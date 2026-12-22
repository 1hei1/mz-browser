//! Page actions for the MCP "act" tier: navigate, open a tab, click, type, press a key.
//!
//! Every action first re-checks that the page and all of its frames are plain http(s) pages,
//! only acts on elements that came from the same privacy-reduced accessibility outline the
//! snapshot tool shows (so password fields and typed values are never reachable), and never
//! evaluates caller-supplied scripts (only fixed functions such as reading a field's state).
//!
//! Fork 修改：导航 / 打开标签页等待加载并返回最终地址；下载、网络错误给出明确错误码，错误页
//! 仍可读、可继续导航；新增关闭标签页、后退前进刷新、滚动、下拉框选项、窗口大小、上传文件、
//! 对话框处理；HTML5 原生拖拽；输入框禁用 / 只读 / 长度限制的检查和实际写入字数。

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Value, json};

use super::browser::WaitUntil;
use super::cdp::{
    CdpConnection, PageInfo, assert_frames, authorized_url, blocked_ids, child_frames, code, find_page,
    frame_ax, is_secret_node, main_frame_url, node_ident, node_is_editable, page_targets, page_url_in_scope,
    public_url, secret_backend_ids, split_frame_node, truncate,
};
use super::error::McpToolError;

pub const MAX_TYPED_CHARS: usize = 2000;
const ALLOWED_KEYS: [(&str, &str, u32); 13] = [
    ("Enter", "Enter", 13),
    ("Tab", "Tab", 9),
    ("Escape", "Escape", 27),
    ("Backspace", "Backspace", 8),
    ("Delete", "Delete", 46),
    ("ArrowUp", "ArrowUp", 38),
    ("ArrowDown", "ArrowDown", 40),
    ("ArrowLeft", "ArrowLeft", 37),
    ("ArrowRight", "ArrowRight", 39),
    ("PageUp", "PageUp", 33),
    ("PageDown", "PageDown", 34),
    ("Home", "Home", 36),
    ("End", "End", 35),
];
/// Page.navigate 要等到服务器返回（慢页面）
const NAVIGATE_TIMEOUT: Duration = Duration::from_secs(20);
/// Fork 新增（NEW-04）：`wait: "none"` 最多等 Page.navigate 回复这么久（很快的下载 / 网络错误还能报出来）
const NAVIGATE_NO_WAIT: Duration = Duration::from_millis(150);
/// Fork 新增：`wait: "none"` 收到 Page.navigate 回复后，最多再等新文档提交（Page.frameNavigated）这么久
const COMMIT_WAIT: Duration = Duration::from_secs(1);
/// 导航提交后最多再等多久加载完
const LOAD_TIMEOUT: Duration = Duration::from_secs(15);

fn upstream(code: &str) -> McpToolError {
    McpToolError::upstream(code)
}

fn invalid(message: &str) -> McpToolError {
    McpToolError::invalid_params(message)
}

/// Attaches to an authorized page and verifies the page and its frames. Returns the session id.
async fn attach_authorized(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
) -> Result<(PageInfo, String), McpToolError> {
    let page = find_page(conn, origins, page_id).await?;
    let session = attach(conn, &page.target_id).await?;
    conn.send("Page.enable", json!({}), Some(&session)).await?;
    let tree = conn.send("Page.getFrameTree", json!({}), Some(&session)).await?;
    assert_frames(tree.get("frameTree").unwrap_or(&Value::Null), origins)?;
    Ok((page, session))
}

async fn attach(conn: &mut CdpConnection, target_id: &str) -> Result<String, McpToolError> {
    let attached = conn
        .send("Target.attachToTarget", json!({ "targetId": target_id, "flatten": true }), None)
        .await?;
    attached
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| upstream(code::COMMAND_FAILED))
}

