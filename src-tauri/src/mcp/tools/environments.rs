use std::borrow::Cow;

use rmcp::{
    handler::server::router::tool::{AsyncTool, ToolBase, ToolRoute, ToolRouter},
    schemars::JsonSchema,
};
use serde::{Deserialize, Serialize};

use crate::{
    domain::environment::EnvironmentStatus,
    local_api::entitys::{
        LocalApiEnvironmentGroup, LocalApiEnvironmentProxy, LocalApiEnvironmentTag,
    },
    mcp::{
        bridge::{LocalApiEnvironmentListFilters, LocalApiListEnvironmentsRequest},
        error::McpToolError,
        server::McpServer,
    },
    services::environment::BatchLaunchResult,
};

pub fn routes() -> Vec<ToolRoute<McpServer>> {
    ToolRouter::new()
        .with_async_tool::<ListEnvironmentsTool>()
        .with_async_tool::<GetEnvironmentTool>()
        .with_async_tool::<StartEnvironmentTool>()
        .with_async_tool::<StopEnvironmentTool>()
        .with_async_tool::<BatchStartEnvironmentsTool>()
        .with_async_tool::<BatchStopEnvironmentsTool>()
        .with_async_tool::<GetEnvironmentStatusTool>()
        .with_async_tool::<GetEnvironmentCdpEndpointTool>()
        .into_iter()
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ListEnvironmentsInput {
    pub page: Option<i64>,
    pub page_size: Option<i64>,
    pub keyword: Option<String>,
    pub group_uuid: Option<String>,
    pub tag_uuids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ListEnvironmentsOutput {
    pub items: Vec<EnvironmentSummary>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct EnvironmentIdentityInput {
    pub env_uuid: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct BatchEnvironmentIdentityInput {
    pub env_uuids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvironmentSummary {
    pub uuid: String,
    pub name: String,
    pub description: Option<String>,
    pub status: String,
    /// Fork 新增：运行状态 running / starting / stopping / stopped / error
    pub runtime_status: String,
    pub last_opened_at: Option<String>,
    pub group: Option<GroupSummary>,
    pub proxy: Option<ProxySummary>,
    pub tags: Vec<TagSummary>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct GroupSummary {
    pub uuid: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ProxySummary {
    pub uuid: String,
    pub name: String,
    pub host: String,
    pub port: i32,
    pub proxy_type: String,
    pub username: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TagSummary {
    pub uuid: String,
    pub name: String,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvironmentActionOutput {
    pub env_uuid: String,
    pub success: bool,
    /// Fork 新增：环境本来就在运行 / 已经停止（这次什么都没做）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub already: Option<bool>,
    /// running / stopped
    pub status: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct BatchEnvironmentActionOutput {
    pub items: Vec<BatchEnvironmentActionItem>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct BatchEnvironmentActionItem {
    pub env_uuid: String,
    pub success: bool,
    pub error: Option<String>,
    /// Fork 新增：错误码（ENV_NOT_FOUND 等）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub already: Option<bool>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvironmentStatusOutput {
    pub env_uuid: String,
    pub status: Option<String>,
    pub running: bool,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvironmentCdpEndpointOutput {
    pub env_uuid: String,
    pub available: bool,
    pub version_url: Option<String>,
    pub list_url: Option<String>,
    pub browser_ws_url: Option<String>,
}

struct ListEnvironmentsTool;
struct GetEnvironmentTool;
struct StartEnvironmentTool;
struct StopEnvironmentTool;
struct BatchStartEnvironmentsTool;
struct BatchStopEnvironmentsTool;
struct GetEnvironmentStatusTool;
struct GetEnvironmentCdpEndpointTool;

impl ToolBase for ListEnvironmentsTool {
    type Parameter = ListEnvironmentsInput;
    type Output = ListEnvironmentsOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_list_environments".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("List MZ指纹浏览器 environments with optional filters. page starts at 1, page_size 1-200 (default 20). When the MCP authorized list is enforced for management (headless server with allowedEnvironmentUuids and without MZ_MCP_ALL_ENVIRONMENTS=1) only authorized environments are listed. `status` is the stored resource state (ready = kernel files ready); `runtime_status` is running / starting / stopping / stopped / error.".into())
    }
}

impl AsyncTool<McpServer> for ListEnvironmentsTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let filters = if param.keyword.is_some()
            || param.group_uuid.is_some()
            || param.tag_uuids.is_some()
        {
            Some(LocalApiEnvironmentListFilters {
                keyword: param.keyword.map(normalize_non_empty),
                group_uuid: param.group_uuid.map(normalize_non_empty),
                tag_uuids: param.tag_uuids.map(|values| {
                    values.into_iter().map(normalize_non_empty).filter(|v| !v.is_empty()).collect()
                }),
            })
        } else {
            None
        };

        let (page, page_size) = super::validate::pagination(param.page, param.page_size, 20)?;
        // Fork 修改：授权列表生效时只列授权环境（NEW-01）
        let (details, total) = if service.config().access.restricts_environment_scope() {
            super::scope::paginate_authorized(&service.config().access, page, page_size, |page, page_size| {
                let filters = filters.clone();
                async move {
                    let response = service
                        .bridge()
                        .list_environments(LocalApiListEnvironmentsRequest { page, page_size, filters })
                        .await?;
                    Ok((response.items, response.total))
                }
            })
            .await?
        } else {
            let response = service
                .bridge()
                .list_environments(LocalApiListEnvironmentsRequest { page, page_size, filters })
                .await?;
            (response.items, response.total)
        };

        let mut items: Vec<EnvironmentSummary> = details.into_iter().map(map_environment_detail).collect();
        for item in &mut items {
            item.runtime_status = super::agent::runtime_status(service, &item.uuid).await.into();
        }
        Ok(ListEnvironmentsOutput { items, total, page, page_size })
    }
}

impl ToolBase for GetEnvironmentTool {
    type Parameter = EnvironmentIdentityInput;
    type Output = EnvironmentSummary;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_get_environment".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Get a MZ指纹浏览器 environment by UUID.".into())
    }
}

impl AsyncTool<McpServer> for GetEnvironmentTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        if param.env_uuid.trim().is_empty() {
            return Err(McpToolError::invalid_params("env_uuid is required"));
        }

        let detail = service.bridge().get_environment(param.env_uuid.trim()).await?;
        let mut summary = map_environment_detail(detail);
        summary.runtime_status = super::agent::runtime_status(service, &summary.uuid).await.into();
        Ok(summary)
    }
}

impl ToolBase for StartEnvironmentTool {
    type Parameter = EnvironmentIdentityInput;
    type Output = EnvironmentActionOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_start_environment".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Start a MZ指纹浏览器 environment by UUID.".into())
    }
}

impl AsyncTool<McpServer> for StartEnvironmentTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        // Fork 修改：幂等。已在运行直接成功；不存在报 ENV_NOT_FOUND
        service.bridge().get_environment(&env_uuid).await?;
        if super::agent::runtime_status(service, &env_uuid).await == "running" {
            return Ok(EnvironmentActionOutput { env_uuid, success: true, already: Some(true), status: "running".into() });
        }
        let result = match service.bridge().start_environment(&env_uuid).await {
            Ok(result) => result,
            Err(error) if error.code() == "ENV_ALREADY_RUNNING" => {
                return Ok(EnvironmentActionOutput { env_uuid, success: true, already: Some(true), status: "running".into() });
            }
            Err(error) => return Err(error),
        };
        Ok(EnvironmentActionOutput {
            env_uuid: result.env_uuid,
            success: result.success,
            already: None,
            status: "running".into(),
        })
    }
}

impl ToolBase for StopEnvironmentTool {
    type Parameter = EnvironmentIdentityInput;
    type Output = EnvironmentActionOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_stop_environment".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Stop a MZ指纹浏览器 environment by UUID.".into())
    }
}

