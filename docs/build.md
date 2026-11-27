# 构建与验证

## 前置条件

构建需要 Rust 工具链(用 [rustup](https://rustup.rs/) 安装)。运行需要 Chrome、Chromium 或 Edge 中的任意一个作为打印引擎,查找方式见[命令行参考](reference.md)。

## 构建发布版

```sh
cargo build --release
```

产物在 `target/release/md2pdf-rs`,Linux 上体积约 6.4 MB。`Cargo.toml` 的 release 配置以体积优先(`opt-level = "z"`、LTO、单 codegen unit、`panic = "abort"`、strip),构建时间比默认配置长,属于预期取舍。

## 交叉编译 Windows 版

在 Linux 上构建 Windows 可执行文件:

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

产物在 `target/x86_64-pc-windows-gnu/release/md2pdf-rs.exe`,约 5.7 MB,只依赖 Windows 系统 DLL。以上命令在 rustc 1.100 环境验证通过;若某个环境在链接阶段报找不到链接器,安装 MinGW-w64 后重试。

## 验证

构建后用仓库样例做冒烟验证:

```sh
target/release/md2pdf-rs examples/sample.md --check
target/release/md2pdf-rs examples/sample.md /tmp/sample.pdf
target/release/md2pdf-rs examples/gaptest2.md /tmp/gaptest2.pdf
```

第二份的输出第一页不应出现 `tags`、`author` 等 front matter 字样,公式应渲染为数学排版而不是 `$` 原文。

Windows 版无法在构建机上运行验证,使用 [tools/test_windows.bat](../tools/test_windows.bat) 在真机上检查。发布打包时,把二进制、该脚本与 `examples/` 的两份样例放在同一目录,双击脚本即可依次检查 Edge 探测与两份样例的导出结果,验收点写在脚本结尾的输出里。
