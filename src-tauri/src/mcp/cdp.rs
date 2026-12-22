//! Minimal CDP client used by the MCP page tools.
//!
//! Replaces the former Node worker (`automation/browser-worker.mjs`), so page tools work in an
//! installed build without any extra runtime. The rules are the same as before:
//! * only `ws://127.0.0.1:<kernel CDP port>/devtools/browser/<id>` endpoints are accepted,
//!   optionally carrying the kernel's `mz_token` access token;
//! * only pages (and every frame inside them) whose origin is explicitly allowed are touched;
//! * the connection is only ever detached, never `Browser.close`; a tab is only closed by the
//!   explicit `mz_browser_close_tab` tool (Fork 新增).
//!
//! Fork 修改：连接里会缓存页面事件（加载完成、对话框、拖拽拦截），按策略自动处理 JavaScript
//! 对话框，导航时可自动取消 HTTP 基本认证弹窗；错误页（chrome-error）和空白页可读、可继续导航。

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config,
    tungstenite::{Message, protocol::WebSocketConfig},
};

use super::error::McpToolError;

/// The kernel CDP port range (see `runtime::...::kernel::cdp`).
const CDP_PORT_START: u16 = 29200;
const CDP_PORT_END: u16 = 29499;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
const INPUT_TIMEOUT: Duration = Duration::from_secs(10);
/// 大页面的无障碍树、DOM 快照要更久
const HEAVY_TIMEOUT: Duration = Duration::from_secs(12);
/// 缓存的事件条数上限
const MAX_EVENTS: usize = 512;
const MAX_MESSAGE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SNAPSHOT_NODES: usize = 400;
/// 单次快照最多返回的节点数（`limit` 参数上限）
pub const MAX_SNAPSHOT_LIMIT: usize = 1000;
const MAX_TABS: usize = 100;

/// Stable error codes; they are returned to the AI client as-is.
pub mod code {
    pub const INVALID_ENDPOINT: &str = "INVALID_CDP_ENDPOINT";
    pub const CONNECTION_FAILED: &str = "CDP_CONNECTION_FAILED";
    pub const CONNECTION_TIMEOUT: &str = "CDP_CONNECTION_TIMEOUT";
    pub const CONNECTION_CLOSED: &str = "CDP_CONNECTION_CLOSED";
    pub const COMMAND_FAILED: &str = "CDP_COMMAND_FAILED";
    pub const COMMAND_TIMEOUT: &str = "CDP_COMMAND_TIMEOUT";
    pub const SEND_FAILED: &str = "CDP_SEND_FAILED";
    pub const FRAME_NOT_AUTHORIZED: &str = "FRAME_ORIGIN_NOT_AUTHORIZED";
    pub const PAGE_NOT_AUTHORIZED: &str = "PAGE_NOT_AUTHORIZED";
    pub const PAGE_CHANGED: &str = "PAGE_CHANGED_RETRY";
    /// Fork 新增：没有这个 page_id 的标签页
    pub const PAGE_NOT_FOUND: &str = "PAGE_NOT_FOUND";
    /// Fork 新增：标签页存在但不是普通网页（chrome://、file:// 等）
    pub const PAGE_NOT_PLAIN: &str = "PAGE_NOT_PLAIN";
    /// Fork 新增：页面开着 JavaScript 对话框（策略为手动时）
    pub const DIALOG_OPEN: &str = "DIALOG_OPEN";
}

fn err(code: &str) -> McpToolError {
    McpToolError::upstream(code)
}

