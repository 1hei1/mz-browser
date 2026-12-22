//! Fork 新增：无界面服务器模式下，MCP 授权列表（allowedEnvironmentUuids）同样限制管理工具（NEW-01）。
//!
//! - 参数里带 `env_uuid` / `env_uuids` 的工具由 [`scope_violation`] 在 `tools::finish` 统一拦截，
//!   授权列表以外的环境报 ENVIRONMENT_NOT_AUTHORIZED（批量启停例外：逐项报错，见 environments.rs）。
//! - 按 URL / Cookie 编号操作的工具先查编号属于哪个环境（[`require_item_owner`]）。
//! - 环境列表、回收站列表只返回授权环境；分组 / 标签 / 代理的环境数只数授权环境。
//! - 新建环境不受限，但新环境不在授权列表里，加进列表之前 MCP 用不了它。
//!
//! 桌面版（以及 MZ_MCP_ALL_ENVIRONMENTS=1）不受影响：管理工具照旧能操作全部环境。
use rmcp::model::JsonObject;
use serde_json::{Value, json};

use crate::{
    local_api::entitys::LocalApiEnvironmentDetailResponse,
    mcp::{config::McpConfig, error::McpToolError, server::McpServer},
};

/// 逐项返回结果的批量工具：授权检查在工具里做，不整批拒绝
const PER_ITEM_TOOLS: &[&str] = &["mz_batch_start_environments", "mz_batch_stop_environments"];

/// 授权列表以外的环境
pub(crate) fn not_authorized(env_uuids: &[String]) -> McpToolError {
    McpToolError::coded(
        "ENVIRONMENT_NOT_AUTHORIZED",
        "Environment is not in the MCP authorized list (allowedEnvironmentUuids)",
    )
    .with_details(json!({ "env_uuids": env_uuids }))
}

/// 工具参数里的环境 ID（`env_uuid` 和 `env_uuids`，去掉空白）。
fn targeted_environments(args: Option<&JsonObject>) -> Vec<String> {
    let Some(args) = args else { return Vec::new() };
    let mut ids = Vec::new();
    if let Some(Value::String(id)) = args.get("env_uuid") {
        ids.push(id.trim().to_string());
    }
    if let Some(Value::Array(items)) = args.get("env_uuids") {
        ids.extend(items.iter().filter_map(Value::as_str).map(|id| id.trim().to_string()));
    }
    ids.retain(|id| !id.is_empty());
    ids
}

/// 统一的授权检查：返回 Some 时这次调用直接报错，不进工具。
pub(crate) fn scope_violation(access: &McpConfig, tool: &str, args: Option<&JsonObject>) -> Option<McpToolError> {
    if !access.restricts_environment_scope() || PER_ITEM_TOOLS.contains(&tool) {
        return None;
    }
    let mut denied: Vec<String> =
        targeted_environments(args).into_iter().filter(|id| !access.authorizes_environment(id)).collect();
    denied.dedup();
    (!denied.is_empty()).then(|| not_authorized(&denied))
}

/// URL / Cookie 编号所属的环境必须在授权列表里（编号不存在也按未授权处理，不暴露其他环境的数据）。
pub(crate) async fn require_item_owner(service: &McpServer, kind: &str, id: i32) -> Result<(), McpToolError> {
    let access = &service.config().access;
    if !access.restricts_environment_scope() {
        return Ok(());
    }
    let owner = service.bridge().dispatch_value("environments/item-owner", json!({ "kind": kind, "id": id })).await?;
    match owner["environment_uuid"].as_str() {
        Some(env) if access.authorizes_environment(env) => Ok(()),
        _ => Err(McpToolError::coded(
            "ENVIRONMENT_NOT_AUTHORIZED",
            "The item does not exist or belongs to an environment outside the MCP authorized list",
        )),
    }
}

/// 授权列表生效时，授权列表里（未删除）的环境；没有限制时返回 None。
pub(crate) async fn authorized_details(
    service: &McpServer,
) -> Result<Option<Vec<LocalApiEnvironmentDetailResponse>>, McpToolError> {
    let access = &service.config().access;
    if !access.restricts_environment_scope() {
        return Ok(None);
    }
    let mut items = Vec::new();
    for id in &access.allowed_environment_uuids {
        // 已删除 / 不存在的跳过
        if let Ok(detail) = service.bridge().get_environment(id).await {
            items.push(detail);
        }
    }
    Ok(Some(items))
}

