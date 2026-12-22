use axum::http::StatusCode;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;

use crate::{
    app::handle::get_app_handle,
    domain::environment::EnvironmentStatus,
    local_api::{
        client::business::dispatch_data_request,
        entitys::{
            LocalApiBrowserKernelListResponse, LocalApiEnvironmentActionResponse,
            LocalApiEnvironmentDetailResponse, LocalApiEnvironmentListResponse,
            LocalApiGroupListResponse, LocalApiProxyDetail, LocalApiProxyListResponse,
            LocalApiTagItem,
        },
    },
    mcp::error::McpToolError,
    services::environment::{
        BatchLaunchResult, CdpEndpointResponse, EnvironmentLaunchRuntimeService, KernelService,
    },
};

#[derive(Debug, Clone, Default)]
pub struct LocalApiBridge;

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct LocalApiEnvironmentListFilters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_uuid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag_uuids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LocalApiListEnvironmentsRequest {
    pub page: i64,
    pub page_size: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<LocalApiEnvironmentListFilters>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub struct LocalApiListProxiesFilters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyword: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LocalApiListProxiesRequest {
    pub page: i64,
    pub page_size: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<LocalApiListProxiesFilters>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LocalApiListBrowserKernelsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub type_code: Option<String>,
}

impl LocalApiBridge {
    pub fn new() -> Self {
        Self
    }

    pub async fn list_environments(
        &self,
        request: LocalApiListEnvironmentsRequest,
    ) -> Result<LocalApiEnvironmentListResponse, McpToolError> {
        self.dispatch_business("environments/list", &request).await
    }

    pub async fn get_environment(
        &self,
        env_uuid: &str,
    ) -> Result<LocalApiEnvironmentDetailResponse, McpToolError> {
        self.dispatch_business(
            "environments/detail",
            &json!({ "uuid": env_uuid }),
        )
        .await
    }

    pub async fn start_environment(
        &self,
        env_uuid: &str,
    ) -> Result<LocalApiEnvironmentActionResponse, McpToolError> {
        let app = get_app_handle().map_err(|error| McpToolError::internal(error.to_string()))?;
        let launch_paths = EnvironmentLaunchRuntimeService::resolve_launch_paths(&app)
            .map_err(|error| McpToolError::internal(error.to_string()))?;

        EnvironmentLaunchRuntimeService::start_environment_by_uuid(
            env_uuid.to_string(),
            launch_paths,
            None,
            None,
        )
        .await
        .map_err(|error| McpToolError::upstream(error.to_string()))?;

        Ok(LocalApiEnvironmentActionResponse {
            env_uuid: env_uuid.to_string(),
            success: true,
        })
    }

    pub async fn stop_environment(
        &self,
        env_uuid: &str,
    ) -> Result<LocalApiEnvironmentActionResponse, McpToolError> {
        KernelService::stop_environment(env_uuid.to_string())
            .await
            .map_err(|error| McpToolError::upstream(error.to_string()))?;

        Ok(LocalApiEnvironmentActionResponse {
            env_uuid: env_uuid.to_string(),
            success: true,
        })
    }

    pub async fn batch_start_environments(
        &self,
        env_uuids: Vec<String>,
    ) -> Result<Vec<BatchLaunchResult>, McpToolError> {
        let app = get_app_handle().map_err(|error| McpToolError::internal(error.to_string()))?;
        let launch_paths = EnvironmentLaunchRuntimeService::resolve_launch_paths(&app)
            .map_err(|error| McpToolError::internal(error.to_string()))?;

        EnvironmentLaunchRuntimeService::batch_start_environments_by_uuid(
            env_uuids,
            launch_paths,
            None,
            None,
        )
        .await
        .map_err(|error| McpToolError::upstream(error.to_string()))
    }

    pub async fn batch_stop_environments(
        &self,
        env_uuids: Vec<String>,
    ) -> Result<Vec<BatchLaunchResult>, McpToolError> {
        KernelService::batch_stop_environments(env_uuids)
            .await
            .map_err(|error| McpToolError::upstream(error.to_string()))
    }

    pub async fn get_environment_status(
        &self,
        env_uuid: &str,
    ) -> Result<Option<EnvironmentStatus>, McpToolError> {
        KernelService::get_environment_status(env_uuid.to_string())
            .await
            .map_err(|error| McpToolError::upstream(error.to_string()))
    }

    pub async fn get_environment_cdp_endpoint(
        &self,
        env_uuid: &str,
    ) -> Result<Option<CdpEndpointResponse>, McpToolError> {
        KernelService::get_cdp_endpoint(env_uuid.to_string())
            .await
            .map_err(|error| McpToolError::upstream(error.to_string()))
    }

    /// Fork 修改：业务路由 groups/list 返回的是分组数组（不是 `{items}`），之前按对象解析，
    /// 空库和有分组时都报解析错误。现在两种形状都认。
    pub async fn list_groups(&self) -> Result<LocalApiGroupListResponse, McpToolError> {
        let value: serde_json::Value = self.dispatch_business("groups/list", &json!({})).await?;
        parse_group_list(value)
    }

    pub async fn create_group<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<serde_json::Value, McpToolError> {
        self.dispatch_business("groups/create", payload).await
    }

    pub async fn update_group<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value =
            self.dispatch_business("groups/update", payload).await?;
        Ok(())
    }

    pub async fn delete_group(&self, group_uuid: &str) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "groups/delete",
                &json!({ "uuid": group_uuid }),
            )
            .await?;
        Ok(())
    }

    pub async fn list_tags(&self) -> Result<Vec<LocalApiTagItem>, McpToolError> {
        self.dispatch_business("tags/list", &json!({})).await
    }

    pub async fn create_tag<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<serde_json::Value, McpToolError> {
        self.dispatch_business("tags/create", payload).await
    }

    pub async fn update_tag<T: Serialize + ?Sized>(&self, payload: &T) -> Result<(), McpToolError> {
        let _: serde_json::Value =
            self.dispatch_business("tags/update", payload).await?;
        Ok(())
    }

    pub async fn delete_tag(&self, tag_uuid: &str) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business("tags/delete", &json!({ "uuid": tag_uuid }))
            .await?;
        Ok(())
    }

    pub async fn list_proxies(
        &self,
        request: LocalApiListProxiesRequest,
    ) -> Result<LocalApiProxyListResponse, McpToolError> {
        self.dispatch_business("proxies/list", &request).await
    }

    pub async fn get_proxy(&self, proxy_uuid: &str) -> Result<LocalApiProxyDetail, McpToolError> {
        self.dispatch_business(
            "proxies/detail",
            &json!({ "uuid": proxy_uuid }),
        )
        .await
    }

    pub async fn create_proxy<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<serde_json::Value, McpToolError> {
        self.dispatch_business("proxies/create", payload).await
    }

    pub async fn update_proxy<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value =
            self.dispatch_business("proxies/update", payload).await?;
        Ok(())
    }

    pub async fn delete_proxy(&self, proxy_uuid: &str) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "proxies/delete",
                &json!({ "uuid": proxy_uuid }),
            )
            .await?;
        Ok(())
    }

    pub async fn batch_delete_proxies(&self, proxy_uuids: Vec<String>) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "proxies/batch-delete",
                &json!({ "uuids": proxy_uuids }),
            )
            .await?;
        Ok(())
    }

    pub async fn list_browser_kernels(
        &self,
        request: LocalApiListBrowserKernelsRequest,
    ) -> Result<LocalApiBrowserKernelListResponse, McpToolError> {
        self.dispatch_business("browser-kernels/list", &request)
            .await
    }

    pub async fn batch_get_environments(
        &self,
        env_uuids: Vec<String>,
    ) -> Result<crate::local_api::entitys::LocalApiBatchEnvironmentDetailResponse, McpToolError>
    {
        self.dispatch_business(
            "environments/batch-detail",
            &json!({ "uuids": env_uuids }),
        )
        .await
    }

    pub async fn create_environment<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<serde_json::Value, McpToolError> {
        self.dispatch_business("environments/create", payload)
            .await
    }

    pub async fn update_environment<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business("environments/update", payload)
            .await?;
        Ok(())
    }

    pub async fn delete_environment(&self, env_uuid: &str) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/delete",
                &json!({ "uuid": env_uuid }),
            )
            .await?;
        Ok(())
    }

    pub async fn batch_delete_environments(
        &self,
        env_uuids: Vec<String>,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/batch-delete",
                &json!({ "uuids": env_uuids }),
            )
            .await?;
        Ok(())
    }

    pub async fn list_recycle_bin_environments(
        &self,
        request: LocalApiListEnvironmentsRequest,
    ) -> Result<crate::local_api::entitys::LocalApiRecycleBinEnvironmentListResponse, McpToolError>
    {
        self.dispatch_business(
            "environments/recycle-bin/list",
            &request,
        )
        .await
    }

    pub async fn restore_environment(&self, env_uuid: &str) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/recycle-bin/restore",
                &json!({ "uuid": env_uuid }),
            )
            .await?;
        Ok(())
    }

    pub async fn batch_restore_environments(
        &self,
        env_uuids: Vec<String>,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/recycle-bin/batch-restore",
                &json!({ "uuids": env_uuids }),
            )
            .await?;
        Ok(())
    }

    pub async fn permanent_delete_environment(&self, env_uuid: &str) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/recycle-bin/permanent-delete",
                &json!({ "uuid": env_uuid }),
            )
            .await?;
        Ok(())
    }

    pub async fn batch_permanent_delete_environments(
        &self,
        env_uuids: Vec<String>,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/recycle-bin/batch-permanent-delete",
                &json!({ "uuids": env_uuids }),
            )
            .await?;
        Ok(())
    }

    pub async fn set_environment_proxy<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business("environments/set-proxy", payload)
            .await?;
        Ok(())
    }

    pub async fn set_environment_accounts<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/set-accounts",
                payload,
            )
            .await?;
        Ok(())
    }

    pub async fn assign_tags<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/assign-tags",
                payload,
            )
            .await?;
        Ok(())
    }

    pub async fn batch_assign_tags<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/batch-assign-tags",
                payload,
            )
            .await?;
        Ok(())
    }

    pub async fn remove_tag<T: Serialize + ?Sized>(&self, payload: &T) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/remove-tag",
                payload,
            )
            .await?;
        Ok(())
    }

    pub async fn batch_remove_tags<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/batch-remove-tags",
                payload,
            )
            .await?;
        Ok(())
    }

    pub async fn move_to_group<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/move-to-group",
                payload,
            )
            .await?;
        Ok(())
    }

    pub async fn batch_move_to_group<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/batch-move-to-group",
                payload,
            )
            .await?;
        Ok(())
    }

    pub async fn list_environment_urls(
        &self,
        env_uuid: &str,
    ) -> Result<Vec<crate::local_api::entitys::LocalApiEnvironmentUrlItem>, McpToolError> {
        self.dispatch_business(
            "environments/urls/list",
            &json!({ "uuid": env_uuid }),
        )
        .await
    }

    pub async fn add_environment_url<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<serde_json::Value, McpToolError> {
        self.dispatch_business("environments/urls/add", payload)
            .await
    }

    pub async fn delete_environment_url(&self, id: i32) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/urls/delete",
                &json!({ "id": id }),
            )
            .await?;
        Ok(())
    }

    pub async fn clear_environment_urls(&self, env_uuid: &str) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/urls/clear",
                &json!({ "environment_uuid": env_uuid }),
            )
            .await?;
        Ok(())
    }

    pub async fn list_environment_cookies(
        &self,
        env_uuid: &str,
    ) -> Result<Vec<crate::local_api::entitys::LocalApiEnvironmentCookieItem>, McpToolError> {
        self.dispatch_business(
            "environments/cookies/list",
            &json!({ "uuid": env_uuid }),
        )
        .await
    }

    pub async fn add_environment_cookie<T: Serialize + ?Sized>(
        &self,
        payload: &T,
    ) -> Result<serde_json::Value, McpToolError> {
        self.dispatch_business(
            "environments/cookies/add",
            payload,
        )
        .await
    }

    pub async fn delete_environment_cookie(&self, id: i32) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/cookies/delete",
                &json!({ "id": id }),
            )
            .await?;
        Ok(())
    }

    pub async fn clear_environment_cookies(&self, env_uuid: &str) -> Result<(), McpToolError> {
        let _: serde_json::Value = self
            .dispatch_business(
                "environments/cookies/clear",
                &json!({ "environment_uuid": env_uuid }),
            )
            .await?;
        Ok(())
    }

    /// 环境的通行密钥列表（业务层只返回元数据，不含私钥）
    pub async fn list_environment_passkeys(
        &self,
        env_uuid: &str,
    ) -> Result<Vec<business::services::passkeys::EnvironmentPasskeyDto>, McpToolError> {
        self.dispatch_business(
            "environments/passkeys/list",
            &json!({ "uuid": env_uuid }),
        )
        .await
    }

    /// Runs a business route and returns its raw JSON (used by the RPA tools).
    pub async fn dispatch_value(
        &self,
        route: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, McpToolError> {
        self.dispatch_business(route, &payload).await
    }

    async fn dispatch_business<T, P>(
        &self,
        route: &str,
        payload: &P,
    ) -> Result<T, McpToolError>
    where
        T: DeserializeOwned,
        P: Serialize + ?Sized,
    {
        let payload = serde_json::to_value(payload)
            .map_err(|error| McpToolError::internal(error.to_string()))?;

        dispatch_data_request::<T>(route, payload)
            .await
            .map_err(map_proxy_error)
    }
}

