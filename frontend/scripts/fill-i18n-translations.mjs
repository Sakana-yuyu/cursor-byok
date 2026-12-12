import fs from "fs";
import path from "path";
import { fileURLToPath } from "url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const localesDir = path.resolve(__dirname, "../src/i18n/locales");
const zh = JSON.parse(fs.readFileSync(path.join(localesDir, "zh-CN.json"), "utf8"));
const en = JSON.parse(fs.readFileSync(path.join(localesDir, "en-US.json"), "utf8"));
const ja = JSON.parse(fs.readFileSync(path.join(localesDir, "ja-JP.json"), "utf8"));

const enMap = {
  "全部模型": "All models",
  "· 已启用": "· Enabled",
  "供应商": "Provider",
  "刷新数据": "Refresh data",
  "点击进入 →": "Open →",
  "近24小时": "Last 24 hours",
  "浏览器预览示例": "Browser preview sample",
  "范围内": "In range",
  "删除模型": "Delete model",
  "当前还没有配置任何模型，点击右上角\"新增模型\"开始添加。":
    "No models configured yet. Click \"Add model\" in the top-right to get started.",
  "Codex-X · 自定义 · 中文化 · 默认关闭": "Codex-X · Custom · Software Chinese · Off by default",
  "个供应商 ·": " providers ·",
  "该供应商下暂无模型。点击上方\"拉取模型\"从远程获取，或\"新增模型\"手动添加。":
    "No models under this provider. Click \"Fetch models\" above to load remotely, or \"Add model\" to add manually.",
  "← 返回": "← Back",
  "快速添加模型": "Quick add models",
  "自定义注入": "Custom injection",
  "最多 10000 条": "Up to 10,000 records",
  "自定义": "Custom",
  "填写自定义提示词，启用后追加到系统提示词末尾；与 Codex-X 模板和中文化独立开关。":
    "Enter a custom prompt. When enabled, it is appended to the end of the system prompt. Independent from Codex-X templates and Software Chinese.",
  "例如：https://api.openai.com": "e.g. https://api.openai.com",
  "缓存率(%)": "Cache rate (%)",
  "近7天": "Last 7 days",
  "刷新中...": "Refreshing...",
  "浏览器预览示例模型": "Browser preview sample model",
  "{0}-副本": "{0}-copy",
  "会话分析": "Session analytics",
  "已选": "Selected",
  "下一页": "Next",
  "每页": "Per page",
  "正在读取请求明细…": "Loading request details…",
  "当日": "Today",
  "详情": "Details",
  "近3天": "Last 3 days",
  "当前供应商没有已有模型，无法确定拉取参数":
    "This provider has no existing models, so fetch parameters cannot be determined",
  "确定删除「{0}」吗？": "Delete \"{0}\"?",
  "接口地址（自动补 /v1）": "API base URL (/v1 is appended automatically)",
  "近30天": "Last 30 days",
  "次请求 · 分桶粒度": " requests · bucket size",
  "著者": "Author",
  "输入自定义注入内容，留空则不注入...": "Enter custom injection content. Leave empty to skip...",
  "已记录 usage": "Usage recorded",
  "上一页": "Previous",
  "加载失败": "Failed to load",
  "模型数": "Models",
  "小时/桶": "h/bucket",
  "提示词模式": "Prompt mode",
  "新增模型": "Add model",
  "模型类型": "Model type",
  "总消耗": "Total usage",
  "可选，例如：用于日常代码补全": "Optional, e.g. for daily code completion",
  "条 · 显示": " items · showing",
  "供应商详情": "Provider details",
};

