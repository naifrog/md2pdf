//! md2pdf-rs:Obsidian 内置 PDF 导出的最小复刻(Rust 版)。
//!
//! 管线与原版一致:Markdown 渲成带阅读视图样式的 HTML,再走 Chromium 的
//! printToPDF。渲染用 pulldown-cmark,代码高亮用 syntect,公式由页面内的
//! KaTeX 渲染,打印由 headless_chrome 通过 CDP 驱动本机的 Chrome/Edge。
//!
//! 用法见仓库 README 与 docs/reference.md。

use headless_chrome::{Browser, LaunchOptions};
use include_dir::{include_dir, Dir};
use pulldown_cmark::{CodeBlockKind, Event, LinkType, Options, Parser, Tag, TagEnd};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;
use syntect::highlighting::ThemeSet;
use syntect::html::highlighted_html_for_string;
use syntect::parsing::SyntaxSet;

// 运行时资源(样式表与 KaTeX)在编译期整目录嵌入二进制,
// 运行时解压到临时目录使用,见 main 的组装阶段。
static ASSETS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/assets");

struct Cli {
    input: PathBuf,
    output: Option<PathBuf>,
    format: String,
    margin: String,
    landscape: bool,
    scale: f64,
    title: bool,
    chrome: Option<PathBuf>,
    page_numbers: bool,
    outline: bool,
    check: bool,
}

const USAGE: &str = "usage: md2pdf-rs <input.md> [output.pdf] [--format A4] [--margin default|minimal|none] [--landscape] [--scale 1] [--title] [--page-numbers] [--no-outline] [--chrome <path>] [--check]";

/// 解析命令行参数。
///
/// 参数解析手写而不引入 clap:本工具把二进制体积当作硬指标,
/// clap 及其派生宏的体积比这段解析代码本身还大。
///
/// 失败:选项缺值、未知选项或缺少输入文件时返回 Err,消息附带用法说明。
fn parse_cli() -> Result<Cli, Box<dyn Error>> {
    let mut cli = Cli {
        input: PathBuf::new(),
        output: None,
        format: "A4".to_string(),
        margin: "default".to_string(),
        landscape: false,
        scale: 1.0,
        title: false,
        chrome: None,
        page_numbers: false,
        outline: true,
        check: false,
    };
    let mut positional: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--landscape" => cli.landscape = true,
            "--title" => cli.title = true,
            "--page-numbers" => cli.page_numbers = true,
            "--no-outline" => cli.outline = false,
            "--check" => cli.check = true,
            "--format" => cli.format = args.next().ok_or("--format needs a value")?,
            "--margin" => cli.margin = args.next().ok_or("--margin needs a value")?,
            "--scale" => {
                cli.scale = args.next().ok_or("--scale needs a value")?.parse()?;
            }
            "--chrome" => {
                cli.chrome = Some(PathBuf::from(args.next().ok_or("--chrome needs a value")?));
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                std::process::exit(0);
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown option: {other}\n{USAGE}").into());
            }
            _ => positional.push(a),
        }
    }
    if positional.is_empty() {
        return Err(format!("missing input file\n{USAGE}").into());
    }
    cli.input = PathBuf::from(positional.remove(0));
    if !positional.is_empty() {
        cli.output = Some(PathBuf::from(positional.remove(0)));
    }
    Ok(cli)
}

