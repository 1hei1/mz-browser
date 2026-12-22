use serde_json::{Value, json};
use std::time::Duration;

use super::{
    bidi_page, cdp, cdp_act,
    config::READ_SLOT_WAIT,
    dialogs,
    error::McpToolError,
    server::McpServer,
};

/// No per-site list: every http(s) page of an authorized environment is in scope.
const ANY_SITE: &[String] = &[];
/// 一次读页面的总时限
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// 一次页面操作的总时限（导航、打开标签页要等加载，内部各步各有自己的时限）
const ACT_TIMEOUT: Duration = Duration::from_secs(45);

/// Fork 修改：同时进行的浏览器操作满了时排队等一会儿，等不到再报 BUSY（带建议的重试间隔）。
async fn acquire_slot(service: &McpServer) -> Result<tokio::sync::OwnedSemaphorePermit, McpToolError> {
    match tokio::time::timeout(READ_SLOT_WAIT, service.config().read_slots.clone().acquire_owned()).await {
        Ok(Ok(permit)) => Ok(permit),
        _ => Err(McpToolError::coded(
            "BUSY",
            format!(
                "Too many browser operations at once (limit {}); retry shortly",
                super::config::READ_SLOTS
            ),
        )
        .with_details(json!({ "retryAfterMs": 2000 }))),
    }
}

/// 环境的浏览器连接地址（顺便确保对话框守护在运行）。
async fn endpoint_of(service: &McpServer, env_uuid: &str) -> Result<String, McpToolError> {
    let endpoint = service
        .bridge()
        .get_environment_cdp_endpoint(env_uuid)
        .await?
        .and_then(|endpoint| endpoint.browser_ws_url)
        .ok_or_else(|| McpToolError::coded("ENV_NOT_RUNNING", "Environment is not running; start it first"))?;
    if !bidi_page::is_gecko_endpoint(&endpoint) {
        dialogs::ensure_guard(env_uuid, &endpoint);
    }
    Ok(endpoint)
}

/// 结果里带上这个标签页最近处理过的 / 还开着的对话框。
fn attach_dialogs(env_uuid: &str, page_id: &str, seen: &[Value], data: &mut Value) {
    dialogs::record(env_uuid, page_id, seen);
    let recent = dialogs::take_recent(env_uuid, page_id);
    if !recent.is_empty() && data.is_object() {
        data["dialogs"] = json!(recent);
    }
    if let Some(open) = dialogs::pending(env_uuid, page_id) {
        if data.is_object() {
            data["pendingDialog"] = open;
        }
    }
}

/// Reads tabs (`page_id == None`) or one page snapshot from an authorized, running environment.
pub(crate) async fn read_page(
    service: &McpServer,
    env_uuid: &str,
    page_id: Option<&str>,
    options: &cdp::SnapshotOptions,
) -> Result<Value, McpToolError> {
    service.require_environment(env_uuid).await?;
    if !service.config().access.page_tools_enabled {
        return Err(McpToolError::invalid_params("Page tools are disabled"));
    }
    let _slot = acquire_slot(service).await?;
    let origins = ANY_SITE;
    let endpoint = endpoint_of(service, env_uuid).await?;
    let action = if page_id.is_some() { "snapshot" } else { "tabs" };
    let full_access = service.config().access.full_page_access_enabled;
    if let Some(page_id) = page_id {
        refuse_when_dialog_pending(env_uuid, page_id)?;
    }
    // Firefox 环境给的是共用 BiDi 会话的地址，Chromium 环境是 CDP 地址
    let read = async {
        if bidi_page::is_gecko_endpoint(&endpoint) {
            bidi_page::read(&endpoint, origins, page_id, full_access).await
        } else {
            cdp::read(&endpoint, origins, page_id, full_access, options, dialogs::policy(env_uuid)).await
        }
    };
    let result = tokio::time::timeout(READ_TIMEOUT, read)
        .await
        .map_err(|_| McpToolError::coded("TIMEOUT", "Browser read timed out"))
        .and_then(|result| result);
    log::info!(
        "MCP browser read env={} action={} success={}",
        env_uuid,
        action,
        result.is_ok()
    );
    let mut data = result?;
    if let Some(page_id) = page_id {
        attach_dialogs(env_uuid, page_id, &[], &mut data);
    } else if let Some(pages) = data["pages"].as_array_mut() {
        for page in pages {
            let id = page["pageId"].as_str().unwrap_or("").to_string();
            if let Some(open) = dialogs::pending(env_uuid, &id) {
                page["pendingDialog"] = open;
            }
        }
    }
    // Recheck session and authorization before releasing page content.
    service.require_environment(env_uuid).await?;
    Ok(data)
}