/// Input events are only acknowledged by a visible tab, so make the page the active one first.
async fn bring_to_front(conn: &mut CdpConnection, session: &str) {
    let _ = conn.send("Page.bringToFront", json!({}), Some(session)).await;
    // let the tab switch settle before the first input event
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// Where the page is now. Fork 修改：地址取主框架（含查询串，错误页给出原地址并标记
/// `errorPage`），不再因为目标信息还没更新就返回 `url: null`。
async fn current_state(
    conn: &mut CdpConnection,
    origins: &[String],
    target_id: &str,
    session: Option<&str>,
) -> Result<Value, McpToolError> {
    let info = conn.send("Target.getTargetInfo", json!({ "targetId": target_id }), None).await;
    let Ok(info) = info else {
        // 标签页已经关了（例如页面自己 window.close()）
        return Ok(json!({ "ok": true, "pageId": target_id, "closed": true }));
    };
    let target_url = info
        .get("targetInfo")
        .and_then(|t| t.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let title = info
        .get("targetInfo")
        .and_then(|t| t.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let mut state = json!({ "ok": true, "pageId": target_id, "title": truncate(&title, 256) });
    let frame = match session {
        Some(session) => conn.send("Page.getFrameTree", json!({}), Some(session)).await.ok(),
        None => None,
    };
    let (frame_url, error_page) = frame.as_ref().map(main_frame_url).unwrap_or_default();
    // 目标地址是普通网页时用它（带片段）；还没更新（导航刚提交）或是错误页时用主框架地址
    let url = if authorized_url(&target_url, &[]) || frame_url.is_empty() { target_url.clone() } else { frame_url };
    state["url"] = json!(public_url(&url));
    if error_page {
        state["errorPage"] = json!(true);
    } else if !page_url_in_scope(&url, origins) && !url.is_empty() {
        state["note"] = json!("The page is no longer a plain web page; page tools will refuse it.");
    }
    Ok(state)
}

fn require_authorized_url(url: &str, origins: &[String]) -> Result<(), McpToolError> {
    if url.len() > 2048 || !authorized_url(url, origins) {
        return Err(invalid("URL must be a plain http(s) address"));
    }
    Ok(())
}

/// 导航的结果
struct Navigation {
    loaded: bool,
    http_auth_cancelled: bool,
    /// Fork 新增：`wait: "none"` 的结果细节（其它档为 None）
    no_wait: Option<NoWait>,
}

/// Fork 新增（NEW-04）：`wait: "none"` 返回时页面到了哪一步
struct NoWait {
    /// 请求的地址（结果里的 `requestedUrl`）
    requested: String,
    /// 新文档还没提交：导航前的页面状态（`url` / `title` 成对用旧页面的）
    before: Option<Value>,
    /// 新文档已提交：主框架的新地址和现读的标题（没有标题时为空串，不用旧标题）
    committed_url: Option<String>,
    fresh_title: Option<String>,
}

/// 等页面加载到指定阶段。返回是否等到了（超时不算失败，页面通常已能操作）。
async fn wait_loaded(
    conn: &mut CdpConnection,
    session: &str,
    wait: WaitUntil,
    limit: Duration,
) -> Result<bool, McpToolError> {
    let method = match wait {
        WaitUntil::Commit => return Ok(true),
        WaitUntil::Load => "Page.loadEventFired",
        WaitUntil::DomContentLoaded => "Page.domContentEventFired",
    };
    let found = conn
        .wait_event(session, limit, |e| {
            let m = e.get("method").and_then(Value::as_str);
            // 往返缓存恢复的页面不会再触发 load
            m == Some(method)
                || (m == Some("Page.frameNavigated")
                    && e["params"]["type"].as_str() == Some("BackForwardCacheRestore"))
        })
        .await?;
    Ok(found.is_some())
}

/// 在已附加的标签页里导航并等待加载。下载 → DOWNLOAD_TRIGGERED；网络错误 → NAVIGATION_FAILED
/// （页面显示 Chromium 错误页，仍可读、可继续导航）。HTTP 基本认证会被取消，页面显示 401 内容。
async fn navigate_session(
    conn: &mut CdpConnection,
    origins: &[String],
    session: &str,
    target_id: &str,
    url: &str,
    wait: WaitUntil,
) -> Result<Navigation, McpToolError> {
    conn.clear_events(session);
    if wait == WaitUntil::Commit {
        // 先读导航前的状态（读的时候还不拦截请求）
        let mut before = current_state(conn, origins, target_id, Some(session)).await?;
        // 旧页面的提示（如空白页「不是普通网页」）对正在打开的新地址没意义
        if let Some(state) = before.as_object_mut() {
            state.remove("note");
        }
        let fetch = enable_auth_cancel(conn, session).await;
        let result = navigate_without_waiting(conn, session, target_id, url, before).await;
        // 还没等到服务器响应：认证框之后才可能出现，交给常驻连接取消（这次连接马上就关了）
        if matches!(&result, Ok(n) if n.no_wait.as_ref().is_some_and(|w| w.before.is_some())) && fetch {
            if !conn.hand_off_http_auth(target_id).await {
                log::info!("MCP navigate wait=none: no guard connection to cancel a later HTTP auth prompt");
            }
        }
        disable_auth_cancel(conn, session, fetch).await;
        return result;
    }
    let fetch = enable_auth_cancel(conn, session).await;
    let result = async {
        let reply = conn.send_with_timeout("Page.navigate", json!({ "url": url }), Some(session), NAVIGATE_TIMEOUT).await?;
        if reply.get("isDownload").and_then(Value::as_bool) == Some(true) {
            return Err(McpToolError::coded(
                "DOWNLOAD_TRIGGERED",
                "The URL started a file download; the page did not change",
            )
            .with_details(json!({ "pageId": target_id })));
        }
        if let Some(error) = reply.get("errorText").and_then(Value::as_str).filter(|e| !e.is_empty()) {
            let hint = if error == "net::ERR_ABORTED" {
                " (the response was probably a download or had no content; the page did not change)"
            } else {
                " (the tab shows the browser's error page; it can be read, navigated elsewhere or closed)"
            };
            return Err(McpToolError::coded("NAVIGATION_FAILED", format!("{}{hint}", truncate(error, 100)))
                .with_details(json!({ "pageId": target_id, "errorText": truncate(error, 100) })));
        }
        // 同文档导航（只改了 #片段）没有 loaderId，也不会再触发 load
        let loaded = if reply.get("loaderId").and_then(Value::as_str).is_some_and(|l| !l.is_empty()) {
            wait_loaded(conn, session, wait, LOAD_TIMEOUT).await?
        } else {
            true
        };
        Ok(Navigation { loaded, http_auth_cancelled: conn.http_auth_cancelled(), no_wait: None })
    }
    .await;
    disable_auth_cancel(conn, session, fetch).await;
    result
}

/// 导航期间拦截主文档请求，网站的 HTTP 基本认证框自动取消（页面显示 401 内容，可读）。
/// 代理认证不动（交给内核）。返回 Fetch 是否打开了。
async fn enable_auth_cancel(conn: &mut CdpConnection, session: &str) -> bool {
    conn.set_cancel_http_auth(true);
    conn.send(
        "Fetch.enable",
        json!({ "patterns": [{ "urlPattern": "*", "resourceType": "Document", "requestStage": "Request" }],
                "handleAuthRequests": true }),
        Some(session),
    )
    .await
    .is_ok()
}

async fn disable_auth_cancel(conn: &mut CdpConnection, session: &str, fetch: bool) {
    if fetch {
        let _ = conn.send("Fetch.disable", json!({}), Some(session)).await;
    }
    conn.set_cancel_http_auth(false);
}

/// Fork 新增（NEW-04）：`wait: "none"` 不等服务器响应。Page.navigate 要等响应头才回复，
/// 所以只等它 [`NAVIGATE_NO_WAIT`]：
/// * 没等到：返回导航前的页面状态（`url` / `title` 都是旧页面的），晚到的回复之后按过期回复丢弃；
/// * 等到了：下载 / 网络错误照常报错；否则再等新文档提交（最多 [`COMMIT_WAIT`]），提交了就用新地址 +
///   现读的标题（还没有标题时为空串），页面已经加载完（readyState complete）时 `loaded: true`。
/// HTTP 基本认证由调用方打开的 Fetch 拦截取消（之后出现的交给常驻连接），和 "load" 一样显示 401 内容。
async fn navigate_without_waiting(
    conn: &mut CdpConnection,
    session: &str,
    target_id: &str,
    url: &str,
    before: Value,
) -> Result<Navigation, McpToolError> {
    let requested = public_url(url);
    let pending = |before: Value, auth: bool| Navigation {
        loaded: false,
        http_auth_cancelled: auth,
        no_wait: Some(NoWait { requested: requested.clone(), before: Some(before), committed_url: None, fresh_title: None }),
    };
    let Some(reply) = conn.send_briefly("Page.navigate", json!({ "url": url }), session, NAVIGATE_NO_WAIT).await? else {
        return Ok(pending(before, conn.http_auth_cancelled()));
    };
    if reply.get("isDownload").and_then(Value::as_bool) == Some(true) {
        return Err(McpToolError::coded(
            "DOWNLOAD_TRIGGERED",
            "The URL started a file download; the page did not change",
        )
        .with_details(json!({ "pageId": target_id })));
    }
    if let Some(error) = reply.get("errorText").and_then(Value::as_str).filter(|e| !e.is_empty()) {
        let hint = if error == "net::ERR_ABORTED" {
            " (the response was probably a download or had no content; the page did not change)"
        } else {
            " (the tab shows the browser's error page; it can be read, navigated elsewhere or closed)"
        };
        return Err(McpToolError::coded("NAVIGATION_FAILED", format!("{}{hint}", truncate(error, 100)))
            .with_details(json!({ "pageId": target_id, "errorText": truncate(error, 100) })));
    }
    // 跨文档导航：等主框架提交新文档（回复到了通常就已提交）；同文档导航（只改 #片段）没有 loaderId
    let loader = reply.get("loaderId").and_then(Value::as_str).filter(|l| !l.is_empty()).map(str::to_string);
    let committed_url = match &loader {
        Some(loader) => {
            let committed = conn
                .wait_event(session, COMMIT_WAIT, |e| {
                    e.get("method").and_then(Value::as_str) == Some("Page.frameNavigated")
                        && e["params"]["frame"].get("parentId").is_none()
                        && e["params"]["frame"]["loaderId"].as_str() == Some(loader.as_str())
                })
                .await?;
            let Some(event) = committed else {
                // 回复到了但新文档还没提交：仍按旧页面返回，避免新地址配旧标题
                return Ok(pending(before, conn.http_auth_cancelled()));
            };
            let frame = &event["params"]["frame"];
            let mut frame_url = frame["url"].as_str().unwrap_or("").to_string();
            if let Some(fragment) = frame["urlFragment"].as_str() {
                frame_url.push_str(fragment);
            }
            Some(frame_url).filter(|u| !u.is_empty())
        }
        None => None,
    };
    // 标题、加载状态从新文档现读（目标信息里的标题可能还是旧页面的）
    let probe = conn
        .send(
            "Runtime.evaluate",
            json!({ "expression": "({ title: document.title, readyState: document.readyState })", "returnByValue": true }),
            Some(session),
        )
        .await
        .ok();
    let value = probe.as_ref().map(|p| &p["result"]["value"]);
    let fresh_title = value.and_then(|v| v["title"].as_str()).unwrap_or("").to_string();
    let loaded = value.and_then(|v| v["readyState"].as_str()) == Some("complete");
    Ok(Navigation {
        loaded,
        http_auth_cancelled: conn.http_auth_cancelled(),
        no_wait: Some(NoWait { requested, before: None, committed_url, fresh_title: Some(fresh_title) }),
    })
}

/// 导航后的结果：`wait: "none"` 新文档没提交时用导航前的状态（旧地址 + 旧标题），否则读当前状态
/// （"none" 已提交时地址用提交的新地址、标题用现读的）
async fn finished_state(
    conn: &mut CdpConnection,
    origins: &[String],
    target_id: &str,
    session: &str,
    navigation: &Navigation,
) -> Result<Value, McpToolError> {
    let state = match navigation.no_wait.as_ref().and_then(|w| w.before.as_ref()) {
        Some(before) => before.clone(),
        None => {
            let mut state = current_state(conn, origins, target_id, Some(session)).await?;
            if let Some(no_wait) = &navigation.no_wait {
                if state.get("closed").is_none() {
                    if let Some(url) = &no_wait.committed_url {
                        if state.get("errorPage").is_none() {
                            state["url"] = json!(public_url(url));
                        }
                    }
                    if let Some(title) = &no_wait.fresh_title {
                        state["title"] = json!(truncate(title, 256));
                    }
                }
            }
            state
        }
    };
    Ok(navigation_state(state, navigation))
}

fn navigation_state(mut state: Value, navigation: &Navigation) -> Value {
    state["loaded"] = json!(navigation.loaded);
    if let Some(no_wait) = &navigation.no_wait {
        // "none" 总是带这两个字段：加载完之前 navigationPending 都是 true
        state["navigationPending"] = json!(!navigation.loaded);
        state["requestedUrl"] = json!(no_wait.requested);
    }
    if navigation.http_auth_cancelled {
        state["httpAuthCancelled"] = json!(true);
    }
    state
}

pub async fn navigate(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    url: &str,
    wait: WaitUntil,
) -> Result<Value, McpToolError> {
    require_authorized_url(url, origins)?;
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    let navigation = navigate_session(conn, origins, &session, &page.target_id, url, wait).await?;
    finished_state(conn, origins, &page.target_id, &session, &navigation).await
}

/// Fork 修改：打开空白标签页再导航，和 mz_browser_navigate 一样等加载、报下载 / 网络错误。
pub async fn open_tab(
    conn: &mut CdpConnection,
    origins: &[String],
    url: &str,
    wait: WaitUntil,
) -> Result<Value, McpToolError> {
    require_authorized_url(url, origins)?;
    let created = conn.send("Target.createTarget", json!({ "url": "about:blank" }), None).await?;
    let target_id = created
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or_else(|| upstream(code::COMMAND_FAILED))?
        .to_string();
    let session = attach(conn, &target_id).await?;
    conn.send("Page.enable", json!({}), Some(&session)).await?;
    match navigate_session(conn, origins, &session, &target_id, url, wait).await {
        Ok(navigation) => finished_state(conn, origins, &target_id, &session, &navigation).await,
        Err(error) => {
            // 下载：新开的空白页没用了，关掉（不是最后一个标签页时）
            if error.code() == "DOWNLOAD_TRIGGERED" && page_targets(conn).await.map(|p| p.len()).unwrap_or(0) > 1 {
                let _ = conn.send("Target.closeTarget", json!({ "targetId": target_id }), None).await;
                return Err(McpToolError::coded(
                    "DOWNLOAD_TRIGGERED",
                    "The URL started a file download; the new tab was closed again",
                ));
            }
            Err(error)
        }
    }
}

/// Looks the node up in the same reduced view the snapshot exposes.
/// Returns the node, its backend id and whether it holds a secret (password, one-time code, card).
async fn find_node(
    conn: &mut CdpConnection,
    session: &str,
    node_id: &str,
) -> Result<(Value, u64, bool), McpToolError> {
    // fail closed: without the DOM view the secret fields cannot be recognised
    let secrets = secret_backend_ids(conn, session).await?;
    let mut last = None;
    // 先按快照的默认深度找，找不到再取更深的树（快照可以用 depth 参数取更深的节点）
    for depth in [8, 64] {
        let ax = conn
            .send("Accessibility.getFullAXTree", json!({ "depth": depth }), Some(session))
            .await?;
        let nodes = ax.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
        match pick_node(conn, nodes, &secrets, node_id) {
            Ok(found) => return Ok(found),
            Err(error) => last = Some(error),
        }
    }
    Err(last.unwrap_or_else(|| upstream(code::COMMAND_FAILED)))
}

fn pick_node(
    conn: &CdpConnection,
    nodes: Vec<Value>,
    secrets: &HashSet<u64>,
    node_id: &str,
) -> Result<(Value, u64, bool), McpToolError> {
    let secrets = secrets.clone();
    // the highest tier may act on secret fields and fields with content
    let blocked: HashSet<String> =
        if conn.full_access() { HashSet::new() } else { blocked_ids(&nodes, &secrets) };
    let node = nodes
        .into_iter()
        .find(|n| node_ident(n).as_deref() == Some(node_id))
        .filter(|n| {
            !blocked.contains(node_id) && n.get("ignored").and_then(Value::as_bool) != Some(true)
        })
        .ok_or_else(|| {
            McpToolError::coded("ELEMENT_NOT_FOUND", "Element not found; take a new snapshot and use a current id")
        })?;
    let backend = node
        .get("backendDOMNodeId")
        .and_then(Value::as_u64)
        .ok_or_else(|| McpToolError::coded("ELEMENT_NOT_TARGETABLE", "Element cannot be targeted"))?;
    let secret = is_secret_node(&node, &secrets);
    Ok((node, backend, secret))
}

/// Fork 新增：快照里的元素可能在 iframe 里（id 形如 `<frameId>:<节点 id>`）。
/// DOM 操作在元素所在的会话里做；鼠标、键盘事件始终发给页面主会话，
/// 跨进程 iframe 的坐标要加上 iframe 元素在页面里的位置。
struct Target {
    /// 元素所在的会话（主页面或跨进程 iframe）
    exec: String,
    node: Value,
    backend: u64,
    secret: bool,
    /// 跨进程 iframe 在主页面里的 <iframe> 元素
    owner: Option<u64>,
}

async fn resolve(
    conn: &mut CdpConnection,
    origins: &[String],
    session: &str,
    node_id: &str,
) -> Result<Target, McpToolError> {
    let (frame_id, inner) = split_frame_node(node_id);
    let Some(frame_id) = frame_id else {
        let (node, backend, secret) = find_node(conn, session, node_id).await?;
        return Ok(Target { exec: session.to_string(), node, backend, secret, owner: None });
    };
    let tree = conn.send("Page.getFrameTree", json!({}), Some(session)).await?;
    let frame = child_frames(conn, origins, session, &tree)
        .await
        .into_iter()
        .find(|f| f.frame_id == frame_id)
        .ok_or_else(|| McpToolError::coded("FRAME_NOT_FOUND", "Frame not found; take a new snapshot and use a current id"))?;
    let page_secrets = secret_backend_ids(conn, session).await?;
    let owner = if frame.oopif {
        let owner = conn.send("DOM.getFrameOwner", json!({ "frameId": frame.frame_id }), Some(session)).await?;
        Some(owner.get("backendNodeId").and_then(Value::as_u64).ok_or_else(|| upstream(code::COMMAND_FAILED))?)
    } else {
        None
    };
    let (exec, nodes, secrets) = frame_ax(conn, session, &frame, &page_secrets).await?;
    let (node, backend, secret) = pick_node(conn, nodes, &secrets, inner)?;
    Ok(Target { exec, node, backend, secret, owner })
}

/// 元素中心在页面视口里的坐标（先滚到可见）。
async fn target_center(conn: &mut CdpConnection, session: &str, target: &Target) -> Result<(f64, f64), McpToolError> {
    conn.send("DOM.enable", json!({}), Some(session)).await?;
    if let Some(owner) = target.owner {
        let _ = conn.send("DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": owner }), Some(session)).await;
        conn.send("DOM.enable", json!({}), Some(&target.exec)).await?;
    }
    let _ = conn
        .send("DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": target.backend }), Some(&target.exec))
        .await;
    let model = conn
        .send("DOM.getBoxModel", json!({ "backendNodeId": target.backend }), Some(&target.exec))
        .await
        .map_err(|_| McpToolError::coded("ELEMENT_NOT_VISIBLE", "Element has no visible box (hidden or not rendered)"))?;
    let (mut x, mut y) = quad_center(&model)
        .ok_or_else(|| McpToolError::coded("ELEMENT_NOT_VISIBLE", "Element is not visible"))?;
    if let Some(owner) = target.owner {
        let frame_box = conn.send("DOM.getBoxModel", json!({ "backendNodeId": owner }), Some(session)).await?;
        let (ox, oy) = quad_origin(&frame_box).ok_or_else(|| invalid("Frame is not visible"))?;
        x += ox;
        y += oy;
    }
    Ok((x, y))
}

