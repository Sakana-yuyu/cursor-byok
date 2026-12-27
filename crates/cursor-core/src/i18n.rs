//! The Rust port of `internal/i18n/`.
//!
//! Replace each `unimplemented!` with the port of the source function. Return `Err` where
//! the source throws or raises: the caller gets an error there too. After changing a
//! signature, run `rust-anything refresh` to regenerate the bindings. `rust-anything diff` checks
//! behavior against what the source recorded.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};

const DEFAULT_LOCALE: &str = "zh-CN";
const LOCALE_ZH_CN: &str = "zh-CN";
const LOCALE_EN_US: &str = "en-US";
const LOCALE_JA_JP: &str = "ja-JP";
const LOCALE_RU_RU: &str = "ru-RU";

fn zh_cn() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("app.name", "Cursor助手"),
        ("picker.local", "本地"),
        ("picker.chat", "本地模型 · 仅当前对话"),
        ("picker.default", "本地模型 · 更改默认模型"),
        ("picker.reset", "跟随默认模型"),
        ("picker.invalid", "重新选模型"),
        ("picker.failed", "切换未生效，请重新选择"),
        ("picker.native", "暂时显示原生按钮"),
        ("tray.status.not_started", "状态：未启动"),
        ("tray.status.running", "状态：运行中"),
        ("tray.start", "启动服务"),
        ("tray.stop", "停止服务"),
        ("tray.update", "检查更新"),
        ("tray.show", "显示主界面"),
        ("tray.show_stats", "显示统计浮窗"),
        ("tray.hide", "隐藏窗口"),
        ("tray.quit", "退出"),
        ("window.model_config", "模型配置"),
        ("window.model_add", "新增模型配置"),
        ("window.model_edit", "编辑模型配置"),
        ("error.update_manager_uninitialized", "更新管理器未初始化"),
        (
            "error.model_adapter.display_name_required",
            "模型适配器名称不能为空",
        ),
        (
            "error.model_adapter.type_invalid",
            "模型适配器类型仅支持 openai 或 anthropic",
        ),
        (
            "error.model_adapter.api_key_required",
            "模型适配器 API 密钥不能为空",
        ),
        (
            "error.model_adapter.tooltip_required",
            "模型适配器说明不能为空",
        ),
        (
            "error.model_adapter.model_id_required",
            "模型适配器模型 ID 不能为空",
        ),
        (
            "error.model_adapter.reasoning_effort_invalid",
            "模型适配器推理强度无效",
        ),
        (
            "error.model_adapter.endpoint_invalid",
            "模型适配器 OpenAI 端点无效",
        ),
        (
            "error.model_adapter.json_required",
            "模型适配器参数必须是合法 JSON 对象",
        ),
        (
            "error.model_adapter.headers_invalid",
            "模型适配器自定义请求头无效",
        ),
        (
            "error.model_adapter.custom_thinking_efforts_invalid",
            "模型适配器自定义思考档位无效",
        ),
        (
            "error.model_adapter.thinking_effort_invalid",
            "模型适配器思考强度无效",
        ),
        ("error.model_catalog.request_failed", "模型列表请求失败"),
        ("error.model_catalog.response_invalid", "模型列表响应无效"),
        ("error.model_catalog.empty", "模型列表中没有可用模型"),
        ("error.request.invalid", "请求参数无效"),
        ("error.backend.failed", "后端处理失败"),
        ("error.proxy.failed", "代理处理失败"),
        ("error.certificate.failed", "证书处理失败"),
        ("error.update.failed", "更新失败"),
        ("error.provider.failed", "模型服务请求失败"),
        (
            "hint.grok_multi_agent_no_client_tools",
            "该模型为 Grok 多代理变体，不支持客户端工具调用（function calling），因此无法在 Cursor 中执行工具类操作。请在模型配置中改用 grok-4.5、grok-4.3 等支持工具调用的模型。",
        ),
    ])
}