/// 转义 HTML 文本内容中的 &, <, >。
///
/// 只用于文本节点与标题等不带属性引号的场合(callout 标题、公式原文、
/// 文件名标题),这些场合不需要转义引号。
fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// 把文件系统路径转换成合规的 file:// URL。
///
/// 不能直接拼接字符串,原因有三:Windows 路径用反斜杠;canonicalize
/// 在 Windows 上返回带 \\?\ 前缀的逐字路径;空格与非 ASCII 字节
/// (如中文目录名)必须做百分号编码。UNC 路径返回 file://主机/ 形式,
/// 其余返回 file:/// 形式。
fn path_to_file_url(p: &Path) -> String {
    let raw = p.to_string_lossy().replace('\\', "/");
    let raw = match raw.strip_prefix("//?/UNC/") {
        Some(rest) => format!("//{rest}"),
        None => match raw.strip_prefix("//?/") {
            Some(rest) => rest.to_string(),
            None => raw,
        },
    };
    fn encode(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for &b in s.as_bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/'
                | b':' | b'@' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b','
                | b';' | b'=' => out.push(b as char),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }
    if let Some(unc) = raw.strip_prefix("//") {
        format!("file://{}", encode(unc))
    } else {
        format!("file:///{}", encode(raw.trim_start_matches('/')))
    }
}

/// 剥离文档开头的 YAML front matter。
///
/// front matter 是元数据而非正文,Obsidian 打印时同样不输出。
/// 判定从严:仅当首行是 --- 且后续存在 --- 或 ... 结束行时才剥离;
/// 不满足时原样返回,避免误删以分隔线开头的正文。
fn strip_frontmatter(src: &str) -> String {
    let mut lines = src.lines();
    if lines.next().map(|l| l.trim()) != Some("---") {
        return src.to_string();
    }
    let rest: Vec<&str> = lines.collect();
    for (i, l) in rest.iter().enumerate() {
        if l.trim() == "---" || l.trim() == "..." {
            return rest[i + 1..].join("\n");
        }
    }
    src.to_string()
}

// 与 Obsidian 内置 callout 对齐的 13 种类型,匹配时不区分大小写。
const CALLOUT_TYPES: [&str; 13] = [
    "note", "tip", "warning", "danger", "info", "quote", "example", "abstract", "question",
    "success", "failure", "todo", "bug",
];

/// 转换 Obsidian callout:首行形如 [!type] 标题的引用块。
///
/// callout 单独渲染成 HTML 后不直接写回源码,而是以占位符段落代替,
/// 正文渲染完成后再替换回来。直接混入块级 HTML 会被解析器按空行
/// 切分,产生破损的标签嵌套。
///
/// 约束:只识别行首为 > 且首行带 [!type] 的块;嵌套 callout 不处理。
/// 返回处理后的源码与按占位符序号排列的 callout HTML。
fn convert_callouts(src: &str) -> (String, Vec<String>) {
    let lines: Vec<&str> = src.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut rendered: Vec<String> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let callout = line.strip_prefix('>').and_then(|rest| {
            let rest = rest.trim_start();
            let inner = rest.strip_prefix("[!")?;
            let close = inner.find(']')?;
            let ty = inner[..close].to_lowercase();
            CALLOUT_TYPES
                .contains(&ty.as_str())
                .then(|| (ty, inner[close + 1..].trim().to_string()))
        });
        match callout {
            Some((ty, title)) => {
                let title = if title.is_empty() {
                    let mut c = ty.chars();
                    match c.next() {
                        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                        None => ty.clone(),
                    }
                } else {
                    title
                };
                let mut inner_lines: Vec<&str> = Vec::new();
                i += 1;
                while i < lines.len() && lines[i].starts_with('>') {
                    inner_lines.push(lines[i].strip_prefix('>').map(|r| r.strip_prefix(' ').unwrap_or(r)).unwrap_or(""));
                    i += 1;
                }
                let inner_html = md_to_html(&inner_lines.join("\n"));
                rendered.push(format!(
                    "<div class=\"callout callout-{ty}\"><div class=\"callout-title\">{}</div>{inner_html}</div>",
                    escape_html(&title)
                ));
                out.push(String::new());
                out.push(format!("MD2PDFCALLOUT{}", rendered.len() - 1));
                out.push(String::new());
            }
            None => {
                out.push(line.to_string());
                i += 1;
            }
        }
    }
    (out.join("\n"), rendered)
}