fn quad_origin(model: &Value) -> Option<(f64, f64)> {
    let quad = model.get("model")?.get("content")?.as_array()?;
    Some((quad.first()?.as_f64()?, quad.get(1)?.as_f64()?))
}

async fn mouse_click(conn: &mut CdpConnection, session: &str, x: f64, y: f64) -> Result<(), McpToolError> {
    for (kind, extra) in [("mouseMoved", false), ("mousePressed", true), ("mouseReleased", true)] {
        let mut params = json!({ "type": kind, "x": x, "y": y, "button": "none" });
        if extra {
            params["button"] = json!("left");
            params["clickCount"] = json!(1);
        }
        conn.send("Input.dispatchMouseEvent", params, Some(session)).await?;
        if kind == "mouseMoved" {
            // 和真人一样，移到位置后稍停再按下
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
    }
    Ok(())
}

/// Fork 新增：按页面视口坐标（CSS 像素，和 mz_browser_screenshot 换算后的坐标一致）点击。
pub async fn click_at(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    x: f64,
    y: f64,
) -> Result<Value, McpToolError> {
    if !valid_point(x, y) {
        return Err(invalid("x and y must be viewport coordinates in CSS pixels"));
    }
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    bring_to_front(conn, &session).await;
    mouse_click(conn, &session, x, y).await?;
    current_state(conn, origins, &page.target_id, Some(&session)).await
}

fn valid_point(x: f64, y: f64) -> bool {
    x.is_finite() && y.is_finite() && (0.0..=20000.0).contains(&x) && (0.0..=20000.0).contains(&y)
}

/// 拖拽轨迹：缓入缓出、带一点弧度和抖动，终点精确落在目标上。
fn drag_path(from: (f64, f64), to: (f64, f64), steps: usize) -> Vec<(f64, f64)> {
    use rand::Rng;
    let mut rng = rand::rng();
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt().max(1.0);
    // 垂直方向的弧度，最多偏离距离的 8%
    let bow = rng.random_range(-0.08..0.08) * len;
    let (nx, ny) = (-dy / len, dx / len);
    (1..=steps)
        .map(|i| {
            let t = i as f64 / steps as f64;
            let e = t * t * (3.0 - 2.0 * t);
            let arc = (std::f64::consts::PI * t).sin() * bow;
            if i == steps {
                return to;
            }
            let jitter = if t > 0.1 && t < 0.9 { 1.0 } else { 0.3 };
            (
                from.0 + dx * e + nx * arc + rng.random_range(-jitter..jitter),
                from.1 + dy * e + ny * arc + rng.random_range(-jitter..jitter),
            )
        })
        .collect()
}

pub const MIN_DRAG_MS: u64 = 100;
pub const MAX_DRAG_MS: u64 = 5000;

/// Fork 新增：按住左键从一点拖到另一点（视口 CSS 像素），用于滑块、拖拽类挑战。
/// Fork 修改：页面开始 HTML5 原生拖拽（draggable）时，用 Input.setInterceptDrags 拦下拖拽数据，
/// 在终点依次派发 dragEnter / dragOver / drop，`drop` 事件才会触发。
pub async fn drag(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    from: (f64, f64),
    to: (f64, f64),
    duration_ms: u64,
) -> Result<Value, McpToolError> {
    if !valid_point(from.0, from.1) || !valid_point(to.0, to.1) {
        return Err(invalid("Coordinates must be viewport CSS pixels"));
    }
    if !(MIN_DRAG_MS..=MAX_DRAG_MS).contains(&duration_ms) {
        return Err(invalid("duration_ms must be between 100 and 5000"));
    }
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    bring_to_front(conn, &session).await;
    conn.clear_events(&session);
    let intercept = conn.send("Input.setInterceptDrags", json!({ "enabled": true }), Some(&session)).await.is_ok();
    let mouse = |kind: &str, (x, y): (f64, f64), button: &str, buttons: u32| {
        let clicks = u32::from(kind != "mouseMoved");
        json!({ "type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": clicks })
    };
    let result = async {
        conn.send("Input.dispatchMouseEvent", mouse("mouseMoved", from, "none", 0), Some(&session)).await?;
        tokio::time::sleep(Duration::from_millis(80)).await;
        conn.send("Input.dispatchMouseEvent", mouse("mousePressed", from, "left", 1), Some(&session)).await?;
        tokio::time::sleep(Duration::from_millis(100)).await;
        let steps = ((duration_ms / 16) as usize).clamp(8, 120);
        let pause = Duration::from_millis(duration_ms / steps as u64);
        let mut drag_data: Option<Value> = None;
        for point in drag_path(from, to, steps) {
            if let Some(data) = &drag_data {
                // 原生拖拽开始后，后续移动用拖拽事件
                let _ = conn
                    .send("Input.dispatchDragEvent", json!({ "type": "dragOver", "x": point.0, "y": point.1, "data": data }), Some(&session))
                    .await;
            } else {
                conn.send("Input.dispatchMouseEvent", mouse("mouseMoved", point, "left", 1), Some(&session)).await?;
                if let Some(event) = conn.find_event(&session, "Input.dragIntercepted") {
                    let data = event["params"]["data"].clone();
                    conn.send("Input.dispatchDragEvent", json!({ "type": "dragEnter", "x": point.0, "y": point.1, "data": data }), Some(&session))
                        .await?;
                    drag_data = Some(data);
                }
            }
            tokio::time::sleep(pause).await;
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
        if drag_data.is_none() {
            // 最后一次移动后才开始的拖拽
            if let Some(event) = conn.find_event(&session, "Input.dragIntercepted") {
                let data = event["params"]["data"].clone();
                conn.send("Input.dispatchDragEvent", json!({ "type": "dragEnter", "x": to.0, "y": to.1, "data": data }), Some(&session))
                    .await?;
                drag_data = Some(data);
            }
        }
        let html5 = drag_data.is_some();
        if let Some(data) = drag_data {
            conn.send("Input.dispatchDragEvent", json!({ "type": "dragOver", "x": to.0, "y": to.1, "data": data }), Some(&session))
                .await?;
            conn.send("Input.dispatchDragEvent", json!({ "type": "drop", "x": to.0, "y": to.1, "data": data }), Some(&session))
                .await?;
        }
        conn.send("Input.dispatchMouseEvent", mouse("mouseReleased", to, "left", 0), Some(&session)).await?;
        Ok::<bool, McpToolError>(html5)
    }
    .await;
    if intercept {
        let _ = conn.send("Input.setInterceptDrags", json!({ "enabled": false }), Some(&session)).await;
    }
    let html5 = result?;
    let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    state["html5Drag"] = json!(html5);
    Ok(state)
}

/// Fork 新增：当前可见区域截图（PNG，base64），附带视口尺寸，用于按坐标点击。
pub async fn screenshot(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
) -> Result<Value, McpToolError> {
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    bring_to_front(conn, &session).await;
    let metrics = conn.send("Page.getLayoutMetrics", json!({}), Some(&session)).await?;
    let viewport = metrics.get("cssVisualViewport").cloned().unwrap_or(Value::Null);
    let width = viewport.get("clientWidth").and_then(Value::as_f64).unwrap_or(0.0);
    let height = viewport.get("clientHeight").and_then(Value::as_f64).unwrap_or(0.0);
    let shot = conn
        .send_with_timeout("Page.captureScreenshot", json!({ "format": "png", "fromSurface": true }), Some(&session), Duration::from_secs(10))
        .await?;
    let data = shot.get("data").and_then(Value::as_str).ok_or_else(|| upstream(code::COMMAND_FAILED))?.to_string();
    let (image_width, image_height) = png_size(&data).unwrap_or((0, 0));
    let scale = if image_width > 0 && width > 0.0 { width / f64::from(image_width) } else { 1.0 };
    let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    state["image"] = json!(data);
    state["imageWidth"] = json!(image_width);
    state["imageHeight"] = json!(image_height);
    state["viewportWidth"] = json!(width);
    state["viewportHeight"] = json!(height);
    // 图片像素坐标乘以 scale 就是 mz_browser_click_at 的坐标
    state["scale"] = json!(scale);
    Ok(state)
}

fn png_size(data: &str) -> Option<(u32, u32)> {
    use base64::Engine;
    // IHDR 在前 24 字节里，只解码开头一小段
    let head = base64::engine::general_purpose::STANDARD.decode(data.get(..32)?).ok()?;
    if head.len() < 24 || head[1..4] != *b"PNG" {
        return None;
    }
    let w = u32::from_be_bytes(head[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(head[20..24].try_into().ok()?);
    Some((w, h))
}

fn quad_center(model: &Value) -> Option<(f64, f64)> {
    let quad = model.get("model")?.get("content")?.as_array()?;
    if quad.len() != 8 {
        return None;
    }
    let n: Vec<f64> = quad.iter().filter_map(Value::as_f64).collect();
    if n.len() != 8 {
        return None;
    }
    Some(((n[0] + n[2] + n[4] + n[6]) / 4.0, (n[1] + n[3] + n[5] + n[7]) / 4.0))
}

/// 在元素上调用一段固定的函数（不是调用方给的脚本），返回它的返回值。
async fn call_on(
    conn: &mut CdpConnection,
    session: &str,
    backend: u64,
    function: &str,
    args: Vec<Value>,
) -> Result<Option<Value>, McpToolError> {
    let object = conn.send("DOM.resolveNode", json!({ "backendNodeId": backend }), Some(session)).await?;
    let Some(object_id) = object.get("object").and_then(|o| o.get("objectId")).and_then(Value::as_str).map(str::to_string)
    else {
        return Ok(None);
    };
    let arguments: Vec<Value> = args.into_iter().map(|value| json!({ "value": value })).collect();
    let result = conn
        .send(
            "Runtime.callFunctionOn",
            json!({ "objectId": object_id, "functionDeclaration": function, "arguments": arguments, "returnByValue": true }),
            Some(session),
        )
        .await;
    let _ = conn.send("Runtime.releaseObject", json!({ "objectId": object_id }), Some(session)).await;
    Ok(result?.get("result").and_then(|r| r.get("value")).cloned())
}

/// 原生 <select> 选项：在下拉框上按序号 / 值 / 文字选中，触发 input 和 change。
const SELECT_FUNCTION: &str = r#"function (by, wanted) {
  const select = this.tagName === 'SELECT' ? this : (this.closest ? this.closest('select') : null);
  if (!select) return { error: 'NOT_A_SELECT' };
  if (select.disabled) return { error: 'FIELD_DISABLED' };
  const options = Array.from(select.options);
  const label = (o) => (o.label || o.text || '').trim();
  let index = -1;
  if (by === 'self') index = options.indexOf(this);
  else if (by === 'index') index = Number(wanted);
  else if (by === 'value') index = options.findIndex((o) => o.value === wanted);
  else index = options.findIndex((o) => label(o) === String(wanted).trim());
  if (by === 'label' && index < 0) {
    const w = String(wanted).trim().toLowerCase();
    index = options.findIndex((o) => label(o).toLowerCase() === w);
  }
  if (!Number.isInteger(index) || index < 0 || index >= options.length) {
    return { error: 'OPTION_NOT_FOUND', options: options.slice(0, 50).map((o) => ({ value: o.value, label: label(o) })) };
  }
  if (options[index].disabled) return { error: 'OPTION_DISABLED' };
  if (document.activeElement === select) select.blur();
  select.selectedIndex = index;
  select.dispatchEvent(new Event('input', { bubbles: true }));
  select.dispatchEvent(new Event('change', { bubbles: true }));
  return { value: select.value, label: label(options[index]), index: index };
}"#;

/// 选项选中方式
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OptionBy {
    Value,
    Label,
    Index,
}

impl OptionBy {
    pub fn parse(value: Option<&str>) -> Result<Self, McpToolError> {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") | Some("label") | Some("text") => Ok(Self::Label),
            Some("value") => Ok(Self::Value),
            Some("index") => Ok(Self::Index),
            _ => Err(invalid("by must be label, value or index")),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Value => "value",
            Self::Label => "label",
            Self::Index => "index",
        }
    }
}

fn select_outcome(result: Option<Value>) -> Result<Value, McpToolError> {
    let result = result.ok_or_else(|| upstream(code::COMMAND_FAILED))?;
    if let Some(error) = result.get("error").and_then(Value::as_str) {
        let message = match error {
            "NOT_A_SELECT" => "Element is not a native <select> or one of its options",
            "FIELD_DISABLED" => "The select box is disabled",
            "OPTION_DISABLED" => "The option is disabled",
            _ => "No such option",
        };
        let mut failure = McpToolError::coded(error, message);
        if let Some(options) = result.get("options") {
            failure = failure.with_details(json!({ "options": options }));
        }
        return Err(failure);
    }
    Ok(result)
}

/// Fork 新增：选中原生 <select> 的选项（mz_browser_select_option）。
pub async fn select_option(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    node_id: &str,
    by: OptionBy,
    value: &str,
) -> Result<Value, McpToolError> {
    if value.chars().count() > 500 {
        return Err(invalid("value is too long"));
    }
    let wanted = match by {
        OptionBy::Index => json!(value.trim().parse::<i64>().map_err(|_| invalid("index must be a number"))?),
        _ => json!(value),
    };
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    let target = resolve(conn, origins, &session, node_id).await?;
    let result = call_on(conn, &target.exec, target.backend, SELECT_FUNCTION, vec![json!(by.as_str()), wanted]).await?;
    let selected = select_outcome(result)?;
    let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    state["selected"] = selected;
    Ok(state)
}

fn node_role(node: &Value) -> &str {
    node.get("role").and_then(|r| r.get("value")).and_then(Value::as_str).unwrap_or("")
}

pub async fn click(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    node_id: &str,
) -> Result<Value, McpToolError> {
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    let target = resolve(conn, origins, &session, node_id).await?;
    // Fork 修改：原生下拉框的选项画在单独的弹出层里，没有可点的位置，改成直接选中
    if matches!(node_role(&target.node), "option" | "MenuListOption") {
        let result = call_on(conn, &target.exec, target.backend, SELECT_FUNCTION, vec![json!("self"), json!("")]).await?;
        let not_native = result
            .as_ref()
            .and_then(|r| r.get("error"))
            .and_then(Value::as_str)
            == Some("NOT_A_SELECT");
        if !not_native {
            let selected = select_outcome(result)?;
            let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
            state["selected"] = selected;
            return Ok(state);
        }
    }
    bring_to_front(conn, &session).await;
    let (x, y) = target_center(conn, &session, &target).await?;
    mouse_click(conn, &session, x, y).await?;
    current_state(conn, origins, &page.target_id, Some(&session)).await
}

async fn key_press(
    conn: &mut CdpConnection,
    session: &str,
    key: &str,
    code: &str,
    vk: u32,
) -> Result<(), McpToolError> {
    for kind in ["keyDown", "keyUp"] {
        let mut params = json!({
            "type": kind, "key": key, "code": code,
            "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk,
        });
        if key == "Enter" && kind == "keyDown" {
            params["text"] = json!("\r");
        }
        conn.send("Input.dispatchKeyEvent", params, Some(session)).await?;
    }
    Ok(())
}

pub async fn press_key(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    key: &str,
) -> Result<Value, McpToolError> {
    let (_, code, vk) = ALLOWED_KEYS
        .iter()
        .find(|(name, _, _)| *name == key)
        .copied()
        .ok_or_else(|| invalid("Key is not allowed"))?;
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    bring_to_front(conn, &session).await;
    key_press(conn, &session, key, code, vk).await?;
    current_state(conn, origins, &page.target_id, Some(&session)).await
}

/// 输入框的状态：是否禁用 / 只读、是否 contenteditable、长度限制和当前字数（不含内容本身）。
const FIELD_STATE_FUNCTION: &str = r#"function () {
  const ce = !!this.isContentEditable;
  const text = ce ? (this.innerText || '') : (typeof this.value === 'string' ? this.value : '');
  return {
    disabled: !!this.disabled || this.getAttribute('aria-disabled') === 'true' || (this.closest && !!this.closest('fieldset[disabled]')),
    readOnly: !ce && (!!this.readOnly || this.getAttribute('aria-readonly') === 'true'),
    contentEditable: ce,
    maxLength: typeof this.maxLength === 'number' && this.maxLength >= 0 ? this.maxLength : -1,
    length: Array.from(text).length
  };
}"#;

/// 光标移到内容末尾（不清空时追加输入）。
const CARET_END_FUNCTION: &str = r#"function () {
  try {
    if (this.isContentEditable) {
      const range = document.createRange();
      range.selectNodeContents(this);
      range.collapse(false);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    } else if (typeof this.setSelectionRange === 'function' && typeof this.value === 'string') {
      this.setSelectionRange(this.value.length, this.value.length);
    }
  } catch (e) {}
  return true;
}"#;

