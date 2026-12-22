//! 统一的路径解析层
//!
//! 目标：
//! - 不再直接依赖 Tauri 提供的 app_data_dir/app_log_dir/app_cache_dir
//! - 所有运行期目录都从同一个根目录体系派生
//! - 启动前可通过固定位置的 bootstrap.json 覆盖默认路径

use anyhow::{Context, Result, anyhow};
use directories::BaseDirs;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(target_os = "windows")]
use winreg::RegKey;
#[cfg(target_os = "windows")]
use winreg::enums::HKEY_CURRENT_USER;

const APP_DIR_NAME: &str = "MZBrowser";
const BOOTSTRAP_FILENAME: &str = "bootstrap.json";
#[cfg(target_os = "windows")]
const RUNTIME_PATHS_REGISTRY_SUBKEY: &str = "Software\\MZBrowser\\RuntimePaths";

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
struct BootstrapConfig {
    root_dir: Option<String>,
    config_dir: Option<String>,
    logs_dir: Option<String>,
    cache_dir: Option<String>,
    data_dir: Option<String>,
    kernels_dir: Option<String>,
}

/// 路径管理器
pub struct PathManager;

/// Fork 新增：config / data / logs 往下收紧权限的层数
#[cfg(unix)]
const HARDEN_DEPTH: usize = 3;

/// 只去掉组和其他人的权限，保留属主自己的（含可执行位）。改不了（不是自己的文件）时记下来，不报错。
#[cfg(unix)]
fn tighten_permissions(path: &Path, private: u32, skipped: &mut Vec<PathBuf>) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = fs::symlink_metadata(path) else { return };
    if meta.file_type().is_symlink() {
        return;
    }
    let mode = meta.permissions().mode() & 0o7777;
    if mode & 0o077 == 0 {
        return;
    }
    let wanted = (mode & 0o700) | (private & 0o700);
    if fs::set_permissions(path, fs::Permissions::from_mode(wanted)).is_err() {
        skipped.push(path.to_path_buf());
    }
}

/// 收紧目录本身和其中的文件 / 子目录；`depth` 是还要往下进几层子目录（0 = 只处理这一层）。
#[cfg(unix)]
fn harden_tree(dir: &Path, depth: usize, skipped: &mut Vec<PathBuf>) {
    tighten_permissions(dir, 0o700, skipped);
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() {
            continue;
        } else if kind.is_dir() {
            if depth > 0 {
                harden_tree(&path, depth - 1, skipped);
            } else {
                tighten_permissions(&path, 0o700, skipped);
            }
        } else if kind.is_file() {
            tighten_permissions(&path, 0o600, skipped);
        }
    }
}