/// 手动策略下页面开着对话框时，除了处理对话框，别的操作都会卡住，直接告诉调用方。
fn refuse_when_dialog_pending(env_uuid: &str, page_id: &str) -> Result<(), McpToolError> {
    match dialogs::pending(env_uuid, page_id) {
        Some(dialog) => Err(McpToolError::coded(
            cdp::code::DIALOG_OPEN,
            "A JavaScript dialog is open on the page; answer it with mz_browser_dialog",
        )
        .with_details(json!({ "dialog": dialog }))),
        None => Ok(()),
    }
}

/// 导航等待到什么时候
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitUntil {
    /// 等 load 事件（默认）
    Load,
    /// 等 DOMContentLoaded
    DomContentLoaded,
    /// 导航提交后马上返回
    Commit,
}

impl WaitUntil {
    pub(crate) fn parse(value: Option<&str>) -> Result<Self, McpToolError> {
        match value.map(|v| v.trim().to_ascii_lowercase()) {
            None => Ok(Self::Load),
            Some(v) if v.is_empty() || v == "load" => Ok(Self::Load),
            Some(v) if v == "domcontentloaded" || v == "dom" => Ok(Self::DomContentLoaded),
            Some(v) if v == "none" || v == "commit" => Ok(Self::Commit),
            Some(_) => Err(McpToolError::invalid_params("wait must be load, domcontentloaded or none")),
        }
    }
}

