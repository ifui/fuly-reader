//! 会话诊断日志：自动落盘、只记录受控字段，并支持一键导出快照。
//!
//! 日志不包含文档路径、标题、文本内容或错误原始消息；这些信息可能来自用户文件。
//! 只记录事件名、页码、缩放、数量和错误分类等可复现诊断所需的标量字段。

use std::cell::RefCell;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

const LOG_DIR_ENV: &str = "FREADER_LOG_DIR";
const SCHEMA: &str = "fuly-reader-session/1";
const MAX_EXPORT_NAME_ATTEMPTS: u32 = 1000;
static NEXT_SESSION: AtomicU64 = AtomicU64::new(0);

/// 一次应用进程的会话日志句柄。
///
/// 克隆只共享同一会话；所有克隆写入同一个日志文件。日志句柄刻意只使用 `Rc`，
/// 因此文档视图和窗口状态都只能留在创建它们的 UI 线程上。
#[derive(Clone)]
pub struct SessionLog {
    inner: Rc<RefCell<SessionState>>,
}

struct SessionState {
    file: Option<File>,
    session_path: Option<PathBuf>,
    started_at: Instant,
    seq: u64,
    finished: bool,
    write_failed: bool,
}

impl SessionLog {
    /// 创建不可写入、也不可导出的会话日志。
    ///
    /// 用于不经过主程序的测试与嵌入式构造；真实应用入口应使用
    /// [`SessionLog::start_default`] 或 [`SessionLog::start_in`]。
    pub fn disabled() -> Self {
        Self {
            inner: Rc::new(RefCell::new(SessionState {
                file: None,
                session_path: None,
                started_at: Instant::now(),
                seq: 0,
                finished: false,
                write_failed: false,
            })),
        }
    }

    /// 在平台默认目录创建本次会话日志，并记录启动事件。
    ///
    /// 目录优先级为 `FREADER_LOG_DIR`、平台用户状态目录、系统临时目录。
    /// 每个候选目录内均无法创建文件时返回不可导出的句柄；不会 panic。
    pub fn start_default() -> Self {
        let roots = default_log_roots();
        Self::start_from_roots(&roots)
    }

    /// 在指定目录创建本次会话日志，并记录启动事件。
    ///
    /// 该目录无法创建或写入时返回不可导出的句柄；不会 panic。
    pub fn start_in(root: impl AsRef<Path>) -> Self {
        Self::start_from_roots(&[root.as_ref().to_path_buf()])
    }