impl AsyncTool<McpServer> for StopEnvironmentTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        // Fork 修改：幂等。已经停止直接成功；不存在报 ENV_NOT_FOUND
        service.bridge().get_environment(&env_uuid).await?;
        if super::agent::runtime_status(service, &env_uuid).await == "stopped" {
            return Ok(EnvironmentActionOutput { env_uuid, success: true, already: Some(true), status: "stopped".into() });
        }
        let result = match service.bridge().stop_environment(&env_uuid).await {
            Ok(result) => result,
            Err(error) if error.code() == "ENV_NOT_RUNNING" => {
                return Ok(EnvironmentActionOutput { env_uuid, success: true, already: Some(true), status: "stopped".into() });
            }
            Err(error) => return Err(error),
        };
        Ok(EnvironmentActionOutput {
            env_uuid: result.env_uuid,
            success: result.success,
            already: None,
            status: "stopped".into(),
        })
    }
}

impl ToolBase for BatchStartEnvironmentsTool {
    type Parameter = BatchEnvironmentIdentityInput;
    type Output = BatchEnvironmentActionOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_batch_start_environments".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Start multiple MZ指纹浏览器 environments by UUID.".into())
    }
}

impl AsyncTool<McpServer> for BatchStartEnvironmentsTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let env_uuids = require_env_uuids(param.env_uuids)?;
        // Fork 修改：逐项返回结果。不存在的环境、已在运行的环境不再让整批报错
        let mut items = Vec::new();
        let mut to_start = Vec::new();
        for env_uuid in env_uuids {
            // Fork 修改：授权列表以外的环境逐项报 ENVIRONMENT_NOT_AUTHORIZED（NEW-01）
            if !service.config().access.manages_environment(&env_uuid) {
                let error = super::scope::not_authorized(std::slice::from_ref(&env_uuid));
                items.push(batch_error(env_uuid, &error));
            } else if let Err(error) = service.bridge().get_environment(&env_uuid).await {
                items.push(batch_error(env_uuid, &error));
            } else if super::agent::runtime_status(service, &env_uuid).await == "running" {
                items.push(BatchEnvironmentActionItem { env_uuid, success: true, error: None, error_code: None, already: Some(true) });
            } else {
                to_start.push(env_uuid);
            }
        }
        if !to_start.is_empty() {
            match service.bridge().batch_start_environments(to_start.clone()).await {
                Ok(results) => items.extend(results.into_iter().map(map_batch_result)),
                Err(error) => items.extend(to_start.into_iter().map(|env_uuid| batch_error(env_uuid, &error))),
            }
        }
        Ok(BatchEnvironmentActionOutput { items })
    }
}

