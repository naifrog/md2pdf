# 设计说明

## 管线

```text
Markdown 源码
  → 剥离 front matter、转换 callout(源码预处理)
  → pulldown-cmark 渲染为 HTML,syntect 高亮代码块,公式包上定界符
  → 套入阅读视图样式,组装成临时目录中的完整页面
  → Chromium 加载页面,页内 KaTeX 渲染公式
  → printToPDF 输出 PDF
```

## 为什么打印引擎是 Chromium

Obsidian 的导出本身就跑在 Electron 里,调用的是 Chromium 的 printToPDF。复刻的目标是导出效果一致,因此打印引擎不换:页面在浏览器里如何排版,PDF 里就是什么样,字体、分页与颜色都由同一套引擎决定。代价是运行时依赖本机已安装的浏览器,程序自身不带引擎,这也是二进制能保持 6 MB 量级的前提之一。

## 渲染分工

pulldown-cmark 负责 CommonMark 与表格、任务列表等扩展。它的能力之外有三处由本程序补齐,都集中在 `src/main.rs`:

- callout 在源码层转换。生成的块级 HTML 若直接混回源码,会被解析器按空行切分,因此先渲染成 HTML 片段,以占位符段落过桥,正文渲染后再替换。
- 裸链接成链在事件层手写。pulldown-cmark 没有 linkify,实测开启 GFM 选项也不成链,因此按 GFM 的切分规则扫描文本事件补齐。
- 公式不在 Rust 侧渲染。KaTeX 的资产只有约 0.6 MB,随二进制内嵌,运行时解压到临时目录,在页面内执行官方的 auto-render。这样避免了在 Rust 侧嵌入 JavaScript 引擎或引入 TeX 排版实现。

## 体积取舍

默认 release 配置下二进制约 14.9 MB,最终发布版约 6.4 MB。手段是 `Cargo.toml` 中的体积优先配置,以及两处依赖克制:命令行参数手写解析而不引入 clap,URL 百分号编码手写而不引入 url 库。对一个批处理转换器,opt-level 换体积带来的速度损失没有实际影响;启动耗时的大头始终是浏览器进程本身。

## 跨平台路径

页面、样式与图片都以 file:// URL 引用,URL 必须正规构造,这是跨平台最容易出错的一处。`path_to_file_url` 处理三个问题:Windows 路径的反斜杠、canonicalize 在 Windows 上返回的 `\\?\` 逐字前缀、空格与中文等非 ASCII 字节的百分号编码。输入文件所在目录作为页面的 base,相对路径图片因此按文档位置解析,与输入文件放在中文或带空格的目录中无关。

## 已知限制

- 每次转换处理一个文件,不提供批量与监听模式。
- 不支持的 Obsidian 专有语法见[命令行参考](reference.md),按普通文本输出。
- 代码块高亮主题固定为 syntect 的 InspiredGitHub,正文样式固定为 `assets/style.css` 的一套浅色排版,不提供主题切换。