const jaMap = {
  "全部模型": "すべてのモデル",
  "· 已启用": "· 有効",
  "供应商": "プロバイダー",
  "刷新数据": "データを更新",
  "点击进入 →": "開く →",
  "近24小时": "直近24時間",
  "浏览器预览示例": "ブラウザプレビュー例",
  "范围内": "範囲内",
  "删除模型": "モデルを削除",
  "当前还没有配置任何模型，点击右上角\"新增模型\"开始添加。":
    "まだモデルがありません。右上の「モデルを追加」から設定を開始してください。",
  "Codex-X · 自定义 · 中文化 · 默认关闭": "Codex-X · カスタム · ソフト中国語化 · 既定はオフ",
  "个供应商 ·": " 件のプロバイダー ·",
  "该供应商下暂无模型。点击上方\"拉取模型\"从远程获取，或\"新增模型\"手动添加。":
    "このプロバイダーにモデルがありません。上の「モデルを取得」でリモート取得するか、「モデルを追加」で手動追加してください。",
  "← 返回": "← 戻る",
  "快速添加模型": "モデルをクイック追加",
  "自定义注入": "カスタム注入",
  "最多 10000 条": "最大 10000 件",
  "自定义": "カスタム",
  "填写自定义提示词，启用后追加到系统提示词末尾；与 Codex-X 模板和中文化独立开关。":
    "カスタムプロンプトを入力します。有効化するとシステムプロンプト末尾に追記されます。Codex-X テンプレートおよびソフト中国語化とは独立したスイッチです。",
  "例如：https://api.openai.com": "例：https://api.openai.com",
  "缓存率(%)": "キャッシュ率(%)",
  "近7天": "直近7日",
  "刷新中...": "更新中...",
  "浏览器预览示例模型": "ブラウザプレビュー用サンプルモデル",
  "{0}-副本": "{0}-コピー",
  "会话分析": "セッション分析",
  "已选": "選択済み",
  "下一页": "次へ",
  "每页": "ページあたり",
  "正在读取请求明细…": "リクエスト明細を読み込み中…",
  "当日": "本日",
  "详情": "詳細",
  "近3天": "直近3日",
  "当前供应商没有已有模型，无法确定拉取参数":
    "このプロバイダーに既存モデルがないため、取得パラメータを決定できません",
  "确定删除「{0}」吗？": "「{0}」を削除しますか？",
  "接口地址（自动补 /v1）": "API アドレス（/v1 を自動補完）",
  "近30天": "直近30日",
  "次请求 · 分桶粒度": " 件のリクエスト · バケット粒度",
  "著者": "著者",
  "输入自定义注入内容，留空则不注入...": "カスタム注入内容を入力。空の場合は注入しません...",
  "已记录 usage": "usage を記録済み",
  "上一页": "前へ",
  "加载失败": "読み込みに失敗しました",
  "模型数": "モデル数",
  "小时/桶": "時間/バケット",
  "提示词模式": "プロンプトモード",
  "新增模型": "モデルを追加",
  "模型类型": "モデル種別",
  "总消耗": "合計使用量",
  "可选，例如：用于日常代码补全": "任意。例：日常のコード補完用",
  "条 · 显示": " 件 · 表示",
  "供应商详情": "プロバイダー詳細",
};