/// 全局只加载一次的语法库与主题库(二者加载开销都不小)。
/// 主题固定 InspiredGitHub,与 assets/style.css 的代码块底色配套。
fn syntaxes() -> &'static (SyntaxSet, ThemeSet) {
    static SS: OnceLock<(SyntaxSet, ThemeSet)> = OnceLock::new();
    SS.get_or_init(|| (SyntaxSet::load_defaults_newlines(), ThemeSet::load_defaults()))
}

/// 把代码块渲染成带行内样式的高亮 HTML。
///
/// 语言名取围栏标注的第一个词。失败回退:语言未识别或高亮出错时
/// 按纯文本转义输出,单块代码的问题不让整篇转换失败。
fn highlight(code: &str, kind: &CodeBlockKind) -> String {
    let (ss, ts) = syntaxes();
    let lang = match kind {
        CodeBlockKind::Fenced(l) => l.split(',').next().unwrap_or("").trim().to_string(),
        CodeBlockKind::Indented => String::new(),
    };
    let syntax = if lang.is_empty() {
        ss.find_syntax_plain_text()
    } else {
        ss.find_syntax_by_token(&lang).unwrap_or_else(|| ss.find_syntax_plain_text())
    };
    highlighted_html_for_string(code, ss, syntax, &ts.themes["InspiredGitHub"])
        .unwrap_or_else(|_| format!("<pre><code>{}</code></pre>", escape_html(code)))
}

/// 裸链接自动成链,行为对齐 Obsidian 与 markdown-it 的 linkify
/// (pulldown-cmark 没有 linkify,其实测开启 GFM 也不成链,故手写)。
///
/// 切分规则按 GFM:URL 是连续的 ASCII 图形字符,尾部去掉句子标点
/// 与不配平的右括号。www. 开头的链接目标补 http:// 前缀。
///
/// 调用方义务:只能对链接与代码之外的文本事件调用,见 md_to_html
/// 中 link_depth 的维护;重复成链会产生嵌套的 a 标签。
fn autolink_text(text: &str, events: &mut Vec<Event>) {
    let mut rest = text;
    while !rest.is_empty() {
        let mut start: Option<usize> = None;
        for pat in ["https://", "http://", "www."] {
            if let Some(i) = rest.find(pat) {
                if start.map_or(true, |b| i < b) {
                    start = Some(i);
                }
            }
        }
        let Some(start) = start else {
            events.push(Event::Text(rest.to_string().into()));
            return;
        };
        let after = &rest[start..];
        let mut end = 0;
        for (i, c) in after.char_indices() {
            if c.is_ascii() && !c.is_ascii_whitespace() && !matches!(c, '<' | '>' | '"') {
                end = i + c.len_utf8();
            } else {
                break;
            }
        }
        let mut url = &after[..end];
        loop {
            let t = url.trim_end_matches(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '\''));
            let t = if t.ends_with(')') && t.matches(')').count() > t.matches('(').count() {
                &t[..t.len() - 1]
            } else {
                t
            };
            let t = if t.ends_with(']') && t.matches(']').count() > t.matches('[').count() {
                &t[..t.len() - 1]
            } else {
                t
            };
            if t.len() == url.len() {
                break;
            }
            url = t;
        }
        // 只有协议头或光秃秃的 www. 不算链接,按原文输出后继续扫描
        let host_part = url.split("://").nth(1).unwrap_or(url);
        if host_part.len() < 3 || !host_part.contains('.') {
            events.push(Event::Text(rest[..start + 4].to_string().into()));
            rest = &rest[start + 4..];
            continue;
        }
        if start > 0 {
            events.push(Event::Text(rest[..start].to_string().into()));
        }
        let href: String = if url.starts_with("www.") {
            format!("http://{url}")
        } else {
            url.to_string()
        };
        events.push(Event::Start(Tag::Link {
            link_type: LinkType::Inline,
            dest_url: href.into(),
            title: "".into(),
            id: "".into(),
        }));
        events.push(Event::Text(url.to_string().into()));
        events.push(Event::End(TagEnd::Link));
        rest = &rest[start + url.len()..];
    }
}

