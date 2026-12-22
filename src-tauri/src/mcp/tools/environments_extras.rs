use std::{borrow::Cow, collections::HashMap};

use rmcp::{
    handler::server::router::tool::{AsyncTool, ToolBase, ToolRoute, ToolRouter},
    schemars::JsonSchema,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    local_api::entitys::{
        LocalApiEnvironmentCookieItem, LocalApiEnvironmentDetailResponse, LocalApiEnvironmentGroup,
        LocalApiEnvironmentProxy, LocalApiEnvironmentTag, LocalApiEnvironmentUrlItem,
    },
    mcp::{
        bridge::{LocalApiEnvironmentListFilters, LocalApiListEnvironmentsRequest},
        error::McpToolError,
        server::McpServer,
    },
};

pub fn routes() -> Vec<ToolRoute<McpServer>> {
    ToolRouter::new()
        .with_async_tool::<BatchGetEnvironmentsTool>()
        .with_async_tool::<CreateEnvironmentTool>()
        .with_async_tool::<UpdateEnvironmentTool>()
        .with_async_tool::<DeleteEnvironmentTool>()
        .with_async_tool::<BatchDeleteEnvironmentsTool>()
        .with_async_tool::<ListRecycleBinEnvironmentsTool>()
        .with_async_tool::<RestoreEnvironmentTool>()
        .with_async_tool::<BatchRestoreEnvironmentsTool>()
        .with_async_tool::<PermanentDeleteEnvironmentTool>()
        .with_async_tool::<BatchPermanentDeleteEnvironmentsTool>()
        .with_async_tool::<SetEnvironmentProxyTool>()
        .with_async_tool::<SetEnvironmentAccountsTool>()
        .with_async_tool::<AssignEnvironmentTagsTool>()
        .with_async_tool::<BatchAssignEnvironmentTagsTool>()
        .with_async_tool::<RemoveEnvironmentTagTool>()
        .with_async_tool::<BatchRemoveEnvironmentTagsTool>()
        .with_async_tool::<MoveEnvironmentToGroupTool>()
        .with_async_tool::<BatchMoveEnvironmentsToGroupTool>()
        .with_async_tool::<ListEnvironmentUrlsTool>()
        .with_async_tool::<AddEnvironmentUrlTool>()
        .with_async_tool::<DeleteEnvironmentUrlTool>()
        .with_async_tool::<ClearEnvironmentUrlsTool>()
        .with_async_tool::<ListEnvironmentCookiesTool>()
        .with_async_tool::<AddEnvironmentCookieTool>()
        .with_async_tool::<DeleteEnvironmentCookieTool>()
        .with_async_tool::<ClearEnvironmentCookiesTool>()
        .with_async_tool::<ListEnvironmentPasskeysTool>()
        .into_iter()
        .collect()
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct EnvironmentIdentityInput {
    pub env_uuid: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct BatchEnvironmentIdentityInput {
    pub env_uuids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ListRecycleBinEnvironmentsInput {
    pub page: Option<i64>,
    pub page_size: Option<i64>,
    pub keyword: Option<String>,
    pub group_uuid: Option<String>,
    pub tag_uuids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct EnvironmentConfigInput {
    pub window_info: Value,
    pub basic_settings: Value,
    pub fingerprint_settings: Value,
    pub device_settings: Value,
    pub preference_settings: Value,
    pub project_metadata: Option<Value>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct EnvironmentCookieGroupInput {
    pub site: String,
    pub cookie_text: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct CreateEnvironmentInput {
    pub name: String,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub icon_color: Option<String>,
    pub group_uuid: Option<String>,
    pub tag_uuids: Option<Vec<String>>,
    pub account_uuids: Option<Vec<String>>,
    pub proxy_uuid: Option<String>,
    pub cookies: Option<Vec<EnvironmentCookieGroupInput>>,
    pub config: EnvironmentConfigInput,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct UpdateEnvironmentInput {
    pub env_uuid: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub icon_color: Option<String>,
    /// Omit to keep the current group; an empty string removes the environment from its group.
    pub group_uuid: Option<String>,
    pub config: Option<EnvironmentConfigInput>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct SetEnvironmentProxyInput {
    pub env_uuid: String,
    pub proxy_uuid: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct SetEnvironmentAccountsInput {
    pub env_uuid: String,
    pub account_uuids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct AssignEnvironmentTagsInput {
    pub env_uuid: String,
    pub tag_uuids: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct BatchAssignEnvironmentTagsInput {
    pub env_uuids: Vec<String>,
    pub tag_uuid: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct RemoveEnvironmentTagInput {
    pub env_uuid: String,
    pub tag_uuid: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct BatchRemoveEnvironmentTagsInput {
    pub env_uuids: Vec<String>,
    pub tag_uuid: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct MoveEnvironmentToGroupInput {
    pub env_uuid: String,
    pub group_uuid: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct BatchMoveEnvironmentsToGroupInput {
    pub env_uuids: Vec<String>,
    pub group_uuid: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct EnvironmentUrlCreateInput {
    pub env_uuid: String,
    pub url: String,
    pub title: Option<String>,
    pub sort_order: Option<i32>,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct EnvironmentCookieCreateInput {
    pub env_uuid: String,
    pub site: String,
    pub cookie_text: String,
}

#[derive(Debug, Clone, Default, Deserialize, JsonSchema)]
pub struct ItemIdentityInput {
    pub id: i32,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct BatchGetEnvironmentsOutput {
    pub items: Vec<EnvironmentSummary>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ListRecycleBinEnvironmentsOutput {
    pub items: Vec<EnvironmentSummary>,
    pub total: i64,
    pub page: i64,
    pub page_size: i64,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvironmentMutationOutput {
    pub success: bool,
    pub uuid: Option<String>,
    pub uuids: Option<Vec<String>>,
    pub id: Option<i32>,
    pub data: Option<Value>,
    /// Fork 新增：新建的环境能否通过 MCP 使用（授权列表生效时为 false，要先加进授权列表）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorized: Option<bool>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvironmentSummary {
    pub uuid: String,
    pub name: String,
    pub description: Option<String>,
    pub status: String,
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
pub struct EnvironmentUrlSummary {
    pub id: i32,
    pub url: String,
    pub title: Option<String>,
    pub sort_order: Option<i32>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ListEnvironmentUrlsOutput {
    pub env_uuid: String,
    pub items: Vec<EnvironmentUrlSummary>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvironmentCookieSummary {
    pub site: String,
    pub cookie_text: String,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ListEnvironmentCookiesOutput {
    pub env_uuid: String,
    pub items: Vec<EnvironmentCookieSummary>,
}

/// 一条通行密钥的元数据。私钥只在应用和内核之间传递，这里不返回
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnvironmentPasskeySummary {
    pub id: i64,
    /// 站点（RP ID），如 webauthn.io
    pub rp_id: String,
    pub user_name: String,
    pub user_display_name: String,
    /// 凭据 ID（base64url，无填充）
    pub credential_id: String,
    pub sign_count: i64,
    pub discoverable: bool,
    /// 创建时间，Unix 毫秒
    pub created_at_ms: i64,
    /// 最近一次使用时间，Unix 毫秒
    pub last_used_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ListEnvironmentPasskeysOutput {
    pub env_uuid: String,
    pub items: Vec<EnvironmentPasskeySummary>,
}

struct BatchGetEnvironmentsTool;
struct CreateEnvironmentTool;
struct UpdateEnvironmentTool;
struct DeleteEnvironmentTool;
struct BatchDeleteEnvironmentsTool;
struct ListRecycleBinEnvironmentsTool;
struct RestoreEnvironmentTool;
struct BatchRestoreEnvironmentsTool;
struct PermanentDeleteEnvironmentTool;
struct BatchPermanentDeleteEnvironmentsTool;
struct SetEnvironmentProxyTool;
struct SetEnvironmentAccountsTool;
struct AssignEnvironmentTagsTool;
struct BatchAssignEnvironmentTagsTool;
struct RemoveEnvironmentTagTool;
struct BatchRemoveEnvironmentTagsTool;
struct MoveEnvironmentToGroupTool;
struct BatchMoveEnvironmentsToGroupTool;
struct ListEnvironmentUrlsTool;
struct AddEnvironmentUrlTool;
struct DeleteEnvironmentUrlTool;
struct ClearEnvironmentUrlsTool;
struct ListEnvironmentCookiesTool;
struct AddEnvironmentCookieTool;
struct DeleteEnvironmentCookieTool;
struct ClearEnvironmentCookiesTool;
struct ListEnvironmentPasskeysTool;

macro_rules! environment_uuid_tool {
    ($tool:ident, $input:ty, $output:ty, $name:literal, $description:literal, |$service:ident, $param:ident| $body:block) => {
        impl ToolBase for $tool {
            type Parameter = $input;
            type Output = $output;
            type Error = McpToolError;

            fn name() -> Cow<'static, str> {
                $name.into()
            }

            fn description() -> Option<Cow<'static, str>> {
                Some($description.into())
            }
        }

        impl AsyncTool<McpServer> for $tool {
            async fn invoke(
                $service: &McpServer,
                $param: Self::Parameter,
            ) -> Result<Self::Output, Self::Error> {
                $service.require_manage().await?;
                $body
            }
        }
    };
}

environment_uuid_tool!(
    BatchGetEnvironmentsTool,
    BatchEnvironmentIdentityInput,
    BatchGetEnvironmentsOutput,
    "mz_batch_get_environments",
    "Get multiple MZ指纹浏览器 environments by UUID.",
    |service, param| {
        let env_uuids = require_env_uuids(param.env_uuids)?;
        let items = service.bridge().batch_get_environments(env_uuids).await?;

        Ok(BatchGetEnvironmentsOutput {
            items: sort_environment_map(items).into_iter().map(map_environment_detail).collect(),
        })
    }
);

environment_uuid_tool!(
    CreateEnvironmentTool,
    CreateEnvironmentInput,
    EnvironmentMutationOutput,
    "mz_create_environment",
    "Create a MZ指纹浏览器 environment. On a headless server that enforces the MCP authorized list (allowedEnvironmentUuids set, MZ_MCP_ALL_ENVIRONMENTS not 1) the new environment is NOT authorized: it is not listed and cannot be started, changed or used by page tools over MCP until its uuid is added to the list. `authorized` in the result says whether it is usable.",
    |service, param| {
        if param.name.trim().is_empty() {
            return Err(McpToolError::invalid_params("name is required"));
        }

        let data = service
            .bridge()
            .create_environment(&serde_json::json!({
                "name": param.name.trim(),
                "description": normalize_optional(param.description),
                "icon": normalize_optional(param.icon),
                "icon_color": normalize_optional(param.icon_color),
                "group_uuid": normalize_optional(param.group_uuid),
                "tag_uuids": normalize_string_vec_optional(param.tag_uuids),
                "account_uuids": normalize_string_vec_optional(param.account_uuids),
                "proxy_uuid": normalize_optional(param.proxy_uuid),
                "cookies": param.cookies,
                "config": map_environment_config(param.config),
            }))
            .await?;

        let uuid = extract_uuid(&data);
        let access = &service.config().access;
        // Fork 新增：授权列表生效时新环境不在列表里，MCP 用不了它（NEW-01）
        let authorized = access
            .restricts_environment_scope()
            .then(|| uuid.as_deref().is_some_and(|id| access.authorizes_environment(id)));
        Ok(EnvironmentMutationOutput {
            success: true,
            uuid,
            uuids: None,
            id: extract_id(&data),
            data: Some(data),
            authorized,
        })
    }
);

environment_uuid_tool!(
    UpdateEnvironmentTool,
    UpdateEnvironmentInput,
    EnvironmentMutationOutput,
    "mz_update_environment",
    "Update a MZ指纹浏览器 environment. Only the fields you pass change (group_uuid omitted keeps the group; empty string removes it).",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        // Fork 修改：业务层每次都按请求写分组，没传 group_uuid 时会把分组清空；这里补上当前分组
        let current = service.bridge().get_environment(&env_uuid).await?;
        let group_uuid = super::validate::patch_reference(param.group_uuid, current.group.map(|g| g.uuid));
        if let Some(group) = &group_uuid {
            let groups = service.bridge().list_groups().await?;
            if !groups.items.iter().any(|g| &g.uuid == group) {
                return Err(McpToolError::coded("GROUP_NOT_FOUND", "Group not found"));
            }
        }
        service
            .bridge()
            .update_environment(&serde_json::json!({
                "uuid": env_uuid.clone(),
                "name": param.name.as_deref().map(str::trim).filter(|v| !v.is_empty()),
                "description": normalize_optional(param.description),
                "icon": normalize_optional(param.icon),
                "icon_color": normalize_optional(param.icon_color),
                "group_uuid": group_uuid,
                "config": param.config.map(map_environment_config),
            }))
            .await?;

        Ok(EnvironmentMutationOutput {
            success: true,
            uuid: Some(env_uuid),
            uuids: None,
            id: None,
            data: None,
            authorized: None,
        })
    }
);

environment_uuid_tool!(
    DeleteEnvironmentTool,
    EnvironmentIdentityInput,
    EnvironmentMutationOutput,
    "mz_delete_environment",
    "Delete a MZ指纹浏览器 environment by UUID.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        service.bridge().delete_environment(&env_uuid).await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    BatchDeleteEnvironmentsTool,
    BatchEnvironmentIdentityInput,
    EnvironmentMutationOutput,
    "mz_batch_delete_environments",
    "Delete multiple MZ指纹浏览器 environments by UUID.",
    |service, param| {
        let env_uuids = require_env_uuids(param.env_uuids)?;
        service.bridge().batch_delete_environments(env_uuids.clone()).await?;

        Ok(success_uuids_output(env_uuids))
    }
);

environment_uuid_tool!(
    ListRecycleBinEnvironmentsTool,
    ListRecycleBinEnvironmentsInput,
    ListRecycleBinEnvironmentsOutput,
    "mz_list_recycle_bin_environments",
    "List deleted MZ指纹浏览器 environments in the recycle bin.",
    |service, param| {
        let (page, page_size) = super::validate::pagination(param.page, param.page_size, 20)?;
        let filters = list_environment_filters(param.keyword, param.group_uuid, param.tag_uuids);
        // Fork 修改：授权列表生效时只列授权环境（NEW-01）
        let (items, total) = if service.config().access.restricts_environment_scope() {
            super::scope::paginate_authorized(&service.config().access, page, page_size, |page, page_size| {
                let filters = filters.clone();
                async move {
                    let response = service
                        .bridge()
                        .list_recycle_bin_environments(LocalApiListEnvironmentsRequest { page, page_size, filters })
                        .await?;
                    Ok((response.items, response.total))
                }
            })
            .await?
        } else {
            let response = service
                .bridge()
                .list_recycle_bin_environments(LocalApiListEnvironmentsRequest { page, page_size, filters })
                .await?;
            (response.items, response.total)
        };

        Ok(ListRecycleBinEnvironmentsOutput {
            items: items.into_iter().map(map_environment_detail).collect(),
            total,
            page,
            page_size,
        })
    }
);

environment_uuid_tool!(
    RestoreEnvironmentTool,
    EnvironmentIdentityInput,
    EnvironmentMutationOutput,
    "mz_restore_environment",
    "Restore a deleted MZ指纹浏览器 environment from the recycle bin.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        // Fork 修改：不在回收站里的环境报错（之前静默成功，NEW-02）
        require_in_recycle_bin(service, std::slice::from_ref(&env_uuid)).await?;
        service.bridge().restore_environment(&env_uuid).await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    BatchRestoreEnvironmentsTool,
    BatchEnvironmentIdentityInput,
    EnvironmentMutationOutput,
    "mz_batch_restore_environments",
    "Restore multiple deleted MZ指纹浏览器 environments from the recycle bin.",
    |service, param| {
        let env_uuids = require_env_uuids(param.env_uuids)?;
        require_in_recycle_bin(service, &env_uuids).await?;
        service.bridge().batch_restore_environments(env_uuids.clone()).await?;

        Ok(success_uuids_output(env_uuids))
    }
);

environment_uuid_tool!(
    PermanentDeleteEnvironmentTool,
    EnvironmentIdentityInput,
    EnvironmentMutationOutput,
    "mz_permanent_delete_environment",
    "Permanently delete an environment from the recycle bin.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        // Fork 修改：不在回收站里的环境报错（之前静默成功，NEW-02）
        require_in_recycle_bin(service, std::slice::from_ref(&env_uuid)).await?;
        service.bridge().permanent_delete_environment(&env_uuid).await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    BatchPermanentDeleteEnvironmentsTool,
    BatchEnvironmentIdentityInput,
    EnvironmentMutationOutput,
    "mz_batch_permanent_delete_environments",
    "Permanently delete multiple environments from the recycle bin.",
    |service, param| {
        let env_uuids = require_env_uuids(param.env_uuids)?;
        require_in_recycle_bin(service, &env_uuids).await?;
        service.bridge().batch_permanent_delete_environments(env_uuids.clone()).await?;

        Ok(success_uuids_output(env_uuids))
    }
);

environment_uuid_tool!(
    SetEnvironmentProxyTool,
    SetEnvironmentProxyInput,
    EnvironmentMutationOutput,
    "mz_set_environment_proxy",
    "Assign or clear a proxy for a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        service
            .bridge()
            .set_environment_proxy(&serde_json::json!({
                "uuid": env_uuid.clone(),
                "proxy_uuid": normalize_optional(param.proxy_uuid),
            }))
            .await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    SetEnvironmentAccountsTool,
    SetEnvironmentAccountsInput,
    EnvironmentMutationOutput,
    "mz_set_environment_accounts",
    "Set account bindings for a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        let account_uuids = require_named_uuids("account_uuids", param.account_uuids)?;
        service
            .bridge()
            .set_environment_accounts(&serde_json::json!({
                "uuid": env_uuid.clone(),
                "account_uuids": account_uuids,
            }))
            .await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    AssignEnvironmentTagsTool,
    AssignEnvironmentTagsInput,
    EnvironmentMutationOutput,
    "mz_assign_environment_tags",
    "Assign multiple tags to a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        let tag_uuids = require_named_uuids("tag_uuids", param.tag_uuids)?;
        service
            .bridge()
            .assign_tags(&serde_json::json!({
                "uuid": env_uuid.clone(),
                "tag_uuids": tag_uuids,
            }))
            .await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    BatchAssignEnvironmentTagsTool,
    BatchAssignEnvironmentTagsInput,
    EnvironmentMutationOutput,
    "mz_batch_assign_environment_tags",
    "Assign a tag to multiple MZ指纹浏览器 environments.",
    |service, param| {
        let env_uuids = require_env_uuids(param.env_uuids)?;
        let tag_uuid = require_non_empty("tag_uuid", param.tag_uuid)?;
        service
            .bridge()
            .batch_assign_tags(&serde_json::json!({
                "env_uuids": env_uuids.clone(),
                "tag_uuid": tag_uuid,
            }))
            .await?;

        Ok(success_uuids_output(env_uuids))
    }
);

environment_uuid_tool!(
    RemoveEnvironmentTagTool,
    RemoveEnvironmentTagInput,
    EnvironmentMutationOutput,
    "mz_remove_environment_tag",
    "Remove a tag from a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        let tag_uuid = require_non_empty("tag_uuid", param.tag_uuid)?;
        service
            .bridge()
            .remove_tag(&serde_json::json!({
                "uuid": env_uuid.clone(),
                "tag_uuid": tag_uuid,
            }))
            .await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    BatchRemoveEnvironmentTagsTool,
    BatchRemoveEnvironmentTagsInput,
    EnvironmentMutationOutput,
    "mz_batch_remove_environment_tags",
    "Remove one or all tags from multiple MZ指纹浏览器 environments.",
    |service, param| {
        let env_uuids = require_env_uuids(param.env_uuids)?;
        service
            .bridge()
            .batch_remove_tags(&serde_json::json!({
                "env_uuids": env_uuids.clone(),
                "tag_uuid": normalize_optional(param.tag_uuid),
            }))
            .await?;

        Ok(success_uuids_output(env_uuids))
    }
);

environment_uuid_tool!(
    MoveEnvironmentToGroupTool,
    MoveEnvironmentToGroupInput,
    EnvironmentMutationOutput,
    "mz_move_environment_to_group",
    "Move a MZ指纹浏览器 environment to a group or clear its group.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        service
            .bridge()
            .move_to_group(&serde_json::json!({
                "uuid": env_uuid.clone(),
                "group_uuid": normalize_optional(param.group_uuid),
            }))
            .await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    BatchMoveEnvironmentsToGroupTool,
    BatchMoveEnvironmentsToGroupInput,
    EnvironmentMutationOutput,
    "mz_batch_move_environments_to_group",
    "Move multiple MZ指纹浏览器 environments to a group.",
    |service, param| {
        let env_uuids = require_env_uuids(param.env_uuids)?;
        let group_uuid = require_non_empty("group_uuid", param.group_uuid)?;
        service
            .bridge()
            .batch_move_to_group(&serde_json::json!({
                "env_uuids": env_uuids.clone(),
                "group_uuid": group_uuid,
            }))
            .await?;

        Ok(success_uuids_output(env_uuids))
    }
);

environment_uuid_tool!(
    ListEnvironmentUrlsTool,
    EnvironmentIdentityInput,
    ListEnvironmentUrlsOutput,
    "mz_list_environment_urls",
    "List configured start URLs for a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        let items = service.bridge().list_environment_urls(&env_uuid).await?;

        Ok(ListEnvironmentUrlsOutput {
            env_uuid,
            items: items.into_iter().map(map_environment_url).collect(),
        })
    }
);

environment_uuid_tool!(
    AddEnvironmentUrlTool,
    EnvironmentUrlCreateInput,
    EnvironmentMutationOutput,
    "mz_add_environment_url",
    "Add a start URL to a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        let url = super::validate::http_url(&param.url)?;

        let data = service
            .bridge()
            .add_environment_url(&serde_json::json!({
                "environment_uuid": env_uuid.clone(),
                "url": url,
                "title": normalize_optional(param.title),
                "sort_order": param.sort_order,
            }))
            .await?;

        Ok(EnvironmentMutationOutput {
            success: true,
            uuid: Some(env_uuid),
            uuids: None,
            id: extract_id(&data),
            data: Some(data),
            authorized: None,
        })
    }
);

environment_uuid_tool!(
    DeleteEnvironmentUrlTool,
    ItemIdentityInput,
    EnvironmentMutationOutput,
    "mz_delete_environment_url",
    "Delete a stored environment URL by ID.",
    |service, param| {
        if param.id <= 0 {
            return Err(McpToolError::invalid_params("id must be greater than 0"));
        }
        super::scope::require_item_owner(service, "url", param.id).await?;
        service.bridge().delete_environment_url(param.id).await?;

        Ok(EnvironmentMutationOutput {
            success: true,
            uuid: None,
            uuids: None,
            id: Some(param.id),
            data: None,
            authorized: None,
        })
    }
);

environment_uuid_tool!(
    ClearEnvironmentUrlsTool,
    EnvironmentIdentityInput,
    EnvironmentMutationOutput,
    "mz_clear_environment_urls",
    "Clear all stored URLs for a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        service.bridge().clear_environment_urls(&env_uuid).await?;

        Ok(success_uuid_output(env_uuid))
    }
);

environment_uuid_tool!(
    ListEnvironmentCookiesTool,
    EnvironmentIdentityInput,
    ListEnvironmentCookiesOutput,
    "mz_list_environment_cookies",
    "List stored cookies for a MZ指纹浏览器 environment. The environment must be MCP-authorized (cookies are session secrets).",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        // Fork 修改：Cookie 能直接接管登录，和 CDP 地址一样只对授权环境开放
        service.require_environment(&env_uuid).await?;
        let items = service.bridge().list_environment_cookies(&env_uuid).await?;

        Ok(ListEnvironmentCookiesOutput {
            env_uuid,
            items: items.into_iter().map(map_environment_cookie).collect(),
        })
    }
);

environment_uuid_tool!(
    AddEnvironmentCookieTool,
    EnvironmentCookieCreateInput,
    EnvironmentMutationOutput,
    "mz_add_environment_cookie",
    "Add a cookie to a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        if param.site.trim().is_empty() {
            return Err(McpToolError::invalid_params("site is required"));
        }
        if param.cookie_text.trim().is_empty() {
            return Err(McpToolError::invalid_params("cookie_text is required"));
        }

        let data = service
            .bridge()
            .add_environment_cookie(&serde_json::json!({
                "environment_uuid": env_uuid.clone(),
                "site": param.site.trim(),
                "cookie_text": param.cookie_text.trim(),
            }))
            .await?;

        Ok(EnvironmentMutationOutput {
            success: true,
            uuid: Some(env_uuid),
            uuids: None,
            id: extract_id(&data),
            data: Some(data),
            authorized: None,
        })
    }
);

environment_uuid_tool!(
    DeleteEnvironmentCookieTool,
    ItemIdentityInput,
    EnvironmentMutationOutput,
    "mz_delete_environment_cookie",
    "Delete a stored environment cookie by ID.",
    |service, param| {
        if param.id <= 0 {
            return Err(McpToolError::invalid_params("id must be greater than 0"));
        }
        super::scope::require_item_owner(service, "cookie", param.id).await?;
        service.bridge().delete_environment_cookie(param.id).await?;

        Ok(EnvironmentMutationOutput {
            success: true,
            uuid: None,
            uuids: None,
            id: Some(param.id),
            data: None,
            authorized: None,
        })
    }
);

environment_uuid_tool!(
    ClearEnvironmentCookiesTool,
    EnvironmentIdentityInput,
    EnvironmentMutationOutput,
    "mz_clear_environment_cookies",
    "Clear all stored cookies for a MZ指纹浏览器 environment.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        service.bridge().clear_environment_cookies(&env_uuid).await?;

        Ok(success_uuid_output(env_uuid))
    }
);

// 只读：列出环境里网站创建的通行密钥（不含私钥）。删除只在界面里做
environment_uuid_tool!(
    ListEnvironmentPasskeysTool,
    EnvironmentIdentityInput,
    ListEnvironmentPasskeysOutput,
    "mz_list_environment_passkeys",
    "List passkeys (WebAuthn credentials) saved for a MZ指纹浏览器 environment: site (rp_id), user name, created and last used time. Read-only; private keys are never returned.",
    |service, param| {
        let env_uuid = require_env_uuid(&param.env_uuid)?;
        let items = service.bridge().list_environment_passkeys(&env_uuid).await?;

        Ok(ListEnvironmentPasskeysOutput {
            env_uuid,
            items: items.into_iter().map(map_environment_passkey).collect(),
        })
    }
);

fn sort_environment_map(
    items: HashMap<String, LocalApiEnvironmentDetailResponse>,
) -> Vec<LocalApiEnvironmentDetailResponse> {
    let mut items = items.into_values().collect::<Vec<_>>();
    items.sort_by(|left, right| left.environment.name.cmp(&right.environment.name));
    items
}

fn map_environment_detail(detail: LocalApiEnvironmentDetailResponse) -> EnvironmentSummary {
    EnvironmentSummary {
        uuid: detail.environment.uuid,
        name: detail.environment.name,
        description: detail.environment.description,
        status: detail.environment.status,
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

fn map_environment_url(item: LocalApiEnvironmentUrlItem) -> EnvironmentUrlSummary {
    EnvironmentUrlSummary {
        id: item.id,
        url: item.url,
        title: item.title,
        sort_order: item.sort_order,
    }
}

fn map_environment_cookie(item: LocalApiEnvironmentCookieItem) -> EnvironmentCookieSummary {
    EnvironmentCookieSummary {
        site: item.site,
        cookie_text: item.cookie_text,
    }
}

fn map_environment_passkey(
    item: business::services::passkeys::EnvironmentPasskeyDto,
) -> EnvironmentPasskeySummary {
    EnvironmentPasskeySummary {
        id: item.id,
        rp_id: item.rp_id,
        user_name: item.user_name,
        user_display_name: item.user_display_name,
        credential_id: item.credential_id,
        sign_count: item.sign_count,
        discoverable: item.discoverable,
        created_at_ms: item.created_at_ms,
        last_used_at_ms: item.last_used_at_ms,
    }
}

fn map_environment_config(config: EnvironmentConfigInput) -> Value {
    serde_json::json!({
        "window_info": config.window_info,
        "basic_settings": config.basic_settings,
        "fingerprint_settings": config.fingerprint_settings,
        "device_settings": config.device_settings,
        "preference_settings": config.preference_settings,
        "project_metadata": config.project_metadata,
    })
}

fn list_environment_filters(
    keyword: Option<String>,
    group_uuid: Option<String>,
    tag_uuids: Option<Vec<String>>,
) -> Option<LocalApiEnvironmentListFilters> {
    if keyword.is_some() || group_uuid.is_some() || tag_uuids.is_some() {
        Some(LocalApiEnvironmentListFilters {
            keyword: keyword.map(normalize_non_empty),
            group_uuid: group_uuid.map(normalize_non_empty),
            tag_uuids: normalize_string_vec_optional(tag_uuids),
        })
    } else {
        None
    }
}

/// Fork 新增：恢复 / 彻底删除只针对回收站里的环境。不存在 → ENV_NOT_FOUND；
/// 还没删除（不在回收站）→ ENV_NOT_IN_RECYCLE_BIN。
async fn require_in_recycle_bin(service: &McpServer, env_uuids: &[String]) -> Result<(), McpToolError> {
    let mut deleted = std::collections::HashSet::new();
    let mut page = 1;
    loop {
        let response = service
            .bridge()
            .list_recycle_bin_environments(LocalApiListEnvironmentsRequest { page, page_size: 200, filters: None })
            .await?;
        let count = response.items.len() as i64;
        deleted.extend(response.items.into_iter().map(|item| item.environment.uuid));
        if env_uuids.iter().all(|id| deleted.contains(id)) || count < 200 || page * 200 >= response.total || page >= 500 {
            break;
        }
        page += 1;
    }
    let missing: Vec<&String> = env_uuids.iter().filter(|id| !deleted.contains(*id)).collect();
    let Some(first) = missing.first() else { return Ok(()) };
    let details = serde_json::json!({ "env_uuids": missing });
    if service.bridge().get_environment(first).await.is_ok() {
        return Err(McpToolError::coded(
            "ENV_NOT_IN_RECYCLE_BIN",
            "Environment is not in the recycle bin (delete it first)",
        )
        .with_details(details));
    }
    Err(McpToolError::coded("ENV_NOT_FOUND", "Environment not found").with_details(details))
}

fn success_uuid_output(uuid: String) -> EnvironmentMutationOutput {
    EnvironmentMutationOutput {
        success: true,
        uuid: Some(uuid),
        uuids: None,
        id: None,
        data: None,
        authorized: None,
    }
}

fn success_uuids_output(uuids: Vec<String>) -> EnvironmentMutationOutput {
    EnvironmentMutationOutput {
        success: true,
        uuid: None,
        uuids: Some(uuids),
        id: None,
        data: None,
        authorized: None,
    }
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
    require_named_uuids("env_uuids", values)
}

fn require_named_uuids(field: &str, values: Vec<String>) -> Result<Vec<String>, McpToolError> {
    let values = values
        .into_iter()
        .map(normalize_non_empty)
        .filter(|item| !item.is_empty())
        .collect::<Vec<_>>();

    if values.is_empty() {
        Err(McpToolError::invalid_params(format!(
            "{field} must contain at least one item"
        )))
    } else {
        Ok(values)
    }
}

fn require_non_empty(field: &str, value: String) -> Result<String, McpToolError> {
    let value = value.trim().to_string();
    if value.is_empty() {
        Err(McpToolError::invalid_params(format!("{field} is required")))
    } else {
        Ok(value)
    }
}

fn normalize_non_empty(value: String) -> String {
    value.trim().to_string()
}

fn normalize_optional(value: Option<String>) -> Option<String> {
    value.map(|item| item.trim().to_string()).filter(|item| !item.is_empty())
}

fn normalize_string_vec_optional(values: Option<Vec<String>>) -> Option<Vec<String>> {
    values
        .map(|items| {
            items
                .into_iter()
                .map(normalize_non_empty)
                .filter(|item| !item.is_empty())
                .collect::<Vec<_>>()
        })
        .filter(|items| !items.is_empty())
}

fn extract_uuid(value: &Value) -> Option<String> {
    value.get("uuid").and_then(Value::as_str).map(ToString::to_string)
}

fn extract_id(value: &Value) -> Option<i32> {
    value.get("id").and_then(Value::as_i64).map(|value| value as i32)
}
