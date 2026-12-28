## v1.0.34

### Windows 启动与退出

- 修复其他窗口无响应时助手长时间停在「启动中」或点击托盘「退出」后进程仍然存在的问题。已有服务就绪时复用该服务。退出期间取消后续启动，避免端口再次被占用。
- 修复原版在检查或下载更新时从托盘退出，窗口已经消失但后台进程卡住的问题。正常退出时取消下载不再提示更新失败。
- 默认点击右上角 × 会收进托盘。要完全退出，请右击系统托盘图标，选择「退出」。退出助手不会强制关闭正在工作的编辑器。
- Rust 版从首页启动 Grok Build 时会先启动所需的本地服务。重启前只检查所选安装目录的编辑器窗口，等待保存期间可以退出助手。
- 修复 Rust 版首页「委派任务」定时刷新报错，恢复任务状态查询和取消。

### Grok Build 3.36.4 对话选模

- Windows x64 Rust 版接入输入框右下角的本地模型菜单。先到「模型」页启用渠道，再从助手启动 Grok Build。原账号请在首页开启「对话选模」，本地资料默认提供对话入口。
- 修复原版首次打开菜单时选项为空，以及搜索框取得焦点后菜单消失的问题。
- 选择「这台电脑」后，点击输入框右下角锁定的模型名即可搜索本地模型。新对话页的选择会更新当前资料的默认值。在已有对话里选模型只影响这条对话，退出助手后临时选择会清除。
- 菜单由助手提供，官方账号、登录和订阅沿用原客户端。使用官方上游或远程环境时不显示本地菜单。
- 原版通过应用内更新。Rust 独立版请在发布页下载同名可执行文件和校验文件，继续使用原 Rust 配置。两个版本的配置目录相互独立，切换前请保存工作并退出旧助手和客户端。

### 下载哪个文件？（按系统选择）

Windows 在「设置 → 系统 → 关于」查看系统类型，按操作系统位数和处理器架构选包。macOS 在「关于本机」查看芯片或处理器，M 系列选 Apple Silicon。Linux 可运行 `uname -m`，显示 `x86_64` 时选 Linux 64 位。

- **Windows 64 位**　`cursor-byok-1.0.34-windows-x64-installer.exe`（安装版）或 `cursor-byok-1.0.34-windows-x64.zip`（绿色版）
- **Windows 64 位 Rust 独立版**　`cursor-byok-1.0.34-rust-windows-x64.exe`（需要 WebView2，另附同名 `.sha256` 校验文件）
- **Windows ARM64**　`cursor-byok-1.0.34-windows-arm64-installer.exe` 或 `cursor-byok-1.0.34-windows-arm64.zip`
- **Windows 32 位**　`cursor-byok-1.0.34-windows-x32-installer.exe` 或 `cursor-byok-1.0.34-windows-x32.zip`
- **macOS Apple Silicon**　`cursor-byok-1.0.34-macos-arm64.dmg` 或 `cursor-byok-1.0.34-macos-arm64.tar.gz`
- **macOS Intel**　`cursor-byok-1.0.34-macos-x64.dmg` 或 `cursor-byok-1.0.34-macos-x64.tar.gz`
- **Linux 64 位**　`cursor-byok-1.0.34-linux-x64.tar.gz`