#[derive(Debug, Clone, Default)]
struct FieldState {
    disabled: bool,
    read_only: bool,
    content_editable: bool,
    max_length: i64,
    length: i64,
}

fn parse_field_state(value: Option<Value>) -> Option<FieldState> {
    let value = value?;
    Some(FieldState {
        disabled: value.get("disabled")?.as_bool().unwrap_or(false),
        read_only: value.get("readOnly").and_then(Value::as_bool).unwrap_or(false),
        content_editable: value.get("contentEditable").and_then(Value::as_bool).unwrap_or(false),
        max_length: value.get("maxLength").and_then(Value::as_i64).unwrap_or(-1),
        length: value.get("length").and_then(Value::as_i64).unwrap_or(0),
    })
}

async fn field_state(conn: &mut CdpConnection, session: &str, backend: u64) -> Option<FieldState> {
    parse_field_state(call_on(conn, session, backend, FIELD_STATE_FUNCTION, vec![]).await.ok().flatten())
}

pub async fn type_text(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    node_id: &str,
    text: &str,
    clear: bool,
    submit: bool,
) -> Result<Value, McpToolError> {
    if text.is_empty() || text.chars().count() > MAX_TYPED_CHARS {
        return Err(invalid("Text must be 1 to 2000 characters"));
    }
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    let Target { exec, node, backend, .. } = resolve(conn, origins, &session, node_id).await?;
    if !node_is_editable(&node) {
        return Err(McpToolError::coded("NOT_EDITABLE", "Element is not an editable field"));
    }
    conn.send("DOM.enable", json!({}), Some(&exec)).await?;
    let before = field_state(conn, &exec, backend).await;
    if let Some(state) = &before {
        if state.disabled {
            return Err(McpToolError::coded("FIELD_DISABLED", "The field is disabled"));
        }
        if state.read_only {
            return Err(McpToolError::coded("FIELD_READONLY", "The field is read-only"));
        }
    }
    bring_to_front(conn, &session).await;
    conn.send("DOM.focus", json!({ "backendNodeId": backend }), Some(&exec))
        .await
        .map_err(|_| McpToolError::coded("FIELD_NOT_FOCUSABLE", "The field cannot be focused"))?;
    if clear {
        conn.send(
            "Input.dispatchKeyEvent",
            json!({
                "type": "keyDown", "key": "a", "code": "KeyA", "modifiers": 2,
                "windowsVirtualKeyCode": 65, "commands": ["selectAll"]
            }),
            Some(&session),
        )
        .await?;
    } else {
        // Fork 修改：不清空时接着已有内容往后写（之前 contenteditable 会插到开头）
        let _ = call_on(conn, &exec, backend, CARET_END_FUNCTION, vec![]).await;
    }
    conn.send("Input.insertText", json!({ "text": text }), Some(&session)).await?;
    let requested = text.chars().count() as i64;
    let after = field_state(conn, &exec, backend).await;
    if submit {
        key_press(conn, &session, "Enter", "Enter", 13).await?;
    }
    let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    // 实际写进去的字数（长度限制会截断）；读不到字段状态时按请求的字数算
    let inserted = match (&before, &after) {
        (Some(b), Some(a)) => (a.length - if clear { 0 } else { b.length }).clamp(0, requested),
        _ => requested,
    };
    state["typedChars"] = json!(inserted);
    state["requestedChars"] = json!(requested);
    if inserted < requested {
        state["truncated"] = json!(true);
        if let Some(max) = after.as_ref().map(|a| a.max_length).filter(|m| *m >= 0) {
            state["maxLength"] = json!(max);
        }
    }
    if after.as_ref().is_some_and(|a| a.content_editable) {
        state["contentEditable"] = json!(true);
    }
    Ok(state)
}

