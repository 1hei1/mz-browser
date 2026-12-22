//! Fork 新增：JavaScript 对话框（alert / confirm / prompt / beforeunload）处理。
//!
//! 之前页面弹出对话框后渲染进程被卡住，之后的点击、快照全部超时，只能重启环境。现在：
//! * 每个用过页面工具的环境有一个常驻的「对话框守护」连接：自动附加到所有标签页并打开
//!   Page 域，对话框一出现就按策略处理（默认接受；prompt 用默认值或设置的文字）；
//! * 单次工具调用的连接也会处理它看到的对话框（守护连接断开时兜底）；
//! * 策略可以用 `mz_browser_dialog` 改成「拒绝」或「手动」；手动时对话框保持打开，
//!   工具返回 `DIALOG_OPEN`，由调用方用 `mz_browser_dialog` 接受或拒绝。
//! * 最近处理过的对话框记在内存里，点击 / 快照的结果里会带上（`dialogs` 字段）。
//! * 另外（NEW-04）：`wait: "none"` 的导航提前返回后，守护连接接手取消这个标签页的 HTTP 基本认证框，
//!   直到新文档提交（或 [`AUTH_WATCH`] 到期），和 "load" 一样显示 401 内容。

use std::{
    collections::HashMap,
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{connect_async_with_config, tungstenite::Message};

use super::{cdp, error::McpToolError};

/// 对话框出现时怎么做
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DialogAction {
    #[default]
    Accept,
    Dismiss,
    Manual,
}

impl DialogAction {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "accept" | "auto_accept" => Some(Self::Accept),
            "dismiss" | "auto_dismiss" => Some(Self::Dismiss),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Dismiss => "dismiss",
            Self::Manual => "manual",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DialogPolicy {
    pub action: DialogAction,
    /// 自动接受 prompt 时填的文字；不设置时用页面给的默认值
    pub prompt_text: Option<String>,
}

impl DialogPolicy {
    /// 自动处理时返回 (是否接受, prompt 文字)；手动时返回 None。
    pub fn decide(&self, dialog_type: &str) -> Option<(bool, Option<String>)> {
        match self.action {
            DialogAction::Manual => None,
            DialogAction::Dismiss => Some((false, None)),
            DialogAction::Accept => {
                let prompt = if dialog_type == "prompt" { self.prompt_text.clone() } else { None };
                Some((true, prompt))
            }
        }
    }

    pub fn to_json(&self) -> Value {
        json!({ "policy": self.action.as_str(), "promptText": self.prompt_text })
    }
}

/// `Page.javascriptDialogOpening` 的参数整理成给调用方看的样子（文字截断）。
pub fn describe_dialog(params: &Value) -> Value {
    json!({
        "type": params.get("type").and_then(Value::as_str).unwrap_or(""),
        "message": cdp::truncate(params.get("message").and_then(Value::as_str).unwrap_or(""), 500),
        "defaultPrompt": cdp::truncate(params.get("defaultPrompt").and_then(Value::as_str).unwrap_or(""), 200),
        "url": cdp::public_url(params.get("url").and_then(Value::as_str).unwrap_or("")),
        "at": chrono::Utc::now().to_rfc3339(),
    })
}

const MAX_RECENT: usize = 5;

#[derive(Default)]
struct EnvState {
    policy: DialogPolicy,
    /// 每个标签页最近的对话框（还没在工具结果里报告过的）
    recent: HashMap<String, Vec<Value>>,
    /// 手动策略下还开着的对话框：标签页 → (会话, 对话框)
    pending: HashMap<String, (String, Value)>,
    guard: Option<GuardHandle>,
}

struct GuardHandle {
    endpoint: String,
    alive: Arc<AtomicBool>,
    commands: mpsc::UnboundedSender<GuardCommand>,
}

enum GuardCommand {
    Handle { target_id: String, accept: bool, prompt_text: Option<String>, reply: oneshot::Sender<Result<(), String>> },
    /// Fork 新增（NEW-04）：接手取消某个标签页正在进行的导航的 HTTP 基本认证
    CancelHttpAuth { target_id: String, reply: oneshot::Sender<Result<(), String>> },
}

/// 守护连接替一次导航取消认证框最多多久（导航本身最多等 20 秒）
const AUTH_WATCH: Duration = Duration::from_secs(30);

static ENVS: LazyLock<Mutex<HashMap<String, EnvState>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn with_env<T>(env_uuid: &str, f: impl FnOnce(&mut EnvState) -> T) -> T {
    let mut envs = ENVS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    f(envs.entry(env_uuid.to_string()).or_default())
}

pub fn policy(env_uuid: &str) -> DialogPolicy {
    with_env(env_uuid, |state| state.policy.clone())
}

pub fn set_policy(env_uuid: &str, policy: DialogPolicy) {
    with_env(env_uuid, |state| state.policy = policy);
}

/// 记录一次工具调用里出现的对话框（守护连接可能也记过，按时间去重不重要，最多几条）。
pub fn record(env_uuid: &str, target_id: &str, dialogs: &[Value]) {
    if dialogs.is_empty() {
        return;
    }
    with_env(env_uuid, |state| {
        let list = state.recent.entry(target_id.to_string()).or_default();
        for dialog in dialogs {
            let duplicate = list.iter().any(|d| d["message"] == dialog["message"] && d["type"] == dialog["type"]);
            if !duplicate {
                list.push(dialog.clone());
            }
        }
        let excess = list.len().saturating_sub(MAX_RECENT);
        list.drain(..excess);
    });
}

/// 取走某个标签页还没报告过的对话框
pub fn take_recent(env_uuid: &str, target_id: &str) -> Vec<Value> {
    with_env(env_uuid, |state| state.recent.remove(target_id).unwrap_or_default())
}

/// 手动策略下标签页上还开着的对话框
pub fn pending(env_uuid: &str, target_id: &str) -> Option<Value> {
    with_env(env_uuid, |state| state.pending.get(target_id).map(|(_, d)| d.clone()))
}

pub fn status(env_uuid: &str) -> Value {
    with_env(env_uuid, |state| {
        let pending: Vec<Value> = state
            .pending
            .iter()
            .map(|(target, (_, dialog))| json!({ "pageId": target, "dialog": dialog }))
            .collect();
        let recent: Vec<Value> = state
            .recent
            .iter()
            .map(|(target, dialogs)| json!({ "pageId": target, "dialogs": dialogs }))
            .collect();
        let guard = state.guard.as_ref().is_some_and(|g| g.alive.load(Ordering::SeqCst));
        json!({
            "policy": state.policy.action.as_str(),
            "promptText": state.policy.prompt_text,
            "pending": pending,
            "recent": recent,
            "watching": guard,
        })
    })
}

/// Fork 新增（NEW-04）：给单次连接用的交接函数（见 [`cdp::AuthHandoff`]）
pub fn auth_handoff(env_uuid: &str) -> cdp::AuthHandoff {
    let env = env_uuid.to_string();
    std::sync::Arc::new(move |target_id: String| -> futures::future::BoxFuture<'static, bool> {
        let env = env.clone();
        Box::pin(async move { cancel_http_auth(&env, &target_id).await })
    })
}

/// 让守护连接在这个标签页的下一次文档提交前自动取消 HTTP 基本认证。返回守护连接是否已经接手。
pub async fn cancel_http_auth(env_uuid: &str, target_id: &str) -> bool {
    let sender = with_env(env_uuid, |state| {
        state.guard.as_ref().filter(|g| g.alive.load(Ordering::SeqCst)).map(|g| g.commands.clone())
    });
    let Some(sender) = sender else { return false };
    // 守护连接刚启动 / 标签页刚打开时可能还没附加上，稍等重试几次
    for _ in 0..10 {
        let (reply, wait) = oneshot::channel();
        if sender.send(GuardCommand::CancelHttpAuth { target_id: target_id.to_string(), reply }).is_err() {
            return false;
        }
        match tokio::time::timeout(Duration::from_secs(3), wait).await {
            Ok(Ok(Ok(()))) => return true,
            Ok(Ok(Err(_))) => tokio::time::sleep(Duration::from_millis(100)).await,
            _ => return false,
        }
    }
    false
}

/// 让守护连接接受 / 拒绝某个标签页上开着的对话框。
pub async fn handle(
    env_uuid: &str,
    target_id: &str,
    accept: bool,
    prompt_text: Option<String>,
) -> Result<bool, McpToolError> {
    let sender = with_env(env_uuid, |state| {
        state.guard.as_ref().filter(|g| g.alive.load(Ordering::SeqCst)).map(|g| g.commands.clone())
    });
    let Some(sender) = sender else { return Ok(false) };
    let (reply, wait) = oneshot::channel();
    if sender
        .send(GuardCommand::Handle { target_id: target_id.to_string(), accept, prompt_text, reply })
        .is_err()
    {
        return Ok(false);
    }
    match tokio::time::timeout(Duration::from_secs(5), wait).await {
        Ok(Ok(Ok(()))) => Ok(true),
        Ok(Ok(Err(message))) => Err(McpToolError::coded("NO_DIALOG", message)),
        _ => Ok(false),
    }
}

/// 确保环境有一个对话框守护连接（已有且地址没变就什么都不做）。
pub fn ensure_guard(env_uuid: &str, endpoint: &str) {
    if cdp::validate_endpoint(endpoint).is_err() {
        return;
    }
    let start = with_env(env_uuid, |state| {
        let running = state
            .guard
            .as_ref()
            .is_some_and(|g| g.endpoint == endpoint && g.alive.load(Ordering::SeqCst));
        if running {
            return None;
        }
        let alive = Arc::new(AtomicBool::new(true));
        let (commands, receiver) = mpsc::unbounded_channel();
        state.guard = Some(GuardHandle { endpoint: endpoint.to_string(), alive: alive.clone(), commands });
        state.pending.clear();
        Some((alive, receiver))
    });
    if let Some((alive, receiver)) = start {
        let env = env_uuid.to_string();
        let endpoint = endpoint.to_string();
        tokio::spawn(async move {
            if let Err(error) = run_guard(&env, &endpoint, receiver).await {
                log::info!("MCP dialog guard env={env} stopped: {error}");
            }
            alive.store(false, Ordering::SeqCst);
        });
    }
}

async fn run_guard(
    env_uuid: &str,
    endpoint: &str,
    mut commands: mpsc::UnboundedReceiver<GuardCommand>,
) -> Result<(), String> {
    let (mut socket, _) = tokio::time::timeout(
        Duration::from_secs(5),
        connect_async_with_config(endpoint, None, false),
    )
    .await
    .map_err(|_| "connect timeout".to_string())?
    .map_err(|e| e.to_string())?;
    let mut next_id: u64 = 1;
    let mut send = |method: &str, params: Value, session: Option<&str>| {
        let id = next_id;
        next_id += 1;
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = json!(session);
        }
        (id, Message::text(message.to_string()))
    };
    // 浏览器级自动附加：已有的和以后打开的标签页都会附加上来
    let (_, message) = send(
        "Target.setAutoAttach",
        json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true,
                "filter": [{ "type": "page", "exclude": false }] }),
        None,
    );
    socket.send(message).await.map_err(|e| e.to_string())?;
    let mut sessions: HashMap<String, String> = HashMap::new();
    let mut replies: HashMap<u64, oneshot::Sender<Result<(), String>>> = HashMap::new();
    // 正在替导航取消认证的会话 → 到期时间
    let mut auth_watch: HashMap<String, tokio::time::Instant> = HashMap::new();
    loop {
        let next_expiry = auth_watch.values().min().copied();
        tokio::select! {
            _ = async {
                match next_expiry {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending::<()>().await,
                }
            } => {
                let now = tokio::time::Instant::now();
                let expired: Vec<String> = auth_watch.iter().filter(|(_, at)| **at <= now).map(|(s, _)| s.clone()).collect();
                for session in expired {
                    auth_watch.remove(&session);
                    let (_, message) = send("Fetch.disable", json!({}), Some(&session));
                    socket.send(message).await.map_err(|e| e.to_string())?;
                }
            }
            frame = socket.next() => {
                let Some(frame) = frame else { return Ok(()) };
                let frame = frame.map_err(|e| e.to_string())?;
                let Message::Text(text) = frame else {
                    if matches!(frame, Message::Close(_)) { return Ok(()); }
                    continue;
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                if let Some(id) = value.get("id").and_then(Value::as_u64) {
                    if let Some(reply) = replies.remove(&id) {
                        let result = match value.get("error") {
                            Some(error) => Err(error.get("message").and_then(Value::as_str).unwrap_or("failed").to_string()),
                            None => Ok(()),
                        };
                        let _ = reply.send(result);
                    }
                    continue;
                }
                let method = value.get("method").and_then(Value::as_str).unwrap_or("");
                let params = &value["params"];
                match method {
                    "Target.attachedToTarget" => {
                        let (Some(session), Some(target)) = (
                            params["sessionId"].as_str(),
                            params["targetInfo"]["targetId"].as_str(),
                        ) else { continue };
                        if params["targetInfo"]["type"].as_str() != Some("page") {
                            continue;
                        }
                        sessions.insert(session.to_string(), target.to_string());
                        let (_, message) = send("Page.enable", json!({}), Some(session));
                        socket.send(message).await.map_err(|e| e.to_string())?;
                    }
                    "Fetch.requestPaused" => {
                        // 只为取消认证才拦截，请求本身照常放行
                        let (Some(session), Some(id)) = (value["sessionId"].as_str(), params["requestId"].as_str()) else { continue };
                        let (_, message) = send("Fetch.continueRequest", json!({ "requestId": id }), Some(session));
                        socket.send(message).await.map_err(|e| e.to_string())?;
                    }
                    "Fetch.authRequired" => {
                        let (Some(session), Some(id)) = (value["sessionId"].as_str(), params["requestId"].as_str()) else { continue };
                        // 代理认证交给内核；网站的登录框取消，页面显示 401 内容
                        let proxy = params["authChallenge"]["source"].as_str() == Some("Proxy");
                        let response = if proxy { "Default" } else { "CancelAuth" };
                        let (_, message) = send(
                            "Fetch.continueWithAuth",
                            json!({ "requestId": id, "authChallengeResponse": { "response": response } }),
                            Some(session),
                        );
                        socket.send(message).await.map_err(|e| e.to_string())?;
                    }
                    "Page.frameNavigated" => {
                        // 主框架提交了新文档：这次导航结束，不再拦截
                        let Some(session) = value["sessionId"].as_str() else { continue };
                        if params["frame"].get("parentId").is_none() && auth_watch.remove(session).is_some() {
                            let (_, message) = send("Fetch.disable", json!({}), Some(session));
                            socket.send(message).await.map_err(|e| e.to_string())?;
                        }
                    }
                    "Target.detachedFromTarget" => {
                        if let Some(session) = params["sessionId"].as_str() {
                            auth_watch.remove(session);
                            if let Some(target) = sessions.remove(session) {
                                with_env(env_uuid, |state| {
                                    state.pending.remove(&target);
                                });
                            }
                        }
                    }
                    "Page.javascriptDialogOpening" => {
                        let Some(session) = value["sessionId"].as_str() else { continue };
                        let Some(target) = sessions.get(session).cloned() else { continue };
                        let mut dialog = describe_dialog(params);
                        let policy = policy(env_uuid);
                        match policy.decide(dialog["type"].as_str().unwrap_or("")) {
                            Some((accept, prompt)) => {
                                let mut args = json!({ "accept": accept });
                                if let Some(text) = prompt { args["promptText"] = json!(text); }
                                let (_, message) = send("Page.handleJavaScriptDialog", args, Some(session));
                                socket.send(message).await.map_err(|e| e.to_string())?;
                                dialog["handled"] = json!(if accept { "accepted" } else { "dismissed" });
                                record(env_uuid, &target, &[dialog]);
                            }
                            None => {
                                dialog["handled"] = json!("pending");
                                with_env(env_uuid, |state| {
                                    state.pending.insert(target.clone(), (session.to_string(), dialog));
                                });
                            }
                        }
                    }
                    "Page.javascriptDialogClosed" => {
                        let Some(session) = value["sessionId"].as_str() else { continue };
                        if let Some(target) = sessions.get(session) {
                            let closed = with_env(env_uuid, |state| state.pending.remove(target));
                            if let Some((_, mut dialog)) = closed {
                                dialog["handled"] = json!(if params["result"].as_bool() == Some(true) { "accepted" } else { "dismissed" });
                                record(env_uuid, target, &[dialog]);
                            }
                        }
                    }
                    _ => {}
                }
            }
            command = commands.recv() => {
                let Some(command) = command else { return Ok(()) };
                let (target_id, accept, prompt_text, reply) = match command {
                    GuardCommand::Handle { target_id, accept, prompt_text, reply } => (target_id, accept, prompt_text, reply),
                    GuardCommand::CancelHttpAuth { target_id, reply } => {
                        let Some(session) = sessions.iter().find(|(_, t)| **t == target_id).map(|(s, _)| s.clone()) else {
                            let _ = reply.send(Err("The guard is not attached to this page".into()));
                            continue;
                        };
                        let (id, message) = send(
                            "Fetch.enable",
                            json!({ "patterns": [{ "urlPattern": "*", "resourceType": "Document", "requestStage": "Request" }],
                                    "handleAuthRequests": true }),
                            Some(&session),
                        );
                        replies.insert(id, reply);
                        auth_watch.insert(session, tokio::time::Instant::now() + AUTH_WATCH);
                        socket.send(message).await.map_err(|e| e.to_string())?;
                        continue;
                    }
                };
                let session = with_env(env_uuid, |state| state.pending.get(&target_id).map(|(s, _)| s.clone()))
                    .or_else(|| sessions.iter().find(|(_, t)| **t == target_id).map(|(s, _)| s.clone()));
                let Some(session) = session else {
                    let _ = reply.send(Err("No dialog is open on this page".into()));
                    continue;
                };
                let mut args = json!({ "accept": accept });
                if let Some(text) = prompt_text { args["promptText"] = json!(text); }
                let (id, message) = send("Page.handleJavaScriptDialog", args, Some(&session));
                replies.insert(id, reply);
                socket.send(message).await.map_err(|e| e.to_string())?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policies_decide_how_dialogs_are_answered() {
        let accept = DialogPolicy::default();
        assert_eq!(accept.decide("alert"), Some((true, None)));
        let with_text = DialogPolicy { action: DialogAction::Accept, prompt_text: Some("hi".into()) };
        assert_eq!(with_text.decide("prompt"), Some((true, Some("hi".into()))));
        assert_eq!(with_text.decide("confirm"), Some((true, None)));
        let dismiss = DialogPolicy { action: DialogAction::Dismiss, prompt_text: None };
        assert_eq!(dismiss.decide("beforeunload"), Some((false, None)));
        let manual = DialogPolicy { action: DialogAction::Manual, prompt_text: None };
        assert_eq!(manual.decide("alert"), None);
        assert_eq!(DialogAction::parse(" Manual "), Some(DialogAction::Manual));
        assert_eq!(DialogAction::parse("nope"), None);
    }

    #[test]
    fn recent_dialogs_are_reported_once_and_bounded() {
        let env = "test-env-dialogs";
        for i in 0..8 {
            record(env, "T", &[json!({"type":"alert","message": format!("m{i}")})]);
        }
        let recent = take_recent(env, "T");
        assert_eq!(recent.len(), MAX_RECENT);
        assert_eq!(recent.last().unwrap()["message"], "m7");
        assert!(take_recent(env, "T").is_empty());
    }

    /// Fork 新增（NEW-04 余留 2）：守护连接接手后，取消网站的认证框（代理认证不动）、放行被拦的请求，
    /// 主框架提交新文档后关掉拦截；没附加的标签页报错
    #[tokio::test]
    async fn guard_cancels_http_auth_until_the_document_commits() {
        use tokio::net::TcpListener;
        use tokio_tungstenite::accept_async;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Arc<Mutex<Vec<Value>>> = Default::default();
        let seen = log.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                seen.lock().unwrap().push(request.clone());
                let method = request["method"].as_str().unwrap_or("").to_string();
                let _ = ws.send(Message::text(json!({"id": request["id"], "result": {}}).to_string())).await;
                if method == "Target.setAutoAttach" {
                    let attached = json!({"method":"Target.attachedToTarget","params":{"sessionId":"GS",
                        "targetInfo":{"targetId":"T","type":"page","url":"https://example.com/"},"waitingForDebugger":false}});
                    let _ = ws.send(Message::text(attached.to_string())).await;
                }
                if method == "Fetch.enable" {
                    let events = [
                        json!({"method":"Fetch.requestPaused","sessionId":"GS","params":{"requestId":"R1","request":{"url":"https://example.com/a"}}}),
                        json!({"method":"Fetch.authRequired","sessionId":"GS","params":{"requestId":"R2","authChallenge":{"source":"Server","scheme":"basic"}}}),
                        json!({"method":"Fetch.authRequired","sessionId":"GS","params":{"requestId":"R3","authChallenge":{"source":"Proxy","scheme":"basic"}}}),
                        json!({"method":"Page.frameNavigated","sessionId":"GS","params":{"frame":{"id":"F","loaderId":"L","url":"https://example.com/a"}}}),
                    ];
                    for event in events {
                        let _ = ws.send(Message::text(event.to_string())).await;
                    }
                }
            }
        });
        let (commands, receiver) = mpsc::unbounded_channel();
        let endpoint = format!("ws://127.0.0.1:{port}/devtools/browser/test");
        tokio::spawn(async move {
            let _ = run_guard("test-env-auth", &endpoint, receiver).await;
        });
        let methods = |log: &Arc<Mutex<Vec<Value>>>| -> Vec<String> {
            log.lock().unwrap().iter().map(|r| r["method"].as_str().unwrap_or("").to_string()).collect()
        };
        for _ in 0..50 {
            if methods(&log).iter().any(|m| m == "Page.enable") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let (reply, wait) = oneshot::channel();
        commands.send(GuardCommand::CancelHttpAuth { target_id: "missing".into(), reply }).unwrap();
        assert!(wait.await.unwrap().is_err());
        let (reply, wait) = oneshot::channel();
        commands.send(GuardCommand::CancelHttpAuth { target_id: "T".into(), reply }).unwrap();
        assert_eq!(tokio::time::timeout(Duration::from_secs(2), wait).await.unwrap().unwrap(), Ok(()));
        for _ in 0..50 {
            if methods(&log).iter().any(|m| m == "Fetch.disable") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let log = log.lock().unwrap().clone();
        let find = |method: &str, id: &str| {
            log.iter().find(|r| r["method"] == method && r["params"]["requestId"] == id).cloned()
        };
        let enable = log.iter().find(|r| r["method"] == "Fetch.enable").expect("Fetch.enable");
        assert_eq!(enable["sessionId"], "GS");
        assert_eq!(enable["params"]["handleAuthRequests"], true);
        assert!(find("Fetch.continueRequest", "R1").is_some());
        assert_eq!(find("Fetch.continueWithAuth", "R2").unwrap()["params"]["authChallengeResponse"]["response"], "CancelAuth");
        assert_eq!(find("Fetch.continueWithAuth", "R3").unwrap()["params"]["authChallengeResponse"]["response"], "Default");
        let disable = log.iter().find(|r| r["method"] == "Fetch.disable").expect("Fetch.disable after commit");
        assert_eq!(disable["sessionId"], "GS");
    }
}
