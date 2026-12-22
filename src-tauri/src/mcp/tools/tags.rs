use std::borrow::Cow;

use rmcp::{
    handler::server::router::tool::{AsyncTool, ToolBase, ToolRoute, ToolRouter},
    schemars::JsonSchema,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    local_api::entitys::LocalApiTagItem,
    mcp::{error::McpToolError, server::McpServer},
};

pub fn routes() -> Vec<ToolRoute<McpServer>> {
    ToolRouter::new()
        .with_async_tool::<ListTagsTool>()
        .with_async_tool::<CreateTagTool>()
        .with_async_tool::<UpdateTagTool>()
        .with_async_tool::<DeleteTagTool>()
        .into_iter()
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ListTagsInput {}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ListTagsOutput {
    pub items: Vec<TagSummary>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TagSummary {
    pub uuid: String,
    pub name: String,
    pub color: Option<String>,
    pub sort_order: Option<i32>,
    pub environments_count: Option<i32>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct CreateTagInput {
    pub name: String,
    pub color: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct UpdateTagInput {
    pub tag_uuid: String,
    pub name: Option<String>,
    pub color: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct TagIdentityInput {
    pub tag_uuid: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct TagMutationOutput {
    pub success: bool,
    pub uuid: Option<String>,
    pub data: Option<Value>,
}

struct ListTagsTool;
struct CreateTagTool;
struct UpdateTagTool;
struct DeleteTagTool;

impl ToolBase for ListTagsTool {
    type Parameter = ListTagsInput;
    type Output = ListTagsOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_list_tags".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("List MZ指纹浏览器 tags.".into())
    }
}

impl AsyncTool<McpServer> for ListTagsTool {
    async fn invoke(
        service: &McpServer,
        _param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let items = service.bridge().list_tags().await?;
        let mut items: Vec<_> = items.into_iter().map(map_tag).collect();
        // Fork 修改：授权列表生效时环境数只数授权环境（NEW-01）
        if let Some(authorized) = super::scope::authorized_details(service).await? {
            for item in &mut items {
                let count = authorized.iter().filter(|d| d.tags.iter().any(|t| t.uuid == item.uuid)).count();
                item.environments_count = Some(count as i32);
            }
        }
        Ok(ListTagsOutput { items })
    }
}

impl ToolBase for CreateTagTool {
    type Parameter = CreateTagInput;
    type Output = TagMutationOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_create_tag".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Create a MZ指纹浏览器 tag.".into())
    }
}

impl AsyncTool<McpServer> for CreateTagTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        if param.name.trim().is_empty() {
            return Err(McpToolError::invalid_params("name is required"));
        }
        let color = super::validate::tag_color(&param.color)?;
        // Fork 修改：标签名不能重复（大小写不敏感）
        let existing = service.bridge().list_tags().await?;
        if existing.iter().any(|tag| tag.name.trim().eq_ignore_ascii_case(param.name.trim())) {
            return Err(McpToolError::coded("ALREADY_EXISTS", "A tag with this name already exists"));
        }

        let data = service
            .bridge()
            .create_tag(&serde_json::json!({
                "name": param.name.trim(),
                "color": color,
            }))
            .await?;

        Ok(TagMutationOutput {
            success: true,
            uuid: extract_uuid(&data),
            data: Some(data),
        })
    }
}

impl ToolBase for UpdateTagTool {
    type Parameter = UpdateTagInput;
    type Output = TagMutationOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_update_tag".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Update a MZ指纹浏览器 tag.".into())
    }
}

impl AsyncTool<McpServer> for UpdateTagTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let tag_uuid = require_tag_uuid(&param.tag_uuid)?;
        let color = match param.color.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            Some(value) => Some(super::validate::tag_color(value)?),
            None => None,
        };
        // Fork 修改：不存在的标签报 TAG_NOT_FOUND（之前静默成功）；改名不能和别的标签重名
        let existing = service.bridge().list_tags().await?;
        if !existing.iter().any(|tag| tag.uuid == tag_uuid) {
            return Err(McpToolError::coded("TAG_NOT_FOUND", "Tag not found"));
        }
        let name = param.name.as_deref().map(str::trim).filter(|v| !v.is_empty());
        if let Some(name) = name {
            if existing.iter().any(|tag| tag.uuid != tag_uuid && tag.name.trim().eq_ignore_ascii_case(name)) {
                return Err(McpToolError::coded("ALREADY_EXISTS", "A tag with this name already exists"));
            }
        }
        service
            .bridge()
            .update_tag(&serde_json::json!({
                "uuid": tag_uuid.clone(),
                "name": name,
                "color": color,
            }))
            .await?;

        Ok(TagMutationOutput {
            success: true,
            uuid: Some(tag_uuid),
            data: None,
        })
    }
}

impl ToolBase for DeleteTagTool {
    type Parameter = TagIdentityInput;
    type Output = TagMutationOutput;
    type Error = McpToolError;

    fn name() -> Cow<'static, str> {
        "mz_delete_tag".into()
    }

    fn description() -> Option<Cow<'static, str>> {
        Some("Delete a MZ指纹浏览器 tag by UUID.".into())
    }
}

impl AsyncTool<McpServer> for DeleteTagTool {
    async fn invoke(
        service: &McpServer,
        param: Self::Parameter,
    ) -> Result<Self::Output, Self::Error> {
        service.require_manage().await?;
        let tag_uuid = require_tag_uuid(&param.tag_uuid)?;
        let existing = service.bridge().list_tags().await?;
        if !existing.iter().any(|tag| tag.uuid == tag_uuid) {
            return Err(McpToolError::coded("TAG_NOT_FOUND", "Tag not found"));
        }
        service.bridge().delete_tag(&tag_uuid).await?;

        Ok(TagMutationOutput {
            success: true,
            uuid: Some(tag_uuid),
            data: None,
        })
    }
}

fn map_tag(tag: LocalApiTagItem) -> TagSummary {
    TagSummary {
        uuid: tag.uuid,
        name: tag.name,
        color: tag.color,
        sort_order: tag.sort_order,
        environments_count: tag.environments_count,
    }
}

fn require_tag_uuid(value: &str) -> Result<String, McpToolError> {
    let tag_uuid = value.trim();
    if tag_uuid.is_empty() {
        Err(McpToolError::invalid_params("tag_uuid is required"))
    } else {
        Ok(tag_uuid.to_string())
    }
}

fn extract_uuid(value: &Value) -> Option<String> {
    value.get("uuid").and_then(Value::as_str).map(ToString::to_string)
}
