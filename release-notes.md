## v1.0.30

### Grok Build 3.36.4

- 首页和设置页显示所选安装包的版本。Windows 可通过 `grok-build.cmd` 或 `cursor.cmd` 找到客户端，也可以在设置中指定安装目录或 `Cursor.exe`。
- 适配输入框右下角的 Grok 4.7 模型入口。原版 Windows x64 和 ARM64 在原生菜单锁定时提供可搜索的本地菜单。
- 统计页修复缓存率标题和时间标签重叠。Windows 窗口支持拖动、最小化、还原及独立关闭请求明细。

### Rust 桌面版（Windows x64）

- 新增可独立运行的 Rust + Tauri 版本。在助手首页选择本地模型，支持原账号和本地资料分别保存选择。两种资料都沿用官方登录与订阅权限。
- 接入流式对话、轮询续读和双向通信。测试模型会向所选渠道发起一次推理，可能消耗额度。遇到 401 或空响应会明确提示失败。
- 新对话按所选模型、推理强度和上下文上限发送。重复发送的同序号消息只处理一次。对话结束时会检查客户端写入确认，遇到拒绝或超时会报告失败。
- 首页、会话分析和请求日志同步显示当轮用量。轮次与渠道请求分开统计，避免重复累加 Token。没有价格信息的请求标为未计价。
- 默认把配置保存在 `%USERPROFILE%\.cursor-byok-rust`，首次使用需单独配置模型。代理仅传给从助手启动的进程。切换版本前请保存工作，正常退出客户端和旧助手，避免端口冲突。
- 目前 Rust 版在助手内选模，检查更新后通过发布页手动下载。原版六个平台的自动更新仍沿用现有安装包。
- Rust 版默认关闭向外部站点转发的代码补全和文件同步。使用自建服务时，请在配置文件中指定可信的 `tabServer.baseURL`，支持 HTTPS 或本机 HTTP 地址。

### 下载哪个文件？（按系统选择）

- **Windows 64 位**　`cursor-byok-1.0.30-windows-x64-installer.exe`（安装版）或 `cursor-byok-1.0.30-windows-x64.zip`（绿色版）
- **Windows 64 位 Rust 独立版**　`cursor-byok-1.0.30-rust-windows-x64.exe`（需要 WebView2，另附同名 `.sha256` 校验文件）
- **Windows ARM64**　`cursor-byok-1.0.30-windows-arm64-installer.exe` 或 `cursor-byok-1.0.30-windows-arm64.zip`
- **Windows 32 位**　`cursor-byok-1.0.30-windows-x32-installer.exe` 或 `cursor-byok-1.0.30-windows-x32.zip`
- **macOS Apple Silicon**　`cursor-byok-1.0.30-macos-arm64.dmg` 或 `cursor-byok-1.0.30-macos-arm64.tar.gz`
- **macOS Intel**　`cursor-byok-1.0.30-macos-x64.dmg` 或 `cursor-byok-1.0.30-macos-x64.tar.gz`
- **Linux 64 位**　`cursor-byok-1.0.30-linux-x64.tar.gz`