/// Reads the real current value of an input or password field. Only for the highest tier.
/// Fork 修改：contenteditable 元素读它的文字。
pub async fn read_field(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    node_id: &str,
) -> Result<Value, McpToolError> {
    if !conn.full_access() {
        return Err(invalid("Full page access is disabled"));
    }
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    let Target { exec, node, backend, secret, .. } = resolve(conn, origins, &session, node_id).await?;
    if !node_is_editable(&node) {
        return Err(McpToolError::coded("NOT_EDITABLE", "Element is not an editable field"));
    }
    // a fixed property read, never caller-supplied script
    let value = call_on(
        conn,
        &exec,
        backend,
        "function() { if (this.isContentEditable) return this.innerText || ''; return typeof this.value === 'string' ? this.value : ''; }",
        vec![],
    )
    .await?
    .ok_or_else(|| upstream(code::COMMAND_FAILED))?;
    let value = value.as_str().unwrap_or("").to_string();
    let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    state["value"] = json!(truncate(&value, 4000));
    state["isPassword"] = json!(secret);
    Ok(state)
}

/// Fork 新增：关闭标签页。只剩这一个标签页时先开一个空白页，免得窗口关掉、内核退出。
pub async fn close_tab(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
) -> Result<Value, McpToolError> {
    let pages = page_targets(conn).await?;
    let page = pages
        .iter()
        .find(|p| p.target_id == page_id)
        .ok_or_else(|| upstream(code::PAGE_NOT_FOUND))?;
    // 错误页的目标地址是原来的 http(s) 地址；chrome:// 之类的内部页面不碰
    if !page_url_in_scope(&page.url, origins) {
        return Err(upstream(code::PAGE_NOT_PLAIN));
    }
    let mut opened = None;
    if pages.len() <= 1 {
        let created = conn.send("Target.createTarget", json!({ "url": "about:blank" }), None).await?;
        opened = created.get("targetId").and_then(Value::as_str).map(str::to_string);
    }
    let closed = conn.send("Target.closeTarget", json!({ "targetId": page_id }), None).await?;
    if closed.get("success").and_then(Value::as_bool) == Some(false) {
        return Err(McpToolError::coded("CLOSE_FAILED", "The browser refused to close the tab"));
    }
    let mut out = json!({ "ok": true, "pageId": page_id, "closed": true });
    if let Some(blank) = opened {
        out["openedBlankPageId"] = json!(blank);
    }
    Ok(out)
}

/// 后退 / 前进 / 刷新
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryAction {
    Back,
    Forward,
    Reload,
}

impl HistoryAction {
    pub fn parse(value: &str) -> Result<Self, McpToolError> {
        match value.trim().to_ascii_lowercase().as_str() {
            "back" => Ok(Self::Back),
            "forward" => Ok(Self::Forward),
            "reload" | "refresh" => Ok(Self::Reload),
            _ => Err(invalid("action must be back, forward or reload")),
        }
    }
}

/// Fork 新增：后退、前进、刷新，并等加载。
pub async fn history(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    action: HistoryAction,
    wait: WaitUntil,
) -> Result<Value, McpToolError> {
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    conn.clear_events(&session);
    match action {
        HistoryAction::Reload => {
            conn.send_with_timeout("Page.reload", json!({}), Some(&session), NAVIGATE_TIMEOUT).await?;
        }
        HistoryAction::Back | HistoryAction::Forward => {
            let entries = conn.send("Page.getNavigationHistory", json!({}), Some(&session)).await?;
            let current = entries.get("currentIndex").and_then(Value::as_i64).unwrap_or(0);
            let list = entries.get("entries").and_then(Value::as_array).cloned().unwrap_or_default();
            let index = if action == HistoryAction::Back { current - 1 } else { current + 1 };
            let entry = usize::try_from(index)
                .ok()
                .and_then(|i| list.get(i))
                .ok_or_else(|| McpToolError::coded("NO_HISTORY_ENTRY", "There is no page to go to in that direction"))?;
            let url = entry.get("url").and_then(Value::as_str).unwrap_or("");
            if !page_url_in_scope(url, origins) {
                return Err(McpToolError::coded("PAGE_NOT_PLAIN", "That history entry is not a plain web page"));
            }
            let entry_id = entry.get("id").cloned().unwrap_or(Value::Null);
            conn.send("Page.navigateToHistoryEntry", json!({ "entryId": entry_id }), Some(&session)).await?;
        }
    }
    let loaded = wait_loaded(conn, &session, wait, LOAD_TIMEOUT).await?;
    let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    state["loaded"] = json!(loaded);
    Ok(state)
}

/// 滚动请求：滚到元素、滚到顶 / 底，或按像素滚动（鼠标滚轮，和真人一样）
#[derive(Debug, Clone, Default)]
pub struct ScrollRequest {
    pub node_id: Option<String>,
    pub to: Option<String>,
    pub delta_x: f64,
    pub delta_y: f64,
    /// 滚轮所在的点（视口 CSS 像素）；默认视口中心
    pub at: Option<(f64, f64)>,
}

async fn scroll_position(conn: &mut CdpConnection, session: &str) -> Result<Value, McpToolError> {
    let metrics = conn.send("Page.getLayoutMetrics", json!({}), Some(session)).await?;
    let viewport = &metrics["cssVisualViewport"];
    let content = &metrics["cssContentSize"];
    Ok(json!({
        "scrollX": viewport["pageX"].as_f64().unwrap_or(0.0).round(),
        "scrollY": viewport["pageY"].as_f64().unwrap_or(0.0).round(),
        "viewportWidth": viewport["clientWidth"].as_f64().unwrap_or(0.0),
        "viewportHeight": viewport["clientHeight"].as_f64().unwrap_or(0.0),
        "contentWidth": content["width"].as_f64().unwrap_or(0.0),
        "contentHeight": content["height"].as_f64().unwrap_or(0.0),
    }))
}

/// 一段距离拆成几次滚轮
fn wheel_steps(delta: f64) -> Vec<f64> {
    if delta.abs() < 0.5 {
        return vec![];
    }
    let count = (delta.abs() / 600.0).ceil().clamp(1.0, 60.0) as usize;
    vec![delta / count as f64; count]
}