    fn start_from_roots(roots: &[PathBuf]) -> Self {
        let wall_now = SystemTime::now();
        let unix_ms = unix_ms(wall_now);
        let started_at = Instant::now();
        let stamp = utc_compact(unix_ms);
        let pid = std::process::id();
        let mut ordinal = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        for root in roots {
            if root.as_os_str().is_empty() || fs::create_dir_all(root).is_err() {
                continue;
            }
            for _ in 0..32 {
                let session_id = format!("freader-{stamp}-{pid}-{ordinal}");
                let path = root.join(format!("{session_id}.log"));
                let opened = OpenOptions::new().write(true).create_new(true).open(&path);
                let mut file = match opened {
                    Ok(file) => file,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                        ordinal = ordinal.wrapping_add(1);
                        continue;
                    }
                    Err(_) => break,
                };
                let header = session_header(&session_id, unix_ms);
                if file.write_all(header.as_bytes()).is_err() || file.flush().is_err() {
                    let _ = fs::remove_file(&path);
                    break;
                }
                let log = Self {
                    inner: Rc::new(RefCell::new(SessionState {
                        file: Some(file),
                        session_path: Some(path),
                        started_at,
                        seq: 0,
                        finished: false,
                        write_failed: false,
                    })),
                };
                log.record("app_start", "");
                return log;
            }
        }
        Self::disabled()
    }

    /// 本次会话日志的自动落盘路径；不可写入时返回 `None`。
    #[must_use]
    pub fn session_path(&self) -> Option<PathBuf> {
        self.inner.borrow().session_path.clone()
    }

    /// 当前会话日志是否仍可用（已创建且未发生写入失败）。
    #[must_use]
    pub fn is_available(&self) -> bool {
        let state = self.inner.borrow();
        state.session_path.is_some() && !state.write_failed
    }

    /// 写入一个事件。`event` 是固定 ASCII 事件名，`fields` 是空格分隔的标量字段。
    ///
    /// 若已经调用 [`SessionLog::finish`]，此调用不会追加内容。不可用或写入失败时
    /// 静默忽略，[`SessionLog::is_available`] 会变为 `false`；导出会返回具体 I/O
    /// 错误供界面反馈。换行符会从字段中移除。
    pub fn record(&self, event: &'static str, fields: &str) {
        self.inner.borrow_mut().append(event, fields);
    }

    /// 结束本次会话并追加退出事件。重复调用不会重复写入。
    ///
    /// 只记录固定原因分类；退出细节由调用方在调用前用 [`SessionLog::record`] 写入。
    pub fn finish(&self, reason: &'static str) {
        let mut state = self.inner.borrow_mut();
        if state.finished {
            return;
        }
        let fields = format!("reason={reason}");
        state.append("session_end", &fields);
        state.finished = true;
        if let Some(file) = state.file.as_mut() {
            let _ = file.flush();
        }
    }

    /// 把当前会话快照复制为同目录下的独立 `.log` 文件并返回其完整路径。
    ///
    /// 首次导出名为 `<会话名>-export.log`；重名时依次尝试 `-export-2.log` 等，
    /// 不覆盖既有文件。导出不会结束会话；之后的日志事件仍继续写入自动会话文件。
    ///
    /// # Errors
    ///
    /// 日志不可用、会话文件刷新/读取失败、目标文件无写权限或磁盘写入失败时返回
    /// 对应 [`std::io::Error`]。失败时不会留下本次导出的半成品。
    pub fn export(&self) -> io::Result<PathBuf> {
        let session_path = {
            let state = self.inner.borrow();
            let Some(path) = state.session_path.clone() else {
                return Err(io::Error::new(io::ErrorKind::NotFound, "会话日志不可用"));
            };
            if state.write_failed {
                return Err(io::Error::other("会话日志写入失败，无法导出完整快照"));
            }
            path
        };
        let result = self.export_session(&session_path);
        match &result {
            Ok(path) => {
                if let Ok(metadata) = fs::metadata(path) {
                    self.record("log_export_saved", &format!("bytes={}", metadata.len()));
                }
            }
            Err(error) => {
                self.record(
                    "log_export_failed",
                    &format!("error_kind={:?}", error.kind()),
                );
            }
        }
        result
    }

    fn export_session(&self, session_path: &Path) -> io::Result<PathBuf> {
        {
            let mut state = self.inner.borrow_mut();
            if let Some(file) = state.file.as_mut() {
                file.flush()?;
            }
        }
        let parent = session_path.parent().unwrap_or_else(|| Path::new("."));
        let stem = session_path
            .file_stem()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "会话日志文件名无效"))?;
        let stem = stem.to_string_lossy();
        for attempt in 1..=MAX_EXPORT_NAME_ATTEMPTS {
            let suffix = if attempt == 1 {
                String::new()
            } else {
                format!("-{attempt}")
            };
            let candidate = parent.join(format!("{stem}-export{suffix}.log"));
            let mut target = match OpenOptions::new().write(true).create_new(true).open(&candidate)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            };
            let copied = (|| -> io::Result<()> {
                let mut source = File::open(session_path)?;
                io::copy(&mut source, &mut target)?;
                target.flush()
            })();
            if let Err(error) = copied {
                let _ = fs::remove_file(&candidate);
                return Err(error);
            }
            return Ok(candidate);
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "没有可用的导出文件名",
        ))
    }
}

impl SessionState {
    fn append(&mut self, event: &str, fields: &str) {
        if self.finished || self.write_failed {
            return;
        }
        let Some(file) = self.file.as_mut() else {
            return;
        };
        self.seq = self.seq.saturating_add(1);
        let now_ms = unix_ms(SystemTime::now());
        let elapsed_ms = self.started_at.elapsed().as_millis();
        let mut clean_fields = fields.trim().to_owned();
        clean_fields.retain(|character| !matches!(character, '\r' | '\n'));
        let mut line = format!(
            "utc={} unix_ms={} elapsed_ms={} seq={} event={}",
            utc_rfc3339(now_ms),
            now_ms,
            elapsed_ms,
            self.seq,
            event
        );
        if !clean_fields.is_empty() {
            line.push(' ');
            line.push_str(&clean_fields);
        }
        line.push('\n');
        if file.write_all(line.as_bytes()).is_err() || file.flush().is_err() {
            self.write_failed = true;
            self.file = None;
        }
    }
}

impl std::fmt::Debug for SessionLog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionLog")
            .field("session_path", &self.session_path())
            .finish()
    }
}

fn default_log_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(directory) = std::env::var_os(LOG_DIR_ENV)
        && !directory.is_empty()
    {
        roots.push(PathBuf::from(directory));
    }
    if cfg!(windows) {
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            roots.push(PathBuf::from(local).join("fuly-reader").join("logs"));
        }
    } else if let Some(state) = std::env::var_os("XDG_STATE_HOME") {
        if !state.is_empty() {
            roots.push(PathBuf::from(state).join("fuly-reader").join("logs"));
        }
    } else if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        roots.push(
            PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("fuly-reader")
                .join("logs"),
        );
    }
    roots.push(std::env::temp_dir().join("fuly-reader").join("logs"));
    roots.dedup();
    roots
}

fn session_header(session_id: &str, unix_ms: u128) -> String {
    format!(
        "schema={SCHEMA}\nsession={session_id}\nstarted_utc={}\nunix_ms={unix_ms}\nversion={}\nos={}\narch={}\npid={}\n",
        utc_rfc3339(unix_ms),
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::process::id(),
    )
}