impl ToolBase for BatchStopEnvironmentsTool {
    type Parameter = BatchEnvironmentIdentityInput;
    type Output = BatchEnvironmentActionOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_batch_stop_environments".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Stop multiple MZ指纹浏览器 environments by UUID.".into())
    }
}

impl AsyncTool<McpServer> for BatchStopEnvironmentsTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let env_uuids = require_env_uuids(param.env_uuids)?;
        let mut items = Vec::new();
        let mut to_stop = Vec::new();
        for env_uuid in env_uuids {
            // Fork 修改：授权列表以外的环境逐项报 ENVIRONMENT_NOT_AUTHORIZED（NEW-01）
            if !service.config().access.manages_environment(&env_uuid) {
                let error = super::scope::not_authorized(std::slice::from_ref(&env_uuid));
                items.push(batch_error(env_uuid, &error));
            } else if let Err(error) = service.bridge().get_environment(&env_uuid).await {
                items.push(batch_error(env_uuid, &error));
            } else if super::agent::runtime_status(service, &env_uuid).await == "stopped" {
                items.push(BatchEnvironmentActionItem { env_uuid, success: true, error: None, error_code: None, already: Some(true) });
            } else {
                to_stop.push(env_uuid);
            }
        }
        if !to_stop.is_empty() {
            match service.bridge().batch_stop_environments(to_stop.clone()).await {
                Ok(results) => items.extend(results.into_iter().map(map_batch_result)),
                Err(error) => items.extend(to_stop.into_iter().map(|env_uuid| batch_error(env_uuid, &error))),
            }
        }
        Ok(BatchEnvironmentActionOutput { items })
    }
}

impl ToolBase for GetEnvironmentStatusTool {
    type Parameter = EnvironmentIdentityInput;
    type Output = EnvironmentStatusOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_get_environment_status".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Get the runtime status of a MZ指纹浏览器 environment.".into())
    }
}

impl AsyncTool<McpServer> for GetEnvironmentStatusTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        let status = service.bridge().get_environment_status(&env_uuid).await?;

        // Fork 修改：从没启动过也报 stopped（之前是 null）
        service.bridge().get_environment(&env_uuid).await?;
        Ok(EnvironmentStatusOutput {
            env_uuid,
            running: matches!(status, Some(EnvironmentStatus::Running)),
            status: Some(status.map_or_else(|| "stopped".to_string(), environment_status_to_string)),
        })
    }
}