/// Fork 新增：滚动页面（mz_browser_scroll）。
pub async fn scroll(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    request: &ScrollRequest,
) -> Result<Value, McpToolError> {
    for value in [request.delta_x, request.delta_y] {
        if !value.is_finite() || value.abs() > 100_000.0 {
            return Err(invalid("delta_x and delta_y must be between -100000 and 100000"));
        }
    }
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    if let Some(node_id) = &request.node_id {
        let target = resolve(conn, origins, &session, node_id).await?;
        conn.send("DOM.enable", json!({}), Some(&session)).await?;
        if let Some(owner) = target.owner {
            let _ = conn.send("DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": owner }), Some(&session)).await;
            conn.send("DOM.enable", json!({}), Some(&target.exec)).await?;
        }
        conn.send("DOM.scrollIntoViewIfNeeded", json!({ "backendNodeId": target.backend }), Some(&target.exec))
            .await
            .map_err(|_| McpToolError::coded("ELEMENT_NOT_VISIBLE", "Element cannot be scrolled into view"))?;
    } else {
        bring_to_front(conn, &session).await;
        let position = scroll_position(conn, &session).await?;
        let (mut dx, mut dy) = (request.delta_x, request.delta_y);
        match request.to.as_deref().map(str::to_ascii_lowercase).as_deref() {
            None | Some("") => {}
            Some("top") => {
                dx = 0.0;
                dy = -position["scrollY"].as_f64().unwrap_or(0.0);
            }
            Some("bottom") => {
                dx = 0.0;
                dy = position["contentHeight"].as_f64().unwrap_or(0.0)
                    - position["scrollY"].as_f64().unwrap_or(0.0)
                    - position["viewportHeight"].as_f64().unwrap_or(0.0);
            }
            Some(_) => return Err(invalid("to must be top or bottom")),
        }
        if dx == 0.0 && dy == 0.0 && request.to.is_none() {
            return Err(invalid("Give node_id, to (top|bottom) or a non-zero delta_x / delta_y"));
        }
        let (x, y) = request.at.unwrap_or((
            position["viewportWidth"].as_f64().unwrap_or(800.0) / 2.0,
            position["viewportHeight"].as_f64().unwrap_or(600.0) / 2.0,
        ));
        if !valid_point(x, y) {
            return Err(invalid("x and y must be viewport coordinates in CSS pixels"));
        }
        let steps_y = wheel_steps(dy);
        let steps_x = wheel_steps(dx);
        let count = steps_y.len().max(steps_x.len());
        for i in 0..count {
            let params = json!({
                "type": "mouseWheel", "x": x, "y": y,
                "deltaX": steps_x.get(i).copied().unwrap_or(0.0),
                "deltaY": steps_y.get(i).copied().unwrap_or(0.0),
            });
            conn.send("Input.dispatchMouseEvent", params, Some(&session)).await?;
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        // 平滑滚动要一点时间才到位
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    state["scroll"] = scroll_position(conn, &session).await?;
    Ok(state)
}

/// Fork 新增：调整浏览器窗口大小（真实窗口，不是模拟视口，关掉连接后仍然有效）。
pub async fn set_window_size(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    width: u32,
    height: u32,
) -> Result<Value, McpToolError> {
    if !(300..=8000).contains(&width) || !(200..=8000).contains(&height) {
        return Err(invalid("width must be 300-8000 and height 200-8000 pixels"));
    }
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    let window = conn.send("Browser.getWindowForTarget", json!({ "targetId": page.target_id }), None).await?;
    let window_id = window.get("windowId").cloned().ok_or_else(|| upstream(code::COMMAND_FAILED))?;
    let state = window["bounds"]["windowState"].as_str().unwrap_or("normal");
    if state != "normal" {
        conn.send("Browser.setWindowBounds", json!({ "windowId": window_id, "bounds": { "windowState": "normal" } }), None)
            .await?;
    }
    conn.send("Browser.setWindowBounds", json!({ "windowId": window_id, "bounds": { "width": width, "height": height } }), None)
        .await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut out = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    let position = scroll_position(conn, &session).await?;
    out["viewportWidth"] = position["viewportWidth"].clone();
    out["viewportHeight"] = position["viewportHeight"].clone();
    // 指纹设置会把窗口限制在伪装的屏幕尺寸内，实际大小可能比请求的小
    let bounds = conn.send("Browser.getWindowForTarget", json!({ "targetId": page.target_id }), None).await?;
    out["windowWidth"] = bounds["bounds"]["width"].clone();
    out["windowHeight"] = bounds["bounds"]["height"].clone();
    Ok(out)
}

pub const MAX_UPLOAD_FILES: usize = 10;

/// Fork 新增：给 <input type=file> 设置要上传的本机文件（只在完全页面访问时可用）。
pub async fn upload_file(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    node_id: &str,
    files: &[String],
) -> Result<Value, McpToolError> {
    if !conn.full_access() {
        return Err(invalid("Full page access is disabled"));
    }
    if files.is_empty() || files.len() > MAX_UPLOAD_FILES {
        return Err(invalid("files must contain 1 to 10 absolute file paths"));
    }
    for file in files {
        let path = std::path::Path::new(file);
        if !path.is_absolute() || !path.is_file() {
            return Err(McpToolError::coded("FILE_NOT_FOUND", format!("Not an existing file: {}", truncate(file, 300))));
        }
    }
    let (page, session) = attach_authorized(conn, origins, page_id).await?;
    let target = resolve(conn, origins, &session, node_id).await?;
    let described = conn.send("DOM.describeNode", json!({ "backendNodeId": target.backend }), Some(&target.exec)).await?;
    let node = &described["node"];
    let is_file_input = node["nodeName"].as_str().is_some_and(|n| n.eq_ignore_ascii_case("input"))
        && node["attributes"]
            .as_array()
            .map(|attrs| {
                attrs.chunks(2).any(|pair| {
                    pair.first().and_then(Value::as_str).is_some_and(|n| n.eq_ignore_ascii_case("type"))
                        && pair.get(1).and_then(Value::as_str).is_some_and(|v| v.trim().eq_ignore_ascii_case("file"))
                })
            })
            .unwrap_or(false);
    if !is_file_input {
        return Err(McpToolError::coded("NOT_FILE_INPUT", "Element is not an <input type=file>"));
    }
    conn.send("DOM.setFileInputFiles", json!({ "files": files, "backendNodeId": target.backend }), Some(&target.exec))
        .await?;
    let mut state = current_state(conn, origins, &page.target_id, Some(&session)).await?;
    state["files"] = json!(files.len());
    Ok(state)
}

/// Fork 新增：没有守护连接时，自己附加到页面去接受 / 拒绝对话框。
pub async fn answer_dialog(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    accept: bool,
    prompt_text: Option<String>,
) -> Result<Value, McpToolError> {
    let page = find_page(conn, origins, page_id).await?;
    let session = attach(conn, &page.target_id).await?;
    let mut params = json!({ "accept": accept });
    if let Some(text) = &prompt_text {
        params["promptText"] = json!(text);
    }
    let mut handled = conn.send("Page.handleJavaScriptDialog", params.clone(), Some(&session)).await.is_ok();
    if !handled {
        // 打开 Page 域后浏览器会把开着的对话框告诉这个会话，连接的策略按这次的回答处理
        let _ = conn.send_with_timeout("Page.enable", json!({}), Some(&session), Duration::from_secs(3)).await;
        handled = conn.dialogs().iter().any(|d| d["handled"] != "pending")
            || conn.send("Page.handleJavaScriptDialog", params, Some(&session)).await.is_ok();
    }
    if !handled {
        return Err(McpToolError::coded("NO_DIALOG", "No JavaScript dialog is open on this page"));
    }
    Ok(json!({ "ok": true, "pageId": page_id, "accepted": accept }))
}

/// Short, log-safe description (never includes typed text).
pub fn describe(action: &str, page_id: &str) -> String {
    format!("{action} page={}", truncate(page_id, 64))
}

#[cfg(test)]
mod drag_tests {
    #[test]
    fn drag_path_ends_exactly_on_target() {
        let path = super::drag_path((10.0, 10.0), (300.0, 40.0), 30);
        assert_eq!(path.len(), 30);
        assert_eq!(*path.last().unwrap(), (300.0, 40.0));
    }

    #[test]
    fn wheel_steps_split_long_distances() {
        assert!(super::wheel_steps(0.0).is_empty());
        assert_eq!(super::wheel_steps(300.0), vec![300.0]);
        let steps = super::wheel_steps(-1500.0);
        assert_eq!(steps.len(), 3);
        assert!((steps.iter().sum::<f64>() + 1500.0).abs() < 1e-6);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{accept_async, tungstenite::Message};

    fn origins() -> Vec<String> {
        vec!["https://example.com".into()]
    }

    /// Scripted fake kernel that records every request it receives.
    async fn fake_kernel(
        replies: Vec<(&'static str, Value)>,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = log.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                seen.lock().unwrap().push(request.clone());
                let method = request["method"].as_str().unwrap().to_string();
                let result = replies
                    .iter()
                    .find(|(m, _)| *m == method)
                    .map(|(_, r)| r.clone())
                    .unwrap_or_else(|| json!({}));
                let _ = ws
                    .send(Message::text(json!({"id": request["id"], "result": result}).to_string()))
                    .await;
            }
        });
        (format!("ws://127.0.0.1:{port}/devtools/browser/test"), log)
    }

    fn page_replies() -> Vec<(&'static str, Value)> {
        vec![
            (
                "Target.getTargets",
                json!({"targetInfos":[
                    {"targetId":"A","type":"page","title":"t","url":"https://example.com/"},
                    {"targetId":"B","type":"page","title":"x","url":"https://evil.example/"}]}),
            ),
            ("Target.attachToTarget", json!({"sessionId":"S"})),
            ("Page.getFrameTree", json!({"frameTree":{"frame":{"url":"https://example.com/"}}})),
            ("Target.getTargetInfo", json!({"targetInfo":{"url":"https://example.com/next?q=1"}})),
            (
                "Accessibility.getFullAXTree",
                json!({"nodes":[
                    {"nodeId":"1","role":{"value":"button"},"name":{"value":"Go"},"backendDOMNodeId":11},
                    {"nodeId":"2","role":{"value":"textbox"},"name":{"value":"q"},"backendDOMNodeId":12},
                    {"nodeId":"3","role":{"value":"textbox"},"name":{"value":"pw"},"backendDOMNodeId":13},
                    {"nodeId":"4","role":{"value":"StaticText"},"name":{"value":"typed"},"backendDOMNodeId":14}
                ]}),
            ),
            ("DOM.getBoxModel", json!({"model":{"content":[10.0,10.0,30.0,10.0,30.0,30.0,10.0,30.0]}})),
            (
                "DOM.getDocument",
                json!({"root":{"nodeName":"#document","backendNodeId":1,"children":[
                    {"nodeName":"HTML","backendNodeId":2,"children":[
                        {"nodeName":"INPUT","backendNodeId":12,"attributes":["type","text"]},
                        {"nodeName":"INPUT","backendNodeId":13,"attributes":["type","PASSWORD","id","pw"]},
                        {"nodeName":"IFRAME","backendNodeId":15,"children":[],"contentDocument":
                            {"nodeName":"#document","backendNodeId":16,"children":[
                                {"nodeName":"INPUT","backendNodeId":17,"attributes":["autocomplete","one-time-code"]}]}}
                    ]}]}}),
            ),
        ]
    }

    fn methods(log: &std::sync::Arc<std::sync::Mutex<Vec<Value>>>) -> Vec<String> {
        log.lock().unwrap().iter().map(|r| r["method"].as_str().unwrap().to_string()).collect()
    }

    #[test]
    fn quad_center_is_the_middle_of_the_box() {
        let model = json!({"model":{"content":[0.0,0.0,10.0,0.0,10.0,20.0,0.0,20.0]}});
        assert_eq!(quad_center(&model), Some((5.0, 10.0)));
        assert_eq!(quad_center(&json!({"model":{"content":[1.0]}})), None);
    }

    #[tokio::test]
    async fn click_sends_a_real_mouse_click_at_the_element_center() {
        let (url, log) = fake_kernel(page_replies()).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        let out = click(&mut conn, &origins(), "A", "1").await.unwrap();
        assert_eq!(out["url"], "https://example.com/next?q=1");
        let sent = log.lock().unwrap().clone();
        let press = sent.iter().find(|r| r["params"]["type"] == "mousePressed").unwrap();
        assert_eq!(press["params"]["x"], 20.0);
        assert_eq!(press["params"]["y"], 20.0);
        assert!(methods(&log).contains(&"Input.dispatchMouseEvent".to_string()));
    }

    #[tokio::test]
    async fn actions_refuse_unauthorized_pages_and_never_touch_them() {
        let (url, log) = fake_kernel(page_replies()).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        let denied = click(&mut conn, &origins(), "B", "1").await;
        assert!(matches!(denied, Err(McpToolError::Upstream(m)) if m == code::PAGE_NOT_AUTHORIZED));
        assert!(!methods(&log).iter().any(|m| m.starts_with("Input.") || m == "Target.attachToTarget"));
    }

    #[tokio::test]
    async fn typing_is_refused_for_password_fields_and_non_fields() {
        let (url, log) = fake_kernel(page_replies()).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        for node in ["3", "1", "4", "99"] {
            let result = type_text(&mut conn, &origins(), "A", node, "hello", false, false).await;
            let code = result.expect_err(node).code();
            assert!(["ELEMENT_NOT_FOUND", "NOT_EDITABLE"].contains(&code.as_str()), "node {node}: {code}");
        }
        assert!(!methods(&log).contains(&"Input.insertText".to_string()));
    }

    #[tokio::test]
    async fn full_access_can_fill_and_read_password_fields_but_only_when_enabled() {
        let mut replies = page_replies();
        replies.push((
            "DOM.resolveNode",
            json!({"object":{"objectId":"obj-1"}}),
        ));
        replies.push((
            "Runtime.callFunctionOn",
            json!({"result":{"type":"string","value":"hunter2"}}),
        ));
        // off: a password node is refused for typing and for reading
        let (url, log) = fake_kernel(replies.clone()).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        assert!(type_text(&mut conn, &origins(), "A", "3", "pw", false, false).await.is_err());
        assert!(read_field(&mut conn, &origins(), "A", "3").await.is_err());
        assert!(!methods(&log).contains(&"Runtime.callFunctionOn".to_string()));
        // on: both work and the value comes back
        let (url, log) = fake_kernel(replies).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap().with_full_access(true);
        let typed = type_text(&mut conn, &origins(), "A", "3", "pw", true, false).await.unwrap();
        assert_eq!(typed["typedChars"], 2);
        let read = read_field(&mut conn, &origins(), "A", "3").await.unwrap();
        assert_eq!(read["value"], "hunter2");
        assert_eq!(read["isPassword"], true);
        assert!(methods(&log).contains(&"Runtime.releaseObject".to_string()));
        // buttons are not fields
        assert!(read_field(&mut conn, &origins(), "A", "1").await.is_err());
    }

    #[tokio::test]
    async fn typing_into_a_text_field_focuses_then_inserts_and_can_submit() {
        let (url, log) = fake_kernel(page_replies()).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        let out = type_text(&mut conn, &origins(), "A", "2", "hello", true, true).await.unwrap();
        assert_eq!(out["typedChars"], 5);
        let m = methods(&log);
        let focus = m.iter().position(|x| x == "DOM.focus").unwrap();
        let insert = m.iter().position(|x| x == "Input.insertText").unwrap();
        assert!(focus < insert);
        assert!(log.lock().unwrap().iter().any(|r| r["params"]["key"] == "Enter"));
    }

    #[tokio::test]
    async fn navigation_stays_on_allowed_sites() {
        let (url, _log) = fake_kernel(page_replies()).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        for bad in ["https://evil.example/", "javascript:alert(1)", "file:///c:/x", "http://example.com/"] {
            let result = navigate(&mut conn, &origins(), "A", bad, WaitUntil::Load).await;
            assert!(matches!(result, Err(McpToolError::InvalidParams(_))), "{bad}");
        }
        let moved = navigate(&mut conn, &origins(), "A", "https://example.com/next", WaitUntil::Load).await.unwrap();
        assert_eq!(moved["url"], "https://example.com/next?q=1");
        assert!(moved.get("note").is_none());
        assert!(open_tab(&mut conn, &origins(), "https://evil.example/", WaitUntil::Load).await.is_err());
    }

    /// Fork 新增（NEW-04）：假内核，Page.navigate 的回复晚 `delay` 才发（模拟响应头很慢的服务器）
    async fn slow_kernel(replies: Vec<(&'static str, Value)>, navigate_reply: Value, delay: Duration) -> CdpConnection {
        let script = NavScript { reply: navigate_reply, delay, events: Vec::new(), auth: false };
        scripted_kernel(replies, script).await.0
    }

    /// Page.navigate 的剧本：`auth` 时先发 Fetch.authRequired，客户端回复 continueWithAuth 后才开始计时；
    /// 到点先发 `events`（如 Page.frameNavigated）再发回复
    struct NavScript {
        reply: Value,
        delay: Duration,
        events: Vec<Value>,
        auth: bool,
    }

    type RequestLog = std::sync::Arc<std::sync::Mutex<Vec<Value>>>;

    async fn scripted_kernel(replies: Vec<(&'static str, Value)>, script: NavScript) -> (CdpConnection, RequestLog) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: RequestLog = Default::default();
        let seen = log.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            // (Page.navigate 的 id, 到点时间；None = 等认证答复)
            let mut late: Vec<(Value, Option<tokio::time::Instant>)> = Vec::new();
            loop {
                let next_due = late.iter().filter_map(|(_, at)| *at).min();
                tokio::select! {
                    _ = async { tokio::time::sleep_until(next_due.unwrap()).await }, if next_due.is_some() => {
                        let now = tokio::time::Instant::now();
                        let (due, rest): (Vec<_>, Vec<_>) = late.drain(..).partition(|(_, at)| at.is_some_and(|at| at <= now));
                        late = rest;
                        for (id, _) in due {
                            for event in &script.events {
                                let _ = ws.send(Message::text(event.to_string())).await;
                            }
                            let reply = json!({"id": id, "result": script.reply});
                            let _ = ws.send(Message::text(reply.to_string())).await;
                        }
                    }
                    message = ws.next() => {
                        let Some(Ok(Message::Text(text))) = message else { break };
                        let request: Value = serde_json::from_str(&text).unwrap();
                        seen.lock().unwrap().push(request.clone());
                        let method = request["method"].as_str().unwrap().to_string();
                        if method == "Page.navigate" {
                            if script.auth {
                                let event = json!({"method":"Fetch.authRequired","sessionId":"S","params":{
                                    "requestId":"R1","request":{"url":request["params"]["url"]},
                                    "authChallenge":{"source":"Server","origin":"https://example.com","scheme":"basic","realm":"r"}}});
                                let _ = ws.send(Message::text(event.to_string())).await;
                                late.push((request["id"].clone(), None));
                            } else {
                                late.push((request["id"].clone(), Some(tokio::time::Instant::now() + script.delay)));
                            }
                            continue;
                        }
                        if method == "Fetch.continueWithAuth" {
                            let at = tokio::time::Instant::now() + script.delay;
                            for entry in late.iter_mut().filter(|(_, at)| at.is_none()) {
                                entry.1 = Some(at);
                            }
                        }
                        let result = replies.iter().find(|(m, _)| *m == method).map(|(_, r)| r.clone()).unwrap_or_else(|| json!({}));
                        let _ = ws.send(Message::text(json!({"id": request["id"], "result": result}).to_string())).await;
                    }
                }
            }
        });
        let conn = CdpConnection::connect_validated(&format!("ws://127.0.0.1:{port}/devtools/browser/test")).await.unwrap();
        (conn, log)
    }

    /// 主框架提交新文档的事件
    fn committed(url: &str) -> Value {
        json!({"method":"Page.frameNavigated","sessionId":"S",
            "params":{"frame":{"id":"F","loaderId":"L","url":url,"securityOrigin":"https://example.com"},"type":"Navigation"}})
    }

    /// 导航前目标信息里是旧页面「Slow」；Runtime.evaluate 读到新文档的标题 / 加载状态
    fn stale_title_replies(title: &str, ready_state: &str) -> Vec<(&'static str, Value)> {
        let mut replies = vec![
            ("Target.getTargetInfo", json!({"targetInfo":{"targetId":"A","type":"page","title":"Slow","url":"https://example.com/slow.html"}})),
            ("Runtime.evaluate", json!({"result":{"type":"object","value":{"title":title,"readyState":ready_state}}})),
        ];
        replies.extend(page_replies());
        replies
    }

    /// Fork 新增（NEW-04）：服务器 2 秒才给响应头，`wait: "none"` 也立刻返回旧地址；晚到的回复不影响后续命令
    #[tokio::test]
    async fn wait_none_returns_before_the_server_answers() {
        let mut conn = slow_kernel(page_replies(), json!({"frameId":"F","loaderId":"L"}), Duration::from_secs(2)).await;
        let started = std::time::Instant::now();
        let state = navigate(&mut conn, &origins(), "A", "https://example.com/slow", WaitUntil::Commit).await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(300), "{:?}", started.elapsed());
        assert_eq!(state["loaded"], false);
        assert_eq!(state["navigationPending"], true);
        assert_eq!(state["requestedUrl"], "https://example.com/slow");
        // `url` 是导航前的旧地址，不是请求的地址
        assert_eq!(state["url"], "https://example.com/next?q=1");
        // 等过期回复到达后，同一连接上的命令照常拿到自己的回复
        tokio::time::sleep(Duration::from_millis(2200)).await;
        let targets = conn.send("Target.getTargets", json!({}), None).await.unwrap();
        assert!(targets["targetInfos"].is_array());
        assert!(page_targets(&mut conn).await.is_ok());
    }

    /// Fork 新增（NEW-04）：新标签页 `wait: "none"`：立刻返回，`url` 还是 about:blank
    #[tokio::test]
    async fn open_tab_wait_none_returns_the_blank_tab() {
        let mut replies = vec![
            ("Target.createTarget", json!({"targetId":"N"})),
            ("Target.getTargetInfo", json!({"targetInfo":{"targetId":"N","type":"page","title":"","url":"about:blank"}})),
            ("Page.getFrameTree", json!({"frameTree":{"frame":{"url":"about:blank"}}})),
        ];
        replies.extend(page_replies());
        let mut conn = slow_kernel(replies, json!({"frameId":"F","loaderId":"L"}), Duration::from_secs(3)).await;
        let started = std::time::Instant::now();
        let state = open_tab(&mut conn, &origins(), "https://example.com/slow", WaitUntil::Commit).await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(300), "{:?}", started.elapsed());
        assert_eq!(state["pageId"], "N");
        assert_eq!(state["url"], "about:blank");
        assert_eq!(state["title"], "");
        assert_eq!(state["navigationPending"], true);
        assert_eq!(state["requestedUrl"], "https://example.com/slow");
        assert!(state.get("note").is_none());
    }

    /// Fork 新增（NEW-04）：服务器很快失败时 `wait: "none"` 仍报 NAVIGATION_FAILED；晚到的失败回复会被忽略
    #[tokio::test]
    async fn wait_none_reports_fast_failures_and_ignores_late_ones() {
        let failed = json!({"frameId":"F","loaderId":"L","errorText":"net::ERR_NAME_NOT_RESOLVED"});
        let mut fast = slow_kernel(page_replies(), failed.clone(), Duration::from_millis(10)).await;
        let error = navigate(&mut fast, &origins(), "A", "https://example.com/x", WaitUntil::Commit).await.unwrap_err();
        assert_eq!(error.code(), "NAVIGATION_FAILED");
        let mut slow = slow_kernel(page_replies(), failed, Duration::from_millis(400)).await;
        let state = navigate(&mut slow, &origins(), "A", "https://example.com/x", WaitUntil::Commit).await.unwrap();
        assert_eq!(state["navigationPending"], true);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let state = current_state(&mut slow, &origins(), "A", None).await.unwrap();
        assert_eq!(state["ok"], true);
    }

    /// Fork 新增（NEW-04 余留 1）：服务器很快响应、新文档已提交：url 是新地址，title 现读（没有标题时为空串，
    /// 不是旧页面的「Slow」），没加载完时 navigationPending:true，总带 requestedUrl
    #[tokio::test]
    async fn wait_none_fast_commit_reports_the_new_page_coherently() {
        let script = NavScript {
            reply: json!({"frameId":"F","loaderId":"L"}),
            delay: Duration::from_millis(5),
            events: vec![committed("https://example.com/adv.html")],
            auth: false,
        };
        let (mut conn, _) = scripted_kernel(stale_title_replies("", "loading"), script).await;
        let state = navigate(&mut conn, &origins(), "A", "https://example.com/adv.html", WaitUntil::Commit).await.unwrap();
        assert_eq!(state["url"], "https://example.com/adv.html");
        assert_eq!(state["title"], "");
        assert_eq!(state["loaded"], false);
        assert_eq!(state["navigationPending"], true);
        assert_eq!(state["requestedUrl"], "https://example.com/adv.html");
        assert!(state.get("httpAuthCancelled").is_none());
    }

    /// Fork 新增（NEW-04 余留 1）：已经加载完（readyState complete）时 loaded:true、navigationPending:false
    #[tokio::test]
    async fn wait_none_fast_load_is_not_pending() {
        let script = NavScript {
            reply: json!({"frameId":"F","loaderId":"L"}),
            delay: Duration::from_millis(5),
            events: vec![committed("https://example.com/test.html")],
            auth: false,
        };
        let (mut conn, _) = scripted_kernel(stale_title_replies("Test page", "complete"), script).await;
        let state = navigate(&mut conn, &origins(), "A", "https://example.com/test.html", WaitUntil::Commit).await.unwrap();
        assert_eq!(state["url"], "https://example.com/test.html");
        assert_eq!(state["title"], "Test page");
        assert_eq!(state["loaded"], true);
        assert_eq!(state["navigationPending"], false);
        assert_eq!(state["requestedUrl"], "https://example.com/test.html");
    }

    /// Fork 新增（NEW-04 余留 1）：回复到了但没看到新文档提交：仍按旧页面成对返回（旧地址 + 旧标题）
    #[tokio::test]
    async fn wait_none_reply_without_commit_keeps_the_old_pair() {
        let script = NavScript {
            reply: json!({"frameId":"F","loaderId":"L"}),
            delay: Duration::from_millis(5),
            events: Vec::new(),
            auth: false,
        };
        let (mut conn, _) = scripted_kernel(stale_title_replies("", "loading"), script).await;
        let state = navigate(&mut conn, &origins(), "A", "https://example.com/adv.html", WaitUntil::Commit).await.unwrap();
        assert_eq!(state["title"], "Slow");
        assert_eq!(state["url"], "https://example.com/slow.html");
        assert_eq!(state["navigationPending"], true);
        assert_eq!(state["loaded"], false);
        assert_eq!(state["requestedUrl"], "https://example.com/adv.html");
    }

    /// Fork 新增（NEW-04 余留 1）：新标签页很快提交：url 新地址配现读标题，不再是 about:blank 标题
    #[tokio::test]
    async fn open_tab_wait_none_fast_commit_reads_the_fresh_title() {
        let mut replies = vec![
            ("Target.createTarget", json!({"targetId":"N"})),
            ("Target.getTargetInfo", json!({"targetInfo":{"targetId":"N","type":"page","title":"about:blank","url":"https://example.com/test.html"}})),
            ("Page.getFrameTree", json!({"frameTree":{"frame":{"url":"https://example.com/test.html"}}})),
            ("Runtime.evaluate", json!({"result":{"type":"object","value":{"title":"","readyState":"interactive"}}})),
        ];
        replies.extend(page_replies());
        let script = NavScript {
            reply: json!({"frameId":"F","loaderId":"L"}),
            delay: Duration::from_millis(5),
            events: vec![committed("https://example.com/test.html")],
            auth: false,
        };
        let (mut conn, _) = scripted_kernel(replies, script).await;
        let state = open_tab(&mut conn, &origins(), "https://example.com/test.html", WaitUntil::Commit).await.unwrap();
        assert_eq!(state["pageId"], "N");
        assert_eq!(state["url"], "https://example.com/test.html");
        assert_eq!(state["title"], "");
        assert_eq!(state["navigationPending"], true);
        assert_eq!(state["requestedUrl"], "https://example.com/test.html");
    }

    /// Fork 新增（NEW-04 余留 2）：HTTP 401 基本认证 + `wait: "none"`：认证框被取消（不是 NAVIGATION_FAILED），
    /// 401 页面提交，返回 ok + httpAuthCancelled:true；拦截用完就关
    #[tokio::test]
    async fn wait_none_cancels_http_auth_like_load() {
        let script = NavScript {
            reply: json!({"frameId":"F","loaderId":"L"}),
            delay: Duration::from_millis(5),
            events: vec![committed("https://example.com/basic-auth")],
            auth: true,
        };
        let (mut conn, log) = scripted_kernel(stale_title_replies("401 Unauthorized", "complete"), script).await;
        let state = navigate(&mut conn, &origins(), "A", "https://example.com/basic-auth", WaitUntil::Commit).await.unwrap();
        assert_eq!(state["ok"], true);
        assert_eq!(state["httpAuthCancelled"], true);
        assert_eq!(state["url"], "https://example.com/basic-auth");
        assert_eq!(state["title"], "401 Unauthorized");
        assert_eq!(state["requestedUrl"], "https://example.com/basic-auth");
        let log = log.lock().unwrap().clone();
        let method = |r: &Value| r["method"].as_str().unwrap_or("").to_string();
        let enable = log.iter().position(|r| method(r) == "Fetch.enable").expect("Fetch.enable");
        let navigate_at = log.iter().position(|r| method(r) == "Page.navigate").unwrap();
        assert!(enable < navigate_at);
        assert_eq!(log[enable]["params"]["handleAuthRequests"], true);
        let answer = log.iter().find(|r| method(r) == "Fetch.continueWithAuth").expect("auth answered");
        assert_eq!(answer["params"]["authChallengeResponse"]["response"], "CancelAuth");
        assert!(log.iter().any(|r| method(r) == "Fetch.disable"));
    }

    /// Fork 新增（NEW-04 余留 2）：服务器慢、提前返回时，取消认证交给常驻连接（在关掉本连接的拦截之前）
    #[tokio::test]
    async fn wait_none_hands_http_auth_to_the_guard_when_returning_early() {
        let script = NavScript {
            reply: json!({"frameId":"F","loaderId":"L"}),
            delay: Duration::from_secs(2),
            events: Vec::new(),
            auth: false,
        };
        let (conn, log) = scripted_kernel(page_replies(), script).await;
        let record = log.clone();
        let handoff: super::super::cdp::AuthHandoff = std::sync::Arc::new(move |target: String| -> futures::future::BoxFuture<'static, bool> {
            record.lock().unwrap().push(json!({"method":"<handoff>","target":target}));
            Box::pin(async { true })
        });
        let mut conn = conn.with_auth_handoff(handoff);
        let started = std::time::Instant::now();
        let state = navigate(&mut conn, &origins(), "A", "https://example.com/slow-auth", WaitUntil::Commit).await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
        assert_eq!(state["navigationPending"], true);
        let log = log.lock().unwrap().clone();
        let method = |r: &Value| r["method"].as_str().unwrap_or("").to_string();
        let handed = log.iter().position(|r| method(r) == "<handoff>").expect("handed off");
        assert_eq!(log[handed]["target"], "A");
        let disabled = log.iter().position(|r| method(r) == "Fetch.disable").expect("Fetch.disable");
        assert!(handed < disabled);
    }

    /// Needs a running kernel: `MZ_LIVE_CDP_WS=ws://127.0.0.1:<port>/devtools/browser/<id>
    /// cargo test live_kernel_round_trip -- --ignored`.
    #[tokio::test]
    #[ignore = "needs a running MZ kernel"]
    async fn live_kernel_round_trip() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let ws = std::env::var("MZ_LIVE_CDP_WS").expect("MZ_LIVE_CDP_WS");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let page = r#"<!doctype html><title>live</title><h1 id=out>idle</h1>
