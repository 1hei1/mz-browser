//! Page-action tools (the "act" tier). Registered only when the user turned them on, and every
//! call is limited to authorized environments and http(s) pages.
use std::borrow::Cow;

use rmcp::{
    handler::server::router::tool::{AsyncTool, ToolBase, ToolRoute, ToolRouter},
    schemars::JsonSchema,
};
use serde::Deserialize;

use super::agent::ReadOutput;
use crate::mcp::{
    browser::{self, ActOp, WaitUntil},
    cdp_act::{HistoryAction, OptionBy, ScrollRequest},
    dialogs::{self, DialogAction, DialogPolicy},
    error::McpToolError,
    server::McpServer,
};

struct Navigate;
struct OpenTab;
struct Click;
struct Type;
struct PressKey;
struct ReadField;
struct ClickAt;
struct Drag;
struct CloseTab;
struct History;
struct Scroll;
struct SelectOption;
struct SetWindowSize;
struct Dialog;
struct UploadFile;

pub fn routes() -> Vec<ToolRoute<McpServer>> {
    ToolRouter::new()
        .with_async_tool::<Navigate>()
        .with_async_tool::<OpenTab>()
        .with_async_tool::<Click>()
        .with_async_tool::<Type>()
        .with_async_tool::<PressKey>()
        .with_async_tool::<ClickAt>()
        .with_async_tool::<Drag>()
        .with_async_tool::<CloseTab>()
        .with_async_tool::<History>()
        .with_async_tool::<Scroll>()
        .with_async_tool::<SelectOption>()
        .with_async_tool::<SetWindowSize>()
        .with_async_tool::<Dialog>()
        .with_route(screenshot_route())
        .into_iter()
        .collect()
}

