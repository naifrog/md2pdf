@echo off
chcp 65001 >nul
rem md2pdf-rs Windows 冒烟测试：放到解压后的 md2pdf_rs 文件夹里（和 md2pdf-rs.exe 同目录），双击运行。
rem 测两件事：1) 程序能不能自动找到系统 Edge；2) sample / 公式样例能不能正常导出 PDF。
cd /d "%~dp0"

echo ===== 1. Edge 探测 =====
if exist "C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe" (
  echo [OK] 找到 Edge: C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe
) else if exist "C:\Program Files\Microsoft\Edge\Application\msedge.exe" (
  echo [OK] 找到 Edge: C:\Program Files\Microsoft\Edge\Application\msedge.exe
  echo 注意：程序只内置了 (x86) 那条路径，如果下面导出失败，可能是这个原因
) else (
  echo [FAIL] 两条常见 Edge 路径都不存在，请确认 Edge 是否已安装
)

echo.
echo ===== 2. 导出 sample.md（正文/代码/表格/callout）=====
if not exist md2pdf-rs.exe (
  echo [FAIL] 找不到 md2pdf-rs.exe，请确认本脚本和 exe 在同一文件夹
  goto :end
)
md2pdf-rs.exe sample.md test_sample.pdf --format A4
if %errorlevel% neq 0 (
  echo [FAIL] sample 导出失败，错误码 %errorlevel%
) else if exist test_sample.pdf (
  echo [OK] sample 导出成功
  dir test_sample.pdf | findstr /i "test_sample"
) else (
  echo [FAIL] 命令返回成功但没生成 test_sample.pdf
)

echo.
echo ===== 3. 导出 gaptest2.md（frontmatter 剥离 + 公式 + JetBrains Mono 连字）=====
md2pdf-rs.exe gaptest2.md test_formula.pdf --format A4
if %errorlevel% neq 0 (
  echo [FAIL] gaptest2 导出失败，错误码 %errorlevel%
) else if exist test_formula.pdf (
  echo [OK] gaptest2 导出成功
  dir test_formula.pdf | findstr /i "test_formula"
) else (
  echo [FAIL] 命令返回成功但没生成 test_formula.pdf
)

echo.
echo ===== 验收清单 =====
echo - test_sample.pdf：标题、代码高亮、表格、callout 是否正常
echo - test_formula.pdf：第一页不应出现 tags/author；公式应正常渲染；
echo   代码块里的 ^>=、^<=、^&^& 若显示为连字，说明命中了 JetBrains Mono
echo   （没装该字体时自动回退，不报错）

:end
echo.
pause