<input id=q aria-label="query"><input id=pw type=password aria-label="secret">
<button id=go onclick="document.getElementById('out').textContent='got:'+document.getElementById('q').value">Send</button>"#;
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let body = page.as_bytes();
                let head = format!(
                    "HTTP/1.1 200 OK
Content-Type: text/html; charset=utf-8
Content-Length: {}
Connection: close

",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body).await;
            }
        });
        let origin = format!("http://127.0.0.1:{port}");
        let origins = vec![origin.clone()];

        let mut conn = CdpConnection::connect(&ws).await.unwrap();
        let tab = open_tab(&mut conn, &origins, &format!("{origin}/"), WaitUntil::Load).await.unwrap();
        let page_id = tab["pageId"].as_str().unwrap().to_string();
        conn.close().await;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;

        let snap = |origins: Vec<String>, page_id: String, ws: String| async move {
            let mut conn = CdpConnection::connect(&ws).await.unwrap();
            let out = crate::mcp::cdp::snapshot(&mut conn, &origins, &page_id).await;
            conn.close().await;
            out
        };
        let first = snap(origins.clone(), page_id.clone(), ws.clone()).await.unwrap();
        let nodes = first["nodes"].as_array().unwrap();
        let find = |role: &str, name: &str| {
            nodes
                .iter()
                .find(|n| n["role"] == role && n["name"].as_str().unwrap_or("").contains(name))
                .map(|n| n["id"].as_str().unwrap().to_string())
        };
        let text = serde_json::to_string(&first).unwrap();
        assert!(text.contains("idle"), "{text}");
        let textbox = nodes.iter().find(|n| n["name"] == "[editable field]").expect("textbox");
        let button = find("button", "Send").expect("button");

        // the password field must be neither listed nor reachable
        let mut conn = CdpConnection::connect(&ws).await.unwrap();
        let pw_ids: Vec<String> = {
            let ax = conn.send("Target.attachToTarget", json!({"targetId": page_id, "flatten": true}), None).await.unwrap();
            let session = ax["sessionId"].as_str().unwrap().to_string();
            let tree = conn.send("Accessibility.getFullAXTree", json!({}), Some(&session)).await.unwrap();
            tree["nodes"].as_array().unwrap().iter()
                .filter(|n| n["name"]["value"] == "secret")
                .map(|n| n["nodeId"].as_str().unwrap().to_string())
                .collect()
        };
        assert!(!pw_ids.is_empty(), "the test page has a password field");
        for id in &pw_ids {
            let r = type_text(&mut conn, &origins, &page_id, id, "nope", false, false).await;
            assert!(r.is_err(), "password field {id} must be refused");
        }
        conn.close().await;

        let mut conn = CdpConnection::connect(&ws).await.unwrap();
        type_text(&mut conn, &origins, &page_id, textbox["id"].as_str().unwrap(), "hello", true, false)
            .await
            .unwrap();
        click(&mut conn, &origins, &page_id, &button).await.unwrap();
        conn.close().await;
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;

        let after = snap(origins.clone(), page_id.clone(), ws.clone()).await.unwrap();
        let text = serde_json::to_string(&after).unwrap();
        assert!(text.contains("got:hello"), "click+type did not reach the page: {text}");

        // leaving the allowed site is refused up front
        let mut conn = CdpConnection::connect(&ws).await.unwrap();
        assert!(navigate(&mut conn, &origins, &page_id, "https://example.org/", WaitUntil::Load).await.is_err());
        conn.close().await;
    }

    #[tokio::test]
    async fn only_listed_keys_can_be_pressed() {
        let (url, _log) = fake_kernel(page_replies()).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        assert!(press_key(&mut conn, &origins(), "A", "Enter").await.is_ok());
        let result = press_key(&mut conn, &origins(), "A", "Control+C").await;
        assert!(matches!(result, Err(McpToolError::InvalidParams(_))));
    }
}
