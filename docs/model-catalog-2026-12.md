# 2026 年 12 月模型自动配置核对记录

2026 年 12 月 13 日核对。以下数字按厂商公开 API 的 token 数填写。渠道、账号套餐和客户端的实际限制可能更低。模型目录只用于识别已配置的渠道，不能开通模型权限。

## 使用方法

在供应商页面导入或填写模型 ID，启用「自动匹配上下文窗口」。新增模型在未填写窗口时采用匹配值。已有渠道的较小窗口会保留，包括旧版自动填入的值。需要使用新版上限时可在渠道编辑页手动调整。最大输出是能力上限，单次请求仍受渠道配置和剩余上下文约束。

| 模型 ID | 上下文 | 最大输出 | 说明和厂商资料 |
| --- | ---: | ---: | --- |
| [gpt-6.3-astra](https://developers.openai.com/api/docs/models/gpt-6.3-astra)、[gpt-6.2-astra](https://developers.openai.com/api/docs/models/gpt-6.2-astra)、[gpt-6-astra](https://developers.openai.com/api/docs/models/gpt-6-astra) | 1,050,000 | 128,000 | 支持 low 至 max 五档，6.3 支持音频输入 |
| [gpt-6.2-sol](https://developers.openai.com/api/docs/models/gpt-6.2-sol)、[gpt-6.1-sol](https://developers.openai.com/api/docs/models/gpt-6.1-sol) | 1,050,000 | 128,000 | 同上五档，不能发送 none |
| [gpt-6.1-terra](https://developers.openai.com/api/docs/models/gpt-6.1-terra)、[gpt-6-sol](https://developers.openai.com/api/docs/models/gpt-6-sol)、[gpt-6-luna](https://developers.openai.com/api/docs/models/gpt-6-luna) | 1,050,000 | 128,000 | 额外支持 none |
| [claude-fable-5-2](https://platform.claude.com/docs/en/models/fable-5-2/whats-new-fable-5-2)、[claude-mythos-5-2](https://platform.claude.com/docs/en/models/mythos-5-2/overview) | 1,000,000 | 128,000 | [五档自适应思考](https://platform.claude.com/docs/en/build-with-claude/effort)，Mythos 受组织权限限制 |
| [gemini-4-carbon](https://aistudio.google.com/docs/models/gemini-4-carbon)、[gemini-4-neon](https://aistudio.google.com/docs/models/gemini-4-neon)、[gemini-4-hydrogen](https://aistudio.google.com/docs/models/gemini-4-hydrogen) | 1,048,576 | 65,536 | 按同步输出填写。[Carbon 支持 low、medium、high，另两款还支持 xhigh](https://aistudio.google.com/docs/thinking) |
| [deepseek-flash、deepseek-v4-pro](https://api-docs.deepseek.com/api/list-models) | 1,048,576 | 393,216 | [推理档位](https://api-docs.deepseek.com/api/create-chat-completion/)为 none、low、high、max。Flash 支持图片。兼容 V4.1 Flash 1017、V4 Pro 0813 和官方旧版 Flash 别名 |
| [qwen3.8-max](https://www.alibabacloud.com/help/en/model-studio/qwen3-8-max)、[qwen3.8-flash](https://www.alibabacloud.com/help/en/model-studio/qwen3-8-flash) | 1,000,000 | 131,072 | 文本、图片和视频输入。Max 正式版和原预览版分别匹配 |
| [Grok 4.6、4.7](https://docs.x.ai/developers/pricing) | 500,000 | 沿用 32,768 | 兼容客户端的 `cursor-grok-` 前缀和档位后缀。这里沿用的输出限制是助手配置值 |

## 数据口径

- 检索词包括各行的模型 ID、`context window`、`max output tokens`、`reasoning effort`、`thinking level`、`pricing`、`最大输出长度`。优先采用厂商开发者文档和模型列表返回示例，便于区分 API 能力、同步请求限制、套餐默认值和长上下文计价阈值。
- 目录内置价格用于估算，每百万 token 以美元计。OpenAI 采用标准短上下文费率，部分型号超过 272,000 输入 token 会按更高费率计算。[DeepSeek](https://api-docs.deepseek.com/quick_start/pricing/) 取高峰价，Qwen3.8 Max 取北京区域基础价。地区、时段、缓存策略和折扣均可能影响实际账单。已配置的渠道报价优先。
- 新规则放在通用家族规则前。保留原始渠道模型 ID，只归一化用于查表的名称。工具、视觉和音频标志描述厂商能力，实际传输还取决于所选协议。
- 核验可运行 `go test ./internal/modelcontext ./internal/client ./internal/backend/agent/model`，并在 `frontend` 目录运行 `npm run test:unit`。检查命名空间、日期后缀、推理档位、双端匹配一致性，以及手动设置较小窗口后的保存和重载。
