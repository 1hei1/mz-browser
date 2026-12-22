mod act;
mod agent;
pub mod browser_kernels;
pub mod environments;
pub mod environments_extras;
pub mod groups;
pub mod proxies;
pub mod rpa;
pub(crate) mod scope;
pub mod tags;
pub mod validate;

use std::sync::Arc;

use futures::future::BoxFuture;
use rmcp::{
    ErrorData,
    handler::server::{
        router::tool::ToolRoute,
        tool::{DynCallToolHandler, ToolCallContext},
    },
    model::{CallToolResult, Content, JsonObject, ToolAnnotations},
};
use serde_json::Value;

use crate::mcp::{
    config::McpConfig,
    error::{ERROR_MARKER, McpToolError},
    server::McpServer,
};

/// The tools offered for the current access policy. The read-only base is always present;
/// page tools, page actions and management are separate opt-in tiers.
/// Fork 修改：每个工具都带 MCP annotations，业务错误统一以 `isError: true` 的结果返回。
pub fn routes(access: &McpConfig) -> Vec<ToolRoute<McpServer>> {
    tier_routes(access).into_iter().map(finish).collect()
}

fn tier_routes(access: &McpConfig) -> Vec<ToolRoute<McpServer>> {
    let mut routes = agent::routes(access.page_tools_enabled);
    if access.act_tools_enabled && access.page_tools_enabled {
        routes.extend(act::routes());
        if access.full_page_access_enabled {
            routes.extend(act::full_access_routes());
        }
    }
    if access.manage_tools_enabled {
        routes.extend(manage_routes());
    }
    routes
}

/// 只读 / 破坏性 / 幂等提示，按工具名归类。
pub(crate) fn annotations_for(name: &str) -> ToolAnnotations {
    let browser = name.starts_with("mz_browser_");
    let read_only = name.starts_with("mz_list_")
        || name.starts_with("mz_get_")
        || name.starts_with("mz_batch_get_")
        || matches!(
            name,
            "mz_browser_tabs" | "mz_browser_snapshot" | "mz_browser_screenshot" | "mz_browser_read_field"
                | "mz_rpa_step_reference"
        );
    let destructive = ["mz_delete_", "mz_batch_delete_", "mz_permanent_delete_", "mz_batch_permanent_delete_",
        "mz_clear_", "mz_remove_", "mz_batch_remove_", "mz_stop_", "mz_batch_stop_"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        || matches!(name, "mz_browser_close_tab" | "mz_set_environment_accounts" | "mz_update_rpa_task");
    let idempotent = read_only
        || ["mz_start_", "mz_batch_start_", "mz_stop_", "mz_batch_stop_", "mz_set_", "mz_update_", "mz_move_",
            "mz_batch_move_", "mz_assign_", "mz_batch_assign_", "mz_remove_", "mz_batch_remove_", "mz_clear_",
            "mz_delete_", "mz_batch_delete_", "mz_permanent_delete_", "mz_batch_permanent_delete_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || matches!(name, "mz_browser_set_window_size" | "mz_browser_select_option" | "mz_browser_close_tab");
    let mut annotations = ToolAnnotations::new().read_only(read_only).open_world(browser);
    if !read_only {
        annotations = annotations.destructive(destructive).idempotent(idempotent);
    } else {
        annotations = annotations.idempotent(true);
    }
    annotations
}

/// 加上 annotations，并把工具的错误转成 `isError: true` 的结果。
fn finish(mut route: ToolRoute<McpServer>) -> ToolRoute<McpServer> {
    route.attr.annotations = Some(annotations_for(&route.attr.name));
    let inner = route.call.clone();
    let schema = route.attr.input_schema.clone();
    ToolRoute::new_dyn(route.attr, catch_errors(inner, schema))
}

fn catch_errors(
    inner: Arc<DynCallToolHandler<McpServer>>,
    schema: Arc<JsonObject>,
) -> impl for<'a> Fn(ToolCallContext<'a, McpServer>) -> BoxFuture<'a, Result<CallToolResult, ErrorData>>
+ Send
+ Sync
+ 'static {
    move |context| {
        // Fork 新增：授权列表以外的环境统一在这里拒绝（NEW-01）
        if let Some(error) =
            scope::scope_violation(&context.service.config().access, &context.name, context.arguments.as_ref())
        {
            return Box::pin(async move { Ok(error_result(&error.into())) });
        }
        let arguments = context.arguments.clone();
        let schema = schema.clone();
        let call = inner(context);
        Box::pin(async move {
            match call.await {
                Ok(result) => Ok(result),
                Err(error) => match describe_type_error(&error, &schema, arguments.as_ref()) {
                    Some(message) => Ok(error_result(&McpToolError::coded("INVALID_PARAMS", message).into())),
                    None => Ok(error_result(&error)),
                },
            }
        })
    }
}

