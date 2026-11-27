# md2pdf-rs

把 Markdown 文件转换成排版精美的 PDF,复刻 Obsidian 内置「导出为 PDF」的效果。管线与原版一致:先把 Markdown 渲成带阅读视图样式的 HTML,再由 Chromium 的 printToPDF 输出 PDF。程序是单个可执行文件,样式表与 KaTeX 资源都已内嵌,不附带其他文件。

## 快速开始

从 [Releases](https://github.com/naifrog/md2pdf/releases) 下载对应平台的二进制,运行时机器上需要装有 Chrome、Chromium 或 Edge 中的任意一个,程序会自动查找(查找顺序见[命令行参考](docs/reference.md))。

```sh
md2pdf-rs 笔记.md            # 在当前目录生成 笔记.pdf
md2pdf-rs 笔记.md 输出.pdf --format A4 --margin default --title
md2pdf-rs 笔记.md --check    # 只做导出前诊断:公式闭合、表格列数、图片存在性
```

导出默认按标题生成 PDF 书签大纲,`--page-numbers` 可加页脚页码。

仓库的 [examples](examples/) 目录有两份可直接试转的样例:`sample.md` 覆盖标题、代码块、表格与 callout,`gaptest2.md` 覆盖 front matter 与公式。

## 从源码构建

```sh
cargo build --release
# 产物:target/release/md2pdf-rs(Windows 上为 md2pdf-rs.exe)
```

交叉编译 Windows 版、真机冒烟测试与发布打包的方式见[构建与验证](docs/build.md)。

## 文档

- [命令行参考](docs/reference.md):参数、纸张与边距规格、浏览器查找顺序、支持的语法范围
- [构建与验证](docs/build.md):本地构建、交叉编译、冒烟测试
- [设计说明](docs/design.md):管线结构与主要取舍

## 许可

本项目代码以 [MIT 许可证](LICENSE)发布。内嵌的 KaTeX 同为 MIT 许可证,版权归 Khan Academy 与贡献者所有,许可证全文见 [third_party_licenses/katex-MIT.txt](third_party_licenses/katex-MIT.txt)。其余依赖经 crates.io 以包形式引入,各自遵循其许可证。
