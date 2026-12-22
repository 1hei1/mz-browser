use rmcp::ErrorData;
use serde_json::{Value, json};

/// Fork 修改：MCP 工具的业务错误统一成「错误码 + 英文说明」，
/// 由 `tools::wrap_errors` 转成 `isError: true` 的工具结果（不再走 JSON-RPC 错误通道）。
/// 数据库 / serde 的原始报错不会原样返回给调用方。
#[derive(Debug, Clone)]
pub enum McpToolError {
    InvalidParams(String),
    Upstream(String),
    Internal(String),
    /// 明确的错误码；`details` 是附带的结构化信息（如 pageId、retryAfterMs）
    Coded { code: String, message: String, details: Option<Value> },
}

impl McpToolError {
    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::InvalidParams(message.into())
    }

    pub fn upstream(message: impl Into<String>) -> Self {
        Self::Upstream(message.into())
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal(message.into())
    }

    pub fn coded(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Coded { code: code.into(), message: message.into(), details: None }
    }

    pub fn with_details(self, extra: Value) -> Self {
        let (code, message) = self.classify();
        Self::Coded { code, message, details: Some(extra) }
    }

    pub fn not_found(what: &str) -> Self {
        Self::coded(format!("{}_NOT_FOUND", what.to_ascii_uppercase()), format!("{what} not found"))
    }

    /// 错误码（不含说明）
    pub fn code(&self) -> String {
        self.classify().0
    }

    /// (错误码, 给调用方看的说明)
    pub fn classify(&self) -> (String, String) {
        match self {
            Self::Coded { code, message, .. } => (code.clone(), message.clone()),
            Self::InvalidParams(message) => classify_message(message, "INVALID_PARAMS"),
            Self::Upstream(message) => classify_message(message, "UPSTREAM_ERROR"),
            Self::Internal(message) => classify_message(message, "INTERNAL_ERROR"),
        }
    }

    pub fn details(&self) -> Option<&Value> {
        match self {
            Self::Coded { details, .. } => details.as_ref(),
            _ => None,
        }
    }

    /// 给调用方的结构化错误
    pub fn to_json(&self) -> Value {
        let (code, message) = self.classify();
        let mut error = json!({ "code": code, "message": message });
        if let Some(Value::Object(extra)) = self.details() {
            for (key, value) in extra {
                error[key] = value.clone();
            }
        }
        json!({ "error": error })
    }
}

/// 已知的内部 / 中文报错映射成稳定的错误码和英文说明。
const KNOWN: &[(&str, &str, &str)] = &[
    ("环境不存在", "ENV_NOT_FOUND", "Environment not found"),
    ("Environment not found", "ENV_NOT_FOUND", "Environment not found"),
    ("分组不存在", "GROUP_NOT_FOUND", "Group not found"),
    ("代理不存在", "PROXY_NOT_FOUND", "Proxy not found"),
    ("标签不存在", "TAG_NOT_FOUND", "Tag not found"),
    ("账号不存在", "ACCOUNT_NOT_FOUND", "Account not found"),
    ("任务不存在", "RPA_TASK_NOT_FOUND", "RPA task not found"),
    ("RPA task not found", "RPA_TASK_NOT_FOUND", "RPA task not found"),
    ("RPA run not found", "RPA_RUN_NOT_FOUND", "RPA run not found"),
    ("运行记录不存在", "RPA_RUN_NOT_FOUND", "RPA run not found"),
    (
        "FOREIGN KEY constraint failed",
        "REFERENCE_NOT_FOUND",
        "A referenced item (tag, account, group or proxy) does not exist",
    ),
    ("UNIQUE constraint failed", "ALREADY_EXISTS", "An item with the same unique value already exists"),
    ("Environment is not authorized for MCP", "ENVIRONMENT_NOT_AUTHORIZED", "Environment is not authorized for MCP"),
    ("Environment is not running", "ENV_NOT_RUNNING", "Environment is not running; start it first"),
    ("is already active", "ENV_ALREADY_RUNNING", "Environment is already running"),
    ("未连接", "ENV_NOT_RUNNING", "Environment is not running"),
    ("Element not found", "ELEMENT_NOT_FOUND", "Element not found; take a new snapshot and use a current id"),
    ("Element is not an editable field", "NOT_EDITABLE", "Element is not an editable field"),
    ("Frame not found", "FRAME_NOT_FOUND", "Frame not found; take a new snapshot and use a current id"),
    ("Key is not allowed", "INVALID_PARAMS", "Key is not allowed"),
    ("are disabled", "TOOL_TIER_DISABLED", ""),
    ("is disabled", "TOOL_TIER_DISABLED", ""),
    ("MCP policy changed", "POLICY_CHANGED", "MCP policy changed; restart MCP"),
    ("capacity reached", "BUSY", "Too many browser operations at once; retry shortly"),
    ("timed out", "TIMEOUT", ""),
    ("The application window did not respond", "APP_NOT_RESPONDING", "The application window did not respond"),
];