fn en_us() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("app.name", "Cursor Assistant"),
        ("picker.local", "Local"),
        ("picker.chat", "Local models · This chat only"),
        ("picker.default", "Local models · Change default"),
        ("picker.reset", "Use default model"),
        ("picker.invalid", "Select model"),
        ("picker.failed", "Change failed. Select again."),
        ("picker.native", "Show native button temporarily"),
        ("tray.status.not_started", "Status: Not Started"),
        ("tray.status.running", "Status: Running"),
        ("tray.start", "Start Service"),
        ("tray.stop", "Stop Service"),
        ("tray.update", "Check for Updates"),
        ("tray.show", "Show Main Window"),
        ("tray.show_stats", "Show Stats Overlay"),
        ("tray.hide", "Hide Window"),
        ("tray.quit", "Exit"),
        ("window.model_config", "Model Configuration"),
        ("window.model_add", "Add Model Configuration"),
        ("window.model_edit", "Edit Model Configuration"),
        (
            "error.update_manager_uninitialized",
            "Update manager is not initialized",
        ),
        (
            "error.model_adapter.display_name_required",
            "Model adapter name is required",
        ),
        (
            "error.model_adapter.type_invalid",
            "Model adapter type must be openai or anthropic",
        ),
        (
            "error.model_adapter.api_key_required",
            "Model adapter API key is required",
        ),
        (
            "error.model_adapter.tooltip_required",
            "Model adapter description is required",
        ),
        (
            "error.model_adapter.model_id_required",
            "Model adapter model ID is required",
        ),
        (
            "error.model_adapter.reasoning_effort_invalid",
            "Model adapter reasoning effort is invalid",
        ),
        (
            "error.model_adapter.endpoint_invalid",
            "OpenAI model adapter endpoint is invalid",
        ),
        (
            "error.model_adapter.json_required",
            "Model adapter parameters must be a valid JSON object",
        ),
        (
            "error.model_adapter.headers_invalid",
            "Model adapter custom headers are invalid",
        ),
        (
            "error.model_adapter.custom_thinking_efforts_invalid",
            "Model adapter custom thinking effort is invalid",
        ),
        (
            "error.model_adapter.thinking_effort_invalid",
            "Model adapter thinking effort is invalid",
        ),
        (
            "error.model_catalog.request_failed",
            "Model list request failed",
        ),
        (
            "error.model_catalog.response_invalid",
            "Model list response is invalid",
        ),
        (
            "error.model_catalog.empty",
            "No usable models were returned",
        ),
        ("error.request.invalid", "Invalid request"),
        ("error.backend.failed", "Backend processing failed"),
        ("error.proxy.failed", "Proxy processing failed"),
        ("error.certificate.failed", "Certificate processing failed"),
        ("error.update.failed", "Update failed"),
        ("error.provider.failed", "Model service request failed"),
        (
            "hint.grok_multi_agent_no_client_tools",
            "This Grok multi-agent variant does not support client-side tool calling (function calling), so it cannot perform tool actions in Cursor. Switch to a tool-capable model such as grok-4.5 or grok-4.3 in your model configuration.",
        ),
    ])
}