impl PathManager {
    /// 默认根目录（不受 bootstrap 影响）
    pub fn get_default_root_dir() -> Result<PathBuf> {
        if let Some(root) = Self::environment_root(std::env::var_os("MZ_ROOT_DIR"))? {
            return Ok(root);
        }
        let base_dirs = BaseDirs::new().ok_or_else(|| anyhow!("无法获取系统基础目录"))?;

        #[cfg(target_os = "windows")]
        {
            Ok(base_dirs.data_local_dir().join(APP_DIR_NAME))
        }

        #[cfg(target_os = "macos")]
        {
            Ok(base_dirs.config_dir().join(APP_DIR_NAME))
        }

        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            Ok(base_dirs.config_dir().join(APP_DIR_NAME))
        }
    }

    /// bootstrap.json 固定位置
    pub fn get_bootstrap_file() -> Result<PathBuf> {
        Ok(Self::get_default_root_dir()?.join(BOOTSTRAP_FILENAME))
    }

    /// 最终根目录
    pub fn get_root_dir() -> Result<PathBuf> {
        let default_root = Self::get_default_root_dir()?;
        let bootstrap = Self::load_bootstrap();
        let root = bootstrap
            .root_dir
            .as_deref()
            .map(|value| Self::resolve_override_path(value, &default_root))
            .transpose()?
            .unwrap_or(default_root);
        Self::ensure_dir(&root)?;
        Ok(root)
    }

    pub fn get_config_dir() -> Result<PathBuf> {
        let dir = Self::resolve_named_dir(
            Self::load_bootstrap().config_dir.as_deref(),
            Self::get_root_dir()?,
            "config",
        )?;
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn get_logs_dir(_app: &tauri::AppHandle) -> Result<PathBuf> {
        let dir = if let Some(value) = Self::read_store_storage_string("logsPath") {
            Self::resolve_override_path(&value, &Self::get_root_dir()?)?
        } else {
            Self::resolve_named_dir(
                Self::load_bootstrap().logs_dir.as_deref(),
                Self::get_root_dir()?,
                "logs",
            )?
        };
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn get_cache_dir(_app: &tauri::AppHandle) -> Result<PathBuf> {
        let dir = if let Some(value) = Self::read_store_storage_string("cachePath") {
            Self::resolve_override_path(&value, &Self::get_root_dir()?)?
        } else {
            Self::resolve_named_dir(
                Self::load_bootstrap().cache_dir.as_deref(),
                Self::get_root_dir()?,
                "cache",
            )?
        };
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn get_app_data_dir(_app: &tauri::AppHandle) -> Result<PathBuf> {
        Self::get_data_dir()
    }

    pub fn get_data_dir() -> Result<PathBuf> {
        let dir = Self::resolve_named_dir(
            Self::load_bootstrap().data_dir.as_deref(),
            Self::get_root_dir()?,
            "data",
        )?;
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    /// SQLite database containing the local-first business data.
    pub fn get_business_database_file() -> Result<PathBuf> {
        let path = Self::get_data_dir()?.join("mz.db");
        Self::ensure_parent_dir(&path)?;
        Ok(path)
    }

    pub fn get_local_dir(app: &tauri::AppHandle) -> Result<PathBuf> {
        let dir = Self::get_app_data_dir(app)?.join(".local");
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn get_profiles_dir(_app: &tauri::AppHandle) -> Result<PathBuf> {
        let dir = if let Some(value) = Self::read_store_storage_string("profilesPath") {
            Self::resolve_override_path(&value, &Self::get_root_dir()?)?
        } else if std::env::var_os("MZ_ROOT_DIR").is_some() {
            Self::get_data_dir()?.join("profiles")
        } else if let Some(workspace_root) = Self::find_workspace_root() {
            workspace_root.join("data").join("profiles")
        } else {
            Self::get_data_dir()?.join("profiles")
        };
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn get_downloads_dir(_app: &tauri::AppHandle) -> Result<PathBuf> {
        let dir = if let Some(value) = Self::read_store_storage_string("downloadsPath") {
            Self::resolve_override_path(&value, &Self::get_root_dir()?)?
        } else {
            Self::get_data_dir()?.join("downloads")
        };
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn get_kernel_cache_dir(app: &tauri::AppHandle) -> Result<PathBuf> {
        let dir = Self::get_cache_dir(app)?.join("kernel");
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn get_kernels_dir() -> Result<PathBuf> {
        let dir = Self::resolve_named_dir(
            Self::load_bootstrap().kernels_dir.as_deref(),
            Self::get_root_dir()?,
            "kernels",
        )?;
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    pub fn get_store_file() -> Result<PathBuf> {
        let path = Self::get_config_dir()?.join("store.json");
        Self::ensure_parent_dir(&path)?;
        Ok(path)
    }

    pub fn get_manifest_file() -> Result<PathBuf> {
        let path = Self::get_root_dir()?.join("manifest.json");
        Self::ensure_parent_dir(&path)?;
        Ok(path)
    }

    pub fn get_webview_data_dir() -> Result<PathBuf> {
        let dir = Self::get_data_dir()?.join("webview");
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    /// 启动早期日志目录，不依赖 Tauri。
    pub fn get_bootstrap_logs_dir() -> Result<PathBuf> {
        let dir = if let Some(value) = Self::read_store_storage_string("logsPath") {
            Self::resolve_override_path(&value, &Self::get_root_dir()?)?
        } else {
            Self::resolve_named_dir(
                Self::load_bootstrap().logs_dir.as_deref(),
                Self::get_root_dir()?,
                "logs",
            )?
        };
        Self::ensure_dir(&dir)?;
        Ok(dir)
    }

    fn resolve_named_dir(
        override_value: Option<&str>,
        root_dir: PathBuf,
        default_child: &str,
    ) -> Result<PathBuf> {
        Ok(override_value
            .map(|value| Self::resolve_override_path(value, &root_dir))
            .transpose()?
            .unwrap_or_else(|| root_dir.join(default_child)))
    }

    fn find_workspace_root() -> Option<PathBuf> {
        let current = std::env::current_dir().ok()?;
        for candidate in current.ancestors() {
            let package_manifest = candidate.join("package.json");
            let tauri_manifest = candidate.join("src-tauri").join("Cargo.toml");
            if package_manifest.is_file() && tauri_manifest.is_file() {
                return Some(candidate.to_path_buf());
            }
        }
        None
    }

    fn resolve_override_path(value: &str, base_dir: &Path) -> Result<PathBuf> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("路径配置不能为空"));
        }

        let path = PathBuf::from(trimmed);
        if path.is_absolute() {
            Ok(path)
        } else {
            Ok(base_dir.join(path))
        }
    }

    fn load_bootstrap() -> BootstrapConfig {
        let Ok(path) = Self::get_bootstrap_file() else {
            return BootstrapConfig::default();
        };

        let Ok(content) = fs::read_to_string(path) else {
            return BootstrapConfig::default();
        };

        serde_json::from_str(&content).unwrap_or_default()
    }

    pub fn sync_bootstrap_from_storage(storage: Option<&Map<String, Value>>) -> Result<()> {
        let mut bootstrap = Self::load_bootstrap();

        bootstrap.logs_dir = Self::storage_path_value(storage, "logsPath");
        bootstrap.cache_dir = Self::storage_path_value(storage, "cachePath");

        let bootstrap_path = Self::get_bootstrap_file()?;

        if bootstrap.is_empty() {
            if bootstrap_path.exists() {
                fs::remove_file(&bootstrap_path).with_context(|| {
                    format!("删除 bootstrap.json 失败: {}", bootstrap_path.display())
                })?;
            }
            return Ok(());
        }

        Self::ensure_parent_dir(&bootstrap_path)?;
        let content =
            serde_json::to_string_pretty(&bootstrap).context("序列化 bootstrap.json 失败")?;
        fs::write(&bootstrap_path, content)
            .with_context(|| format!("写入 bootstrap.json 失败: {}", bootstrap_path.display()))
    }

    pub fn sync_runtime_paths_registry(app: &tauri::AppHandle) -> Result<()> {
        // An isolated development run must not overwrite the installed app's registry paths.
        if std::env::var_os("MZ_ROOT_DIR").is_some() {
            return Ok(());
        }
        #[cfg(target_os = "windows")]
        {
            let hkcu = RegKey::predef(HKEY_CURRENT_USER);
            let (key, _) = hkcu
                .create_subkey(RUNTIME_PATHS_REGISTRY_SUBKEY)
                .context("创建运行时路径注册表键失败")?;

            key.set_value(
                "RootDir",
                &Self::get_root_dir()?.to_string_lossy().to_string(),
            )
            .context("写入注册表 RootDir 失败")?;
            key.set_value(
                "ConfigDir",
                &Self::get_config_dir()?.to_string_lossy().to_string(),
            )
            .context("写入注册表 ConfigDir 失败")?;
            key.set_value(
                "LogsDir",
                &Self::get_logs_dir(app)?.to_string_lossy().to_string(),
            )
            .context("写入注册表 LogsDir 失败")?;
            key.set_value(
                "CacheDir",
                &Self::get_cache_dir(app)?.to_string_lossy().to_string(),
            )
            .context("写入注册表 CacheDir 失败")?;
            key.set_value(
                "DataDir",
                &Self::get_data_dir()?.to_string_lossy().to_string(),
            )
            .context("写入注册表 DataDir 失败")?;
            key.set_value(
                "KernelsDir",
                &Self::get_kernels_dir()?.to_string_lossy().to_string(),
            )
            .context("写入注册表 KernelsDir 失败")?;
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = app;
        }

        Ok(())
    }

    fn ensure_dir(path: &Path) -> Result<()> {
        fs::create_dir_all(path).with_context(|| format!("创建目录失败: {}", path.display()))
    }

    /// Fork 新增（Linux / macOS）：数据、配置、日志里有 Cookie、代理密码、MCP 令牌等，
    /// 目录收紧到 700、其中的文件 600（只有当前用户能读）。
    /// 根目录只处理一层（下面的内核、浏览器缓存不动）；config / data / logs 往下处理几层，
    /// 旧版本留下的文件（如 store.json.bak）也一起收紧。
    /// 返回改不了权限的文件（通常属于别的用户，比如以前用 root 跑留下的），调用方写进日志。
    #[cfg(unix)]
    pub fn harden_permissions() -> Vec<PathBuf> {
        let mut skipped = Vec::new();
        if let Ok(root) = Self::get_root_dir() {
            harden_tree(&root, 0, &mut skipped);
        }
        for dir in [Self::get_config_dir(), Self::get_data_dir(), Self::get_bootstrap_logs_dir()].into_iter().flatten() {
            harden_tree(&dir, HARDEN_DEPTH, &mut skipped);
        }
        skipped.sort();
        skipped.dedup();
        skipped
    }

    #[cfg(not(unix))]
    pub fn harden_permissions() -> Vec<PathBuf> {
        Vec::new()
    }

    fn environment_root(value: Option<std::ffi::OsString>) -> Result<Option<PathBuf>> {
        let Some(value) = value else { return Ok(None) };
        let path = PathBuf::from(value);
        if !path.is_absolute() {
            return Err(anyhow!("MZ_ROOT_DIR 必须为非空绝对路径"));
        }
        Ok(Some(path))
    }

    fn ensure_parent_dir(path: &Path) -> Result<()> {
        let parent = path.parent().ok_or_else(|| anyhow!("无法获取父目录: {}", path.display()))?;
        Self::ensure_dir(parent)
    }

    fn read_store_storage_string(sub_key: &str) -> Option<String> {
        let store_path = Self::get_store_file().ok()?;
        let content = fs::read_to_string(store_path).ok()?;
        let root: Value = serde_json::from_str(&content).ok()?;
        let value = root.get("storage")?.get(sub_key)?.as_str()?;
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    }

    fn storage_path_value(storage: Option<&Map<String, Value>>, key: &str) -> Option<String> {
        let value = storage?.get(key)?.as_str()?.trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    }
}

impl BootstrapConfig {
    fn is_empty(&self) -> bool {
        self.root_dir.is_none()
            && self.config_dir.is_none()
            && self.logs_dir.is_none()
            && self.cache_dir.is_none()
            && self.data_dir.is_none()
            && self.kernels_dir.is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::PathManager;

    /// Fork 新增（NEW-07）：旧版本留下的文件、子目录里的文件也收紧到 600 / 700
    #[cfg(unix)]
    #[test]
    fn hardening_tightens_leftover_and_nested_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("mz-harden-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/deeper")).unwrap();
        for file in ["store.json.bak", "sub/a.log", "sub/deeper/b.db"] {
            std::fs::write(dir.join(file), "x").unwrap();
            std::fs::set_permissions(dir.join(file), std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        std::fs::set_permissions(dir.join("sub"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("run.sh"), "x").unwrap();
        std::fs::set_permissions(dir.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut skipped = Vec::new();
        super::harden_tree(&dir, 3, &mut skipped);
        let mode = |p: &str| std::fs::metadata(dir.join(p)).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode("store.json.bak"), 0o600);
        assert_eq!(mode("sub/a.log"), 0o600);
        assert_eq!(mode("sub/deeper/b.db"), 0o600);
        assert_eq!(mode("sub"), 0o700);
        // 属主自己的可执行位保留
        assert_eq!(mode("run.sh"), 0o700);
        assert!(skipped.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn environment_root_requires_an_absolute_path() {
        assert!(PathManager::environment_root(Some("".into())).is_err());
        assert!(PathManager::environment_root(Some("relative/runtime".into())).is_err());
        assert!(PathManager::environment_root(None).unwrap().is_none());
        let root = std::env::temp_dir().join("mz-isolated-path-test");
        assert_eq!(
            PathManager::environment_root(Some(root.clone().into_os_string())).unwrap(),
            Some(root)
        );
    }

    #[test]
    fn finds_the_workspace_root_when_running_from_the_project() {
        let root =
            PathManager::find_workspace_root().expect("workspace root should be discoverable");
        assert!(root.join("package.json").is_file());
        assert!(root.join("src-tauri").join("Cargo.toml").is_file());
    }
}