/// Fork 新增：参数类型错误（serde 的 `invalid type: integer 123, expected a string`）说清是哪个参数：
/// `Invalid parameter <field>: expected string`。只看顶层参数和数组元素。
fn describe_type_error(error: &ErrorData, schema: &JsonObject, args: Option<&JsonObject>) -> Option<String> {
    if error.code != rmcp::model::ErrorCode::INVALID_PARAMS
        || error.data.as_ref().is_some_and(|data| data.get(ERROR_MARKER).is_some())
        || !(error.message.contains("invalid type") || error.message.contains("invalid value"))
    {
        return None;
    }
    let properties = schema.get("properties")?.as_object()?;
    for (field, value) in args? {
        let Some(property) = properties.get(field) else { continue };
        let Some(expected) = schema_types(property, schema) else { continue };
        if !expected.iter().any(|t| type_matches(t, value)) {
            return Some(format!("Invalid parameter {field}: expected {}", describe_types(&expected)));
        }
        if let (Value::Array(items), Some(item_schema)) = (value, property.get("items")) {
            if let Some(item_types) = schema_types(item_schema, schema) {
                if items.iter().any(|item| !item_types.iter().any(|t| type_matches(t, item))) {
                    return Some(format!(
                        "Invalid parameter {field}: expected an array of {}",
                        describe_types(&item_types)
                    ));
                }
            }
        }
    }
    None
}

/// 属性允许的 JSON 类型；不限类型时返回 None。
fn schema_types(property: &Value, root: &JsonObject) -> Option<Vec<String>> {
    match property.get("type") {
        Some(Value::String(t)) => return Some(vec![t.clone()]),
        Some(Value::Array(types)) => return Some(types.iter().filter_map(Value::as_str).map(str::to_string).collect()),
        _ => {}
    }
    if let Some(reference) = property.get("$ref").and_then(Value::as_str) {
        let name = reference.rsplit('/').next()?;
        let defs = root.get("$defs").or_else(|| root.get("definitions"))?;
        return schema_types(defs.get(name)?, root).or_else(|| Some(vec!["object".into()]));
    }
    let variants = property.get("anyOf").or_else(|| property.get("oneOf"))?.as_array()?;
    let mut types = Vec::new();
    for variant in variants {
        types.extend(schema_types(variant, root)?);
    }
    Some(types)
}

fn type_matches(expected: &str, value: &Value) -> bool {
    match expected {
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "null" => value.is_null(),
        _ => true,
    }
}

fn describe_types(types: &[String]) -> String {
    let named: Vec<&str> = types.iter().map(String::as_str).filter(|t| *t != "null").collect();
    if named.is_empty() { "null".into() } else { named.join(" or ") }
}

/// 工具出错时的结果：`{"error":{"code","message",...}}`，`isError: true`。
pub(crate) fn error_result(error: &ErrorData) -> CallToolResult {
    let body = match error.data.as_ref().and_then(|data| data.get(ERROR_MARKER)) {
        Some(inner) => serde_json::json!({ "error": inner }),
        // 参数解析失败等 rmcp 自己的错误
        None if error.code == rmcp::model::ErrorCode::INVALID_PARAMS => {
            McpToolError::invalid_params(error.message.to_string()).to_json()
        }
        None => McpToolError::internal(error.message.to_string()).to_json(),
    };
    CallToolResult::error(vec![Content::text(body.to_string())])
}