// 补齐扫描结果中的空值，现有译文保持不变。三列依次为英语、日语、俄语。
const translations = {
  "最早记录": ["First record", "最初の記録", "Первая запись"],
  "清空站点消耗": ["Clear site usage", "サイトの使用量をクリア", "Сбросить расход сайтов"],
  "将清除当前时间范围内所有站点的消耗，包含全部模型。": ["This clears usage for all sites and models in the selected time range.", "選択した期間のすべてのサイトとモデルの使用量をクリアします。", "Будет сброшен расход всех сайтов и моделей за выбранный период."],
  "按站点汇总用量与预估花费，清除后重新累计": ["Usage and estimated costs by site. Tracking restarts after clearing.", "サイト別の使用量と推定費用です。クリア後は新たに集計します。", "Расход и примерная стоимость по сайтам. После сброса подсчёт начнётся заново."],
  "将清除该站点在当前时间范围内的消耗，包含所有渠道和模型。": ["This clears usage for all channels and models at this site in the selected time range.", "選択した期間について、このサイトのすべてのチャネルとモデルの使用量をクリアします。", "Будет сброшен расход всех каналов и моделей этого сайта за выбранный период."],
  "清除站点消耗失败：{0}": ["Could not clear site usage. {0}", "サイトの使用量をクリアできませんでした。{0}", "Не удалось сбросить расход сайта. {0}"],
  "清空站点消耗？": ["Clear site usage?", "サイトの使用量をクリアしますか？", "Сбросить расход сайтов?"],
  "确认清除": ["Clear usage", "クリアする", "Сбросить"],
  "清除{0}的消耗": ["Clear usage for {0}", "{0} の使用量をクリア", "Сбросить расход для {0}"],
  "将清除该站点所有渠道的历史消耗。": ["This clears all past usage across every channel at this site.", "このサイトのすべてのチャネルの使用量履歴をクリアします。", "Будет сброшен расход всех каналов этого сайта за всё время."],
  "清空当前范围": ["Clear selected range", "選択期間をクリア", "Сбросить за период"],
  "清除「{0}」的消耗？": ["Clear usage for “{0}”?", "「{0}」の使用量をクリアしますか？", "Сбросить расход для «{0}»?"],
  "{0} 至 {1}": ["{0} to {1}", "{0} ～ {1}", "С {0} по {1}"],
  "已清除站点消耗": ["Site usage cleared", "サイトの使用量をクリアしました", "Расход сброшен"],
  "清除前请选择有效的起止日期": ["Choose valid start and end dates to clear usage.", "クリアするには正しい開始日と終了日を選択してください。", "Перед сбросом укажите корректные даты начала и окончания периода."],
  "会话统计、请求明细和站点余额不受影响。清除后无法撤销。": ["Session statistics, request details and site balances will stay intact. You can’t undo this action.", "セッション統計、リクエストの詳細、サイトの残高は変わりません。この操作は取り消せません。", "Статистика сеансов, сведения о запросах и баланс сайтов сохранятся. Отменить действие нельзя."],
  "将清空所有站点的历史消耗。": ["This clears all past usage for every site.", "すべてのサイトの使用量履歴をクリアします。", "Будет сброшен расход всех сайтов за всё время."],
  "操作": ["Actions", "操作", "Действия"],
  "清空当前范围的站点消耗": ["Clear site usage for the selected range", "選択期間のサイトの使用量をクリア", "Сбросить расход сайтов за выбранный период"],
  "沿用 Grok Build 官方登录。登录后显示本地名称，暂停可选的官方配套服务。": ["Sign in through Grok Build. Once signed in, a local name is shown and optional official services are paused.", "Grok Build で公式アカウントにログインします。ログイン後はローカル名を表示し、任意の公式連携サービスを一時停止します。", "Вход выполняется через Grok Build. После входа отображается локальное имя, а дополнительные официальные сервисы приостанавливаются."],
  "Grok Build 正在运行": ["Grok Build is running", "Grok Build は実行中です", "Grok Build запущен"],
  "关闭服务后，当前窗口可能无法登录或对话。要改用直连，请先退出 Grok Build，再关闭服务并从原快捷方式打开。": ["Stopping the service may interrupt sign-in or chat in this window. For a direct connection, quit Grok Build first, stop the service, then open Grok Build from its original shortcut.", "サービスを停止すると、このウィンドウでログインやチャットができなくなる場合があります。直接接続するには、先に Grok Build を終了し、サービスを停止してから元のショートカットで起動してください。", "Если остановить сервис, вход и чат в этом окне могут стать недоступны. Для прямого подключения закройте Grok Build, остановите сервис и откройте приложение с исходного ярлыка."],
  "仍然关闭": ["Stop anyway", "停止する", "Всё равно остановить"],
  "重新启动后，Grok Build 会读取当前连接设置。重启会中断正在执行的任务，请先保存工作。": ["Grok Build will use the current connection settings after restarting. A restart interrupts running tasks. Save your work first.", "再起動後、Grok Build は現在の接続設定を読み込みます。実行中のタスクは中断されるため、先に作業内容を保存してください。", "После перезапуска Grok Build применит текущие настройки подключения. Выполняемые задачи прервутся. Сначала сохраните работу."],
  "Grok Build 资料": ["Grok Build profile", "Grok Build のプロフィール", "Профиль Grok Build"],
  "本地资料": ["Local profile", "ローカル", "Локальный"],
  "原账号": ["Original account", "元のアカウント", "Мой аккаунт"],
  "资料已保存。请从助手启动 Grok Build。": ["Profile saved. Launch Grok Build from the assistant.", "プロフィールを保存しました。アシスタントから Grok Build を起動してください。", "Профиль сохранён. Запустите Grok Build из помощника."],
  "资料已保存": ["Profile saved", "プロフィールを保存しました", "Профиль сохранён"],
  "模型设置已更新。重启 Grok Build 后会重新读取账号资料。重启会中断当前任务，请先保存工作。": ["Model settings updated. Restart Grok Build to reload your profile. Save your work first. Restarting interrupts running tasks.", "モデル設定を更新しました。プロフィールを再読み込みするには Grok Build を再起動してください。実行中のタスクが中断されるため、先に作業内容を保存してください。", "Модель обновлена. Перезапустите Grok Build для загрузки профиля. Сначала сохраните работу. Перезапуск прервёт активные задачи."],
  "使用已登录的账号。切换本地资料不会改动登录和订阅。": ["Uses your signed-in account. Switching profiles keeps your sign-in and subscription unchanged.", "ログイン中のアカウントを使用します。プロフィールを切り替えてもログイン状態と契約は変わりません。", "Используется текущий аккаунт. Переключение профиля не изменит данные входа и подписку."],
  "资料保存失败，已保留原设置。请重试。": ["Couldn’t save the profile. Your previous settings are intact. Try again.", "プロフィールを保存できませんでした。元の設定は維持されています。もう一度お試しください。", "Не удалось сохранить профиль. Ваши прежние настройки сохранены. Повторите попытку."],
  "自定义档位最多 8 个": ["Add up to 8 custom levels", "カスタムレベルは最大 8 個です", "Можно добавить до 8 своих уровней"],
  "思考档位（默认与上限）：客户端未选择时用这里；客户端选择更高档位时自动限制到这里。自定义档位仅 OpenAI 兼容渠道可用，会出现在 Cursor 的 Effort 下拉并原样发送给服务端。": ["Reasoning effort sets both the default and the upper limit. Higher choices in the client are capped at this level. Custom levels are available only on OpenAI-compatible channels. Cursor lists them under Effort and sends the selected value unchanged.", "推論レベルの既定値と上限を設定します。クライアントでこれより高いレベルを選んでも、この値が適用されます。カスタムレベルは OpenAI 互換の接続先でのみ利用できます。Cursor の Effort に表示され、選んだ値がそのまま送信されます。", "Уровень рассуждения задаёт значение по умолчанию и верхний предел. Если в клиенте выбрать более высокий уровень, применится этот предел. Свои уровни доступны только для каналов, совместимых с OpenAI. Cursor показывает их в меню Effort и передаёт выбранное значение без изменений."],
  "思考档位": ["Reasoning effort", "推論レベル", "Уровень рассуждения"],
  "目录检测到该模型的原生档位，点击添加：": ["Select a level supported by this model to add it", "検出されたモデル標準のレベルをクリックして追加", "Нажмите, чтобы добавить доступный для модели уровень"],
  "使用自定义档位 {0}": ["Use custom level {0}", "カスタムレベル {0} を使う", "Использовать свой уровень {0}"],
  "添加": ["Add", "追加", "Добавить"],
  "{0} 的思考档位仅支持 low、medium、high、xhigh、max 或自定义档位内的值": ["For {0}, choose low, medium, high, xhigh, max or a custom level.", "{0} の推論レベルは low、medium、high、xhigh、max または登録したカスタムレベルから選んでください。", "Для {0} выберите low, medium, high, xhigh, max или свой уровень."],
  "自定义档位会出现在 Cursor 的 Effort 下拉，选中后原样发送给服务端（reasoning_effort）。": ["Cursor shows custom levels under Effort and sends your selection unchanged as reasoning_effort.", "カスタムレベルは Cursor の Effort に表示され、選んだ値がそのまま reasoning_effort として送信されます。", "Свои уровни появятся в меню Effort в Cursor. Выбранное значение передаётся без изменений в reasoning_effort."],
  "本地模型 + 官方服务": ["Local models + official services", "ローカルモデル＋公式サービス", "Локальные модели и сервисы"],
  "兼容模式": ["Compatibility mode", "互換モード", "Режим совместимости"],
  "Grok Build 接入方式": ["Grok Build connection", "Grok Build の接続方法", "Подключение Grok Build"],
  "Grok Build 本地模型": ["Grok Build local model", "Grok Build のローカルモデル", "Локальная модель Grok Build"],
  "启动 Grok Build": ["Launch Grok Build", "Grok Build を起動", "Запустить Grok Build"],
  "重启 Grok Build": ["Restart Grok Build", "Grok Build を再起動", "Перезапустить Grok Build"],
  "Grok Build 操作": ["Grok Build actions", "Grok Build の操作", "Действия Grok Build"],
  "Grok Build 启动成功": ["Grok Build started", "Grok Build を起動しました", "Grok Build запущен"],
  "Grok Build 已重新启动。": ["Grok Build has restarted.", "Grok Build を再起動しました。", "Grok Build перезапущен."],
  "Grok Build 运行中": ["Grok Build is running", "Grok Build は起動中です", "Grok Build запущен"],
  "Grok Build 未运行": ["Grok Build is not running", "Grok Build は停止中です", "Grok Build не запущен"],
  "Grok Build 状态未知": ["Grok Build status unknown", "Grok Build の状態は不明です", "Статус Grok Build неизвестен"],
  "跟随客户端": ["Use client selection", "クライアントの選択に従う", "Как в клиенте"],
  "助手选模": ["Assistant", "アシスタント", "В помощнике"],
  "对话选模": ["In chat", "チャット", "В чате"],
  "选模方式": ["Model selection", "モデルの選び方", "Выбор модели"],
  "首个可用模型": ["First available model", "最初の使用可能なモデル", "Первая доступная модель"],
  "新一轮对话使用所选模型。客户端可能仍显示官方名称。": ["The next turn uses this model. The client may still show its own model name.", "次のターンでは選択したモデルを使います。クライアントには公式名が表示される場合があります。", "Следующее сообщение получит выбранная модель. В клиенте может остаться официальное название."],
  "从助手启动 Grok Build，点击输入框右下角的模型名。原生菜单锁定时，Windows 版会在原位置提供可搜索的本地菜单。": ["Launch Grok Build from the assistant, then click the model name at the bottom right of the composer. If the built-in picker is locked, Windows shows a searchable local menu in the same spot.", "アシスタントから Grok Build を起動し、入力欄の右下にあるモデル名をクリックします。標準メニューがロックされている場合、Windows では同じ位置に検索可能なローカルメニューが表示されます。", "Запустите Grok Build из помощника и нажмите на название модели справа внизу поля ввода. Если встроенное меню заблокировано, в Windows на его месте появится локальное меню с поиском."],
  "在此对话中使用助手的默认模型。": ["Use the assistant’s default model in this chat.", "このチャットではアシスタントの既定のモデルを使用します。", "В этом чате используется модель помощника по умолчанию."],
  "将首个可用的本地模型用于新对话。": ["Use the first available local model for new chats.", "新しいチャットでは最初に利用できるローカルモデルを使用します。", "В новых чатах используется первая доступная локальная модель."],
  "仅为当前对话选择本地模型和推理强度。": ["Choose a local model and reasoning effort for this chat only.", "このチャットにのみローカルモデルと推論レベルを設定します。", "Локальная модель и уровень рассуждения только для этого чата."],
  "设置新对话使用的本地模型和推理强度。": ["Set the local model and reasoning effort for new chats.", "新しいチャットのローカルモデルと推論レベルを設定します。", "Локальная модель и уровень рассуждения для новых чатов."],
  "搜索模型": ["Search models", "モデルを検索", "Поиск моделей"],
  "更多模型": ["More Models", "その他のモデル", "Другие модели"],
  "没有匹配的模型": ["No matching models", "一致するモデルがありません", "Совпадений нет"],
  "返回模型菜单": ["Back to model menu", "モデルメニューに戻る", "Назад к меню моделей"],
  "清除搜索内容": ["Clear search", "検索をクリア", "Очистить поиск"],
  "重新选模": ["Choose a model", "モデルを選び直す", "Выберите модель"],
  "推理强度": ["Reasoning", "推論レベル", "Рассуждение"],
  "本地模型选择": ["Local model picker", "ローカルモデルの選択", "Выбор локальной модели"],
  "模型": ["Model", "モデル", "Модель"],
  "模型不可用，请重新选择": ["Unavailable. Select a model.", "モデルを選び直してください", "Выберите доступную модель"],
  "选定后，新一轮本地对话会使用此模型。客户端可能仍显示官方名称。云端任务不受影响。": ["The next local turn will use this model. The client may still show the official model name. Cloud tasks are unaffected.", "次のローカルターンからこのモデルを使用します。クライアントには公式モデル名が表示される場合があります。クラウドタスクには影響しません。", "Следующий локальный запрос будет отправлен этой модели. Клиент может показывать название официальной модели. На облачные задачи выбор не влияет."],
  "自选模型由助手调用，账号和订阅状态由官方提供。启用官方服务后，补全、审查、语音、云端任务和协作等功能可能发送工作区数据并使用官方额度。切换后请重启 Grok Build。": ["The assistant handles your chosen model. Account and subscription status come from Grok Build. Enabling official services may send workspace data and use your account quota for completions, reviews, voice, cloud tasks and collaboration. Restart Grok Build after switching.", "選択したモデルはアシスタント経由で使用し、アカウントと契約の状態は公式サービスから取得します。公式サービスを有効にすると、補完、レビュー、音声、クラウドタスク、共同作業などでワークスペースのデータが送信され、利用枠を消費する場合があります。切り替え後は Grok Build を再起動してください。", "Помощник вызывает выбранную модель. Статус аккаунта и подписки сообщает Grok Build. При включении официальных сервисов автодополнение, проверка кода, голос, облачные задачи и совместная работа могут передавать данные проекта и расходовать квоту аккаунта. После переключения перезапустите Grok Build."],
  "添加厂商自定义思考档位（如 adaptive），出现在 Cursor 的 Effort 下拉中": ["Add a provider-specific level such as adaptive to the Effort menu in Cursor", "プロバイダー独自の推論レベル（例 adaptive）を Cursor の Effort に追加します", "Добавить уровень провайдера, например adaptive, в меню Effort в Cursor"],
  "该档位已存在": ["This level already exists", "このレベルは登録済みです", "Такой уровень уже есть"],
  "如 adaptive": ["e.g. adaptive", "例 adaptive", "Например, adaptive"],
  "厂商自定义思考档位（如 adaptive、none），仅 OpenAI 兼容渠道支持：添加后出现在 Cursor 的 Effort 下拉与变体列表，选中即按原值发送 reasoning_effort；也可直接点击作为渠道默认档位。": ["Provider-specific levels such as adaptive or none require an OpenAI-compatible channel. Cursor lists them in Effort and model variants and sends the selected value unchanged as reasoning_effort. Click a level to make it the channel default.", "独自の推論レベル（adaptive、none など）は OpenAI 互換の接続先でのみ利用できます。Cursor の Effort とバリエーション一覧に表示され、選んだ値がそのまま reasoning_effort として送信されます。クリックすると接続先の既定値に設定できます。", "Уровни провайдера, например adaptive и none, доступны только в каналах, совместимых с OpenAI. Они появятся в меню Effort и списке вариантов Cursor. Выбор передаётся без изменений в reasoning_effort. Нажмите на уровень, чтобы сделать его основным для канала."],
  "点击选择默认档位，客户端更高选择会被限制到这里": ["Click to set the default and maximum level for the client", "クリックして既定値とクライアントの上限を設定します", "Нажмите, чтобы задать уровень по умолчанию и верхний предел для клиента"],
  "随系统自动启动时保持主窗口隐藏，仅显示托盘图标（手动打开应用仍会显示窗口）": ["When starting with the system, show only the tray icon. Opening the app manually still shows the main window.", "自動起動時はトレイアイコンだけを表示します。手動で起動するとメインウィンドウが表示されます。", "При автозапуске показывать только значок в системном трее. При ручном запуске главное окно откроется как обычно."],
  "删除自定义档位 {0}": ["Remove custom level {0}", "カスタムレベル {0} を削除", "Удалить свой уровень {0}"],
  "仅支持字母/数字开头，可含 - 和 _，且不与标准档位同名": ["Start with a letter or digit. You can use - and _. Choose a name different from the standard levels.", "英数字で始めてください。- と _ も使用できます。標準レベルとは異なる名前を指定してください。", "Начните с буквы или цифры. Допускаются знаки - и _. Не используйте названия стандартных уровней."],
  "保留新版窗口，改用兼容对话协议。切换后请重启 Grok Build。": ["Keep the new interface and use the compatibility chat protocol. Restart Grok Build after switching.", "新しい画面のまま、互換チャットプロトコルを使用します。切り替え後は Grok Build を再起動してください。", "Новый интерфейс сохранится. Чат будет использовать протокол совместимости. После переключения перезапустите Grok Build."],
  "自定义档位": ["Custom levels", "カスタムレベル", "Свои уровни"],
  "把厂商原生档位 {0} 加入自定义档位并设为默认": ["Add provider level {0} and set it as the default", "プロバイダーの標準レベル {0} を追加して既定値にする", "Добавить уровень провайдера {0} и сделать его основным"]
};
const placeholders = (s) => (s.match(/\$?\{\d+\}/g) || []).sort().join(",");
const checkOnly = process.argv.includes("--check");
for (const [index, [locale, messages, existing]] of [
  ["en-US", en, enMap],
  ["ja-JP", ja, jaMap],
  ["ru-RU", JSON.parse(fs.readFileSync(path.join(localesDir, "ru-RU.json"), "utf8")), {}],
].entries()) {
  let filled = 0;
  const invalid = [];
  for (const [id, source] of Object.entries(zh)) {
    if (!messages[id] && !checkOnly) {
      const translation = translations[source]?.[index] ?? existing[source];
      if (typeof translation === "string" && translation && placeholders(source) === placeholders(translation)) {
        messages[id] = translation;
        filled++;
      }
    }
    if (!messages[id] || placeholders(messages[id]) !== placeholders(source)) invalid.push(source);
  }
  if (filled > 0) {
    fs.writeFileSync(path.join(localesDir, `${locale}.json`), `${JSON.stringify(messages, null, 2)}\n`);
  }
  console.log(JSON.stringify({ locale, filled, invalid }));
  if (invalid.length || Object.keys(messages).length !== Object.keys(zh).length) process.exitCode = 1;
}
