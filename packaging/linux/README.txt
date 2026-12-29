fuly-reader 最小 PDF 应用（Linux ARM64 测试包）
================================================

版本：{{VERSION}}
构建时间：{{BUILT_AT}}
源码提交：{{SOURCE_HEAD}}（{{SOURCE_STATE}}）
PDFium：{{PDFIUM_VERSION}}
目标平台：Linux ARM64（aarch64，glibc 目标 2.23）

这是一个用于平台验收的只读 PDF 阅读预览包，不是正式安装包。它没有安装程序，
也不修改 PDF 文件；解压即可运行。内容是 ARM64 二进制，不是 x86_64 版本。


一、准备与启动
--------------

1. 在 ARM64 Linux 桌面会话中解压，并进入解压出的目录：

       tar -xzf freader-minimal-linux-arm64.tar.gz
       cd freader-minimal-linux-arm64
       chmod +x START-HERE.sh TEST-ARM64.sh freader tests/pdf_engine

   请保留 freader 与 libpdfium.so 在同一目录，不要单独移走主程序。
2. 启动（无需 root）：

       ./START-HERE.sh

   默认打开包内 demo.pdf。
3. 打开自己的 PDF：

       ./START-HERE.sh "/路径/含 空格 或 中文.pdf"

   也可直接调用主程序，但要让 PDFium 同目录：

       FREADER_PDFIUM_PATH="$PWD/libpdfium.so" ./freader "/路径/示例.pdf"

4. `./freader --help`、`./freader --version` 可查看用法与版本。
5. 图形窗口需要桌面会话以及发行版提供的 X11/Wayland 加载库。最小系统若缺
   libx11/libxcb/libxcursor/libxrandr/libxi/libxkbcommon/libfontconfig 等依赖，
   请用系统包管理安装对应运行库后再启动。通过无显示服务的 SSH 登录时不能打开
   窗口；这不是 PDF 渲染错误。本次打包不安装、不捆绑这些桌面系统库。


二、操作与会话日志
-----------------

- “上一页”“下一页”按钮；页码显示为“当前页 / 总页数”。
- “缩小”“放大”按钮；缩放从 25% 到 400%，每次 25%。
- 键盘：←/PageUp 上一页，→/PageDown 下一页，Home 首页，End 末页。
- 页面区域可滚动；大页面分块异步渲染，等待时显示“正在准备页面…”。
- 只读；不会保存、覆盖或修改源 PDF。
- 应用启动时会自动创建会话诊断日志并持续写入，无需手动开启。默认目录是
  `${FREADER_LOG_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/fuly-reader/logs}`；
  若不能创建则回退到系统临时目录下的 `fuly-reader/logs`。文件名形如
  `freader-UTC时间-PID-序号.log`。需要时可用 `find ~/.local/state/fuly-reader/logs -type f`
  查看；也可先设置 `FREADER_LOG_DIR=/路径` 再启动。
- 点击窗口内“导出日志”会把当前日志复制为同目录的独立
  `*-export.log` 文件（重名自动编号，不覆盖旧日志），并在窗口内显示完整导出路径。
  导出失败时窗口会显示错误。导出后继续操作仍追加到原会话日志。
- 日志只记录受控诊断字段（操作事件、页码、缩放、数量、错误分类等），不包含
  PDF 路径、文件名、正文、选中文字或原始错误消息。它不会上传到网络。
- 如果启动后报错，请把窗口文字/截图以及导出的日志文件一起反馈；日志文件本身
  不包含你的 PDF 内容。窗口打不开时，请按上面的默认目录查找本次会话日志。


三、离线自检（可选）
-------------------

在实际 ARM64 Linux 上：

    ./TEST-ARM64.sh

它会启动主程序查版本，并在不打开窗口的情况下运行 PDFium 分块渲染测试，打印
`6 passed` 等内容。自检不打开窗口，只需要系统 C 运行库；如果要在 x86_64
开发机用 QEMU 用户态复核，可设置
`FREADER_QEMU_AARCH64=/path/to/qemu-aarch64` 与可选的
`FREADER_QEMU_SYSROOT=/usr/aarch64-linux-gnu` 后运行同一脚本。

自检通过不等于 GUI 真机验收通过；窗口仍请按下一节人工检查。


四、当前边界
-----------

- 仅提供 Linux ARM64（aarch64，glibc）便携包；Windows/Linux x86_64 或其 ARM
  musl 环境不包含在本包内。glibc 目标下限是 2.23，二进制链接符号最高需要
  GLIBC_2.18；更老或 musl 发行版请反馈发行版信息。
- 单文件、单页显示；没有文件选择对话框或拖放到窗口，需要命令行传路径或用
  START-HERE.sh。命令参数中的路径请保留引号。
- 尚未实现文本选择/复制、搜索、书签/目录、批注、打印、密码输入、连续多页滚动、
  标签页或安装脚本。加密或需要密码的 PDF 会显示错误，不会弹出密码输入框。
- 默认带一个 PDFium 动态库；无需单独安装 PDFium，但文件必须随包保留。
- 本包附有 fuly-reader 的 LICENSE/NOTICE、FUI 的许可证声明以及完整 PDFium
  许可目录；其余 Rust 依赖的许可汇总仍待正式发布前补齐，因此仅用于预览验收。


五、建议的验收项
---------------

1. 桌面会话中 `./START-HERE.sh` 能出现阅读窗口并显示 demo.pdf 第 1 页。
2. “上一页/下一页”与键盘 Home/End 能正确切换并显示页码。
3. 连续放大到 400%，等待渲染后能滚动查看，再缩小回 100%；检查中文/图片仍在
   正确位置、页面无明显缺块。
4. 用自己的含中文路径 PDF 启动，检查方向、清晰度、滚动与内存是否可接受。
5. 用不存在路径启动，确认窗口出现错误说明而不是静默退出。
6. 用 `file freader libpdfium.so` 或 `uname -m` 确认是 ARM aarch64 产物。
7. 执行 `./TEST-ARM64.sh`，确认版本命令与 PDFium 渲染自检通过。
8. 操作几页并点击“导出日志”，反馈：发行版与版本、芯片/架构、窗口文字或截图、
   BUILD-INFO.txt 中的版本与源码提交，以及窗口显示的导出日志路径。


六、包内文件
-----------

  freader                       主程序（Rust release，Zig glibc 目标构建）
  libpdfium.so                  PDFium {{PDFIUM_VERSION}} 动态库（ARM64）
  demo.pdf                      内置的两页自造验收 PDF
  START-HERE.sh                 启动示例或传入文件
  TEST-ARM64.sh                 ARM64 版本与渲染自检入口
  tests/pdf_engine              可执行的 PDFium 引擎集成测试
  tests/fixtures/two_pages.pdf  自检夹具（与 demo.pdf 内容相同）
  README.txt                    本说明
  BUILD-INFO.txt                版本、交叉构建来源与二进制哈希
  SHA256SUMS.txt                包内文件校验值
  LICENSE                       fuly-reader 的 Apache-2.0 许可
  NOTICE                        fuly-reader 与上游声明汇总
  licenses/fui/                 FUI 的 LICENSE、NOTICE、TRADEMARKS.md
  licenses/pdfium/              PDFium 包 LICENSE、VERSION、revinfo.json 与 licenses/ 全文

完整包还包含同名 `.tar.gz` 和 `.tar.gz.sha256`；校验时以 `.tar.gz.sha256` 为准。
在解压目录内可用 `sha256sum -c SHA256SUMS.txt` 核对文件。