fn manage_routes() -> Vec<ToolRoute<McpServer>> {
    let mut routes = Vec::new();
    routes.extend(browser_kernels::routes());
    routes.extend(environments::routes());
    routes.extend(environments_extras::routes());
    routes.extend(groups::routes());
    routes.extend(proxies::routes());
    routes.extend(rpa::routes());
    routes.extend(tags::routes());
    routes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(access: &McpConfig) -> Vec<String> {
        routes(access).iter().map(|route| route.attr.name.to_string()).collect()
    }

    #[test]
    fn each_tier_adds_its_own_tools_and_the_default_is_read_only() {
        let mut access = McpConfig::default();
        let base = names(&access);
        assert_eq!(base.len(), 2);
        assert!(base.iter().all(|n| n.contains("authorized")));

        access.page_tools_enabled = true;
        assert_eq!(names(&access).len(), 4);
        access.act_tools_enabled = true;
        let act = names(&access);
        assert_eq!(act.len(), 18);
        assert!(act.contains(&"mz_browser_close_tab".to_string()));
        assert!(act.contains(&"mz_browser_dialog".to_string()));
        assert!(act.contains(&"mz_browser_click".to_string()));
        assert!(!act.iter().any(|n| n.starts_with("mz_create") || n.starts_with("mz_delete")));

        // the highest tier adds the field-read and file-upload tools, only on top of page actions
        access.full_page_access_enabled = true;
        let full = names(&access);
        assert_eq!(full.len(), 20);
        assert!(full.contains(&"mz_browser_upload_file".to_string()));
        assert!(full.contains(&"mz_browser_read_field".to_string()));
        access.full_page_access_enabled = false;
        assert!(!names(&access).contains(&"mz_browser_read_field".to_string()));
        let full_without_act = McpConfig { page_tools_enabled: true, full_page_access_enabled: true, ..McpConfig::default() };
        assert!(!names(&full_without_act).contains(&"mz_browser_read_field".to_string()));

        // an act flag without page reading never exposes act tools
        let orphan = McpConfig { act_tools_enabled: true, ..McpConfig::default() };
        assert_eq!(names(&orphan).len(), 2);

        let manage = McpConfig { manage_tools_enabled: true, ..McpConfig::default() };
        let manage_names = names(&manage);
        assert!(manage_names.len() > 30);
        assert!(manage_names.contains(&"mz_create_environment".to_string()));
        assert!(!manage_names.contains(&"mz_browser_click".to_string()));
    }

    #[test]
    fn tool_names_are_unique_with_every_tier_on() {
        let all = McpConfig {
            page_tools_enabled: true,
            act_tools_enabled: true,
            manage_tools_enabled: true,
            full_page_access_enabled: true,
            ..McpConfig::default()
        };
        let mut seen = names(&all);
        let total = seen.len();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), total, "duplicate tool names");
    }

    #[test]
    fn every_tool_is_annotated_and_destructive_tools_say_so() {
        let all = McpConfig {
            page_tools_enabled: true,
            act_tools_enabled: true,
            manage_tools_enabled: true,
            full_page_access_enabled: true,
            ..McpConfig::default()
        };
        for route in routes(&all) {
            let annotations = route.attr.annotations.clone().expect("annotations");
            let name = route.attr.name.to_string();
            if name.starts_with("mz_delete_") || name.starts_with("mz_permanent_delete_") {
                assert_eq!(annotations.read_only_hint, Some(false), "{name}");
                assert_eq!(annotations.destructive_hint, Some(true), "{name}");
            }
            if name == "mz_browser_snapshot" || name.starts_with("mz_list_") {
                assert_eq!(annotations.read_only_hint, Some(true), "{name}");
            }
        }
        let shot = routes(&all).into_iter().find(|r| r.attr.name == "mz_browser_screenshot").unwrap();
        assert!(shot.attr.output_schema.is_some());
    }

    #[test]
    fn type_errors_name_the_parameter() {
        let schema: JsonObject = serde_json::from_value(serde_json::json!({
            "type": "object",
            "properties": {
                "env_uuid": { "type": "string" },
                "page": { "type": ["integer", "null"], "format": "int64" },
                "env_uuids": { "type": "array", "items": { "type": "string" } },
                "config": { "anyOf": [{ "$ref": "#/$defs/Config" }, { "type": "null" }] },
                "any": true
            },
            "$defs": { "Config": { "type": "object" } }
        }))
        .unwrap();
        let error = ErrorData::invalid_params("failed to deserialize parameters: invalid type: integer `123`, expected a string", None);
        let check = |args: Value| {
            describe_type_error(&error, &schema, args.as_object())
        };
        assert_eq!(check(serde_json::json!({ "env_uuid": 123 })).unwrap(), "Invalid parameter env_uuid: expected string");
        assert_eq!(check(serde_json::json!({ "env_uuid": "a", "page": "1" })).unwrap(), "Invalid parameter page: expected integer");
        assert_eq!(
            check(serde_json::json!({ "env_uuids": ["a", 1] })).unwrap(),
            "Invalid parameter env_uuids: expected an array of string"
        );
        assert_eq!(check(serde_json::json!({ "config": "x" })).unwrap(), "Invalid parameter config: expected object");
        assert!(check(serde_json::json!({ "page": null, "any": 5, "config": {} })).is_none());
        // 其他错误不改
        let other = ErrorData::invalid_params("failed to deserialize parameters: missing field `env_uuid`", None);
        assert!(describe_type_error(&other, &schema, serde_json::json!({}).as_object()).is_none());
    }

    #[test]
    fn errors_become_tool_results_with_a_code() {
        let error: ErrorData = McpToolError::invalid_params("环境不存在").into();
        let result = error_result(&error);
        assert_eq!(result.is_error, Some(true));
        let text = serde_json::to_string(&result.content).unwrap();
        assert!(text.contains("ENV_NOT_FOUND"), "{text}");
        let raw = ErrorData::invalid_params("failed to deserialize parameters: missing field `env_uuid`", None);
        let text = serde_json::to_string(&error_result(&raw).content).unwrap();
        assert!(text.contains("Missing required parameter: env_uuid"), "{text}");
    }
}