/// Extra tools of the highest tier (real input and password content).
pub fn full_access_routes() -> Vec<ToolRoute<McpServer>> {
    ToolRouter::new()
        .with_async_tool::<ReadField>()
        .with_async_tool::<UploadFile>()
        .into_iter()
        .collect()
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct NavigateInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Full http(s) URL.
    pub url: String,
    /// When to return: "load" (default, waits up to 15 s after the page responds), "domcontentloaded" or "none". "none" returns within about a second without waiting for the page to load, and always includes `requestedUrl` (the address asked for) and `navigationPending` (true unless the new page has already finished loading; `loaded` is its opposite). `url` and `title` are always a matching pair: if the server has not answered yet (new document not committed) both belong to the previous page (about:blank for a new tab); once the new document is committed, `url` is the new address and `title` is read from the new document ("" if it has no title yet, never the previous page's title). HTTP basic-auth prompts are cancelled as with "load", so a 401 page shows its body (`httpAuthCancelled: true` when this happened before returning; later prompts are cancelled too). Downloads and network errors that happen after returning are not reported; check with mz_browser_tabs / mz_browser_snapshot (snapshot waits for a pending navigation).
    #[serde(default)]
    pub wait: Option<String>,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct OpenTabInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Full http(s) URL.
    pub url: String,
    /// When to return: "load" (default), "domcontentloaded" or "none". "none" returns within about a second without waiting for the page to load, and always includes `requestedUrl` (the address asked for) and `navigationPending` (true unless the new page has already finished loading; `loaded` is its opposite). `url` and `title` are always a matching pair: if the server has not answered yet (new document not committed) both belong to the previous page (about:blank for a new tab); once the new document is committed, `url` is the new address and `title` is read from the new document ("" if it has no title yet, never the previous page's title). HTTP basic-auth prompts are cancelled as with "load", so a 401 page shows its body (`httpAuthCancelled: true` when this happened before returning; later prompts are cancelled too). Downloads and network errors that happen after returning are not reported; check with mz_browser_tabs / mz_browser_snapshot (snapshot waits for a pending navigation).
    #[serde(default)]
    pub wait: Option<String>,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct PageOnlyInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct HistoryInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// back, forward or reload.
    pub action: String,
    /// When to return: "load" (default), "domcontentloaded" or "none".
    #[serde(default)]
    pub wait: Option<String>,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct ScrollInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Scroll this element (snapshot id) into view.
    #[serde(default)]
    pub node_id: Option<String>,
    /// "top" or "bottom" of the page.
    #[serde(default)]
    pub to: Option<String>,
    /// Pixels to scroll right (negative: left).
    #[serde(default)]
    pub delta_x: Option<f64>,
    /// Pixels to scroll down (negative: up).
    #[serde(default)]
    pub delta_y: Option<f64>,
    /// Where the mouse wheel is, viewport CSS pixels (default: viewport center). Use it to scroll an inner panel.
    #[serde(default)]
    pub x: Option<f64>,
    #[serde(default)]
    pub y: Option<f64>,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct SelectOptionInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Snapshot id of the native <select> (role combobox / listbox) or one of its options.
    pub node_id: String,
    /// The option to choose: its visible label (default), its value, or its 0-based index.
    pub value: String,
    /// How `value` is matched: label (default), value or index.
    #[serde(default)]
    pub by: Option<String>,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct SetWindowSizeInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Any page id of the window, from mz_browser_tabs.
    pub page_id: String,
    /// Outer window width in pixels, 300-8000.
    pub width: u32,
    /// Outer window height in pixels, 200-8000.
    pub height: u32,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct DialogInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id with the dialog (required for accept / dismiss).
    #[serde(default)]
    pub page_id: Option<String>,
    /// status (default), accept, dismiss or set_policy.
    #[serde(default)]
    pub action: Option<String>,
    /// For prompt() dialogs: the text to answer with (accept), or the default answer (set_policy).
    #[serde(default)]
    pub prompt_text: Option<String>,
    /// For set_policy: accept (default for new environments), dismiss or manual.
    #[serde(default)]
    pub policy: Option<String>,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct UploadFileInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Snapshot id of an <input type=file> (usually a button named like "Choose File").
    pub node_id: String,
    /// Absolute paths of files on the computer running MZ, 1-10.
    pub files: Vec<String>,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct ClickInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Element id (`id`) from a fresh mz_browser_snapshot of the same page.
    pub node_id: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct TypeInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Element id of an editable field from a fresh mz_browser_snapshot. Password fields are refused unless full page access is on.
    pub node_id: String,
    /// Text to type, 1 to 2000 characters.
    pub text: String,
    /// Select and replace the existing content first.
    #[serde(default)]
    pub clear: bool,
    /// Press Enter after typing.
    #[serde(default)]
    pub submit: bool,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct PressKeyInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// One of Enter, Tab, Escape, Backspace, Delete, ArrowUp, ArrowDown, ArrowLeft, ArrowRight,
    /// PageUp, PageDown, Home, End.
    pub key: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct ReadFieldInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Element id of an input or password field from a fresh mz_browser_snapshot.
    pub node_id: String,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct ClickAtInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Viewport x in CSS pixels (screenshot pixel x times its `scale`).
    pub x: f64,
    /// Viewport y in CSS pixels (screenshot pixel y times its `scale`).
    pub y: f64,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct DragInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
    /// Start point x in viewport CSS pixels.
    pub from_x: f64,
    /// Start point y in viewport CSS pixels.
    pub from_y: f64,
    /// End point x in viewport CSS pixels.
    pub to_x: f64,
    /// End point y in viewport CSS pixels.
    pub to_y: f64,
    /// How long the move takes, 100 to 5000 ms (default 700). Values outside are rejected.
    #[serde(default)]
    pub duration_ms: Option<u64>,
}

/// mz_browser_screenshot 的结构化结果（PNG 图片本身在 content 的 image 项里）
#[derive(serde::Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ScreenshotOutput {
    pub ok: bool,
    pub page_id: String,
    pub url: Option<String>,
    pub image_width: u32,
    pub image_height: u32,
    pub viewport_width: f64,
    pub viewport_height: f64,
    /// Image pixel coordinates times `scale` are viewport CSS pixels for mz_browser_click_at.
    pub scale: f64,
}

