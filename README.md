# Cursor助手

<p align="center">
  <img src="frontend/src/assets/logo.png" width="96" alt="Cursor助手 logo" />
</p>

<h1 align="center">Cursor助手</h1>

<p align="center">面向 Cursor 的本地模型适配、代理网关、用量统计与 Agent 工作台。</p>

<p align="center">
  <a href="https://github.com/Sakana-yuyu/cursor-byok/releases"><img src="https://img.shields.io/github/v/release/Sakana-yuyu/cursor-byok?display_name=tag&logo=github&label=Release" alt="Latest release" /></a>
  <a href="https://github.com/Sakana-yuyu/cursor-byok/actions/workflows/build.yml"><img src="https://img.shields.io/github/actions/workflow/status/Sakana-yuyu/cursor-byok/build.yml?logo=githubactions&label=Build" alt="Build status" /></a>
  <a href="https://github.com/Sakana-yuyu/cursor-byok/blob/main/LICENSE"><img src="https://img.shields.io/github/license/Sakana-yuyu/cursor-byok?logo=opensourceinitiative&label=License" alt="License" /></a>
  <a href="https://go.dev/"><img src="https://img.shields.io/badge/Go-1.25-00ADD8?logo=go&logoColor=white" alt="Go 1.25" /></a>
  <a href="https://linux.do/"><img src="https://img.shields.io/badge/Community-Linux.do-111827?logo=discourse&logoColor=white" alt="Linux.do community" /></a>
</p>

<p align="center">
  <a href="#快速开始">快速开始</a> ·
  <a href="#功能概览">功能概览</a> ·
  <a href="#模型配置与可用性管理">模型配置与可用性管理</a> ·
  <a href="#视频与动态图">视频与动态图</a> ·
  <a href="#社区与反馈">社区与反馈</a>
</p>

<p align="center">
  <img src="docs/assets/home-preview.png" width="960" alt="Cursor助手 首页预览" />
</p>

<p align="center">
  <img src="docs/assets/model-config-preview.png" width="960" alt="Cursor助手 模型配置页预览" />
</p>

> 把自己的模型 API 接入 Cursor，在本地完成供应商管理、协议适配、模型路由、用量统计、自动委派和问题排查。

## 为什么使用 Cursor助手

Cursor 本身负责优秀的编辑器与 Agent 体验，Cursor助手负责把模型连接与本地运行链路整理好：你可以继续使用 Cursor 的工具调用和任务工作流，同时自由选择官方 API、兼容网关或自建服务。

## 功能概览

| 图标 | 能力 | 说明 |
| :---: | --- | --- |
| <img src="frontend/public/supplier-icons/openai.svg" width="22" height="22" alt="OpenAI" /> | 多供应商接入 | OpenAI 兼容接口、Anthropic 原生协议、Gemini 原生协议与常见第三方网关。 |
| <img src="https://cdn.simpleicons.org/serverless/10AD5D" width="22" alt="Gateway" /> | 本地代理网关 | 在本机完成 Cursor 与模型供应商之间的请求转发和流式事件转换。 |
| <img src="https://cdn.simpleicons.org/googleanalytics/4285F4" width="22" alt="Metrics" /> | 用量与费用统计 | 查看请求数、输入/输出 token、缓存命中率、站点消耗和估算费用。 |
| <img src="https://cdn.simpleicons.org/robotframework/10AD5D" width="22" alt="Agent" /> | Agent 与 Multitask | 支持 Explorer 子代理、视觉委派、监督状态和 Cursor Task 状态同步。 |
| <img src="https://cdn.simpleicons.org/icloud/4F46E5" width="22" alt="Catalog" /> | 模型目录与自动匹配 | 拉取供应商模型目录，自动匹配上下文窗口，并支持模型可用性探测。 |
| <img src="https://cdn.simpleicons.org/bugcrowd/F59E0B" width="22" alt="Debug" /> | Debug 与诊断 | 保存脱敏后的请求链路、provider pass、工具调用和终态信息，方便定位问题。 |
| <img src="frontend/public/supplier-icons/privacy-shield.svg" width="22" height="22" alt="Privacy" /> | 本地凭据管理 | API Key 与余额查询凭据由本地配置管理；发布到云端的源码不包含用户凭据。 |
| <img src="https://cdn.simpleicons.org/rotate/10AD5D" width="22" alt="Rotation" /> | 多密钥轮换 | 同一模型可配置多把备用密钥，自动轮换并按密钥独立处理冷却与失败。 |
| <img src="https://cdn.simpleicons.org/shieldcheck/10AD5D" width="22" alt="Availability" /> | 可用性保护 | 可选择开启“测试失败自动停用”，失败模型会从 Cursor 列表和请求路由中排除，成功后自动恢复。 |