/// 转义一行表格源码中公式内的竖线。
///
/// 表格单元格里的 $...$ 若含未转义的 |(绝对值符号),会被解析器
/// 当成列分隔符,公式被拆散且不报错。此函数在解析前把公式内、
/// 行内代码外的 | 改写为 \|,与 GFM 的表格规则一致。
fn escape_pipes_in_table_row(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut in_code = false;
    let mut in_math = false;
    let mut prev = '\0';
    for c in line.chars() {
        match c {
            '`' => {
                in_code = !in_code;
                out.push(c);
            }
            '$' if !in_code && prev != '\\' => {
                in_math = !in_math;
                out.push(c);
            }
            '|' if in_math && prev != '\\' => out.push_str("\\|"),
            _ => out.push(c),
        }
        prev = c;
    }
    out
}

/// 对全文的表格行应用 escape_pipes_in_table_row。
///
/// 只处理行首为 | 的行;围栏代码块与块级公式 $$ 内部的行原样保留,
/// 避免改动代码示例与多行公式的内容。
fn fix_table_math(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut in_fence = false;
    let mut in_display = false;
    for line in src.lines() {
        let t = line.trim_start();
        if t.starts_with("```") {
            in_fence = !in_fence;
        }
        let was_display = in_display;
        if line.matches("$$").count() % 2 == 1 {
            in_display = !in_display;
        }
        if !in_fence && !was_display && !in_display && t.starts_with('|') {
            out.push_str(&escape_pipes_in_table_row(line));
        } else {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// 按未转义的 | 切分表格行并统计列数。
/// 首尾都有竖线时列数是竖线数减一,只有一端有时相等,都没有时加一。
fn count_table_cells(line: &str) -> usize {
    let mut pipes = 0usize;
    let mut prev = '\0';
    for c in line.chars() {
        if c == '|' && prev != '\\' {
            pipes += 1;
        }
        prev = c;
    }
    match (line.trim_start().starts_with('|'), line.trim_end().ends_with('|')) {
        (true, true) => pipes - 1,
        (true, false) | (false, true) => pipes,
        (false, false) => pipes + 1,
    }
}

/// 判断一行是否为表格的分隔行(每列形如 ---、:---:)。
fn is_delimiter_row(line: &str) -> bool {
    line.split('|')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .all(|s| s.chars().all(|c| c == '-' || c == ':') && s.contains('-'))
}

/// 统计一行中行内代码之外、未转义的 $ 个数。
fn count_dollars(line: &str) -> usize {
    let mut n = 0;
    let mut in_code = false;
    let mut prev = '\0';
    for c in line.chars() {
        match c {
            '`' => in_code = !in_code,
            '$' if !in_code && prev != '\\' => n += 1,
            _ => {}
        }
        prev = c;
    }
    n
}

/// 提取一行中的 Markdown 图片路径。
fn image_paths(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    while let Some(i) = rest.find("![") {
        let after = &rest[i..];
        let Some(close) = after.find("](") else { break };
        let after = &after[close + 2..];
        let Some(end) = after.find(')') else { break };
        out.push(after[..end].trim());
        rest = &after[end..];
    }
    out
}

/// 导出前诊断:检查会静默损坏输出的三类问题,每条带源文件行号。
///
/// 覆盖块级与行内公式未闭合、表格行列数与表头不一致、本地图片
/// 不存在。货币写法如 $5 与 $10 成对出现不会触发公式告警;
/// 诊断只提示不拦截,导出照常进行,--check 模式下则只诊断。
fn diagnose(src: &str, input_dir: &Path) -> Vec<String> {
    let mut issues = Vec::new();
    let mut in_fence = false;
    let mut display_start: Option<usize> = None;
    let mut header_cells: Option<usize> = None;
    for (idx, line) in src.lines().enumerate() {
        let n = idx + 1;
        let t = line.trim_start();
        if t.starts_with("```") {
            in_fence = !in_fence;
            header_cells = None;
            continue;
        }
        if in_fence {
            continue;
        }
        if line.matches("$$").count() % 2 == 1 {
            display_start = if display_start.is_none() { Some(n) } else { None };
            header_cells = None;
            continue;
        }
        if display_start.is_some() {
            continue;
        }
        if count_dollars(line) % 2 == 1 {
            issues.push(format!("第 {n} 行:行内公式 $ 可能未闭合"));
        }
        if t.starts_with('|') {
            if !is_delimiter_row(line) {
                let cells = count_table_cells(line);
                match header_cells {
                    None => header_cells = Some(cells),
                    Some(h) if cells != h => issues.push(format!(
                        "第 {n} 行:表格行有 {cells} 列,与表头 {h} 列不一致(公式中的 | 请写成 \\| 或 \\lvert/\\rvert)"
                    )),
                    _ => {}
                }
            }
        } else if !t.is_empty() {
            header_cells = None;
        }
        for p in image_paths(line) {
            if p.starts_with("http://") || p.starts_with("https://") || p.starts_with("data:") {
                continue;
            }
            let full = if Path::new(p).is_absolute() {
                PathBuf::from(p)
            } else {
                input_dir.join(p)
            };
            if !full.exists() {
                issues.push(format!("第 {n} 行:图片不存在:{p}"));
            }
        }
    }
    if let Some(s) = display_start {
        issues.push(format!("第 {s} 行:块级公式 $$ 未闭合"));
    }
    issues
}

/// 提取块级公式:以占位符段落代替 $$...$$ 整段,渲染后再换回。
///
/// 块级公式交给 pulldown-cmark 解析有个硬伤:公式内部若有一行
/// 只写一个 =(或若干 -),会被 CommonMark 当成 Setext 标题
/// 下划线(或分隔线),段落被劈开,公式整体退化为普通文本,
/// $$ 便原样出现在 PDF 里。此函数在解析前把块级公式整段摘出,
/// 与 callout 的占位符手法相同:公式内容不经过 Markdown 块级
/// 解析,只在页面阶段交给 KaTeX。
///
/// 识别范围:行首(容许前导空白)出现 $$ 的块级公式,包括 $$
/// 与内容同行、跨多行的写法;围栏代码块内的 $$ 不处理。
/// 未闭合的 $$ 块原样保留,由 diagnose 负责报告,不在此吞掉。
/// 返回处理后的源码与按占位符序号排列的公式原文。
fn extract_display_math(src: &str) -> (String, Vec<String>) {
    let lines: Vec<&str> = src.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut maths: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim_start();
        if t.starts_with("```") {
            in_fence = !in_fence;
            out.push(line.to_string());
            i += 1;
            continue;
        }
        if in_fence || !t.starts_with("$$") {
            out.push(line.to_string());
            i += 1;
            continue;
        }
        // 进入块级公式:收集自 $$ 起、到下一个 $$ 止的原文
        let mut content: Vec<String> = Vec::new();
        let mut raw: Vec<String> = vec![line.to_string()];
        let rest = &t[2..];
        let mut closed = false;
        let mut trailing = String::new();
        if let Some(end) = rest.find("$$") {
            content.push(rest[..end].to_string());
            trailing = rest[end + 2..].to_string();
            closed = true;
            i += 1;
        } else {
            if !rest.is_empty() {
                content.push(rest.to_string());
            }
            i += 1;
            while i < lines.len() {
                let l2 = lines[i];
                raw.push(l2.to_string());
                if let Some(end) = l2.find("$$") {
                    let before = &l2[..end];
                    if !before.is_empty() {
                        content.push(before.to_string());
                    }
                    trailing = l2[end + 2..].to_string();
                    closed = true;
                    i += 1;
                    break;
                }
                content.push(l2.to_string());
                i += 1;
            }
        }
        if !closed {
            out.extend(raw);
            break;
        }
        maths.push(content.join("\n").trim().to_string());
        out.push(String::new());
        out.push(format!("MD2PDFMATH{}", maths.len() - 1));
        out.push(String::new());
        if !trailing.trim().is_empty() {
            out.push(trailing);
        }
    }
    (out.join("\n"), maths)
}

/// 把 Markdown 源码渲染为正文 HTML。
///
/// 在 pulldown-cmark 的事件流上做三处改写:代码块换成 syntect 高亮,
/// 公式包上定界符(渲染在页面阶段),链接之外的裸链接成链。
/// 解析前先提取块级公式(见 extract_display_math),再经
/// fix_table_math 转义表格公式内的竖线。
/// callout 占位符段落在此保持原样,替换由 render_body 完成。
fn md_to_html(src: &str) -> String {
    let (extracted, maths) = extract_display_math(src);
    let src = &fix_table_math(&extracted);
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_MATH);
    opts.insert(Options::ENABLE_FOOTNOTES);

    let mut events: Vec<Event> = Vec::new();
    let mut parser = Parser::new_ext(src, opts);
    let mut link_depth = 0usize;
    while let Some(ev) = parser.next() {
        match ev {
            Event::Text(t) if link_depth == 0 => autolink_text(&t, &mut events),
            Event::Start(Tag::CodeBlock(kind)) => {
                let mut code = String::new();
                for e2 in parser.by_ref() {
                    match e2 {
                        Event::Text(t) => code.push_str(&t),
                        Event::End(TagEnd::CodeBlock) => break,
                        _ => {}
                    }
                }
                events.push(Event::Html(highlight(&code, &kind).into()));
            }
            // 公式不在此渲染:只包上 \( \) 或 \[ \] 定界符,
            // 页面加载后由 KaTeX auto-render 处理(见 main)
            Event::InlineMath(t) => {
                events.push(Event::InlineHtml(format!("<span class=\"math\">\\({}\\)</span>", escape_html(&t)).into()));
            }
            Event::DisplayMath(t) => {
                events.push(Event::Html(format!("<div class=\"math\">\\[{}\\]</div>", escape_html(&t)).into()));
            }
            other => {
                match &other {
                    Event::Start(Tag::Link { .. }) => link_depth += 1,
                    Event::End(TagEnd::Link) => link_depth = link_depth.saturating_sub(1),
                    _ => {}
                }
                events.push(other);
            }
        }
    }
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events.into_iter());
    for (i, m) in maths.iter().enumerate() {
        html = html.replace(
            &format!("<p>MD2PDFMATH{i}</p>"),
            &format!("<div class=\"math\">\\[{}\\]</div>", escape_html(m)),
        );
    }
    html
}