pub(crate) fn parse_group_list(value: serde_json::Value) -> Result<LocalApiGroupListResponse, McpToolError> {
    let items = match value {
        serde_json::Value::Null => serde_json::Value::Array(vec![]),
        serde_json::Value::Array(items) => serde_json::Value::Array(items),
        serde_json::Value::Object(mut map) => map.remove("items").unwrap_or(serde_json::Value::Array(vec![])),
        _ => return Err(McpToolError::internal("Unexpected group list")),
    };
    let items = serde_json::from_value(items).map_err(|_| McpToolError::internal("Unexpected group list"))?;
    Ok(LocalApiGroupListResponse { items })
}

fn map_proxy_error((status, message): (StatusCode, String)) -> McpToolError {
    if status.is_client_error() {
        McpToolError::invalid_params(message)
    } else {
        McpToolError::upstream(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn group_lists_parse_as_array_object_or_empty() {
        assert!(parse_group_list(json!([])).unwrap().items.is_empty());
        assert!(parse_group_list(serde_json::Value::Null).unwrap().items.is_empty());
        // business 层 GroupDto 的真实形状（多出的字段忽略）
        let dto = json!([{
            "id": 1, "uuid": "8f0c7f9e-0000-4000-8000-000000000001", "name": "G1", "description": null,
            "sort_order": 0, "environments_count": 2,
            "created_at": "2026-12-22T00:00:00Z", "updated_at": "2026-12-22T00:00:00Z", "deleted_at": null
        }]);
        let list = parse_group_list(dto).unwrap();
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].name, "G1");
        assert_eq!(list.items[0].environments_count, Some(2));
        let wrapped = parse_group_list(json!({ "items": [{ "uuid": "u", "name": "n" }] })).unwrap();
        assert_eq!(wrapped.items[0].uuid, "u");
    }
}