#[derive(Default, Deserialize, JsonSchema)]
pub struct ScreenshotInput {
    /// Environment UUID (must be authorized).
    pub env_uuid: String,
    /// Page id from mz_browser_tabs.
    pub page_id: String,
}

macro_rules! act_tool {
    ($tool:ty, $param:ty, $name:literal, $description:literal) => {
        impl ToolBase for $tool {
            type Parameter = $param;
            type Output = ReadOutput;
            type Error = McpToolError;
            fn name() -> Cow<'static, str> {
                $name.into()
            }
            fn description() -> Option<Cow<'static, str>> {
                Some($description.into())
            }
        }
    };
}

act_tool!(
    Navigate,
    NavigateInput,
    "mz_browser_navigate",
    "Navigate an authorized page to an http(s) URL and wait for it to load (see `wait`). Returns the final URL after redirects and `loaded` (with wait \"none\": also `navigationPending` and `requestedUrl`; `url`/`title` are the previous page's until the new one is committed). Errors: DOWNLOAD_TRIGGERED (the URL is a file download; the page did not change), NAVIGATION_FAILED (network error; the tab shows the browser's error page, which can be read, navigated elsewhere or closed). HTTP basic-auth prompts are cancelled so the 401 page can be read (`httpAuthCancelled`). Works on error pages and blank tabs too."
);
act_tool!(
    OpenTab,
    OpenTabInput,
    "mz_browser_open_tab",
    "Open a new tab with an http(s) URL in an authorized running environment and wait for it to load like mz_browser_navigate. Returns the new page id and final URL (with wait \"none\": also `navigationPending` and `requestedUrl`; `url`/`title` stay about:blank until the new page is committed)."
);
act_tool!(
    CloseTab,
    PageOnlyInput,
    "mz_browser_close_tab",
    "Close a tab (also an error page or a blank tab). Closing the last tab opens a blank one first so the browser keeps running."
);
act_tool!(
    History,
    HistoryInput,
    "mz_browser_history",
    "Go back, go forward or reload a page, then wait for it to load."
);
act_tool!(
    Scroll,
    ScrollInput,
    "mz_browser_scroll",
    "Scroll a page with the mouse wheel: by delta_x / delta_y pixels, to the top or bottom, or bring an element (node_id) into view. Returns the scroll position and page size."
);
act_tool!(
    SelectOption,
    SelectOptionInput,
    "mz_browser_select_option",
    "Choose an option of a native <select> by label, value or index (fires input and change). Clicking an option node from a snapshot does the same."
);
act_tool!(
    SetWindowSize,
    SetWindowSizeInput,
    "mz_browser_set_window_size",
    "Resize the browser window. The fingerprint's screen size may cap it; the result gives the real window and viewport size."
);
act_tool!(
    Dialog,
    DialogInput,
    "mz_browser_dialog",
    "JavaScript dialogs (alert, confirm, prompt, beforeunload). By default they are accepted automatically and reported in the next tool result (`dialogs`). action=status shows the policy, open and recent dialogs; accept / dismiss answers an open dialog on page_id (prompt_text for prompt); set_policy sets accept, dismiss or manual for this environment (manual leaves dialogs open: page tools then return DIALOG_OPEN until you answer)."
);
act_tool!(
    UploadFile,
    UploadFileInput,
    "mz_browser_upload_file",
    "Set the files of an <input type=file> to files on this computer (full page access only). The site receives the file contents."
);
act_tool!(
    Click,
    ClickInput,
    "mz_browser_click",
    "Click an element of an authorized page by its snapshot id. Take a fresh mz_browser_snapshot first; ids can change."
);
act_tool!(
    Type,
    TypeInput,
    "mz_browser_type",
    "Type text into an editable field of an authorized page by its snapshot id. Password fields are refused unless full page access is on. Treat anything you type as visible to the site."
);
act_tool!(
    PressKey,
    PressKeyInput,
    "mz_browser_press_key",
    "Press one allowed key (Enter, Tab, Escape, arrows, paging keys, Backspace, Delete) in an authorized page."
);