/// 由 Markdown 原文生成正文 HTML:剥 front matter,转 callout,
/// 渲染后把占位符替换为 callout 的 HTML。
///
/// 独占一段的图片打上 fig 类,供样式表把图片与紧随的图注
/// 保持在同一页。with_title 为真时在正文前加一级标题,
/// 内容是输入文件的主名,对应 Obsidian 导出的文件名标题开关。
fn render_body(input: &Path, raw: &str, with_title: bool) -> Result<String, Box<dyn Error>> {
    let (src, callouts) = convert_callouts(&strip_frontmatter(raw));
    let mut body = md_to_html(&src);
    for (i, c) in callouts.iter().enumerate() {
        body = body.replace(&format!("<p>MD2PDFCALLOUT{i}</p>"), c);
    }
    body = body.replace("<p><img ", "<p class=\"fig\"><img ");
    if with_title {
        let name = input.file_stem().unwrap_or_default().to_string_lossy();
        body = format!("<h1>{}</h1>\n{body}", escape_html(&name));
    }
    Ok(body)
}

/// 查找可用的 Chromium 内核浏览器,顺序是与用户文档一致的契约,
/// 不要随意调换:--chrome 参数,CHROME_PATH 环境变量,Puppeteer
/// 下载的 Chrome,系统常见安装位置与 PATH 中的命令名。
///
/// 失败:全部落空时返回 None,由调用方报错。
fn find_chrome(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(p) = std::env::var("CHROME_PATH") {
        let p = PathBuf::from(p);
        if p.exists() {
            return Some(p);
        }
    }
    // Puppeteer 下载的 Chrome:~/.cache/puppeteer/chrome/<版本>/<平台>/chrome[.exe]
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from).or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from)) {
        let base = home.join(".cache").join("puppeteer").join("chrome");
        if let Ok(versions) = std::fs::read_dir(&base) {
            for v in versions.flatten() {
                for sub in ["chrome-linux64", "chrome-win64", "chrome-mac-arm64", "chrome-mac-x64"] {
                    for exe in ["chrome", "chrome.exe", "Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"] {
                        let cand = v.path().join(sub).join(exe);
                        if cand.exists() {
                            return Some(cand);
                        }
                    }
                }
            }
        }
    }
    // 系统常见安装位置与 PATH 中的命令名
    let candidates = [
        "google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "chrome",
        "microsoft-edge", "msedge",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_absolute() && p.exists() {
            return Some(p);
        }
        if let Ok(paths) = std::env::var("PATH") {
            for dir in std::env::split_paths(&paths) {
                for name in [c.to_string(), format!("{c}.exe")] {
                    let cand = dir.join(name);
                    if cand.exists() {
                        return Some(cand);
                    }
                }
            }
        }
    }
    None
}