/// One page action of the "act" tier.
pub(crate) enum ActOp<'a> {
    Navigate { page_id: &'a str, url: &'a str, wait: WaitUntil },
    OpenTab { url: &'a str, wait: WaitUntil },
    Click { page_id: &'a str, node_id: &'a str },
    Type { page_id: &'a str, node_id: &'a str, text: &'a str, clear: bool, submit: bool },
    PressKey { page_id: &'a str, key: &'a str },
    ReadField { page_id: &'a str, node_id: &'a str },
    /// Fork 新增：按视口坐标点击、可见区域截图
    ClickAt { page_id: &'a str, x: f64, y: f64 },
    Screenshot { page_id: &'a str },
    Drag { page_id: &'a str, from: (f64, f64), to: (f64, f64), duration_ms: u64 },
    /// Fork 新增：关闭标签页、后退 / 前进 / 刷新、滚动、下拉框选项、窗口大小、上传文件
    CloseTab { page_id: &'a str },
    History { page_id: &'a str, action: cdp_act::HistoryAction, wait: WaitUntil },
    Scroll { page_id: &'a str, scroll: cdp_act::ScrollRequest },
    SelectOption { page_id: &'a str, node_id: &'a str, by: cdp_act::OptionBy, value: &'a str },
    SetWindowSize { page_id: &'a str, width: u32, height: u32 },
    UploadFile { page_id: &'a str, node_id: &'a str, files: &'a [String] },
    /// 接受 / 拒绝页面上开着的对话框
    Dialog { page_id: &'a str, accept: bool, prompt_text: Option<String> },
}

impl ActOp<'_> {
    fn name(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "navigate",
            Self::OpenTab { .. } => "open_tab",
            Self::Click { .. } => "click",
            Self::Type { .. } => "type",
            Self::PressKey { .. } => "press_key",
            Self::ReadField { .. } => "read_field",
            Self::ClickAt { .. } => "click_at",
            Self::Screenshot { .. } => "screenshot",
            Self::Drag { .. } => "drag",
            Self::CloseTab { .. } => "close_tab",
            Self::History { .. } => "history",
            Self::Scroll { .. } => "scroll",
            Self::SelectOption { .. } => "select_option",
            Self::SetWindowSize { .. } => "set_window_size",
            Self::UploadFile { .. } => "upload_file",
            Self::Dialog { .. } => "dialog",
        }
    }

    fn page_id(&self) -> Option<&str> {
        match self {
            Self::OpenTab { .. } => None,
            Self::Navigate { page_id, .. }
            | Self::Click { page_id, .. }
            | Self::Type { page_id, .. }
            | Self::PressKey { page_id, .. }
            | Self::ReadField { page_id, .. }
            | Self::ClickAt { page_id, .. }
            | Self::Screenshot { page_id }
            | Self::Drag { page_id, .. }
            | Self::CloseTab { page_id }
            | Self::History { page_id, .. }
            | Self::Scroll { page_id, .. }
            | Self::SelectOption { page_id, .. }
            | Self::SetWindowSize { page_id, .. }
            | Self::UploadFile { page_id, .. }
            | Self::Dialog { page_id, .. } => Some(page_id),
        }
    }
}

/// Runs a page action in an authorized, running environment (http/https pages only).
pub(crate) async fn act(
    service: &McpServer,
    env_uuid: &str,
    op: ActOp<'_>,
) -> Result<Value, McpToolError> {
    if matches!(op, ActOp::ReadField { .. } | ActOp::UploadFile { .. }) {
        service.require_full_access().await?;
    } else {
        service.require_act().await?;
    }
    service.require_environment(env_uuid).await?;
    let _slot = acquire_slot(service).await?;
    let origins = ANY_SITE;
    let endpoint = endpoint_of(service, env_uuid).await?;
    let name = op.name();
    let page_id = op.page_id().map(str::to_string);
    let full_access = service.config().access.full_page_access_enabled;
    if bidi_page::is_gecko_endpoint(&endpoint) {
        let run_gecko = async {
            let mut page = bidi_page::BidiPage::connect(&endpoint, full_access).await?;
            let result = match op {
                ActOp::Navigate { page_id, url, .. } => bidi_page::navigate(&mut page, origins, page_id, url).await,
                ActOp::OpenTab { url, .. } => bidi_page::open_tab(&mut page, origins, url).await,
                ActOp::Click { page_id, node_id } => bidi_page::click(&mut page, origins, page_id, node_id).await,
                ActOp::Type { page_id, node_id, text, clear, submit } => {
                    bidi_page::type_text(&mut page, origins, page_id, node_id, text, clear, submit).await
                }
                ActOp::PressKey { page_id, key } => bidi_page::press_key(&mut page, origins, page_id, key).await,
                ActOp::ReadField { page_id, node_id } => bidi_page::read_field(&mut page, origins, page_id, node_id).await,
                _ => Err(McpToolError::coded("NOT_SUPPORTED", "Not supported for Firefox environments")),
            };
            page.close().await;
            result
        };
        let result = tokio::time::timeout(ACT_TIMEOUT, run_gecko)
            .await
            .map_err(|_| McpToolError::coded("TIMEOUT", "Browser action timed out"))
            .and_then(|result| result);
        log::info!("MCP browser act env={} action={} success={}", env_uuid, name, result.is_ok());
        let data = result?;
        service.require_environment(env_uuid).await?;
        return Ok(data);
    }
    // 对话框操作本身不需要页面能响应：先试守护连接
    if let ActOp::Dialog { page_id, accept, prompt_text } = &op {
        let handled = dialogs::handle(env_uuid, page_id, *accept, prompt_text.clone()).await?;
        if handled {
            let mut data = json!({ "ok": true, "pageId": page_id, "accepted": accept });
            attach_dialogs(env_uuid, page_id, &[], &mut data);
            return Ok(data);
        }
    } else if let Some(page_id) = &page_id {
        refuse_when_dialog_pending(env_uuid, page_id)?;
    }
    let policy = match &op {
        // 自己附加去回答时，连接按这次的回答处理对话框
        ActOp::Dialog { accept, prompt_text, .. } => dialogs::DialogPolicy {
            action: if *accept { dialogs::DialogAction::Accept } else { dialogs::DialogAction::Dismiss },
            prompt_text: prompt_text.clone(),
        },
        _ => dialogs::policy(env_uuid),
    };
    let mut seen: Vec<Value> = Vec::new();
    let run = async {
        let mut conn = cdp::CdpConnection::connect(&endpoint)
            .await?
            .with_full_access(full_access)
            .with_dialog_policy(policy)
            .with_auth_handoff(dialogs::auth_handoff(env_uuid));
        let result = match op {
            ActOp::Navigate { page_id, url, wait } => {
                cdp_act::navigate(&mut conn, origins, page_id, url, wait).await
            }
            ActOp::OpenTab { url, wait } => cdp_act::open_tab(&mut conn, origins, url, wait).await,
            ActOp::Click { page_id, node_id } => {
                cdp_act::click(&mut conn, origins, page_id, node_id).await
            }
            ActOp::Type { page_id, node_id, text, clear, submit } => {
                cdp_act::type_text(&mut conn, origins, page_id, node_id, text, clear, submit).await
            }
            ActOp::PressKey { page_id, key } => {
                cdp_act::press_key(&mut conn, origins, page_id, key).await
            }
            ActOp::ReadField { page_id, node_id } => {
                cdp_act::read_field(&mut conn, origins, page_id, node_id).await
            }
            ActOp::ClickAt { page_id, x, y } => cdp_act::click_at(&mut conn, origins, page_id, x, y).await,
            ActOp::Screenshot { page_id } => cdp_act::screenshot(&mut conn, origins, page_id).await,
            ActOp::Drag { page_id, from, to, duration_ms } => {
                cdp_act::drag(&mut conn, origins, page_id, from, to, duration_ms).await
            }
            ActOp::CloseTab { page_id } => cdp_act::close_tab(&mut conn, origins, page_id).await,
            ActOp::History { page_id, action, wait } => {
                cdp_act::history(&mut conn, origins, page_id, action, wait).await
            }
            ActOp::Scroll { page_id, scroll } => cdp_act::scroll(&mut conn, origins, page_id, &scroll).await,
            ActOp::SelectOption { page_id, node_id, by, value } => {
                cdp_act::select_option(&mut conn, origins, page_id, node_id, by, value).await
            }
            ActOp::SetWindowSize { page_id, width, height } => {
                cdp_act::set_window_size(&mut conn, origins, page_id, width, height).await
            }
            ActOp::UploadFile { page_id, node_id, files } => {
                cdp_act::upload_file(&mut conn, origins, page_id, node_id, files).await
            }
            ActOp::Dialog { page_id, accept, prompt_text } => {
                cdp_act::answer_dialog(&mut conn, origins, page_id, accept, prompt_text).await
            }
        };
        seen.extend(conn.dialogs().iter().cloned());
        conn.close().await;
        result
    };
    let result = tokio::time::timeout(ACT_TIMEOUT, run)
        .await
        .map_err(|_| McpToolError::coded("TIMEOUT", "Browser action timed out"))
        .and_then(|result| result);
    // never log typed text or full URLs
    log::info!("MCP browser act env={} action={} success={}", env_uuid, name, result.is_ok());
    if let Some(page_id) = &page_id {
        dialogs::record(env_uuid, page_id, &seen);
    }
    let mut data = result?;
    let target = data["pageId"].as_str().map(str::to_string).or(page_id);
    if let Some(target) = target {
        if name != "close_tab" {
            attach_dialogs(env_uuid, &target, &seen, &mut data);
        }
    }
    service.require_environment(env_uuid).await?;
    Ok(data)
}
