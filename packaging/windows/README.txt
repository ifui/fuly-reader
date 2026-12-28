fuly-reader 最小 PDF 应用（Windows x64 预览包）
================================================

版本：{{VERSION}}
构建时间：{{BUILT_AT}}
源码提交：{{SOURCE_HEAD}}
PDFium：{{PDFIUM_VERSION}}
目标平台：Windows x64

这是一个用于平台验收的只读 PDF 阅读预览包，不是正式安装包。它没有安装程序，
也不写注册表或修改 PDF 文件；解压即可运行。


一、启动
--------

1. 先把整个压缩包解压到同一目录，不要在压缩软件里直接双击程序。
   必须保留 freader.exe 与 pdfium.dll 在同一目录。
2. 双击 START-HERE.cmd，会用同目录的 demo.pdf 打开阅读窗口。
3. 打开自己的 PDF：
   - 把 PDF 文件拖到 START-HERE.cmd 或 freader.exe 上；或
   - 打开命令行，执行（路径有空格时要保留双引号）：

         freader.exe "D:\文档\示例.pdf"

   - freader.exe --help / freader.exe --version 可查看用法与版本。
4. 也可以把 START-HERE.cmd 当作拖放入口：它会优先打开拖入的文件。

窗口启动时可能同时出现一个命令行控制台窗口；这是当前最小入口的形态，关闭
阅读窗口（或控制台窗口）即可退出。未签名的预览程序可能触发 Windows
SmartScreen 提示；这只影响系统信任提示，不代表 PDFium 加载失败。


二、已实现的操作
----------------

- “上一页”“下一页”按钮；页码显示为“当前页 / 总页数”。
- “缩小”“放大”按钮；缩放从 25% 到 400%，每次 25%。
- 键盘：←/PageUp 上一页，→/PageDown 下一页，Home 首页，End 末页。
- 页面区域可滚动；大页面会分块异步渲染，等待时显示“正在准备页面…”。
- 打开失败、文件损坏、缺少动态库或渲染失败时，在窗口内显示错误信息。
- 只读；不会保存、覆盖或修改源 PDF。


三、当前边界
------------

- 仅提供 Windows x64 便携包；Linux 版本没有包含在本包内。
- 单文件、单页显示；没有文件选择对话框，需要拖放或命令行传路径。
- 尚未实现文本选择/复制、搜索、书签/目录、批注、打印、密码输入、
  连续多页滚动、标签页或安装程序。
- 加密或需要密码的 PDF 会显示错误，不会弹出密码输入框。
- 中文、空格等路径请使用引号；如果拖放或启动失败，请记录完整错误文字。
- 本包附有 fuly-reader 的 LICENSE/NOTICE、FUI 的许可证声明以及完整 PDFium
  许可目录；其余 Rust 依赖的许可汇总仍待正式发布前补齐，因此仅用于预览验收。


四、建议的验收项
----------------

1. 双击 START-HERE.cmd 能出现阅读窗口并显示 demo.pdf 第 1 页。
2. 上一页/下一页、Home/End 能正确切换并显示页码。
3. 连续点放大到 400%，等待渲染后能滚动查看，再缩小回 100%。
4. 拖入一个自己的 PDF（建议包含中文或文字内容），检查方向、清晰度与滚动。
5. 用不存在的路径启动，确认出现错误说明而不是静默退出。
6. 如遇问题，请反馈：Windows 版本与架构、做了什么操作、窗口文字或截图、
   以及本包 BUILD-INFO.txt 中的版本和源码提交。


五、包内文件
------------

  freader.exe         主程序（Rust release 构建）
  pdfium.dll          PDFium {{PDFIUM_VERSION}} 动态库
  demo.pdf            内置的两页自造验收 PDF
  START-HERE.cmd      启动示例或拖放入口
  README.txt          本说明
  BUILD-INFO.txt       版本、构建来源与可执行文件哈希
  SHA256SUMS.txt       包内文件校验值
  LICENSE             fuly-reader 的 Apache-2.0 许可
  NOTICE              fuly-reader 与上游声明汇总
  licenses/fui/       FUI 的 LICENSE、NOTICE、TRADEMARKS.md
  licenses/pdfium/    PDFium 包 LICENSE、VERSION、revinfo.json 与 licenses/ 全文

完整包还包含同名的 .zip 和 .zip.sha256；校验时以 .zip.sha256 为准。