/// 返回纸张的 (宽, 高),单位英寸,是 CDP printToPDF 的入参要求。
/// 一律按纵向给出;横向由打印参数的 landscape 标志处理,
/// 不要在这里交换宽高。未知名称按 A4 处理,调用方负责先校验。
fn paper_size(format: &str) -> (f64, f64) {
    match format.to_ascii_uppercase().as_str() {
        "A3" => (11.69, 16.54),
        "A5" => (5.83, 8.27),
        "LEGAL" => (8.5, 14.0),
        "LETTER" => (8.5, 11.0),
        "TABLOID" => (11.0, 17.0),
        _ => (8.27, 11.69), // A4
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let cli = parse_cli()?;
    let output = cli.output.clone().unwrap_or_else(|| cli.input.with_extension("pdf"));
    let input_dir = cli.input.canonicalize()?.parent().unwrap().to_path_buf();

    let raw = std::fs::read_to_string(&cli.input)?;
    let issues = diagnose(&raw, &input_dir);
    if cli.check {
        for i in &issues {
            println!("{i}");
        }
        if issues.is_empty() {
            println!("未发现问题");
            return Ok(());
        }
        std::process::exit(1);
    }
    for i in &issues {
        eprintln!("warning: {i}");
    }

    let body = render_body(&cli.input, &raw, cli.title)?;
    let css = ASSETS.get_file("style.css").unwrap().contents_utf8().unwrap();

    // 在临时目录组装页面:解压内嵌资源并写出 index.html,再以 file://
    // 加载。页面必须有真实文件地址,本地图片与 KaTeX 字体才允许加载;
    // 目录名带进程号,避免并发运行互相覆盖;用完尽力删除,删不掉不报错。
    let tmp = std::env::temp_dir().join(format!("md2pdf-rs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp)?;
    ASSETS.extract(&tmp)?;
    let katex_dir = tmp.join("katex");
    let doc_title = cli
        .input
        .file_stem()
        .map(|s| escape_html(&s.to_string_lossy()))
        .unwrap_or_default();
    let page_html = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <title>{doc_title}</title>\
         <base href=\"{}\">\
         <link rel=\"stylesheet\" href=\"{}\">\
         <style>{css}</style></head>\
         <body><div class=\"markdown-preview-view markdown-rendered\">{body}</div>\
         <script src=\"{}\"></script>\
         <script src=\"{}\"></script>\
         </body></html>",
        format!("{}/", path_to_file_url(&input_dir)),
        path_to_file_url(&katex_dir.join("katex.min.css")),
        path_to_file_url(&katex_dir.join("katex.min.js")),
        path_to_file_url(&katex_dir.join("auto-render.min.js")),
    );
    let page_path = tmp.join("index.html");
    std::fs::write(&page_path, page_html)?;

    let chrome = find_chrome(cli.chrome.clone()).ok_or(
        "no Chrome/Chromium/Edge found — install one, set CHROME_PATH, or pass --chrome <path>",
    )?;

    // 参数取值先校验,再启动浏览器,配置错误尽早暴露
    const FORMATS: [&str; 6] = ["A3", "A4", "A5", "LEGAL", "LETTER", "TABLOID"];
    if !FORMATS.contains(&cli.format.to_ascii_uppercase().as_str()) {
        return Err(format!(
            "unknown --format \"{}\" (expected A3/A4/A5/Legal/Letter/Tabloid)",
            cli.format
        )
        .into());
    }
    if !["default", "minimal", "none"].contains(&cli.margin.as_str()) {
        return Err(format!(
            "unknown --margin \"{}\" (expected default/minimal/none)",
            cli.margin
        )
        .into());
    }

    let (pw, ph) = paper_size(&cli.format);
    let margin_in = match cli.margin.as_str() {
        "none" => 0.0,
        "minimal" => 5.0 / 25.4,
        _ => 10.0 / 25.4,
    };

    // 浏览器流程收进闭包:成功与失败都汇合到后面同一点,
    // 统一做临时目录清理与结果写出
    let result = (|| -> Result<Vec<u8>, Box<dyn Error>> {
        let browser = Browser::new(LaunchOptions {
            headless: true,
            sandbox: false,
            path: Some(chrome),
            idle_browser_timeout: Duration::from_secs(60),
            ..Default::default()
        })?;
        let tab = browser.new_tab()?;
        tab.navigate_to(&path_to_file_url(&page_path))?;
        tab.wait_until_navigated()?;
        // 先在页面内渲染公式,再等 300 ms 让字体与布局稳定后打印
        // (Obsidian 导出同样留了 200 ms 等待)。渲染脚本报错时中止
        // 转换,不输出带着公式原文的 PDF
        tab.evaluate(
            "renderMathInElement(document.body, { delimiters: [\
               {left: '\\\\(', right: '\\\\)', display: false},\
               {left: '\\\\[', right: '\\\\]', display: true}], throwOnError: false })",
            false,
        )?;
        std::thread::sleep(Duration::from_millis(300));
        let pdf = tab.print_to_pdf(Some(headless_chrome::types::PrintToPdfOptions {
            landscape: Some(cli.landscape),
            display_header_footer: Some(cli.page_numbers),
            header_template: Some("<span></span>".to_string()),
            footer_template: Some(
                "<div style=\"font-size: 9px; width: 100%; text-align: center; color: #999;\"><span class=\"pageNumber\"></span> / <span class=\"totalPages\"></span></div>"
                    .to_string(),
            ),
            generate_document_outline: Some(cli.outline),
            print_background: Some(true),
            scale: Some(cli.scale.clamp(0.1, 2.0)),
            paper_width: Some(pw),
            paper_height: Some(ph),
            margin_top: Some(margin_in),
            margin_bottom: Some(margin_in),
            margin_left: Some(margin_in),
            margin_right: Some(margin_in),
            ..Default::default()
        }))?;
        Ok(pdf)
    })();

    let _ = std::fs::remove_dir_all(&tmp);
    let pdf = result?;
    std::fs::write(&output, pdf)?;
    println!("PDF saved to {}", output.display());
    Ok(())
}