fn classify_message(message: &str, fallback: &str) -> (String, String) {
    // `CODE` 或 `CODE: 说明` 形式（CDP 层的错误码）
    let head = message.split(':').next().unwrap_or("").trim();
    if !head.is_empty()
        && head.len() <= 48
        && head.chars().all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
        && head.contains('_')
    {
        let rest = message[head.len()..].trim_start_matches(':').trim();
        let text = if rest.is_empty() { describe_code(head).to_string() } else { rest.to_string() };
        return (head.to_string(), text);
    }
    for (needle, code, text) in KNOWN {
        if message.contains(needle) {
            let text = if text.is_empty() { message.to_string() } else { text.to_string() };
            return (code.to_string(), text);
        }
    }
    if let Some(field) = missing_field(message) {
        return ("INVALID_PARAMS".into(), format!("Missing required parameter: {field}"));
    }
    if message.contains("Invalid request payload") || message.contains("failed to deserialize") {
        let detail = message.rsplit(':').next().unwrap_or("").trim();
        return ("INVALID_PARAMS".into(), format!("Invalid parameters: {}", strip_serde_noise(detail)));
    }
    if message.contains("error returned from database") || message.contains("(code: ") {
        return ("DATABASE_ERROR".into(), "The database rejected the change".into());
    }
    if message.contains("failed to parse local response") || message.contains("Failed to serialize") {
        return ("INTERNAL_ERROR".into(), "Unexpected internal response".into());
    }
    (fallback.to_string(), message.to_string())
}

fn missing_field(message: &str) -> Option<String> {
    let start = message.find("missing field `")? + "missing field `".len();
    let end = message[start..].find('`')?;
    Some(message[start..start + end].to_string())
}

fn strip_serde_noise(text: &str) -> String {
    let cut = text.find(" at line ").map_or(text, |at| &text[..at]);
    cut.replace('`', "")
}

/// 只有错误码时的默认说明
fn describe_code(code: &str) -> &'static str {
    match code {
        "PAGE_NOT_FOUND" => "No page with this page_id; list pages with mz_browser_tabs",
        "PAGE_NOT_PLAIN" => "The page is not a plain web page (for example chrome:// or file://)",
        "PAGE_NOT_AUTHORIZED" => "The page is outside the authorized sites",
        "FRAME_ORIGIN_NOT_AUTHORIZED" => "A frame of the page is not a plain web page",
        "PAGE_CHANGED_RETRY" => "The page changed while it was being read; retry",
        "CDP_COMMAND_FAILED" => "The browser rejected the command",
        "CDP_CONNECTION_FAILED" => "Cannot connect to the browser; is the environment running?",
        "CDP_CONNECTION_TIMEOUT" => "Connecting to the browser timed out",
        "CDP_CONNECTION_CLOSED" => "The browser connection closed",
        "INVALID_CDP_ENDPOINT" => "The environment's browser endpoint is not valid",
        "DIALOG_OPEN" => "A JavaScript dialog is open on the page; answer it with mz_browser_dialog",
        "DOWNLOAD_TRIGGERED" => "The URL started a download; the page did not change",
        "NAVIGATION_FAILED" => "Navigation failed",
        _ => "",
    }
}

impl From<anyhow::Error> for McpToolError {
    fn from(value: anyhow::Error) -> Self {
        Self::internal(value.to_string())
    }
}

impl From<reqwest::Error> for McpToolError {
    fn from(value: reqwest::Error) -> Self {
        Self::upstream(value.to_string())
    }
}

/// 业务错误作为 JSON-RPC 错误时带上 `data.mzError`，`tools::wrap_errors` 据此转成工具结果。
pub const ERROR_MARKER: &str = "mzError";

impl From<McpToolError> for ErrorData {
    fn from(value: McpToolError) -> Self {
        let (code, message) = value.classify();
        let data = Some(json!({ ERROR_MARKER: value.to_json()["error"].clone() }));
        let text = format!("{code}: {message}");
        match value {
            McpToolError::InvalidParams(_) => ErrorData::invalid_params(text, data),
            _ => ErrorData::internal_error(text, data),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn internal_messages_become_stable_codes_without_leaking_details() {
        let fk = McpToolError::invalid_params("error returned from database: (code: 787) FOREIGN KEY constraint failed");
        assert_eq!(fk.code(), "REFERENCE_NOT_FOUND");
        assert!(!fk.classify().1.contains("787"));
        let db = McpToolError::upstream("error returned from database: (code: 5) database is locked");
        assert_eq!(db.classify(), ("DATABASE_ERROR".into(), "The database rejected the change".into()));
        let serde = McpToolError::invalid_params("Invalid request payload: missing field `window_info`");
        assert_eq!(serde.classify().1, "Missing required parameter: window_info");
        assert_eq!(McpToolError::invalid_params("环境不存在").code(), "ENV_NOT_FOUND");
        assert_eq!(McpToolError::upstream("[080601] Kernel preparation failed: 环境不存在").code(), "ENV_NOT_FOUND");
    }

    #[test]
    fn cdp_codes_keep_their_code_and_get_a_description() {
        let (code, text) = McpToolError::upstream("PAGE_NOT_FOUND").classify();
        assert_eq!(code, "PAGE_NOT_FOUND");
        assert!(text.contains("mz_browser_tabs"));
        let (code, text) = McpToolError::upstream("CDP_COMMAND_TIMEOUT: Page.enable").classify();
        assert_eq!((code.as_str(), text.as_str()), ("CDP_COMMAND_TIMEOUT", "Page.enable"));
    }

    #[test]
    fn details_are_merged_into_the_error_object() {
        let error = McpToolError::coded("NAVIGATION_FAILED", "net::ERR_CONNECTION_REFUSED")
            .with_details(json!({ "pageId": "A" }));
        let value = error.to_json();
        assert_eq!(value["error"]["code"], "NAVIGATION_FAILED");
        assert_eq!(value["error"]["pageId"], "A");
        let data: ErrorData = error.into();
        assert_eq!(data.data.unwrap()[ERROR_MARKER]["pageId"], "A");
    }
}