fn unix_ms(time: SystemTime) -> u128 {
    time.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()
}

fn utc_rfc3339(unix_ms: u128) -> String {
    let total_seconds = i64::try_from(unix_ms / 1000).unwrap_or(i64::MAX);
    let days = total_seconds.div_euclid(86_400);
    let seconds = total_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let millisecond = unix_ms % 1000;
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millisecond:03}Z",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}

fn utc_compact(unix_ms: u128) -> String {
    let total_seconds = i64::try_from(unix_ms / 1000).unwrap_or(i64::MAX);
    let days = total_seconds.div_euclid(86_400);
    let seconds = total_seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}Z",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}

/// 将 Unix 纪元后的天数换算为公历 (年, 月, 日)。
///
/// 使用 Howard Hinnant 的 civil-from-days 算法；对闰年和 1970 年之前同样成立。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_piece = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_piece + 2) / 5 + 1;
    let month = month_piece + if month_piece < 10 { 3 } else { -9 };
    (
        year + i64::from(month <= 2),
        u32::try_from(month).unwrap_or(1),
        u32::try_from(day).unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST: AtomicU64 = AtomicU64::new(0);

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "freader-session-log-{}-{}-{name}",
                std::process::id(),
                NEXT_TEST.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).expect("创建日志测试目录");
            Self { path }
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn utc_conversion_matches_known_dates() {
        assert_eq!(utc_rfc3339(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(utc_rfc3339(951_782_400_000), "2000-02-29T00:00:00.000Z");
        assert_eq!(utc_rfc3339(1_767_226_123_456), "2026-01-01T00:08:43.456Z");
        assert_eq!(utc_compact(1_767_226_123_000), "20260101-000843Z");
    }

    #[test]
    fn automatic_log_records_events_and_exports_independent_snapshots() {
        let directory = TestDir::new("export");
        let log = SessionLog::start_in(&directory.path);
        let session_path = log.session_path().expect("应创建自动日志");
        assert!(session_path.starts_with(&directory.path));
        assert!(session_path.file_name().unwrap().to_string_lossy().starts_with("freader-"));

        log.record(
            "page_refresh",
            "trigger=test page=2 pages=2 zoom_percent=125",
        );
        log.record("render_error", "stage=render code=dimension_mismatch");
        let first = log.export().expect("首次导出应成功");
        let first_bytes = fs::read(&first).expect("读取首次导出");
        let first_text = String::from_utf8(first_bytes.clone()).expect("日志应为 UTF-8");
        assert!(first_text.starts_with("schema=fuly-reader-session/1\n"));
        assert!(first_text.contains("event=app_start"));
        assert!(
            first_text.contains("event=page_refresh trigger=test page=2 pages=2 zoom_percent=125")
        );
        assert!(first_text.contains("event=render_error stage=render code=dimension_mismatch"));
        assert!(!first_text.contains(&directory.path.display().to_string()));
        assert!(first.starts_with(&directory.path));

        log.record("zoom_change", "zoom_percent=150");
        let second = log.export().expect("再次导出应成功");
        assert_ne!(first, second, "重复导出不应覆盖既有文件");
        assert!(
            second
                .file_name()
                .expect("导出文件应有文件名")
                .to_string_lossy()
                .ends_with("-export-2.log")
        );
        assert_eq!(fs::read(&first).expect("首次导出应保持不变"), first_bytes);
        let second_text = fs::read_to_string(&second).expect("读取第二次导出");
        assert!(second_text.contains("event=zoom_change zoom_percent=150"));

        log.finish("window_closed");
        log.finish("ignored_second_reason");
        log.record("after_finish", "ignored=1");
        let final_text = fs::read_to_string(&session_path).expect("读取自动日志");
        assert!(final_text.contains("event=log_export_saved bytes="));
        assert!(final_text.contains("event=session_end reason=window_closed"));
        assert!(!final_text.contains("ignored_second_reason"));
        assert!(!final_text.contains("event=after_finish"));
    }

    #[test]
    fn unavailable_log_reports_export_error_without_panicking() {
        let directory = TestDir::new("unavailable");
        let blocker = directory.path.join("not-a-directory");
        fs::write(&blocker, b"x").expect("创建阻塞文件");
        let log = SessionLog::start_in(&blocker);
        assert!(log.session_path().is_none());
        assert!(log.export().is_err());
        log.record("ignored", "value=1");
        log.finish("test");
    }

    #[test]
    fn write_failure_blocks_a_partial_export_and_is_observable() {
        let directory = TestDir::new("write-failure");
        let log = SessionLog::start_in(&directory.path);
        assert!(log.is_available());
        log.inner.borrow_mut().write_failed = true;
        assert!(!log.is_available());
        let error = log.export().expect_err("写入失败后不应导出旧内容冒充成功");
        assert_eq!(error.kind(), io::ErrorKind::Other);
    }
}
