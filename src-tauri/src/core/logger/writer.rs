//! 多文件日志写入器：按 target 分发到不同日志文件

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::core::logger::channels;

/// 第三方库的 target 前缀，这些仅记录 Warn 及以上，避免泄露敏感信息
const THIRD_PARTY_PREFIXES: &[&str] = &[
    "reqwest",
    "hyper",
    "hyper_util",
    "h2",
    "http",
    "http_body",
    "tower",
    "tower_http",
    "rustls",
    "tls",
    "keyring",
];

/// Fork 新增：单个日志文件超过这个大小就轮转（`x.log` → `x.log.1` …），最多保留 [KEEP_ROTATED] 份旧文件。
pub const MAX_LOG_BYTES: u64 = 10 * 1024 * 1024;
pub const KEEP_ROTATED: usize = 5;

pub struct MultiFileLogger {
    pub log_dir: PathBuf,
    pub max_level: LevelFilter,
    /// 单个文件的大小上限和保留的旧文件数（默认 [MAX_LOG_BYTES] / [KEEP_ROTATED]）
    max_bytes: u64,
    keep: usize,
    /// file_stem -> (File, 当前大小)，按需打开并缓存
    files: Mutex<HashMap<String, (std::fs::File, u64)>>,
}

/// 只有当前用户可读写（Linux / macOS）
fn open_log(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// `x.log.4` → `x.log.5`、…、`x.log` → `x.log.1`，最旧的删掉。
pub fn rotate_files(dir: &std::path::Path, file_stem: &str, keep: usize) {
    let name = |index: usize| {
        if index == 0 { dir.join(format!("{file_stem}.log")) } else { dir.join(format!("{file_stem}.log.{index}")) }
    };
    let _ = std::fs::remove_file(name(keep));
    for index in (0..keep).rev() {
        let from = name(index);
        if from.exists() {
            let _ = std::fs::rename(&from, name(index + 1));
        }
    }
}

impl MultiFileLogger {
    pub fn new(log_dir: PathBuf, max_level: LevelFilter) -> Self {
        Self::with_limits(log_dir, max_level, MAX_LOG_BYTES, KEEP_ROTATED)
    }

    /// Fork 新增：自定义轮转阈值（测试用）
    pub fn with_limits(log_dir: PathBuf, max_level: LevelFilter, max_bytes: u64, keep: usize) -> Self {
        Self {
            log_dir,
            max_level,
            max_bytes,
            keep,
            files: Mutex::new(HashMap::new()),
        }
    }

    /// 第三方库仅记录 Warn 及以上，避免泄露敏感信息
    fn should_skip_third_party(&self, record: &Record) -> bool {
        let target = record.target();
        for prefix in THIRD_PARTY_PREFIXES {
            if target.starts_with(prefix) && record.level() < Level::Warn {
                return true;
            }
        }
        false
    }

    fn write_log(&self, file_stem: &str, record: &Record, level: Level) {
        let line = format!(
            "{} [{}] [{}] {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f"),
            level,
            record.target(),
            record.args()
        );
        let mut guard = match self.files.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let path = self.log_dir.join(format!("{}.log", file_stem));
        let full = guard.get(file_stem).is_some_and(|(_, size)| *size + line.len() as u64 > self.max_bytes);
        if full {
            guard.remove(file_stem);
            rotate_files(&self.log_dir, file_stem, self.keep);
        }
        if !guard.contains_key(file_stem) {
            let Ok(file) = open_log(&path) else { return };
            let size = file.metadata().map(|m| m.len()).unwrap_or(0);
            if size + line.len() as u64 > self.max_bytes {
                // 启动时已有的大文件先轮转
                drop(file);
                rotate_files(&self.log_dir, file_stem, self.keep);
                let Ok(file) = open_log(&path) else { return };
                guard.insert(file_stem.to_string(), (file, 0));
            } else {
                guard.insert(file_stem.to_string(), (file, size));
            }
        }
        let Some((file, size)) = guard.get_mut(file_stem) else { return };
        if file.write_all(line.as_bytes()).is_ok() {
            *size += line.len() as u64;
        }
        let _ = file.flush();
    }
}

impl Log for MultiFileLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        metadata.level() <= self.max_level
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        if self.should_skip_third_party(record) {
            return;
        }
        let file_stem = channels::file_stem_for_target(record.target());
        self.write_log(file_stem, record, record.level());
    }

    fn flush(&self) {
        if let Ok(mut guard) = self.files.lock() {
            for (f, _) in guard.values_mut() {
                let _ = f.flush();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_keeps_a_bounded_number_of_old_files() {
        let dir = std::env::temp_dir().join(format!("mz-log-rotate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for round in 0..8 {
            std::fs::write(dir.join("app.log"), format!("round {round}")).unwrap();
            rotate_files(&dir, "app", 3);
        }
        assert!(!dir.join("app.log").exists());
        assert_eq!(std::fs::read_to_string(dir.join("app.log.1")).unwrap(), "round 7");
        assert_eq!(std::fs::read_to_string(dir.join("app.log.3")).unwrap(), "round 5");
        assert!(!dir.join("app.log.4").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn write_lines(logger: &MultiFileLogger, count: usize) {
        for i in 0..count {
            logger.log(
                &Record::builder()
                    .level(Level::Info)
                    .target("mz_browser")
                    .args(format_args!("line {i:05} {}", "x".repeat(60)))
                    .build(),
            );
        }
    }

    /// Fork 新增（NEW-07）：运行中写满就轮转，不只是启动时；旧文件最多保留 keep 份，每份不超过上限
    #[test]
    fn the_logger_rotates_while_running() {
        let dir = std::env::temp_dir().join(format!("mz-log-runtime-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let logger = MultiFileLogger::with_limits(dir.clone(), LevelFilter::Info, 2_000, 5);
        write_lines(&logger, 400);
        let stem = channels::file_stem_for_target("mz_browser");
        let current = dir.join(format!("{stem}.log"));
        assert!(current.exists());
        for index in 1..=5 {
            let rotated = dir.join(format!("{stem}.log.{index}"));
            assert!(rotated.exists(), "{}", rotated.display());
            assert!(std::fs::metadata(&rotated).unwrap().len() <= 2_000);
        }
        assert!(!dir.join(format!("{stem}.log.6")).exists());
        assert!(std::fs::metadata(&current).unwrap().len() <= 2_000);
        // 最新的内容在当前文件，紧接着的是 .1
        let newest = std::fs::read_to_string(&current).unwrap();
        assert!(newest.contains("line 00399"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&current).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // 启动时已有的大文件：先轮转再写
        drop(logger);
        std::fs::write(&current, "y".repeat(5_000)).unwrap();
        let restarted = MultiFileLogger::with_limits(dir.clone(), LevelFilter::Info, 2_000, 5);
        write_lines(&restarted, 1);
        assert_eq!(std::fs::metadata(dir.join(format!("{stem}.log.1"))).unwrap().len(), 5_000);
        assert!(std::fs::metadata(&current).unwrap().len() < 200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 生产环境的阈值：10MB、保留 5 份
    #[test]
    fn production_limits_are_ten_megabytes_and_five_files() {
        assert_eq!(MAX_LOG_BYTES, 10 * 1024 * 1024);
        assert_eq!(KEEP_ROTATED, 5);
        let logger = MultiFileLogger::new(std::env::temp_dir(), LevelFilter::Info);
        assert_eq!((logger.max_bytes, logger.keep), (MAX_LOG_BYTES, KEEP_ROTATED));
    }
}