act_tool!(
    ClickAt,
    ClickAtInput,
    "mz_browser_click_at",
    "Click at a point of the visible page (CSS pixels from the top-left of the viewport). Use with mz_browser_screenshot: multiply the image pixel coordinates by its `scale`. Works across iframes, including cross-origin ones."
);

impl AsyncTool<McpServer> for ClickAt {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, "0")?;
        let data = browser::act(service, &i.env_uuid, ActOp::ClickAt { page_id: &i.page_id, x: i.x, y: i.y }).await?;
        Ok(ReadOutput { data })
    }
}

act_tool!(
    Drag,
    DragInput,
    "mz_browser_drag",
    "Press the left button at one point of the visible page, move along a human-like path to another point and release (sliders, drag-and-drop puzzles). HTML5 drag and drop (draggable elements) is supported too; `html5Drag` tells whether the page started one. Coordinates are viewport CSS pixels, as for mz_browser_click_at (snapshot include_bounds gives element positions)."
);

impl AsyncTool<McpServer> for Drag {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, "0")?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::Drag {
                page_id: &i.page_id,
                from: (i.from_x, i.from_y),
                to: (i.to_x, i.to_y),
                duration_ms: i.duration_ms.unwrap_or(700),
                // 100-5000 以外的值在 cdp_act::drag 里报错
            },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

const SCREENSHOT_DESCRIPTION: &str = "Capture the visible part of an authorized page as a PNG image (shows what a person sees, including iframes such as captchas). The text part gives imageWidth/imageHeight, viewportWidth/viewportHeight and `scale`; image pixel coordinates times `scale` are the coordinates for mz_browser_click_at.";

/// Fork 新增：截图要以 MCP 图片内容返回（模型能直接看），所以不用 AsyncTool 的 JSON 输出，手写路由。
fn screenshot_route() -> ToolRoute<McpServer> {
    use rmcp::model::Tool;
    let attr = Tool::new(
        "mz_browser_screenshot",
        SCREENSHOT_DESCRIPTION,
        rmcp::handler::server::common::schema_for_type::<ScreenshotInput>(),
    )
    .with_output_schema::<ScreenshotOutput>();
    ToolRoute::new_dyn(attr, screenshot_call)
}

fn screenshot_call(
    context: rmcp::handler::server::tool::ToolCallContext<'_, McpServer>,
) -> futures::future::BoxFuture<'_, Result<rmcp::model::CallToolResult, rmcp::ErrorData>> {
    use rmcp::model::{CallToolResult, Content};
    Box::pin(async move {
        let input: ScreenshotInput =
            serde_json::from_value(serde_json::Value::Object(context.arguments.clone().unwrap_or_default()))
                .map_err(|e| rmcp::ErrorData::invalid_params(e.to_string(), None))?;
        check_ids(&input.page_id, "0").map_err(rmcp::ErrorData::from)?;
        let mut data = browser::act(context.service, &input.env_uuid, ActOp::Screenshot { page_id: &input.page_id })
            .await
            .map_err(rmcp::ErrorData::from)?;
        let image = data
            .as_object_mut()
            .and_then(|o| o.remove("image"))
            .and_then(|v| v.as_str().map(ToOwned::to_owned))
            .unwrap_or_default();
        // 图片放在 content 里；structuredContent 是除图片外的元数据（符合 outputSchema）
        let mut result = CallToolResult::success(vec![Content::image(image, "image/png"), Content::text(data.to_string())]);
        result.structured_content = Some(data);
        Ok(result)
    })
}

act_tool!(
    ReadField,
    ReadFieldInput,
    "mz_browser_read_field",
    "Read the real current value of an input or password field by its snapshot id. Only available with full page access; the result is secret data."
);