fn ja_jp() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("app.name", "Cursorアシスタント"),
        ("picker.local", "ローカル"),
        ("picker.chat", "ローカルモデル · このチャットのみ"),
        ("picker.default", "ローカルモデル · 既定を変更"),
        ("picker.reset", "既定のモデルを使用"),
        ("picker.invalid", "モデルを選択"),
        ("picker.failed", "変更できません。選び直してください。"),
        ("picker.native", "元のボタンを一時表示"),
        ("tray.status.not_started", "状態：未起動"),
        ("tray.status.running", "状態：実行中"),
        ("tray.start", "サービス起動"),
        ("tray.stop", "サービス停止"),
        ("tray.update", "アップデートを確認"),
        ("tray.show", "メイン画面を表示"),
        ("tray.show_stats", "統計オーバーレイを表示"),
        ("tray.hide", "ウィンドウを非表示"),
        ("tray.quit", "終了"),
        ("window.model_config", "モデル設定"),
        ("window.model_add", "モデル設定を追加"),
        ("window.model_edit", "モデル設定を編集"),
        (
            "error.update_manager_uninitialized",
            "更新マネージャーが初期化されていません",
        ),
        (
            "error.model_adapter.display_name_required",
            "モデルアダプター名は必須です",
        ),
        (
            "error.model_adapter.type_invalid",
            "モデルアダプターの種類は openai または anthropic です",
        ),
        (
            "error.model_adapter.api_key_required",
            "モデルアダプターの API キーは必須です",
        ),
        (
            "error.model_adapter.tooltip_required",
            "モデルアダプターの説明は必須です",
        ),
        (
            "error.model_adapter.model_id_required",
            "モデルアダプターのモデル ID は必須です",
        ),
        (
            "error.model_adapter.reasoning_effort_invalid",
            "モデルアダプターの推論強度が無効です",
        ),
        (
            "error.model_adapter.endpoint_invalid",
            "OpenAI モデルアダプターのエンドポイントが無効です",
        ),
        (
            "error.model_adapter.json_required",
            "モデルアダプターのパラメーターは有効な JSON オブジェクトである必要があります",
        ),
        (
            "error.model_adapter.headers_invalid",
            "モデルアダプターのカスタムヘッダーが無効です",
        ),
        (
            "error.model_adapter.custom_thinking_efforts_invalid",
            "モデルアダプターのカスタム思考強度が無効です",
        ),
        (
            "error.model_adapter.thinking_effort_invalid",
            "モデルアダプターの思考強度が無効です",
        ),
        (
            "error.model_catalog.request_failed",
            "モデル一覧の取得に失敗しました",
        ),
        (
            "error.model_catalog.response_invalid",
            "モデル一覧の応答が無効です",
        ),
        ("error.model_catalog.empty", "使用可能なモデルがありません"),
        ("error.request.invalid", "リクエストパラメーターが無効です"),
        ("error.backend.failed", "バックエンド処理に失敗しました"),
        ("error.proxy.failed", "プロキシ処理に失敗しました"),
        ("error.certificate.failed", "証明書処理に失敗しました"),
        ("error.update.failed", "更新に失敗しました"),
        (
            "error.provider.failed",
            "モデルサービスへのリクエストに失敗しました",
        ),
        (
            "hint.grok_multi_agent_no_client_tools",
            "この Grok マルチエージェント系モデルはクライアント側ツール呼び出し（function calling）に対応していないため、Cursor でツール操作を実行できません。モデル設定で grok-4.5 や grok-4.3 などツール対応モデルに切り替えてください。",
        ),
    ])
}

fn ru_ru() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        ("app.name", "Помощник Cursor"),
        ("picker.local", "Свои"),
        ("picker.chat", "Свои модели · Только этот чат"),
        (
            "picker.default",
            "Свои модели · Сменить модель по умолчанию",
        ),
        ("picker.reset", "Использовать модель по умолчанию"),
        ("picker.invalid", "Выбрать модель"),
        (
            "picker.failed",
            "Не удалось изменить модель. Выберите ещё раз.",
        ),
        ("picker.native", "Временно показать исходную кнопку"),
        ("tray.status.not_started", "Статус: не запущен"),
        ("tray.status.running", "Статус: выполняется"),
        ("tray.start", "Запустить службу"),
        ("tray.stop", "Остановить службу"),
        ("tray.update", "Проверить обновления"),
        ("tray.show", "Показать главное окно"),
        ("tray.show_stats", "Показать панель статистики"),
        ("tray.hide", "Скрыть окно"),
        ("tray.quit", "Выход"),
        ("window.model_config", "Конфигурация моделей"),
        ("window.model_add", "Добавить конфигурацию модели"),
        ("window.model_edit", "Изменить конфигурацию модели"),
        (
            "error.update_manager_uninitialized",
            "Менеджер обновлений не инициализирован",
        ),
        (
            "error.model_adapter.display_name_required",
            "Укажите имя адаптера модели",
        ),
        (
            "error.model_adapter.type_invalid",
            "Тип адаптера модели должен быть openai или anthropic",
        ),
        (
            "error.model_adapter.api_key_required",
            "Укажите API-ключ адаптера модели",
        ),
        (
            "error.model_adapter.tooltip_required",
            "Укажите описание адаптера модели",
        ),
        (
            "error.model_adapter.model_id_required",
            "Укажите идентификатор модели адаптера",
        ),
        (
            "error.model_adapter.reasoning_effort_invalid",
            "Недопустимое значение силы рассуждений адаптера модели",
        ),
        (
            "error.model_adapter.endpoint_invalid",
            "Недопустимая конечная точка OpenAI адаптера модели",
        ),
        (
            "error.model_adapter.json_required",
            "Параметры адаптера модели должны быть корректным объектом JSON",
        ),
        (
            "error.model_adapter.headers_invalid",
            "Недопустимые пользовательские заголовки адаптера модели",
        ),
        (
            "error.model_adapter.custom_thinking_efforts_invalid",
            "Недопустимое пользовательское значение силы мышления адаптера модели",
        ),
        (
            "error.model_adapter.thinking_effort_invalid",
            "Недопустимое значение силы мышления адаптера модели",
        ),
        (
            "error.model_catalog.request_failed",
            "Не удалось получить список моделей",
        ),
        (
            "error.model_catalog.response_invalid",
            "Некорректный ответ списка моделей",
        ),
        (
            "error.model_catalog.empty",
            "Не возвращено ни одной доступной модели",
        ),
        ("error.request.invalid", "Некорректный запрос"),
        ("error.backend.failed", "Сбой внутренней обработки"),
        ("error.proxy.failed", "Сбой обработки прокси"),
        ("error.certificate.failed", "Сбой обработки сертификата"),
        ("error.update.failed", "Сбой обновления"),
        ("error.provider.failed", "Сбой запроса к службе модели"),
        (
            "hint.grok_multi_agent_no_client_tools",
            "Этот многоагентный вариант Grok не поддерживает вызов клиентских инструментов (function calling) и не может выполнять инструментальные действия в Cursor. Переключитесь на модель с поддержкой инструментов, например grok-4.5 или grok-4.3, в настройках модели.",
        ),
    ])
}