/// 列表结果只留授权环境，再在本地分页（总数也是授权环境的数量）。
/// `fetch(page, page_size)` 按页取原始列表（每页 200 个，筛选条件由调用方带上）。
pub(crate) async fn paginate_authorized<F, Fut>(
    access: &McpConfig,
    page: i64,
    page_size: i64,
    mut fetch: F,
) -> Result<(Vec<LocalApiEnvironmentDetailResponse>, i64), McpToolError>
where
    F: FnMut(i64, i64) -> Fut,
    Fut: std::future::Future<Output = Result<(Vec<LocalApiEnvironmentDetailResponse>, i64), McpToolError>>,
{
    const CHUNK: i64 = 200;
    let mut kept = Vec::new();
    let mut fetched_page = 1;
    loop {
        let (items, total) = fetch(fetched_page, CHUNK).await?;
        let count = items.len() as i64;
        kept.extend(items.into_iter().filter(|item| access.authorizes_environment(&item.environment.uuid)));
        if count < CHUNK || fetched_page * CHUNK >= total || fetched_page >= 500 {
            break;
        }
        fetched_page += 1;
    }
    let total = kept.len() as i64;
    let start = ((page - 1) * page_size).max(0) as usize;
    let items = kept.into_iter().skip(start).take(page_size as usize).collect();
    Ok((items, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALLOWED: &str = "86b388b5-bc92-c28f-020f-883237b32637";
    const OTHER: &str = "0eb37a2e-0000-4000-8000-000000000000";

    fn scoped() -> McpConfig {
        McpConfig {
            allowed_environment_uuids: vec![ALLOWED.into()],
            scope_manage_tools: true,
            allow_all_environments: false,
            enabled: true,
            ..McpConfig::default()
        }
    }

    fn args(value: Value) -> JsonObject {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn tools_targeting_an_environment_outside_the_list_are_refused() {
        let access = scoped();
        for tool in ["mz_get_environment", "mz_start_environment", "mz_update_environment", "mz_list_environment_urls"] {
            let error = scope_violation(&access, tool, Some(&args(json!({ "env_uuid": OTHER })))).expect(tool);
            assert_eq!(error.code(), "ENVIRONMENT_NOT_AUTHORIZED");
            assert_eq!(error.to_json()["error"]["env_uuids"][0], OTHER);
            assert!(scope_violation(&access, tool, Some(&args(json!({ "env_uuid": ALLOWED })))).is_none());
        }
        // 批量：有一个未授权就整批拒绝（批量启停除外，逐项报错）
        let mixed = args(json!({ "env_uuids": [ALLOWED, OTHER], "tag_uuid": "t" }));
        assert!(scope_violation(&access, "mz_batch_assign_environment_tags", Some(&mixed)).is_some());
        assert!(scope_violation(&access, "mz_batch_start_environments", Some(&mixed)).is_none());
        // 空白也算同一个 ID
        assert!(scope_violation(&access, "mz_get_environment", Some(&args(json!({ "env_uuid": format!(" {ALLOWED} ") })))).is_none());
        // 不针对环境的工具不受影响
        assert!(scope_violation(&access, "mz_create_environment", Some(&args(json!({ "name": "x" })))).is_none());
        assert!(scope_violation(&access, "mz_list_environments", None).is_none());
    }

    #[test]
    fn desktop_mode_and_allow_all_are_not_scoped() {
        let desktop = McpConfig { scope_manage_tools: false, ..scoped() };
        assert!(scope_violation(&desktop, "mz_get_environment", Some(&args(json!({ "env_uuid": OTHER })))).is_none());
        let all = McpConfig { allow_all_environments: true, ..scoped() };
        assert!(scope_violation(&all, "mz_get_environment", Some(&args(json!({ "env_uuid": OTHER })))).is_none());
    }

    fn detail(uuid: &str) -> LocalApiEnvironmentDetailResponse {
        serde_json::from_value(json!({
            "environment": { "uuid": uuid, "name": uuid, "description": null, "status": "ready", "last_opened_at": null },
            "group": null, "proxy": null, "tags": []
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn lists_keep_only_authorized_environments_and_page_locally() {
        let mut access = scoped();
        let allowed: Vec<String> = (0..3).map(|i| format!("a-{i}")).collect();
        access.allowed_environment_uuids = allowed.clone();
        // 450 个环境，授权的 3 个分散在不同的页里
        let all: Vec<String> = (0..450)
            .map(|i| match i {
                5 => allowed[0].clone(),
                250 => allowed[1].clone(),
                449 => allowed[2].clone(),
                _ => format!("o-{i}"),
            })
            .collect();
        let fetch = |page: i64, page_size: i64| {
            let all = all.clone();
            async move {
                let start = ((page - 1) * page_size) as usize;
                let items = all.iter().skip(start).take(page_size as usize).map(|id| detail(id)).collect();
                Ok((items, all.len() as i64))
            }
        };
        let (items, total) = paginate_authorized(&access, 1, 2, fetch).await.unwrap();
        assert_eq!(total, 3);
        assert_eq!(items.iter().map(|i| i.environment.uuid.clone()).collect::<Vec<_>>(), allowed[..2].to_vec());
        let (items, _) = paginate_authorized(&access, 2, 2, fetch).await.unwrap();
        assert_eq!(items[0].environment.uuid, allowed[2]);
    }
}