### 模型配置与可用性管理

模型配置页采用左侧供应商/模型列表、右侧详情面板的主从布局，常用操作集中在同一页：

- **供应商分组**：可按名称或连接地址分组，支持搜索、拉取模型目录和一键诊断优化。
- **模型测试**：对单个模型或整组模型执行测试，查看可用状态、首响应、首字和输出速度。
- **多密钥池**：在模型编辑器的“备用密钥”中每行填写一把密钥，系统会把主密钥与备用密钥作为独立候选进行轮换。
- **测试失败自动停用**：在页面顶部手动开启后，失败模型自动标记为“已停用”，不会出现在 Cursor 模型列表，也不会参与路由；测试成功或点击“启用”后恢复。
- **诊断与统计**：通过侧边栏进入“诊断”查看协议问题和运行证据，进入“会话分析”查看请求、token、缓存和耗时明细。

### 支持的平台

- Windows x64、Windows ARM64、Windows x32
- Linux x64
- macOS Intel、macOS Apple Silicon

发布包会由 GitHub Actions 自动构建，前往 [Releases](https://github.com/Sakana-yuyu/cursor-byok/releases) 下载对应平台版本。

## 视频与动态图

### 60 秒快速演示

<video controls muted loop playsinline poster="docs/assets/home-preview.png" width="960">
  <source src="docs/assets/cursor-assistant-demo.mp4" type="video/mp4" />
  当前环境不支持内嵌视频，请直接打开 <a href="docs/assets/cursor-assistant-demo.mp4">演示视频</a>。
</video>

### GIF 预览

![Cursor助手 配置与统计动态图](docs/assets/cursor-assistant-demo.gif)

视频和 GIF 展示浏览器预览模式中的真实界面状态，演示数据为本地 mock 数据，不会发送真实 API 请求，也不包含真实密钥。

## 快速开始

### 1. 下载并安装

1. 打开 [GitHub Releases](https://github.com/Sakana-yuyu/cursor-byok/releases)。
2. 下载对应平台的安装包或压缩包。
3. Windows 如果出现 SmartScreen 提示，确认文件来源后选择“更多信息”并继续运行。
4. 启动 Cursor助手，首次启动会在用户数据目录生成本地 MITM CA；私钥不会写入源码仓库。

### 2. 添加并验证模型

1. 通过左侧导航进入“模型配置”。
2. 点击左栏顶部的 `+`，或进入已有供应商后添加模型。
3. 填写 API 地址、API Key 和模型 ID；需要容灾时，在“备用密钥”中每行填写一把密钥。
4. 优先点击“拉取模型”，从供应商目录选择模型。
5. 点击“测试”确认请求能够正常返回。
6. 如果希望自动隔离不可用模型，在页面顶部开启“测试失败自动停用”。
7. 保存配置；停用的模型可在模型卡片上点击“启用”恢复。

> 地址要填写供应商实际使用的协议入口。不同供应商可能分别要求 /v1、Anthropic 原生入口、Gemini /v1beta 或网关自定义路径；如果模型列表为空，先检查地址、鉴权方式和模型目录接口是否匹配。

### 3. 让 Cursor 使用本地代理

1. 在首页启动本地服务。
2. 点击“修复 Cursor 配置”，让应用写入本地代理地址。
3. 完全退出并重新打开 Cursor，使代理设置生效。
4. 在 Cursor 中发送一条普通请求，确认模型回复和工具调用均正常。

#### 模型自动配置与轮次统计

- 供应商导入模型后可自动识别上下文、输出上限和支持的思考档位。手动设置的较小窗口会保留。详见[模型参数和官方来源](docs/model-catalog-2026-12.md)。
- 首页按主对话运行计轮次。一次对话中的多次工具调用、重试只结算一轮。预热、选模指令、总结与子代理调用不单独计轮次。异常和取消单列，站点消耗仍按模型调用统计。
- 「全部」读取累计轮次，自定义日期按本机自然日统计。旧版原生通道缺少结束记录时，仅在保留首条调用且最后一次成功输出的可识别记录中只读推算。历史推算可能无法区分工具回传后的中断，超出明细保留范围的漏记无法追溯。

#### Grok Build 独立窗口

以下步骤适用于 Windows 版 Grok Build 3.34.14。客户端的程序名仍是 `Cursor.exe`。

1. **原账号和本地资料共用一次官方登录。** 如果 Grok Build 已显示账号和新聊天，沿用本次登录即可。第一次使用时，可从原快捷方式打开 Grok Build，按提示完成网页登录，等桌面端显示账号后再继续。助手通过用户目录下的 `.grok/build-desktop` 识别新版客户端。
2. 在助手的**设置 → 服务与模型 → Cursor 与服务 → 本地配置**里，将**运行模式**设为**本地服务模式**。启用一个测试通过的自选模型，按下表选择 **Grok Build 接入方式**。
3. 在助手首页的 **Grok Build 资料**中选择**原账号**或**本地资料**，再从 **Grok Build 本地模型**中选择已启用的渠道。启动本地服务，确认客户端使用本机代理。首次使用会沿用助手的本地证书安装流程。
4. 点击**启动 Grok Build**。如果客户端正在运行，等任务结束并保存工作，再点**重启**，让新进程读取代理和证书设置。点**取消**会保留当前窗口。如果助手未识别安装位置，在设置里指定原快捷方式指向的 `Cursor.exe`。
5. 用一个临时目录新建本机对话，让它读取测试文件，再追问文件中的内容。正常情况下会看到工具卡片和回答。关掉客户端再从助手打开，原会话仍能继续。普通回复不再额外显示“已总结聊天上下文”，真正压缩上下文时仍可看到提示。

| 接入方式 | 用途 |
| --- | --- |
| 本地模型 | 默认保留新版窗口和本机 Agent。助手将对话交给所选供应商，窗口配置、登录、账号与订阅状态仍由官方提供。 |
| 本地模型 + 官方服务 | 保留本地模型，允许客户端按账号设置使用官方补全、审查、语音、联网搜索、媒体、插件市场、MCP、云端 Agent、自动化、仓库协作和反馈。 |
| 兼容模式 | 在新版窗口里改用 `AgentService`。适用于本机 Agent 的原生推理协议不可用时。 |

**切换资料。** 首页和「设置 → 服务与模型 → Cursor 与服务」共用同一开关。旧配置默认使用**原账号**。切换后模型设置立即保存，账号显示可能要等客户端重新读取资料才会刷新。确认任务已结束并保存工作后点「立即重启」，也可选「稍后重启」，再从助手启动 Grok Build。遇到未保存提示，请先在客户端处理。助手不会强制结束 Grok Build。

| 资料 | 显示和选模 | 切换后保留的内容 |
| --- | --- | --- |
| 原账号 | 显示当前登录的官方账号，按原有接入方式和选模方式工作。 | 恢复此资料自己的默认模型、会话选择和官方配套服务设置。 |
| 本地资料 | 在客户端读取账号资料时显示「BYOK 本地」，提供已启用的自选模型，自动使用对话选模，暂停可选的官方配套服务。 | 首次沿用原账号已指定的本地模型，以后独立记住默认模型。真实登录、邮箱、订阅和权限不变。 |

两种资料共用本机的工作区和历史记录。切换资料不会新建或退出账号。主动退出登录后，切回原账号会保留退出状态。若旧版助手留下了占位登录，只有当前仍为该占位登录且存在有效备份时，切回原账号才会还原备份。已经换号的用户会保留新账号。未登录时仍需按客户端提示登录。

**如果停在 Log In 页面**，先检查助手首页是否显示「服务运行中」。从助手打开的窗口会继续使用启动时的代理地址。关闭服务后，如果要改用直连，先保存工作并完全退出 Grok Build，再从原快捷方式打开。要继续用本地模型，启动服务后在助手里点「启动 Grok Build」，已有窗口时确认重启。授权期间保持服务运行，等桌面端显示账号后再切换资料。

新版设备登录通过 `POST /auth/poll` 轮询。助手将它、旧版 `GET /auth/poll` 和登录方式检测 `GET /auth/use-mc-auth-sot` 交给官方处理。若官方返回等待或拒绝，助手会将原状态传给客户端。

配置项 `routing.grokBuildProfile` 的值为 `account` 或 `local`。两套默认模型分别记录在 `routing.grokBuildModelID` 和 `routing.grokBuildLocalModelID`。如需退回先前的助手，请先切回原账号，正常退出客户端和当前助手，再启动旧版。

**助手选模**适合固定使用一个本地模型。部分账号的客户端模型菜单会显示官方名称或升级提示。在助手首页固定渠道后，本机主对话和子代理使用指定渠道，已停用的子代理仍保持停用。渠道失效时，助手会提示重新选择。选**跟随客户端**可按请求选择本地渠道。账号权限和云端任务的模型选择由官方管理。

**对话选模**让你在 Grok Build 输入框右下角选模型。准备切换助手版本时，先保存工作，等任务结束后正常退出 Grok Build 和旧助手，避免两个助手同时占用 `127.0.0.1:18080`。

1. 在助手首页选择「原账号 → 对话选模」。第一次识别到 Grok Build 且尚未保存过接入设置时，助手默认采用这一组合。选「本地资料」会自动启用对话选模。需要官方配套功能时，在原账号下选「本地模型 + 官方服务」。
2. 从助手启动 Grok Build，确认环境为「这台电脑」。新聊天的环境选择在输入框上方，已有聊天通常在下方。点击输入框右下角、麦克风左侧的 `Auto` 或模型名。客户端已开放选模时，直接使用原生菜单。检测到锁定入口时，Windows 64 位版助手才会在原位显示本地菜单。打开菜单和切换模型不会发送推理请求。
3. 在本地菜单中，悬停或点击「模型」展开第二层。输入名称搜索，点击模型或用方向键和回车选择。对勾表示当前选择。选定模型后，再打开菜单即可调整「推理强度」。可选档位取决于渠道配置和策略上限。「更多模型」打开助手的模型配置页。

| 操作位置 | 选择具体模型 | 选择 `Auto` |
| --- | --- | --- |
| 已有对话 | 仅从当前对话的下一条消息开始使用。本轮工具回传仍用原模型。 | 跟随当前资料的默认模型。在菜单中悬停于 `Auto` 可查看实际模型名。 |
| 尚无会话标识的新聊天 | 保存为当前资料的默认模型，同时影响其他跟随默认值的对话。 | 将默认值设为首个已启用的本地渠道。 |

对话选择按资料分别保存在内存中，重启助手后恢复默认值。两份资料的默认推理强度分别保存在 `routing.grokBuildEffort` 和 `routing.grokBuildLocalEffort`。`routing.grokBuildLocalAuto` 用于记住已在本地资料中主动选过 `Auto`。旧助手再次保存配置可能会丢弃新版字段，换回新版后请核对接入方式和默认模型。

- 右击本地入口，原生按钮会显示 12 秒。要一直显示原生入口，在「原账号」下切到「助手选模」。助手保留客户端文件、真实订阅和官方云端任务的选模方式。
- 如果看不到入口，先确认本地服务正在运行，且 Grok Build 由同一个助手启动。多栏聊天或无法准确定位时，助手会收起按钮。在本地对话里也能单独发送 `选模型` 查看列表，发送 `选模型 2` 选择第二项，或发送 `选模型 默认` 恢复默认值。

**数据与费用。** 本地服务可调用远程模型供应商。对话、相关文件、工具结果和已保存的用户规则可能随请求发送给该供应商。一次对话可能包含多次模型调用。启用官方服务后，相关操作还可能将工作区内容发给官方并消耗官方额度。可用范围取决于账号、地区、网络及客户端配置。要关闭配套服务，选**本地模型**并重启。要恢复直连，先退出 Grok Build，再停止助手的本地服务，最后从原快捷方式重开。

**排查连接。** 遇到 `127.0.0.1:18080` 占用，先检查系统托盘，保留一个助手实例。可在 PowerShell 用 `Get-NetTCPConnection -LocalPort 18080 -State Listen` 查看 `OwningProcess`。若是其他程序，请调整助手的监听端口和客户端代理地址。遇到四次重试时，在助手日志里查找“Grok Build RunInference 握手完成”和“Grok Build 本地推理”。原生模式支持 HTTP/2 双向流、HTTP/1.1 的 `RunInferenceSSE` 和 `RunInferencePoll`。兼容模式使用 `Run`、`RunSSE` 和 `RunPoll`。若网络只允许 WebSocket，可在客户端改用 HTTP/1.1 后重启。

**开发验证。** 在仓库根目录执行 `wails3 task common:generate:proto`，生成包含 `proto/grok_composer.proto` 的 Go 和 Connect 代码。运行 `go test -count=1 ./internal/backend ./internal/backend/forwarder ./internal/backend/server/config ./internal/bridge ./internal/client ./internal/configprofile ./internal/cursor ./internal/grokpicker ./internal/mitm ./proto/apply_tool -run Grok`。在 `frontend` 目录执行 `npm run test:e2e -- grok-picker.spec.mjs grok-profile.spec.mjs grok-chat-picker.spec.mjs grok-build-settings.spec.mjs` 验证菜单、资料和选模设置。再执行 `npm run build` 和 `node scripts/test-grok-picker-build.mjs`，用生产页面和模拟的 Wails 消息接口测试搜索、选模及推理强度回传。这些测试无需真实 API Key 或账号。窗口定位、焦点切换和账号显示仍需在实际客户端中核对。

### 4. 使用 Multitask 与视觉委派

1. 在设置中打开 Multitask。
2. 为 Explorer 或视觉委派选择可用模型。
3. 在 Cursor 中使用普通探索型任务，Cursor助手会按配置创建委派任务。
4. 在“会话分析”或“实时统计”中查看运行状态、token 与缓存情况。

### 5. 查询余额与用量

- 供应商详情：查看模型目录、测试结果、可用性状态和供应商余额。
- 首页统计：查看总请求量、token、缓存命中率、站点消耗和估算费用。
- **清除站点消耗**。在首页的「站点消耗」卡片点某行右侧的垃圾桶，可清除该站点所有渠道和币种的历史消耗。点卡片内的「清空站点消耗」可一次清空全部站点。新请求会重新累计。
- 只想清除一段时间的消耗时，在「会话分析」选好时间，再点站点行右侧的垃圾桶或「清空当前范围」。自定义日期包含起止当天，需填全两个日期。站点汇总涵盖所有模型，不受图表的模型筛选影响。
- 确认后无法在界面撤销。清除只影响本地站点汇总，保留会话统计、请求明细和服务商账单、余额。首页「会话统计」里的「清空」会同时重置会话与站点数据。
- 会话分析：按请求查看模型、provider、耗时、终态、缓存和异常信息。
- 诊断：检查协议配置、渠道健康度、冷却状态和可追踪的运行证据。
- 导出日志：导出前请先检查是否包含你自己的请求文本或供应商返回内容。

## 常见问题

### Cursor 显示 stopped，但应用里看不到结果

请保留请求时间、Cursor 版本、模型 ID、任务文本和应用目录下的 runtime/debug 日志。重点检查 request_id、conversation_id、model_call_id、tool_call_id 和 exec_id 是否能够串起完整执行链路。

### 模型列表为空或返回 401/404

依次检查：

1. API 地址是否包含正确的版本路径。
2. 当前供应商的鉴权头是否正确。
3. 该供应商是否提供 /models 或其他模型目录接口。
4. 模型 ID 是否属于当前账号或当前网关。
5. 是否把 Gemini、Anthropic 原生接口误配成 OpenAI 兼容接口。

### Windows 或 macOS 证书提示

Cursor助手会在用户数据目录生成 CA 证书，并在需要时引导宿主信任该证书。不要把用户目录中的 ca.key、API Key 或完整请求日志上传到 issue、网盘或 Git 仓库。

### 如何清空本地敏感数据

先退出 Cursor 和 Cursor助手，再删除应用用户数据目录中的配置、日志、历史与 data/ca.key。删除 CA 后下次启动会重新生成一对新的本地 CA 材料。

## 开发与验证

后端使用 Go，桌面前端位于 frontend，协议定义位于 proto。

    go test ./...
    go vet ./...
    go build ./...

    Set-Location frontend
    yarn install --frozen-lockfile
    yarn lint
    node ./scripts/run-vite-build.mjs --scan --mode production

浏览器预览模式：

    Set-Location frontend
    yarn dev:browser

发布前请额外检查：

    git status --short
    git ls-files | Select-String -Pattern '(^|/)(\.env|.*\.key|.*\.pem|logs?|dist|bin|node_modules)(/|$)'
    $sk = ((115,107,45 | ForEach-Object { [char]$_ }) -join '')
    $google = ((65,73,122,97 | ForEach-Object { [char]$_ }) -join '')
    $github = ((103,104,112,95 | ForEach-Object { [char]$_ }) -join '')
    $privateKey = ('-----' + 'BEGIN .*PRIVATE KEY' + '-----')
    $pattern = ($sk + '[A-Za-z0-9]{12,}|' + $google + '[A-Za-z0-9_-]{20,}|' + $github + '[A-Za-z0-9]{20,}|' + $privateKey)
    rg -n --hidden --glob '!frontend/node_modules/**' --glob '!frontend/dist/**' $pattern .

## 安全与隐私

- 不要提交 API Key、访问令牌、Cookie、私钥、用户数据库、完整请求日志或本地历史。
- internal/certs/ca.key 只允许存在于用户数据目录，不属于源码分发内容。
- Debug 日志可能包含请求文本、模型名称和 provider 元数据；分享前请脱敏。
- 供应商的计费、余额和数据保留策略由供应商决定，请自行确认其服务条款。
- 本项目只提供本地适配与转发能力，不托管你的 API Key，也不保证第三方供应商服务持续可用。

## 社区与反馈

- <img src="https://cdn.simpleicons.org/github/111827" width="16" alt="GitHub" /> [GitHub 仓库](https://github.com/Sakana-yuyu/cursor-byok)
- <img src="https://cdn.simpleicons.org/github/111827" width="16" alt="GitHub" /> [GitHub Releases](https://github.com/Sakana-yuyu/cursor-byok/releases)
- <img src="https://cdn.simpleicons.org/discourse/111827" width="16" alt="Linux.do" /> [Linux.do 社区](https://linux.do/)
- <img src="https://cdn.simpleicons.org/bilibili/00A1D6" width="16" alt="Bilibili" /> [原作者地址（作者主页）](https://space.bilibili.com/311706663/upload/video)

> 原作者地址说明：上方 Bilibili 链接是项目原作者公开的作者主页，保留该地址用于作者署名、更新动态和视频内容；项目代码、发行版和社区反馈入口由本仓库维护。

Linux.do 发布文案位于 docs/promotion/linuxdo-post.md，欢迎反馈安装体验、供应商适配和 Cursor 本地模式问题。

## 贡献

提交 Issue 或 Pull Request 时，请提供：

1. 可复现步骤。
2. 操作系统、Cursor 版本和 Cursor助手版本。
3. 使用的 provider 类型与模型 ID；不要提供 API Key。
4. 脱敏后的错误信息和必要日志片段。

请先阅读 CONTRIBUTING.md 和 CONTRIBUTING_EN.md。

## 许可证

本项目基于 [MIT License](LICENSE) 发布。

<!-- contributors-start -->
<table><tr>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://avatars.githubusercontent.com/u/20703959?v=4&s=80" width="48" height="48" alt="Sakana-yuyu" title="Sakana-yuyu (558 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/e91e20e8d5f83234900a3878086e1fe7?d=identicon&s=80" width="48" height="48" alt="呆呆可达鸭鸭" title="呆呆可达鸭鸭 (236 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://avatars.githubusercontent.com/u/41898282?v=4&s=80" width="48" height="48" alt="github-actions[bot]" title="github-actions[bot] (82 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://avatars.githubusercontent.com/u/131544788?v=4&s=80" width="48" height="48" alt="leookun" title="leookun (18 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/e32a23a62c503dd189268d84dbd12c2d?d=identicon&s=80" width="48" height="48" alt="hudawang" title="hudawang (7 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/4fa4116634f7a272554140a170e7e300?d=identicon&s=80" width="48" height="48" alt="DedSecer" title="DedSecer (5 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/92ab25d105c69286f299bdc514bef2ca?d=identicon&s=80" width="48" height="48" alt="philau2512" title="philau2512 (3 次提交)"/></a></td>
<td><a href="https://github.com/kael-odin"><img src="https://avatars.githubusercontent.com/kael-odin?v=4&s=80" width="48" height="48" alt="kael-odin" title="kael-odin (3 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/3f43639246884941cd37c80aaf1c8293?d=identicon&s=80" width="48" height="48" alt="上玄" title="上玄 (2 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/2d94f41c79230c6c7afb2023d8250167?d=identicon&s=80" width="48" height="48" alt="杨超" title="杨超 (1 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://avatars.githubusercontent.com/u/266937838?v=4&s=80" width="48" height="48" alt="octo-patch" title="octo-patch (1 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/a86b8f4b14ce67e4e6a4f3b25612e99c?d=identicon&s=80" width="48" height="48" alt="lixingcheng" title="lixingcheng (1 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/edd1b95493e930ffec5730df1d8ae4d7?d=identicon&s=80" width="48" height="48" alt="lixiangwuxian" title="lixiangwuxian (1 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/eaa039f995d17d9c5bc80586f4523276?d=identicon&s=80" width="48" height="48" alt="aike1202" title="aike1202 (1 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/3972eaf41431b5a058211d1262fbd2a3?d=identicon&s=80" width="48" height="48" alt="TigerWang" title="TigerWang (1 次提交)"/></a></td>
<td><a href="https://github.com/Sakana-yuyu/cursor-byok"><img src="https://secure.gravatar.com/avatar/38f67cb0e7464d31dc810917801e61ae?d=identicon&s=80" width="48" height="48" alt="GGHansome" title="GGHansome (1 次提交)"/></a></td>
</tr></table>
<!-- contributors-end -->