fn catalog(locale: &str) -> Option<HashMap<&'static str, &'static str>> {
    match locale {
        LOCALE_ZH_CN => Some(zh_cn()),
        LOCALE_EN_US => Some(en_us()),
        LOCALE_JA_JP => Some(ja_jp()),
        LOCALE_RU_RU => Some(ru_ru()),
        _ => None,
    }
}

/// Port of `Normalize` (`internal/i18n/i18n.go:118`).
pub fn normalize(locale: String) -> Result<String, String> {
    let normalized = locale.trim().replace('_', "-").to_lowercase();
    let out = match normalized.as_str() {
        "en" | "en-us" => LOCALE_EN_US,
        "ja" | "ja-jp" => LOCALE_JA_JP,
        "ru" | "ru-ru" => LOCALE_RU_RU,
        "zh" | "zh-cn" | "zh-hans" => LOCALE_ZH_CN,
        _ => DEFAULT_LOCALE,
    };
    Ok(out.to_string())
}

/// Port of `T` (`internal/i18n/i18n.go:133`).
pub fn t(locale: String, key: String) -> Result<String, String> {
    let normalized = normalize(locale)?;
    if let Some(cat) = catalog(&normalized)
        && let Some(value) = cat.get(key.as_str())
    {
        return Ok((*value).to_string());
    }
    if let Some(cat) = catalog(DEFAULT_LOCALE)
        && let Some(value) = cat.get(key.as_str())
    {
        return Ok((*value).to_string());
    }
    Ok(key)
}

// currentLocaleHolder mirrors the Go atomic.Value holding the process-level UI locale.
// Stored as a small atomic enum: 0 zh-CN, 1 en-US, 2 ja-JP, 3 ru-RU.
static CURRENT_LOCALE: AtomicU8 = AtomicU8::new(0);

fn locale_to_index(locale: &str) -> u8 {
    match locale {
        LOCALE_EN_US => 1,
        LOCALE_JA_JP => 2,
        LOCALE_RU_RU => 3,
        _ => 0,
    }
}

fn index_to_locale(idx: u8) -> &'static str {
    match idx {
        1 => LOCALE_EN_US,
        2 => LOCALE_JA_JP,
        3 => LOCALE_RU_RU,
        _ => LOCALE_ZH_CN,
    }
}

/// Port of `CurrentLocale` (`internal/i18n/i18n.go:158`).
pub fn current_locale() -> Result<String, String> {
    Ok(index_to_locale(CURRENT_LOCALE.load(Ordering::SeqCst)).to_string())
}

/// Port of `SetCurrentLocale` (`internal/i18n/i18n.go:166`).
pub fn set_current_locale(locale: String) -> Result<(), String> {
    let normalized = normalize(locale)?;
    CURRENT_LOCALE.store(locale_to_index(&normalized), Ordering::SeqCst);
    Ok(())
}