impl ToolBase for GetEnvironmentCdpEndpointTool {
    type Parameter = EnvironmentIdentityInput;
    type Output = EnvironmentCdpEndpointOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_get_environment_cdp_endpoint".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Get the CDP endpoint of a running, authorized MZ指纹浏览器 environment. Needs full page access: the endpoint gives complete control of the browser.".into())
    }
}

impl AsyncTool<McpServer> for GetEnvironmentCdpEndpointTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        service.require_full_access().await?;
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        service.require_environment(&env_uuid).await?;
        let endpoint = service.bridge().get_environment_cdp_endpoint(&env_uuid).await?;

        Ok(EnvironmentCdpEndpointOutput {
            env_uuid,
            available: endpoint.is_some(),
            version_url: endpoint.as_ref().map(|item| item.version_url.clone()),
            list_url: endpoint.as_ref().map(|item| item.list_url.clone()),
            browser_ws_url: endpoint.and_then(|item| item.browser_ws_url),
        })
    }
}

fn map_environment_detail(
    detail: crate::local_api::entitys::LocalApiEnvironmentDetailResponse,
) -> EnvironmentSummary {
    EnvironmentSummary {
        uuid: detail.environment.uuid,
        name: detail.environment.name,
        description: detail.environment.description,
        status: detail.environment.status,
        runtime_status: "stopped".into(),
        last_opened_at: detail.environment.last_opened_at,
        group: detail.group.map(map_group),
        proxy: detail.proxy.map(map_proxy),
        tags: detail.tags.into_iter().map(map_tag).collect(),
    }
}

fn map_group(group: LocalApiEnvironmentGroup) -> GroupSummary {
    GroupSummary {
        uuid: group.uuid,
        name: group.name,
    }
}

fn map_proxy(proxy: LocalApiEnvironmentProxy) -> ProxySummary {
    ProxySummary {
        uuid: proxy.uuid,
        name: proxy.name,
        host: proxy.host,
        port: proxy.port,
        proxy_type: proxy.proxy_type,
        username: proxy.username,
    }
}

fn map_tag(tag: LocalApiEnvironmentTag) -> TagSummary {
    TagSummary {
        uuid: tag.uuid,
        name: tag.name,
        color: tag.color,
    }
}

fn map_batch_result(result: BatchLaunchResult) -> BatchEnvironmentActionItem {
    let (error_code, error) = match result.error {
        Some(message) => {
            let (code, text) = McpToolError::upstream(message).classify();
            (Some(code), Some(text))
        }
        None => (None, None),
    };
    BatchEnvironmentActionItem { env_uuid: result.env_uuid, success: result.success, error, error_code, already: None }
}

fn batch_error(env_uuid: String, error: &McpToolError) -> BatchEnvironmentActionItem {
    let (code, text) = error.classify();
    BatchEnvironmentActionItem { env_uuid, success: false, error: Some(text), error_code: Some(code), already: None }
}

fn environment_status_to_string(status: EnvironmentStatus) -> String {
    match status {
        EnvironmentStatus::Verifying => "verifying",
        EnvironmentStatus::Downloading => "downloading",
        EnvironmentStatus::Extracting => "extracting",
        // Fork 修改：运行时的 Ready 就是没在运行
        EnvironmentStatus::Ready => "stopped",
        EnvironmentStatus::Initializing => "initializing",
        EnvironmentStatus::Starting => "starting",
        EnvironmentStatus::Running => "running",
        EnvironmentStatus::Stopping => "stopping",
        EnvironmentStatus::Stopped => "stopped",
        EnvironmentStatus::Error => "error",
    }
    .to_string()
}

fn require_env_uuid(value: &str) -> Result<String, McpToolError> {
    let env_uuid = value.trim();
    if env_uuid.is_empty() {
        Err(McpToolError::invalid_params("env_uuid is required"))
    } else {
        Ok(env_uuid.to_string())
    }
}

fn require_env_uuids(values: Vec<String>) -> Result<Vec<String>, McpToolError> {
    let env_uuids = values
        .into_iter()
        .map(normalize_non_empty)
        .filter(|item| !item.is_empty())
        .collect::<Vec<_>>();

    if env_uuids.is_empty() {
        Err(McpToolError::invalid_params(
            "env_uuids must contain at least one item",
        ))
    } else {
        Ok(env_uuids)
    }
}

fn normalize_non_empty(value: String) -> String {
    value.trim().to_string()
}