fn is_debug_token_query(query: &str) -> bool {
    query
        .strip_prefix("mz_token=")
        .is_some_and(|token| !token.is_empty() && token.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Accepts only the browser-level websocket of a local kernel.
pub fn validate_endpoint(value: &str) -> Result<reqwest::Url, McpToolError> {
    let url = reqwest::Url::parse(value).map_err(|_| err(code::INVALID_ENDPOINT))?;
    let port_ok = matches!(url.port(), Some(port) if (CDP_PORT_START..=CDP_PORT_END).contains(&port));
    let path_ok = url
        .path()
        .strip_prefix("/devtools/browser/")
        .is_some_and(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
    if url.scheme() != "ws"
        || url.host_str() != Some("127.0.0.1")
        || !port_ok
        || !url.username().is_empty()
        || url.password().is_some()
        || !url.query().is_none_or(is_debug_token_query)
        || url.fragment().is_some()
        || !path_ok
    {
        return Err(err(code::INVALID_ENDPOINT));
    }
    Ok(url)
}

/// `true` when `value` is a plain http(s) URL without credentials (so never `file:`, `chrome:`,
/// `devtools:`, extension or `about:` pages). A non-empty `origins` list narrows that further to
/// exactly those origins; the app passes an empty list, i.e. any web page.
pub fn authorized_url(value: &str, origins: &[String]) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && (origins.is_empty() || origins.iter().any(|origin| *origin == url.origin().ascii_serialization()))
}

/// The page's URL as reported to the client. Fork 修改：保留查询串和片段（之前去掉了，
/// 调用方无法判断 `?a=1` 这类参数是否生效）；带账号密码的 URL 去掉账号密码。
pub fn public_url(value: &str) -> String {
    match reqwest::Url::parse(value) {
        Ok(mut url) => {
            let _ = url.set_username("");
            let _ = url.set_password(None);
            truncate(url.as_str(), 2048)
        }
        Err(_) => String::new(),
    }
}

/// Fork 新增：新标签页、下载后留下的空白页也能被列出、导航和关闭。
pub fn is_blank_url(value: &str) -> bool {
    value == "about:blank"
}

/// Fork 新增：Chromium 的网络错误页（无法访问、证书错误等）。
pub fn is_error_page_url(value: &str) -> bool {
    value.starts_with("chrome-error://")
}

/// 页面工具可以处理的标签页：普通网页、空白页。错误页的目标地址是原来要打开的 http(s) 地址。
pub fn page_url_in_scope(value: &str, origins: &[String]) -> bool {
    authorized_url(value, origins) || is_blank_url(value)
}

pub(super) fn truncate(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Null) | None => false,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn node_id(node: &Value) -> Option<String> {
    match node.get("nodeId") {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn child_ids(node: &Value) -> Vec<String> {
    node.get("childIds")
        .and_then(Value::as_array)
        .map(|ids| {
            ids.iter()
                .filter_map(|id| match id {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => Some(n.to_string()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

fn has_property(node: &Value, name: &str) -> bool {
    node.get("properties")
        .and_then(Value::as_array)
        .is_some_and(|props| {
            props.iter().any(|p| {
                p.get("name").and_then(Value::as_str) == Some(name)
                    && truthy(p.get("value").and_then(|v| v.get("value")))
            })
        })
}

fn is_editable(node: &Value) -> bool {
    let role = node
        .get("role")
        .and_then(|r| r.get("value"))
        .and_then(Value::as_str)
        .unwrap_or("");
    ["textbox", "searchbox", "combobox", "spinbutton"].contains(&role) || has_property(node, "editable")
}

/// Ids of nodes that must never be exposed or acted on: password ("protected") nodes and
/// everything below them, and the children of editable fields (which carry the typed value).
pub(super) fn blocked_ids(nodes: &[Value], secrets: &HashSet<u64>) -> HashSet<String> {
    let by_id: HashMap<String, &Value> =
        nodes.iter().filter_map(|n| node_id(n).map(|id| (id, n))).collect();
    let mut queue: Vec<String> = nodes
        .iter()
        .filter(|n| is_secret_node(n, secrets))
        .filter_map(node_id)
        .collect();
    for node in nodes.iter().filter(|n| is_editable(n)) {
        queue.extend(child_ids(node));
    }
    let mut blocked: HashSet<String> = HashSet::new();
    while let Some(id) = queue.pop() {
        if !blocked.insert(id.clone()) {
            continue;
        }
        if let Some(node) = by_id.get(&id) {
            queue.extend(child_ids(node));
        }
    }
    blocked
}

/// The accessibility tree of the DevTools protocol does not report a `protected` property for
/// password fields, so secrets are found in the DOM (see [`secret_backend_ids`]) and matched here
/// by `backendDOMNodeId`; the property check stays as a second signal.
pub(super) fn is_secret_node(node: &Value, secrets: &HashSet<u64>) -> bool {
    has_property(node, "protected")
        || node
            .get("backendDOMNodeId")
            .and_then(Value::as_u64)
            .is_some_and(|id| secrets.contains(&id))
}

const SECRET_AUTOCOMPLETE: [&str; 6] =
    ["current-password", "new-password", "one-time-code", "cc-number", "cc-csc", "cc-exp"];
const MAX_DOM_NODES: usize = 400_000;

fn collect_secret_inputs(root: &Value, out: &mut HashSet<u64>) {
    let mut stack = vec![root];
    let mut seen = 0usize;
    while let Some(node) = stack.pop() {
        seen += 1;
        if seen > MAX_DOM_NODES {
            break;
        }
        if node.get("nodeName").and_then(Value::as_str).is_some_and(|n| n.eq_ignore_ascii_case("input")) {
            let attrs = node.get("attributes").and_then(Value::as_array);
            let attr = |wanted: &str| -> Option<String> {
                let attrs = attrs?;
                attrs
                    .chunks(2)
                    .find(|pair| pair.first().and_then(Value::as_str).is_some_and(|n| n.eq_ignore_ascii_case(wanted)))
                    .and_then(|pair| pair.get(1))
                    .and_then(Value::as_str)
                    .map(|v| v.to_ascii_lowercase())
            };
            let secret_type = attr("type").is_some_and(|t| t.trim() == "password");
            let secret_hint = attr("autocomplete")
                .is_some_and(|a| a.split_whitespace().any(|token| SECRET_AUTOCOMPLETE.contains(&token)));
            if secret_type || secret_hint {
                if let Some(id) = node.get("backendNodeId").and_then(Value::as_u64) {
                    out.insert(id);
                }
            }
        }
        for key in ["children", "shadowRoots"] {
            if let Some(items) = node.get(key).and_then(Value::as_array) {
                stack.extend(items.iter());
            }
        }
        for key in ["contentDocument", "templateContent"] {
            if let Some(child) = node.get(key) {
                stack.push(child);
            }
        }
    }
}

/// `backendNodeId`s of password inputs and inputs that hint at a secret (one-time codes, card
/// data), including those inside iframes and shadow roots. Fails closed: if the DOM cannot be
/// read, the caller must not continue.
pub(super) async fn secret_backend_ids(
    conn: &mut CdpConnection,
    session: &str,
) -> Result<HashSet<u64>, McpToolError> {
    let document = conn
        .send("DOM.getDocument", json!({ "depth": -1, "pierce": true }), Some(session))
        .await?;
    let root = document.get("root").ok_or_else(|| err(code::COMMAND_FAILED))?;
    let mut out = HashSet::new();
    collect_secret_inputs(root, &mut out);
    Ok(out)
}

pub(super) fn node_is_editable(node: &Value) -> bool {
    is_editable(node)
}

pub(super) fn node_ident(node: &Value) -> Option<String> {
    node_id(node)
}

/// Reduces a full accessibility tree to a bounded, privacy-reduced outline: editable-field
/// values are replaced and password ("protected") nodes with all their descendants are dropped.
pub fn summarize_nodes(nodes: &[Value]) -> Vec<Value> {
    summarize_nodes_with(nodes, false, &HashSet::new())
}

/// With `full` the outline keeps field names, shows the AX `value` of fields (for a password
/// field that is what the browser exposes, usually bullets; use the field-read tool for the
/// real text) and marks password fields with `"protected": true` instead of dropping them.
pub fn summarize_nodes_with(nodes: &[Value], full: bool, secrets: &HashSet<u64>) -> Vec<Value> {
    outline(nodes, full, secrets, 0, MAX_SNAPSHOT_NODES).0
}

/// Fork 新增：从无障碍树取的控件状态（复选框是否勾选、是否禁用、只读、展开、选中等）。
/// `(属性名, 输出名, 只在为真时输出)`
const STATE_PROPERTIES: [(&str, &str, bool); 12] = [
    ("checked", "checked", false),
    ("pressed", "pressed", false),
    ("expanded", "expanded", false),
    ("selected", "selected", false),
    ("disabled", "disabled", true),
    ("readonly", "readonly", true),
    ("required", "required", true),
    ("focused", "focused", true),
    ("invalid", "invalid", true),
    ("modal", "modal", true),
    ("multiselectable", "multiselectable", true),
    ("level", "level", false),
];

fn property<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    node.get("properties")?
        .as_array()?
        .iter()
        .find(|p| p.get("name").and_then(Value::as_str) == Some(name))?
        .get("value")?
        .get("value")
}

/// 无障碍属性值整理成 JSON：tristate 的 "true"/"false" 变成布尔，"mixed" 保留字符串。
fn state_value(raw: &Value) -> Option<Value> {
    match raw {
        Value::Bool(b) => Some(json!(b)),
        Value::Number(n) => Some(json!(n)),
        Value::String(s) => match s.as_str() {
            "true" => Some(json!(true)),
            "false" => Some(json!(false)),
            "" => None,
            other => Some(json!(truncate(other, 40))),
        },
        _ => None,
    }
}

pub(super) fn node_states(node: &Value) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    for (name, key, only_true) in STATE_PROPERTIES {
        let Some(value) = property(node, name).and_then(state_value) else { continue };
        if only_true && value == json!(false) {
            continue;
        }
        out.insert(key.to_string(), value);
    }
    out
}

/// Fork 新增：快照分页。返回 (本页节点, 可见节点总数)。
pub fn outline(
    nodes: &[Value],
    full: bool,
    secrets: &HashSet<u64>,
    offset: usize,
    limit: usize,
) -> (Vec<Value>, usize) {
    let blocked = if full { HashSet::new() } else { blocked_ids(nodes, secrets) };
    let visible: Vec<&Value> = nodes
        .iter()
        .filter(|n| !truthy(n.get("ignored")) && node_id(n).is_some_and(|id| !blocked.contains(&id)))
        .collect();
    let total = visible.len();
    let entries = visible
        .into_iter()
        .skip(offset)
        .take(limit.min(MAX_SNAPSHOT_LIMIT))
        .map(|node| {
            let id = node_id(node).unwrap_or_default();
            let role = node
                .get("role")
                .and_then(|r| r.get("value"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = if is_editable(node) && !full {
                "[editable field]".to_string()
            } else {
                truncate(
                    node.get("name").and_then(|n| n.get("value")).and_then(Value::as_str).unwrap_or(""),
                    300,
                )
            };
            let children: Vec<String> = child_ids(node)
                .into_iter()
                .filter(|c| !blocked.contains(c))
                .take(20)
                .map(|c| truncate(&c, 100))
                .collect();
            let mut entry = json!({ "id": truncate(&id, 100), "role": truncate(role, 100), "name": name, "children": children });
            for (key, value) in node_states(node) {
                entry[key] = value;
            }
            if full {
                if let Some(value) = node.get("value").and_then(|v| v.get("value")).and_then(Value::as_str) {
                    entry["value"] = json!(truncate(value, 1000));
                }
                if is_secret_node(node, secrets) {
                    entry["protected"] = json!(true);
                }
            }
            entry
        })
        .collect();
    (entries, total)
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Fork 新增：`wait: "none"` 的导航还没等到服务器响应就返回时，把「取消 HTTP 基本认证」交给
/// 常驻连接（对话框守护）继续做，参数是标签页 id；返回是否交接成功。单次连接一关，它的拦截就没了。
pub type AuthHandoff = std::sync::Arc<dyn Fn(String) -> futures::future::BoxFuture<'static, bool> + Send + Sync>;

/// One short-lived browser-level CDP connection. Requests are strictly sequential.
pub struct CdpConnection {
    socket: Socket,
    next_id: u64,
    /// Sessions that saw a navigation/detach event while we were reading.
    changed_sessions: HashSet<String>,
    /// Highest tier: do not hide input/password content.
    full_access: bool,
    /// Fork 新增：等回复时收到的页面事件（带 sessionId），给等待加载、拖拽拦截等用
    events: VecDeque<Value>,
    /// Fork 新增：JavaScript 对话框的处理策略
    dialog_policy: super::dialogs::DialogPolicy,
    /// 本次连接里出现过的对话框
    dialogs: Vec<Value>,
    /// 导航期间自动取消 HTTP 基本认证（否则页面一直停在登录框）
    cancel_http_auth: bool,
    http_auth_cancelled: bool,
    /// Fork 新增：见 [`AuthHandoff`]
    auth_handoff: Option<AuthHandoff>,
}

impl CdpConnection {
    pub async fn connect(endpoint: &str) -> Result<Self, McpToolError> {
        let url = validate_endpoint(endpoint)?;
        Self::connect_validated(url.as_str()).await
    }

    /// Skips the endpoint policy; only for tests against an ephemeral local server.
    pub(crate) async fn connect_validated(url: &str) -> Result<Self, McpToolError> {
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_MESSAGE_BYTES));
        let (socket, _) = tokio::time::timeout(
            CONNECT_TIMEOUT,
            connect_async_with_config(url, Some(config), false),
        )
        .await
        .map_err(|_| err(code::CONNECTION_TIMEOUT))?
        .map_err(|_| err(code::CONNECTION_FAILED))?;
        Ok(Self {
            socket,
            next_id: 1,
            changed_sessions: HashSet::new(),
            full_access: false,
            events: VecDeque::new(),
            dialog_policy: Default::default(),
            dialogs: Vec::new(),
            cancel_http_auth: false,
            http_auth_cancelled: false,
            auth_handoff: None,
        })
    }

    pub fn with_full_access(mut self, on: bool) -> Self {
        self.full_access = on;
        self
    }

    pub fn with_dialog_policy(mut self, policy: super::dialogs::DialogPolicy) -> Self {
        self.dialog_policy = policy;
        self
    }

    pub fn with_auth_handoff(mut self, handoff: AuthHandoff) -> Self {
        self.auth_handoff = Some(handoff);
        self
    }

    /// 把某个标签页正在进行的导航的 HTTP 基本认证交给常驻连接取消（没有常驻连接时返回 false）
    pub async fn hand_off_http_auth(&self, target_id: &str) -> bool {
        match &self.auth_handoff {
            Some(handoff) => handoff(target_id.to_string()).await,
            None => false,
        }
    }

    pub fn full_access(&self) -> bool {
        self.full_access
    }

    pub fn session_changed(&self, session_id: &str) -> bool {
        self.changed_sessions.contains(session_id)
    }

    /// 本次连接里出现过的对话框（已按策略处理或待处理）
    pub fn dialogs(&self) -> &[Value] {
        &self.dialogs
    }

    pub fn set_cancel_http_auth(&mut self, on: bool) {
        self.cancel_http_auth = on;
    }

    pub fn http_auth_cancelled(&self) -> bool {
        self.http_auth_cancelled
    }

    /// 清掉某个会话已缓存的事件（开始导航前调用）
    pub fn clear_events(&mut self, session_id: &str) {
        self.events.retain(|e| e.get("sessionId").and_then(Value::as_str) != Some(session_id));
    }

    /// 已缓存的事件里找一条
    pub fn find_event(&self, session_id: &str, method: &str) -> Option<Value> {
        self.events
            .iter()
            .find(|e| {
                e.get("sessionId").and_then(Value::as_str) == Some(session_id)
                    && e.get("method").and_then(Value::as_str) == Some(method)
            })
            .cloned()
    }

    pub async fn send(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value, McpToolError> {
        // input events are acknowledged by the page itself, so a busy page needs more time
        let limit = if method.starts_with("Input.") {
            INPUT_TIMEOUT
        } else if matches!(method, "Accessibility.getFullAXTree" | "DOMSnapshot.captureSnapshot" | "DOM.getDocument") {
            HEAVY_TIMEOUT
        } else {
            COMMAND_TIMEOUT
        };
        self.send_with_timeout(method, params, session_id, limit).await
    }

    /// 只发不等回复（处理对话框、放行被拦截的请求时用）；回复按过期回复忽略。
    async fn fire(&mut self, method: &str, params: Value, session_id: &str) {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "id": id, "method": method, "params": params, "sessionId": session_id });
        let _ = self.socket.send(Message::text(message.to_string())).await;
    }

    /// 处理一条事件。返回 `Err` 时当前等待的命令提前结束（手动策略下页面弹了对话框）。
    async fn on_event(&mut self, value: Value) -> Result<(), McpToolError> {
        let method = value.get("method").and_then(Value::as_str).unwrap_or("").to_string();
        let Some(session) = value.get("sessionId").and_then(Value::as_str).map(str::to_string) else {
            return Ok(());
        };
        match method.as_str() {
            "Page.frameNavigated" | "Page.frameDetached" => {
                self.changed_sessions.insert(session.clone());
            }
            "Fetch.requestPaused" => {
                if let Some(id) = value["params"]["requestId"].as_str().map(str::to_string) {
                    self.fire("Fetch.continueRequest", json!({ "requestId": id }), &session).await;
                }
                return Ok(());
            }
            "Fetch.authRequired" => {
                if let Some(id) = value["params"]["requestId"].as_str().map(str::to_string) {
                    // 代理认证交给浏览器自己处理（环境代理的账号密码由内核填）
                    let proxy = value["params"]["authChallenge"]["source"].as_str() == Some("Proxy");
                    let response = if proxy || !self.cancel_http_auth { "Default" } else { "CancelAuth" };
                    // 取消网站的登录框，页面显示服务器返回的 401 内容，可读、可继续导航
                    if response == "CancelAuth" {
                        self.http_auth_cancelled = true;
                    }
                    self.fire(
                        "Fetch.continueWithAuth",
                        json!({ "requestId": id, "authChallengeResponse": { "response": response } }),
                        &session,
                    )
                    .await;
                }
                return Ok(());
            }
            "Page.javascriptDialogOpening" => {
                let mut dialog = super::dialogs::describe_dialog(&value["params"]);
                let policy = self.dialog_policy.clone();
                if let Some((accept, prompt)) = policy.decide(dialog["type"].as_str().unwrap_or("")) {
                    let mut params = json!({ "accept": accept });
                    if let Some(text) = prompt {
                        params["promptText"] = json!(text);
                    }
                    self.fire("Page.handleJavaScriptDialog", params, &session).await;
                    dialog["handled"] = json!(if accept { "accepted" } else { "dismissed" });
                    self.dialogs.push(dialog);
                } else {
                    dialog["handled"] = json!("pending");
                    self.dialogs.push(dialog.clone());
                    return Err(McpToolError::coded(
                        code::DIALOG_OPEN,
                        "A JavaScript dialog is open on the page; answer it with mz_browser_dialog",
                    )
                    .with_details(json!({ "dialog": dialog })));
                }
            }
            _ => {}
        }
        if method.starts_with("Page.") || method.starts_with("Input.") {
            if self.events.len() >= MAX_EVENTS {
                self.events.pop_front();
            }
            self.events.push_back(value);
        }
        Ok(())
    }

    pub async fn send_with_timeout(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        limit: Duration,
    ) -> Result<Value, McpToolError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session_id) = session_id {
            message["sessionId"] = json!(session_id);
        }
        self.socket
            .send(Message::text(message.to_string()))
            .await
            .map_err(|_| err(code::SEND_FAILED))?;
        let method_name = method.to_string();
        let wait = async {
            loop {
                let value = self.next_message().await?;
                match value.get("id").and_then(Value::as_u64) {
                    Some(reply) if reply == id => {
                        return match value.get("error") {
                            Some(error) => Err(command_error(&method_name, error)),
                            None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
                        };
                    }
                    Some(_) => {} // stale reply of an earlier timed-out request
                    None => self.on_event(value).await?,
                }
            }
        };
        tokio::time::timeout(limit, wait)
            .await
            .map_err(|_| McpToolError::upstream(format!("{}: {method_name}", code::COMMAND_TIMEOUT)))?
    }

    /// Fork 新增（NEW-04）：发命令，最多等 `limit` 看回复；没等到返回 `Ok(None)`，不算失败。
    /// `wait: "none"` 的导航用：Page.navigate 要等服务器响应头才回复，这里不等。
    /// 晚到的回复由之后的命令 / 等事件按过期回复丢弃（id 不匹配），连接照常可用。
    pub async fn send_briefly(
        &mut self,
        method: &str,
        params: Value,
        session_id: &str,
        limit: Duration,
    ) -> Result<Option<Value>, McpToolError> {
        let id = self.next_id;
        self.next_id += 1;
        let message = json!({ "id": id, "method": method, "params": params, "sessionId": session_id });
        self.socket
            .send(Message::text(message.to_string()))
            .await
            .map_err(|_| err(code::SEND_FAILED))?;
        let method_name = method.to_string();
        let wait = async {
            loop {
                let value = self.next_message().await?;
                match value.get("id").and_then(Value::as_u64) {
                    Some(reply) if reply == id => {
                        return match value.get("error") {
                            Some(error) => Err(command_error(&method_name, error)),
                            None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
                        };
                    }
                    Some(_) => {}
                    None => self.on_event(value).await?,
                }
            }
        };
        match tokio::time::timeout(limit, wait).await {
            Ok(reply) => reply.map(Some),
            Err(_) => Ok(None),
        }
    }

    async fn next_message(&mut self) -> Result<Value, McpToolError> {
        while let Some(frame) = self.socket.next().await {
            let frame = frame.map_err(|_| err(code::CONNECTION_CLOSED))?;
            let Message::Text(text) = frame else {
                if matches!(frame, Message::Close(_)) {
                    return Err(err(code::CONNECTION_CLOSED));
                }
                continue;
            };
            if let Ok(value) = serde_json::from_str::<Value>(&text) {
                return Ok(value);
            } // ignore malformed, non-protocol messages
        }
        Err(err(code::CONNECTION_CLOSED))
    }

    /// Fork 新增：等某个会话的事件，`pick` 返回 true 的第一条（先查已缓存的）。超时返回 None。
    pub async fn wait_event(
        &mut self,
        session_id: &str,
        limit: Duration,
        pick: impl Fn(&Value) -> bool,
    ) -> Result<Option<Value>, McpToolError> {
        let matches = |e: &Value| e.get("sessionId").and_then(Value::as_str) == Some(session_id) && pick(e);
        if let Some(found) = self.events.iter().find(|e| matches(e)).cloned() {
            return Ok(Some(found));
        }
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            let Ok(next) = tokio::time::timeout(remaining, self.next_message()).await else {
                return Ok(None);
            };
            let value = next?;
            if value.get("id").is_some() {
                continue;
            }
            let hit = matches(&value);
            self.on_event(value.clone()).await?;
            if hit {
                return Ok(Some(value));
            }
        }
    }

    /// Detach only; never closes the browser or a target.
    pub async fn close(mut self) {
        let _ = self.socket.close(None).await;
    }
}

/// CDP 返回的错误：带上命令名和浏览器给的原因（不含页面内容）。
fn command_error(method: &str, error: &Value) -> McpToolError {
    let reason = error.get("message").and_then(Value::as_str).unwrap_or("");
    if reason.is_empty() {
        McpToolError::upstream(format!("{}: {method}", code::COMMAND_FAILED))
    } else {
        McpToolError::upstream(format!("{}: {method}: {}", code::COMMAND_FAILED, truncate(reason, 200)))
    }
}

pub(super) struct PageInfo {
    pub(super) target_id: String,
    pub(super) title: String,
    pub(super) url: String,
}

/// 浏览器里所有标签页（page 类型的目标）。
pub(super) async fn page_targets(conn: &mut CdpConnection) -> Result<Vec<PageInfo>, McpToolError> {
    let result = conn.send("Target.getTargets", json!({}), None).await?;
    let infos = result.get("targetInfos").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok(infos
        .iter()
        .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
        .filter_map(|t| {
            Some(PageInfo {
                target_id: t.get("targetId").and_then(Value::as_str)?.to_string(),
                title: t.get("title").and_then(Value::as_str).unwrap_or("").to_string(),
                url: t.get("url").and_then(Value::as_str)?.to_string(),
            })
        })
        .collect())
}

/// Plain web pages and blank tabs (Fork 修改：空白页也算，下载后留下的空白页可以导航、关闭).
pub(super) async fn authorized_pages(
    conn: &mut CdpConnection,
    origins: &[String],
) -> Result<Vec<PageInfo>, McpToolError> {
    Ok(page_targets(conn)
        .await?
        .into_iter()
        .filter(|p| page_url_in_scope(&p.url, origins))
        .collect())
}

/// Fork 新增：按 page_id 找标签页，区分「不存在」和「不是普通网页」。
pub(super) async fn find_page(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
) -> Result<PageInfo, McpToolError> {
    let page = page_targets(conn)
        .await?
        .into_iter()
        .find(|p| p.target_id == page_id)
        .ok_or_else(|| err(code::PAGE_NOT_FOUND))?;
    if page_url_in_scope(&page.url, origins) {
        return Ok(page);
    }
    if authorized_url(&page.url, &[]) {
        return Err(err(code::PAGE_NOT_AUTHORIZED));
    }
    Err(err(code::PAGE_NOT_PLAIN))
}

/// Every frame in the tree must be a plain web page (and match the optional site list).
/// Fork 修改：主框架也可以是空白页或 Chromium 的网络错误页（可读、可继续导航）。
pub(super) fn assert_frames(tree: &Value, origins: &[String]) -> Result<(), McpToolError> {
    let url = tree
        .get("frame")
        .and_then(|f| f.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !(authorized_url(url, origins) || is_blank_url(url) || is_error_page_url(url)) {
        return Err(err(code::PAGE_NOT_PLAIN));
    }
    assert_child_frames(tree, origins)
}

/// 主框架的地址：错误页给出原本要打开的地址，再加上片段。返回 (地址, 是否错误页)。
pub(super) fn main_frame_url(tree: &Value) -> (String, bool) {
    let frame = tree.get("frameTree").and_then(|t| t.get("frame")).unwrap_or(&Value::Null);
    let url = frame.get("url").and_then(Value::as_str).unwrap_or("");
    if is_error_page_url(url) {
        let target = frame.get("unreachableUrl").and_then(Value::as_str).unwrap_or(url);
        return (target.to_string(), true);
    }
    let fragment = frame.get("urlFragment").and_then(Value::as_str).unwrap_or("");
    (format!("{url}{fragment}"), false)
}

fn assert_child_frames(tree: &Value, origins: &[String]) -> Result<(), McpToolError> {
    for child in tree.get("childFrames").and_then(Value::as_array).into_iter().flatten() {
        let url = child.get("frame").and_then(|f| f.get("url")).and_then(Value::as_str).unwrap_or("");
        if !authorized_child_frame_url(url, origins) {
            return Err(err(code::FRAME_NOT_AUTHORIZED));
        }
        assert_child_frames(child, origins)?;
    }
    Ok(())
}

/// Fork 新增：iframe 除了 http(s) 页面，还允许页面自己生成的 about:blank / about:srcdoc /
/// data: / blob: 框架（广告位、检测站常见），它们继承父页面，不会是 file:// 或 chrome:// 页面。
/// 之前一律拒绝，browserleaks 这类站整页读不了（FRAME_ORIGIN_NOT_AUTHORIZED）。
pub fn authorized_child_frame_url(value: &str, origins: &[String]) -> bool {
    let value = value.trim();
    value.is_empty()
        || value.starts_with("about:")
        || value.starts_with("data:")
        || value.starts_with("blob:")
        || is_error_page_url(value)
        || authorized_url(value, origins)
}

pub async fn list_tabs(conn: &mut CdpConnection, origins: &[String]) -> Result<Value, McpToolError> {
    let pages = authorized_pages(conn, origins).await?;
    Ok(json!({
        "pages": pages.iter().take(MAX_TABS).map(|p| {
            let mut entry = json!({
                "pageId": p.target_id,
                "title": truncate(&p.title, 256),
                "url": public_url(&p.url),
            });
            if is_blank_url(&p.url) {
                entry["blank"] = json!(true);
            }
            entry
        }).collect::<Vec<_>>()
    }))
}

/// Fork 新增：快照参数（分页、深度、坐标）。
#[derive(Debug, Clone)]
pub struct SnapshotOptions {
    pub offset: usize,
    pub limit: usize,
    /// 无障碍树深度（Accessibility.getFullAXTree 的 depth）
    pub depth: u32,
    /// 附带每个节点在视口里的位置（CSS 像素 [x, y, 宽, 高]），给 mz_browser_click_at 用
    pub include_bounds: bool,
    /// 是否读取 iframe（翻页时可以关掉）
    pub include_frames: bool,
}

impl Default for SnapshotOptions {
    fn default() -> Self {
        Self { offset: 0, limit: MAX_SNAPSHOT_NODES, depth: 8, include_bounds: false, include_frames: true }
    }
}

pub async fn snapshot(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
) -> Result<Value, McpToolError> {
    snapshot_with(conn, origins, page_id, &SnapshotOptions::default()).await
}

pub async fn snapshot_with(
    conn: &mut CdpConnection,
    origins: &[String],
    page_id: &str,
    options: &SnapshotOptions,
) -> Result<Value, McpToolError> {
    let page = find_page(conn, origins, page_id).await?;
    let attached = conn
        .send("Target.attachToTarget", json!({ "targetId": page.target_id, "flatten": true }), None)
        .await?;
    let session = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or_else(|| err(code::COMMAND_FAILED))?
        .to_string();
    conn.send("Page.enable", json!({}), Some(&session)).await?;
    let tree = conn.send("Page.getFrameTree", json!({}), Some(&session)).await?;
    assert_frames(tree.get("frameTree").unwrap_or(&Value::Null), origins)?;
    let secrets = secret_backend_ids(conn, &session).await?;
    let ax = conn
        .send("Accessibility.getFullAXTree", json!({ "depth": options.depth }), Some(&session))
        .await?;
    let final_info = conn
        .send("Target.getTargetInfo", json!({ "targetId": page.target_id }), None)
        .await?;
    let tree = conn.send("Page.getFrameTree", json!({}), Some(&session)).await?;
    assert_frames(tree.get("frameTree").unwrap_or(&Value::Null), origins)?;
    let final_url = final_info
        .get("targetInfo")
        .and_then(|t| t.get("url"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if conn.session_changed(&session) || !page_url_in_scope(final_url, origins) || final_url != page.url {
        return Err(err(code::PAGE_CHANGED));
    }
    let (frame_url, error_page) = main_frame_url(&tree);
    let nodes = ax.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
    let full = conn.full_access;
    let mut frames = Vec::new();
    if options.include_frames {
        for frame in child_frames(conn, origins, &session, &tree).await {
            // iframe 读不到（刚被移除、还在加载）就跳过，不影响主页面
            let Ok((_, frame_nodes, frame_secrets)) = frame_ax(conn, &session, &frame, &secrets).await else {
                continue;
            };
            let (frame_entries, frame_total) = outline(&frame_nodes, full, &frame_secrets, 0, MAX_SNAPSHOT_NODES);
            frames.push(json!({
                "frameId": frame.frame_id,
                "url": public_url(&frame.url),
                "crossOrigin": frame.oopif,
                "nodes": prefix_ids(frame_entries, &frame.frame_id),
                "truncated": frame_total > MAX_SNAPSHOT_NODES,
            }));
        }
    }
    let limit = options.limit.clamp(1, MAX_SNAPSHOT_LIMIT);
    let (mut entries, total) = outline(&nodes, full, &secrets, options.offset, limit);
    if options.include_bounds {
        add_bounds(conn, &session, &nodes, &mut entries).await;
    }
    let shown = entries.len();
    let mut out = json!({
        "pageId": page.target_id,
        "url": public_url(if error_page { &frame_url } else { final_url }),
        "nodes": entries,
        "totalNodes": total,
        "offset": options.offset,
        "truncated": options.offset + shown < total,
        "frames": frames,
    });
    if options.offset + shown < total {
        out["nextOffset"] = json!(options.offset + shown);
    }
    if error_page {
        // Chromium 的错误页（无法访问、证书错误等）：可读，可以继续导航到别处
        out["errorPage"] = json!(true);
    }
    if is_blank_url(final_url) {
        out["blank"] = json!(true);
    }
    Ok(out)
}

/// Fork 新增：用 DOMSnapshot 一次取主文档里所有元素的位置，换算成视口坐标。
async fn add_bounds(conn: &mut CdpConnection, session: &str, nodes: &[Value], entries: &mut [Value]) {
    let Ok(snapshot) = conn
        .send("DOMSnapshot.captureSnapshot", json!({ "computedStyles": [] }), Some(session))
        .await
    else {
        return;
    };
    let Some(document) = snapshot.get("documents").and_then(Value::as_array).and_then(|d| d.first()) else {
        return;
    };
    let backend_ids = document["nodes"]["backendNodeId"].as_array().cloned().unwrap_or_default();
    let scroll_x = document.get("scrollOffsetX").and_then(Value::as_f64).unwrap_or(0.0);
    let scroll_y = document.get("scrollOffsetY").and_then(Value::as_f64).unwrap_or(0.0);
    let mut by_backend: HashMap<u64, [f64; 4]> = HashMap::new();
    let indexes = document["layout"]["nodeIndex"].as_array().cloned().unwrap_or_default();
    let bounds = document["layout"]["bounds"].as_array().cloned().unwrap_or_default();
    for (index, rect) in indexes.iter().zip(bounds.iter()) {
        let (Some(index), Some(rect)) = (index.as_u64(), rect.as_array()) else { continue };
        let Some(backend) = backend_ids.get(index as usize).and_then(Value::as_u64) else { continue };
        let r: Vec<f64> = rect.iter().filter_map(Value::as_f64).collect();
        if r.len() == 4 {
            by_backend.entry(backend).or_insert([r[0] - scroll_x, r[1] - scroll_y, r[2], r[3]]);
        }
    }
    let backend_of: HashMap<String, u64> = nodes
        .iter()
        .filter_map(|n| Some((node_id(n)?, n.get("backendDOMNodeId")?.as_u64()?)))
        .collect();
    for entry in entries.iter_mut() {
        let id = entry["id"].as_str().unwrap_or("").to_string();
        if let Some(rect) = backend_of.get(&id).and_then(|b| by_backend.get(b)) {
            entry["bounds"] = json!(rect.iter().map(|v| (v * 10.0).round() / 10.0).collect::<Vec<_>>());
        }
    }
}

/// Fork 新增：页面里的 iframe 也进快照，包括跨域 iframe（站点隔离下是独立的 OOPIF 目标，
/// 例如 hCaptcha / reCAPTCHA 的复选框和挑战框）。元素 id 写成 `<frameId>:<节点 id>`，
/// 点击、输入工具按这个前缀找到对应的 iframe。
pub const MAX_FRAMES: usize = 8;

#[derive(Debug, Clone)]
pub(super) struct FrameRef {
    pub frame_id: String,
    pub url: String,
    /// 跨进程 iframe（有自己的 CDP 目标）
    pub oopif: bool,
}

/// 页面里能读的 iframe：同进程的来自页面 frame 树，跨进程的来自 iframe 目标，
/// 并用 DOM.getFrameOwner 确认它确实挂在这个页面上。只收 http(s) 页面。
pub(super) async fn child_frames(
    conn: &mut CdpConnection,
    origins: &[String],
    session: &str,
    tree: &Value,
) -> Vec<FrameRef> {
    let mut frames: Vec<FrameRef> = Vec::new();
    fn walk(node: &Value, origins: &[String], out: &mut Vec<FrameRef>) {
        for child in node.get("childFrames").and_then(Value::as_array).into_iter().flatten() {
            let frame = child.get("frame").unwrap_or(&Value::Null);
            let id = frame.get("id").and_then(Value::as_str).unwrap_or("");
            let url = frame.get("url").and_then(Value::as_str).unwrap_or("");
            if !id.is_empty() && authorized_url(url, origins) {
                out.push(FrameRef { frame_id: id.to_string(), url: url.to_string(), oopif: false });
            }
            walk(child, origins, out);
        }
    }
    walk(tree.get("frameTree").unwrap_or(&Value::Null), origins, &mut frames);
    let _ = conn.send("DOM.enable", json!({}), Some(session)).await;
    if let Ok(targets) = conn.send("Target.getTargets", json!({}), None).await {
        for target in targets.get("targetInfos").and_then(Value::as_array).cloned().unwrap_or_default() {
            if target.get("type").and_then(Value::as_str) != Some("iframe") {
                continue;
            }
            let (Some(id), Some(url)) = (
                target.get("targetId").and_then(Value::as_str),
                target.get("url").and_then(Value::as_str),
            ) else {
                continue;
            };
            if !authorized_url(url, origins) {
                continue;
            }
            // 跨进程 iframe 的目标 id 就是它的 frame id；不属于这个页面时这里会失败
            if conn.send("DOM.getFrameOwner", json!({ "frameId": id }), Some(session)).await.is_err() {
                continue;
            }
            frames.retain(|f| f.frame_id != id);
            frames.push(FrameRef { frame_id: id.to_string(), url: url.to_string(), oopif: true });
        }
    }
    frames.truncate(MAX_FRAMES);
    frames
}

/// 读一个 iframe 的无障碍树。返回 (执行会话, 节点, 敏感字段)；跨进程 iframe 会新附加一个会话。
pub(super) async fn frame_ax(
    conn: &mut CdpConnection,
    session: &str,
    frame: &FrameRef,
    page_secrets: &HashSet<u64>,
) -> Result<(String, Vec<Value>, HashSet<u64>), McpToolError> {
    let (exec, params, secrets) = if frame.oopif {
        let attached = conn
            .send("Target.attachToTarget", json!({ "targetId": frame.frame_id, "flatten": true }), None)
            .await?;
        let exec = attached
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| err(code::COMMAND_FAILED))?
            .to_string();
        let secrets = secret_backend_ids(conn, &exec).await?;
        (exec, json!({ "depth": 8 }), secrets)
    } else {
        (session.to_string(), json!({ "depth": 8, "frameId": frame.frame_id }), page_secrets.clone())
    };
    let ax = conn.send("Accessibility.getFullAXTree", params, Some(&exec)).await?;
    let nodes = ax.get("nodes").and_then(Value::as_array).cloned().unwrap_or_default();
    Ok((exec, nodes, secrets))
}

/// `<frameId>:<节点 id>` 拆成 (frame, 节点)；主页面元素没有前缀。
pub fn split_frame_node(id: &str) -> (Option<&str>, &str) {
    match id.split_once(':') {
        Some((frame, node)) if !frame.is_empty() && !node.is_empty() => (Some(frame), node),
        _ => (None, id),
    }
}

fn prefix_ids(mut entries: Vec<Value>, frame_id: &str) -> Vec<Value> {
    let prefixed = |v: &Value| json!(format!("{frame_id}:{}", v.as_str().unwrap_or("")));
    for entry in &mut entries {
        if let Some(id) = entry.get("id") {
            entry["id"] = prefixed(id);
        }
        if let Some(children) = entry.get("children").and_then(Value::as_array) {
            entry["children"] = Value::Array(children.iter().map(prefixed).collect());
        }
    }
    entries
}

/// Connects, runs `tabs` (when `page_id` is `None`) or `snapshot`, then detaches.
pub async fn read(
    endpoint: &str,
    origins: &[String],
    page_id: Option<&str>,
    full_access: bool,
    options: &SnapshotOptions,
    dialog_policy: super::dialogs::DialogPolicy,
) -> Result<Value, McpToolError> {
    let mut conn = CdpConnection::connect(endpoint)
        .await?
        .with_full_access(full_access)
        .with_dialog_policy(dialog_policy);
    let result = match page_id {
        None => list_tabs(&mut conn, origins).await,
        Some(page_id) => snapshot_with(&mut conn, origins, page_id, options).await,
    };
    conn.close().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;
    use tokio_tungstenite::accept_async;

    fn origins() -> Vec<String> {
        vec!["https://example.com".into()]
    }

    #[test]
    fn endpoint_policy_only_allows_local_kernel_browser_sockets() {
        assert!(validate_endpoint("ws://127.0.0.1:29200/devtools/browser/abc-123").is_ok());
        assert!(validate_endpoint("ws://127.0.0.1:29200/devtools/browser/abc?mz_token=ab12").is_ok());
        for bad in [
            "ws://localhost:29200/devtools/browser/abc",
            "ws://127.0.0.1:29199/devtools/browser/abc",
            "ws://127.0.0.1:29500/devtools/browser/abc",
            "ws://127.0.0.1/devtools/browser/abc",
            "wss://127.0.0.1:29200/devtools/browser/abc",
            "ws://user@127.0.0.1:29200/devtools/browser/abc",
            "ws://127.0.0.1:29200/devtools/page/abc",
            "ws://127.0.0.1:29200/devtools/browser/",
            "ws://127.0.0.1:29200/devtools/browser/abc?x=1",
            "ws://127.0.0.1:29200/devtools/browser/abc?mz_token=",
            "ws://127.0.0.1:29200/devtools/browser/abc?mz_token=ab&x=1",
            "ws://127.0.0.1:29200/devtools/browser/a/b",
        ] {
            assert!(validate_endpoint(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn without_a_site_list_only_plain_web_pages_are_in_scope() {
        let any: Vec<String> = vec![];
        assert!(authorized_url("https://mail.example.com/inbox?x=1", &any));
        assert!(authorized_url("http://127.0.0.1:3000/", &any));
        for bad in [
            "file:///c:/windows/win.ini",
            "chrome://settings/",
            "devtools://devtools/bundled/inspector.html",
            "chrome-extension://abc/page.html",
            "about:blank",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://user:pw@example.com/",
        ] {
            assert!(!authorized_url(bad, &any), "{bad}");
        }
    }

    #[test]
    fn url_policy_is_exact_origin_without_credentials() {
        let o = origins();
        assert!(authorized_url("https://example.com/a?b=1", &o));
        assert!(!authorized_url("http://example.com/", &o));
        assert!(!authorized_url("https://example.com.evil.net/", &o));
        assert!(!authorized_url("https://user:pw@example.com/", &o));
        assert!(!authorized_url("file:///c:/x", &o));
        assert!(!authorized_url("not a url", &o));
        // Fork 修改：保留查询串和片段，去掉账号密码
        assert_eq!(public_url("https://example.com/a/b?token=1#x"), "https://example.com/a/b?token=1#x");
        assert_eq!(public_url("https://u:p@example.com/"), "https://example.com/");
    }

    #[test]
    fn snapshot_hides_editable_values_and_password_subtrees() {
        let nodes = vec![
            json!({"nodeId":"1","role":{"value":"WebArea"},"name":{"value":"Login"},"childIds":["2","3","5"]}),
            json!({"nodeId":"2","role":{"value":"textbox"},"name":{"value":"alice@example.com"},"childIds":["4"]}),
            json!({"nodeId":"3","role":{"value":"textbox"},"name":{"value":"secret"},
                   "properties":[{"name":"protected","value":{"value":true}}],"childIds":[]}),
            json!({"nodeId":"4","role":{"value":"StaticText"},"name":{"value":"typed-value"}}),
            json!({"nodeId":"5","role":{"value":"button"},"name":{"value":"Sign in"},"ignored":false}),
            json!({"nodeId":"6","role":{"value":"none"},"name":{"value":"hidden"},"ignored":true}),
        ];
        let out = summarize_nodes(&nodes);
        let text = serde_json::to_string(&out).unwrap();
        assert!(!text.contains("alice@example.com") && !text.contains("secret"));
        assert!(!text.contains("typed-value") && !text.contains("hidden"));
        assert!(text.contains("[editable field]") && text.contains("Sign in"));
        // the password node and the editable field's child are not offered as children either
        assert_eq!(out[0]["children"], json!(["2", "5"]));
        // the password node itself is removed entirely
        assert!(out.iter().all(|n| n["id"] != "3"));
    }

    #[test]
    fn full_access_snapshot_shows_fields_and_marks_passwords() {
        let nodes = vec![
            json!({"nodeId":"1","role":{"value":"WebArea"},"name":{"value":"Login"},"childIds":["2","3"]}),
            json!({"nodeId":"2","role":{"value":"textbox"},"name":{"value":"Email"},"backendDOMNodeId":22,
                   "value":{"value":"alice@example.com"},"childIds":[]}),
            json!({"nodeId":"3","role":{"value":"textbox"},"name":{"value":"Password"},"backendDOMNodeId":23,
                   "childIds":[]}),
        ];
        let secrets: HashSet<u64> = [23].into_iter().collect();
        let out = summarize_nodes_with(&nodes, true, &secrets);
        assert_eq!(out.len(), 3);
        assert_eq!(out[1]["name"], "Email");
        assert_eq!(out[1]["value"], "alice@example.com");
        assert!(out[1].get("protected").is_none());
        assert_eq!(out[2]["protected"], true);
        assert_eq!(out[0]["children"], json!(["2", "3"]));
        // the default view of the same tree hides the fields, and the password node entirely
        let hidden = summarize_nodes_with(&nodes, false, &secrets);
        let text = serde_json::to_string(&hidden).unwrap();
        assert!(!text.contains("alice@example.com") && !text.contains("Password") && !text.contains("Email"));
        assert!(hidden.iter().all(|n| n["id"] != "3"));
    }

    #[test]
    fn secrets_are_found_in_the_dom_including_frames_and_shadow_roots() {
        let root = json!({"nodeName":"#document","backendNodeId":1,"children":[
            {"nodeName":"HTML","backendNodeId":2,"children":[
                {"nodeName":"INPUT","backendNodeId":10,"attributes":["type","text","name","q"]},
                {"nodeName":"input","backendNodeId":11,"attributes":["TYPE"," Password "]},
                {"nodeName":"INPUT","backendNodeId":12,"attributes":["type","text","autocomplete","section-x new-password"]},
                {"nodeName":"INPUT","backendNodeId":13,"attributes":["autocomplete","one-time-code"]},
                {"nodeName":"INPUT","backendNodeId":14,"attributes":["autocomplete","email"]},
                {"nodeName":"IFRAME","backendNodeId":15,"contentDocument":{"nodeName":"#document","backendNodeId":16,
                    "children":[{"nodeName":"INPUT","backendNodeId":17,"attributes":["type","password"]}]}},
                {"nodeName":"DIV","backendNodeId":18,"shadowRoots":[{"nodeName":"#document-fragment","backendNodeId":19,
                    "children":[{"nodeName":"INPUT","backendNodeId":20,"attributes":["type","password"]}]}]},
                {"nodeName":"TEXTAREA","backendNodeId":21,"attributes":["type","password"]}
            ]}]});
        let mut found = HashSet::new();
        collect_secret_inputs(&root, &mut found);
        let mut ids: Vec<u64> = found.into_iter().collect();
        ids.sort();
        assert_eq!(ids, vec![11, 12, 13, 17, 20]);
    }

    #[test]
    fn secret_nodes_and_their_subtree_are_blocked_without_any_protected_property() {
        // real accessibility trees never carry a `protected` property; the DOM tells us instead
        let nodes = vec![
            json!({"nodeId":"1","role":{"value":"WebArea"},"childIds":["2"]}),
            json!({"nodeId":"2","role":{"value":"textbox"},"backendDOMNodeId":42,"childIds":["3"]}),
            json!({"nodeId":"3","role":{"value":"generic"},"name":{"value":"bullets"},"childIds":[]}),
        ];
        let secrets: HashSet<u64> = [42].into_iter().collect();
        let blocked = blocked_ids(&nodes, &secrets);
        assert!(blocked.contains("2") && blocked.contains("3") && !blocked.contains("1"));
    }

    #[test]
    fn snapshot_exposes_control_states_from_the_accessibility_tree() {
        let nodes = vec![
            json!({"nodeId":"1","role":{"value":"checkbox"},"name":{"value":"Check me"},
                   "properties":[{"name":"checked","value":{"type":"tristate","value":"true"}},
                                 {"name":"focusable","value":{"type":"booleanOrUndefined","value":true}}]}),
            json!({"nodeId":"2","role":{"value":"textbox"},"name":{"value":"x"},
                   "properties":[{"name":"disabled","value":{"type":"boolean","value":true}},
                                 {"name":"readonly","value":{"type":"boolean","value":false}}]}),
            json!({"nodeId":"3","role":{"value":"radio"},"name":{"value":"r"},
                   "properties":[{"name":"checked","value":{"type":"tristate","value":"false"}}]}),
            json!({"nodeId":"4","role":{"value":"checkbox"},"name":{"value":"m"},
                   "properties":[{"name":"checked","value":{"type":"tristate","value":"mixed"}},
                                 {"name":"expanded","value":{"type":"booleanOrUndefined","value":false}}]}),
        ];
        let out = summarize_nodes(&nodes);
        assert_eq!(out[0]["checked"], true);
        assert!(out[0].get("focusable").is_none());
        assert_eq!(out[1]["disabled"], true);
        assert!(out[1].get("readonly").is_none());
        assert_eq!(out[2]["checked"], false);
        assert_eq!(out[3]["checked"], "mixed");
        assert_eq!(out[3]["expanded"], false);
    }

    #[test]
    fn snapshot_pages_through_large_trees() {
        let nodes: Vec<Value> = (0..1200)
            .map(|i| json!({"nodeId": i.to_string(), "role": {"value": "x"}, "name": {"value": "n"}}))
            .collect();
        let (first, total) = outline(&nodes, false, &HashSet::new(), 0, 400);
        assert_eq!((first.len(), total), (400, 1200));
        let (last, _) = outline(&nodes, false, &HashSet::new(), 1000, 400);
        assert_eq!(last.len(), 200);
        assert_eq!(last[0]["id"], "1000");
        let (capped, _) = outline(&nodes, false, &HashSet::new(), 0, 5000);
        assert_eq!(capped.len(), MAX_SNAPSHOT_LIMIT);
    }

    #[test]
    fn error_and_blank_pages_are_in_scope_but_internal_pages_are_not() {
        assert!(page_url_in_scope("about:blank", &[]));
        assert!(!page_url_in_scope("chrome://settings/", &[]));
        let tree = json!({"frame":{"url":"chrome-error://chromewebdata/","unreachableUrl":"http://127.0.0.1:1/"}});
        assert!(assert_frames(&tree, &[]).is_ok());
        assert_eq!(main_frame_url(&json!({"frameTree": tree})), ("http://127.0.0.1:1/".to_string(), true));
        let internal = json!({"frame":{"url":"chrome://settings/"}});
        assert!(matches!(assert_frames(&internal, &[]), Err(McpToolError::Upstream(m)) if m == code::PAGE_NOT_PLAIN));
        let normal = json!({"frameTree":{"frame":{"url":"https://a.example/p?q=1","urlFragment":"#x"}}});
        assert_eq!(main_frame_url(&normal), ("https://a.example/p?q=1#x".to_string(), false));
    }

    #[test]
    fn snapshot_is_bounded() {
        let nodes: Vec<Value> = (0..500)
            .map(|i| json!({"nodeId": i.to_string(), "role": {"value": "x"}, "name": {"value": "n".repeat(900)}}))
            .collect();
        let out = summarize_nodes(&nodes);
        assert_eq!(out.len(), MAX_SNAPSHOT_NODES);
        assert_eq!(out[0]["name"].as_str().unwrap().chars().count(), 300);
    }

    /// A scripted fake kernel: answers every request by `method` from `replies`.
    async fn fake_kernel(replies: Vec<(&'static str, Value)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                // an unrelated event first, to prove events do not confuse reply matching
                let _ = ws
                    .send(Message::text(json!({"method":"Other.event","params":{}}).to_string()))
                    .await;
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
        format!("ws://127.0.0.1:{port}/devtools/browser/test")
    }

    #[tokio::test]
    async fn tabs_only_lists_authorized_pages_and_keeps_queries() {
        let url = fake_kernel(vec![(
            "Target.getTargets",
            json!({"targetInfos":[
                {"targetId":"A","type":"page","title":"ok","url":"https://example.com/p?token=1"},
                {"targetId":"B","type":"page","title":"other","url":"https://evil.example/"},
                {"targetId":"C","type":"service_worker","title":"sw","url":"https://example.com/sw.js"},
            ]}),
        )])
        .await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        let tabs = list_tabs(&mut conn, &origins()).await.unwrap();
        assert_eq!(tabs["pages"].as_array().unwrap().len(), 1);
        assert_eq!(tabs["pages"][0]["pageId"], "A");
        assert_eq!(tabs["pages"][0]["url"], "https://example.com/p?token=1");
    }

    #[tokio::test]
    async fn snapshot_refuses_unauthorized_pages_and_foreign_frames() {
        let targets = json!({"targetInfos":[
            {"targetId":"A","type":"page","title":"ok","url":"https://example.com/"}]});
        let url = fake_kernel(vec![("Target.getTargets", targets.clone())]).await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        let denied = snapshot(&mut conn, &origins(), "NOPE").await;
        assert!(matches!(denied, Err(McpToolError::Upstream(m)) if m == code::PAGE_NOT_FOUND));

        let url = fake_kernel(vec![
            ("Target.getTargets", targets),
            ("Target.attachToTarget", json!({"sessionId":"S"})),
            ("DOM.getDocument", json!({"root":{"nodeName":"#document","backendNodeId":1,"children":[]}})),
            (
                "Page.getFrameTree",
                json!({"frameTree":{"frame":{"url":"https://example.com/"},
                       "childFrames":[{"frame":{"url":"https://ads.evil.example/"}}]}}),
            ),
        ])
        .await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        let denied = snapshot(&mut conn, &origins(), "A").await;
        assert!(matches!(denied, Err(McpToolError::Upstream(m)) if m == code::FRAME_NOT_AUTHORIZED));
    }

    #[test]
    fn frame_node_ids_carry_the_frame() {
        assert_eq!(split_frame_node("ABC:12"), (Some("ABC"), "12"));
        assert_eq!(split_frame_node("12"), (None, "12"));
        let out = prefix_ids(vec![json!({"id":"5","children":["6"]})], "F");
        assert_eq!(out[0]["id"], "F:5");
        assert_eq!(out[0]["children"][0], "F:6");
    }

    #[test]
    fn page_generated_iframes_are_allowed() {
        assert!(authorized_child_frame_url("about:blank", &[]));
        assert!(authorized_child_frame_url("about:srcdoc", &[]));
        assert!(authorized_child_frame_url("blob:https://example.com/1", &[]));
        assert!(authorized_child_frame_url("", &[]));
        assert!(!authorized_child_frame_url("file:///etc/passwd", &[]));
        assert!(!authorized_child_frame_url("chrome://settings", &[]));
    }

    #[tokio::test]
    async fn snapshot_returns_outline_when_page_is_stable() {
        let url = fake_kernel(vec![
            (
                "Target.getTargets",
                json!({"targetInfos":[{"targetId":"A","type":"page","title":"t","url":"https://example.com/x"}]}),
            ),
            ("Target.attachToTarget", json!({"sessionId":"S"})),
            ("DOM.getDocument", json!({"root":{"nodeName":"#document","backendNodeId":1,"children":[]}})),
            (
                "Page.getFrameTree",
                json!({"frameTree":{"frame":{"url":"https://example.com/x"}}}),
            ),
            (
                "Accessibility.getFullAXTree",
                json!({"nodes":[{"nodeId":"1","role":{"value":"heading"},"name":{"value":"Hello"}}]}),
            ),
            (
                "Target.getTargetInfo",
                json!({"targetInfo":{"url":"https://example.com/x"}}),
            ),
        ])
        .await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        let out = snapshot(&mut conn, &origins(), "A").await.unwrap();
        assert_eq!(out["nodes"][0]["name"], "Hello");
        assert_eq!(out["truncated"], false);
        assert_eq!(out["totalNodes"], 1);
        assert_eq!(out["url"], "https://example.com/x");
    }

    #[tokio::test]
    async fn snapshot_fails_with_retry_when_the_page_moved() {
        let url = fake_kernel(vec![
            (
                "Target.getTargets",
                json!({"targetInfos":[{"targetId":"A","type":"page","title":"t","url":"https://example.com/x"}]}),
            ),
            ("Target.attachToTarget", json!({"sessionId":"S"})),
            ("DOM.getDocument", json!({"root":{"nodeName":"#document","backendNodeId":1,"children":[]}})),
            ("Page.getFrameTree", json!({"frameTree":{"frame":{"url":"https://example.com/y"}}})),
            ("Accessibility.getFullAXTree", json!({"nodes":[]})),
            ("Target.getTargetInfo", json!({"targetInfo":{"url":"https://example.com/y"}})),
        ])
        .await;
        let mut conn = CdpConnection::connect_validated(&url).await.unwrap();
        let moved = snapshot(&mut conn, &origins(), "A").await;
        assert!(matches!(moved, Err(McpToolError::Upstream(m)) if m == code::PAGE_CHANGED));
    }
}
