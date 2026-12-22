//! Fork 新增：管理工具的输入校验（分页、URL、端口、代理类型、标签颜色）。
//! 非法值直接报 INVALID_PARAMS，不再静默改成默认值或原样写进数据库。

use crate::mcp::error::McpToolError;

/// 每页最多条数
pub const MAX_PAGE_SIZE: i64 = 200;

/// 分页参数：page 从 1 开始，page_size 1..=200；不传时用默认值。
pub fn pagination(page: Option<i64>, page_size: Option<i64>, default_size: i64) -> Result<(i64, i64), McpToolError> {
    let page = page.unwrap_or(1);
    let page_size = page_size.unwrap_or(default_size);
    if page < 1 {
        return Err(McpToolError::invalid_params("page must be 1 or greater"));
    }
    if !(1..=MAX_PAGE_SIZE).contains(&page_size) {
        return Err(McpToolError::invalid_params(format!("page_size must be between 1 and {MAX_PAGE_SIZE}")));
    }
    Ok((page, page_size))
}

/// 只接受 http(s) 地址
pub fn http_url(value: &str) -> Result<String, McpToolError> {
    let value = value.trim();
    let parsed = reqwest::Url::parse(value).map_err(|_| McpToolError::invalid_params("url must be a valid http(s) URL"))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none_or(str::is_empty) {
        return Err(McpToolError::invalid_params("url must be a valid http(s) URL"));
    }
    if value.len() > 2048 {
        return Err(McpToolError::invalid_params("url is too long"));
    }
    Ok(value.to_string())
}

pub fn port(value: i32) -> Result<i32, McpToolError> {
    if !(1..=65535).contains(&value) {
        return Err(McpToolError::invalid_params("port must be between 1 and 65535"));
    }
    Ok(value)
}

/// 应用支持的代理类型（和代理中心一致）
pub const PROXY_TYPES: [&str; 3] = ["http", "https", "socks5"];

pub fn proxy_type(value: &str) -> Result<String, McpToolError> {
    let value = value.trim().to_ascii_lowercase();
    if !PROXY_TYPES.contains(&value.as_str()) {
        return Err(McpToolError::invalid_params("proxy_type must be http, https or socks5"));
    }
    Ok(value)
}

/// 标签颜色：界面上的颜色名，或 #RGB / #RRGGBB
pub const TAG_COLORS: [&str; 10] =
    ["slate", "blue", "purple", "green", "orange", "red", "yellow", "pink", "cyan", "indigo"];

pub fn tag_color(value: &str) -> Result<String, McpToolError> {
    let value = value.trim().to_ascii_lowercase();
    let hex = value
        .strip_prefix('#')
        .is_some_and(|h| (h.len() == 3 || h.len() == 6) && h.chars().all(|c| c.is_ascii_hexdigit()));
    if !hex && !TAG_COLORS.contains(&value.as_str()) {
        return Err(McpToolError::invalid_params(format!(
            "color must be one of {} or a #RRGGBB value",
            TAG_COLORS.join(", ")
        )));
    }
    Ok(value)
}

/// 父分组 / 代理等引用：省略表示不变，空字符串（或 "none"）表示清除
pub fn patch_reference(requested: Option<String>, current: Option<String>) -> Option<String> {
    match requested.map(|value| value.trim().to_string()) {
        None => current,
        Some(value) if value.is_empty() || value.eq_ignore_ascii_case("none") || value.eq_ignore_ascii_case("null") => None,
        Some(value) => Some(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pagination_rejects_out_of_range_values() {
        assert_eq!(pagination(None, None, 20).unwrap(), (1, 20));
        assert!(pagination(Some(0), None, 20).is_err());
        assert!(pagination(Some(-1), None, 20).is_err());
        assert!(pagination(None, Some(-5), 20).is_err());
        assert!(pagination(None, Some(100_000), 20).is_err());
        assert_eq!(pagination(Some(3), Some(200), 20).unwrap(), (3, 200));
    }

    #[test]
    fn urls_ports_types_and_colors_are_checked() {
        assert!(http_url("javascript:alert(1)").is_err());
        assert!(http_url("file:///etc/passwd").is_err());
        assert!(http_url("https://example.com/a?b=1").is_ok());
        assert!(port(0).is_err() && port(99999).is_err() && port(1080).is_ok());
        assert!(proxy_type("ftp").is_err());
        assert_eq!(proxy_type(" SOCKS5 ").unwrap(), "socks5");
        assert!(tag_color("notacolor").is_err());
        assert!(tag_color("Blue").is_ok() && tag_color("#1a2B3c").is_ok() && tag_color("#12345").is_err());
    }

    #[test]
    fn group_patch_keeps_the_current_group_unless_told() {
        let current = Some("g1".to_string());
        assert_eq!(patch_reference(None, current.clone()), current);
        assert_eq!(patch_reference(Some("".into()), current.clone()), None);
        assert_eq!(patch_reference(Some("none".into()), current.clone()), None);
        assert_eq!(patch_reference(Some(" g2 ".into()), current), Some("g2".to_string()));
    }
}