impl AsyncTool<McpServer> for ReadField {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, &i.node_id)?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::ReadField { page_id: &i.page_id, node_id: &i.node_id },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Navigate {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, "0")?;
        let wait = WaitUntil::parse(i.wait.as_deref())?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::Navigate { page_id: &i.page_id, url: &i.url, wait },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for OpenTab {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        let wait = WaitUntil::parse(i.wait.as_deref())?;
        let data = browser::act(service, &i.env_uuid, ActOp::OpenTab { url: &i.url, wait }).await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Click {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, &i.node_id)?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::Click { page_id: &i.page_id, node_id: &i.node_id },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Type {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, &i.node_id)?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::Type {
                page_id: &i.page_id,
                node_id: &i.node_id,
                text: &i.text,
                clear: i.clear,
                submit: i.submit,
            },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for PressKey {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, "0")?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::PressKey { page_id: &i.page_id, key: &i.key },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for CloseTab {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, "0")?;
        let data = browser::act(service, &i.env_uuid, ActOp::CloseTab { page_id: &i.page_id }).await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for History {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, "0")?;
        let action = HistoryAction::parse(&i.action)?;
        let wait = WaitUntil::parse(i.wait.as_deref())?;
        let data = browser::act(service, &i.env_uuid, ActOp::History { page_id: &i.page_id, action, wait }).await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Scroll {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, i.node_id.as_deref().unwrap_or("0"))?;
        let at = match (i.x, i.y) {
            (Some(x), Some(y)) => Some((x, y)),
            (None, None) => None,
            _ => return Err(McpToolError::invalid_params("Give both x and y, or neither")),
        };
        let scroll = ScrollRequest {
            node_id: i.node_id.clone(),
            to: i.to.clone(),
            delta_x: i.delta_x.unwrap_or(0.0),
            delta_y: i.delta_y.unwrap_or(0.0),
            at,
        };
        let data = browser::act(service, &i.env_uuid, ActOp::Scroll { page_id: &i.page_id, scroll }).await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for SelectOption {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, &i.node_id)?;
        let by = OptionBy::parse(i.by.as_deref())?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::SelectOption { page_id: &i.page_id, node_id: &i.node_id, by, value: &i.value },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for SetWindowSize {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, "0")?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::SetWindowSize { page_id: &i.page_id, width: i.width, height: i.height },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

impl AsyncTool<McpServer> for Dialog {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        let action = i.action.as_deref().unwrap_or("status").trim().to_ascii_lowercase();
        if i.prompt_text.as_ref().is_some_and(|t| t.chars().count() > 2000) {
            return Err(McpToolError::invalid_params("prompt_text must be at most 2000 characters"));
        }
        match action.as_str() {
            "status" | "set_policy" => {
                service.require_act().await?;
                service.require_environment(&i.env_uuid).await?;
                if action == "set_policy" {
                    let policy = DialogAction::parse(i.policy.as_deref().unwrap_or(""))
                        .ok_or_else(|| McpToolError::invalid_params("policy must be accept, dismiss or manual"))?;
                    dialogs::set_policy(&i.env_uuid, DialogPolicy { action: policy, prompt_text: i.prompt_text.clone() });
                }
                Ok(ReadOutput { data: dialogs::status(&i.env_uuid) })
            }
            "accept" | "dismiss" => {
                let page_id = i.page_id.as_deref().unwrap_or("");
                check_ids(page_id, "0")?;
                let data = browser::act(
                    service,
                    &i.env_uuid,
                    ActOp::Dialog { page_id, accept: action == "accept", prompt_text: i.prompt_text.clone() },
                )
                .await?;
                Ok(ReadOutput { data })
            }
            _ => Err(McpToolError::invalid_params("action must be status, accept, dismiss or set_policy")),
        }
    }
}

impl AsyncTool<McpServer> for UploadFile {
    async fn invoke(service: &McpServer, i: Self::Parameter) -> Result<ReadOutput, McpToolError> {
        check_ids(&i.page_id, &i.node_id)?;
        let data = browser::act(
            service,
            &i.env_uuid,
            ActOp::UploadFile { page_id: &i.page_id, node_id: &i.node_id, files: &i.files },
        )
        .await?;
        Ok(ReadOutput { data })
    }
}

fn check_ids(page_id: &str, node_id: &str) -> Result<(), McpToolError> {
    if page_id.is_empty() || page_id.len() > 128 || node_id.is_empty() || node_id.len() > 128 {
        return Err(McpToolError::invalid_params("Invalid page_id or node_id"));
    }
    Ok(())
}
