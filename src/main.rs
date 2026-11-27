// md2pdf-rs — minimal replica of Obsidian's built-in PDF export, in Rust.
// Same pipeline as the original: markdown -> reading-view-styled HTML ->
// Chromium printToPDF. Differences from the Node version: pulldown-cmark
// renders, syntect highlights, KaTeX runs in-page, and headless_chrome
// drives a locally installed Chrome/Edge over CDP.
//
// Usage: md2pdf-rs <input.md> [output.pdf] [--format A4] [--margin default|minimal|none]
//        [--landscape] [--scale 1] [--title] [--chrome <path-to-chrome>]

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
}

const USAGE: &str = "usage: md2pdf-rs <input.md> [output.pdf] [--format A4] [--margin default|minimal|none] [--landscape] [--scale 1] [--title] [--chrome <path>]";

// Hand-rolled on purpose: clap costs more binary size than this whole parser.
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
    };
    let mut positional: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--landscape" => cli.landscape = true,
            "--title" => cli.title = true,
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

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Build a standards-compliant file:// URL from a filesystem path.
/// Plain string concatenation breaks cross-platform: Windows paths carry
/// backslashes, canonicalize() adds a \\?\ verbatim prefix there, and
/// spaces / non-ASCII bytes (e.g. Chinese folder names) must be %-encoded.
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

/// YAML front matter is metadata, not body text (Obsidian hides it in print too)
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

const CALLOUT_TYPES: [&str; 13] = [
    "note", "tip", "warning", "danger", "info", "quote", "example", "abstract", "question",
    "success", "failure", "todo", "bug",
];

/// Obsidian callouts: a blockquote whose first line is [!type] Title.
/// Rendered separately, then substituted into the final HTML via placeholders
/// (keeps block-level HTML out of the markdown parser's way).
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

fn syntaxes() -> &'static (SyntaxSet, ThemeSet) {
    static SS: OnceLock<(SyntaxSet, ThemeSet)> = OnceLock::new();
    SS.get_or_init(|| (SyntaxSet::load_defaults_newlines(), ThemeSet::load_defaults()))
}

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

/// Bare-URL autolinking, Obsidian/markdown-it linkify style (pulldown-cmark
/// has no linkify): plain-text http(s):// and www. runs become real links.
/// GFM trimming rules: the URL is the run of ASCII graphic characters,
/// minus trailing sentence punctuation and unbalanced closing brackets.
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
        // a bare scheme or "www." with nothing after the dot is not a link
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

fn md_to_html(src: &str) -> String {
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
            // KaTeX auto-render picks these delimiters up in the page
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
    html
}

fn render_body(input: &Path, with_title: bool) -> Result<String, Box<dyn Error>> {
    let raw = std::fs::read_to_string(input)?;
    let (src, callouts) = convert_callouts(&strip_frontmatter(&raw));
    let mut body = md_to_html(&src);
    for (i, c) in callouts.iter().enumerate() {
        body = body.replace(&format!("<p>MD2PDFCALLOUT{i}</p>"), c);
    }
    if with_title {
        let name = input.file_stem().unwrap_or_default().to_string_lossy();
        body = format!("<h1>{}</h1>\n{body}", escape_html(&name));
    }
    Ok(body)
}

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
    // Puppeteer-downloaded Chrome: ~/.cache/puppeteer/chrome/<ver>/<plat>/chrome[.exe]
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
    // Common install locations / PATH names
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

fn paper_size(format: &str) -> (f64, f64) {
    // inches, portrait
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

    let body = render_body(&cli.input, cli.title)?;
    let css = ASSETS.get_file("style.css").unwrap().contents_utf8().unwrap();

    // Stage a temp dir: extracted KaTeX assets + the page itself, loaded via file://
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
        // render math in-page, then give layout a beat (Obsidian sleeps 200 ms too)
        tab.evaluate(
            "renderMathInElement(document.body, { delimiters: [\
               {left: '\\\\(', right: '\\\\)', display: false},\
               {left: '\\\\[', right: '\\\\]', display: true}], throwOnError: false })",
            false,
        )?;
        std::thread::sleep(Duration::from_millis(300));
        let pdf = tab.print_to_pdf(Some(headless_chrome::types::PrintToPdfOptions {
            landscape: Some(cli.landscape),
            display_header_footer: Some(false),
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
