//! 增量构建、文件监听与阅读器子进程的生命周期。

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::watch;

const POLL_INTERVAL: Duration = Duration::from_millis(300);
const DEBOUNCE: Duration = Duration::from_millis(250);
const STOP_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChildExit {
    pub(crate) code: Option<i32>,
    pub(crate) success: bool,
}

/// 开发期后端。真实实现是 Cargo 与子进程，测试以内存实现驱动同一条状态机。
pub(crate) trait Host {
    fn build(&mut self, root: &Path) -> Result<PathBuf, String>;
    fn spawn(
        &mut self,
        executable: &Path,
        root: &Path,
        arguments: &[OsString],
    ) -> io::Result<Box<dyn ManagedChild>>;
}

pub(crate) trait ManagedChild {
    fn id(&self) -> u32;
    fn try_wait(&mut self) -> io::Result<Option<ChildExit>>;
    /// 请求窗口关闭；超时后强制结束并回收，保证旧快照可以清理。
    fn stop(&mut self, timeout: Duration) -> io::Result<()>;
}

#[derive(Debug, Clone, Copy)]
struct Timing {
    poll_interval: Duration,
    debounce: Duration,
    stop_timeout: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll_interval: POLL_INTERVAL,
            debounce: DEBOUNCE,
            stop_timeout: STOP_TIMEOUT,
        }
    }
}

struct Active {
    child: Box<dyn ManagedChild>,
    snapshot_directory: PathBuf,
}

struct RunDirectory {
    path: PathBuf,
}

impl RunDirectory {
    fn new(root: &Path) -> io::Result<Self> {
        let path = root
            .join("target")
            .join("freader-dev")
            .join(format!("session-{}", std::process::id()));
        if path.exists() {
            let _ = fs::remove_dir_all(&path);
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for RunDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// 运行开发会话，直到用户关闭阅读器窗口或进程收到中断。
pub(crate) fn run(
    host: &mut dyn Host,
    root: &Path,
    reader_args: Vec<OsString>,
) -> Result<(), String> {
    run_with_timing(host, root, reader_args, Timing::default())
}

fn run_with_timing(
    host: &mut dyn Host,
    root: &Path,
    reader_args: Vec<OsString>,
    timing: Timing,
) -> Result<(), String> {
    let run_directory = RunDirectory::new(root).map_err(|error| {
        format!(
            "无法创建开发会话目录 {}：{error}",
            root.join("target/freader-dev").display()
        )
    })?;
    let mut active: Option<Active> = None;
    let mut generation = 0_u64;
    let mut pending_since: Option<Instant> = None;

    let before_initial_build = watch::snapshot(root);
    let mut baseline = before_initial_build.clone();
    note("正在构建 freader...");
    build_and_launch(
        host,
        root,
        &reader_args,
        &run_directory.path,
        &mut generation,
        &mut active,
        timing.stop_timeout,
    );
    let after_initial_build = watch::snapshot(root);
    if after_initial_build != before_initial_build {
        baseline = after_initial_build;
        pending_since = Some(Instant::now());
    }
    if active.is_some() {
        note("已开始监听；保存源码后自动增量编译并重启，关闭窗口或按 Ctrl+C 结束。");
    } else {
        note("尚无可用版本；修正并保存源码后会自动重试，按 Ctrl+C 结束。");
    }

    loop {
        std::thread::sleep(timing.poll_interval);

        if let Some(outcome) = poll_child(active.as_mut()) {
            match outcome {
                Ok(exit) => {
                    if let Some(finished) = active.take() {
                        let _ = fs::remove_dir_all(finished.snapshot_directory);
                    }
                    if exit.success {
                        note("阅读器已关闭，开发会话结束。");
                        return Ok(());
                    }
                    note(format!(
                        "阅读器异常退出（{}），继续监听；保存源码后会重新构建并启动。",
                        describe_exit(exit)
                    ));
                }
                Err(error) => {
                    if let Some(mut finished) = active.take() {
                        let _ = finished.child.stop(timing.stop_timeout);
                        let _ = fs::remove_dir_all(finished.snapshot_directory);
                    }
                    return Err(format!("无法读取阅读器进程状态：{error}"));
                }
            }
        }

        let current = watch::snapshot(root);
        if current != baseline {
            baseline = current;
            pending_since = Some(Instant::now());
            continue;
        }
        if pending_since.is_some_and(|since| since.elapsed() >= timing.debounce) {
            pending_since = None;
            if active.is_some() {
                note("检测到源码变化，正在增量构建...");
            } else {
                note("检测到源码变化，正在构建...");
            }
            let before_build = baseline.clone();
            build_and_launch(
                host,
                root,
                &reader_args,
                &run_directory.path,
                &mut generation,
                &mut active,
                timing.stop_timeout,
            );
            let after_build = watch::snapshot(root);
            if after_build != before_build {
                // 编译期间又有保存：等这一轮保存安静下来后再构建一次。
                baseline = after_build;
                pending_since = Some(Instant::now());
            }
        }
    }
}

/// 构建并启动新版本。只有新版本成功启动后才停止旧版本；
/// 构建或启动失败时保留旧版本继续服务。
fn build_and_launch(
    host: &mut dyn Host,
    root: &Path,
    reader_args: &[OsString],
    run_directory: &Path,
    generation: &mut u64,
    active: &mut Option<Active>,
    stop_timeout: Duration,
) {
    let executable = match host.build(root) {
        Ok(executable) => executable,
        Err(error) => {
            if active.is_some() {
                note(format!(
                    "构建失败，继续使用上一版；修正并保存源码后会重试。{error}"
                ));
            } else {
                note(format!(
                    "构建失败，尚无可用版本；修正并保存源码后会自动重试。{error}"
                ));
            }
            return;
        }
    };

    let snapshot_directory = match make_snapshot(&executable, run_directory, *generation) {
        Ok(directory) => directory,
        Err(error) => {
            note(format!("无法准备运行快照：{error}；保留当前版本。"));
            return;
        }
    };
    let Some(executable_name) = executable.file_name() else {
        note("构建产物没有文件名；保留当前版本。");
        let _ = fs::remove_dir_all(&snapshot_directory);
        return;
    };
    let snapshot_executable = snapshot_directory.join(executable_name);
    *generation += 1;
    let had_previous = active.is_some();
    let child = match host.spawn(&snapshot_executable, root, reader_args) {
        Ok(child) => child,
        Err(error) => {
            note(format!("新版本启动失败：{error}；保留当前版本。"));
            let _ = fs::remove_dir_all(&snapshot_directory);
            return;
        }
    };
    let pid = child.id();

    if let Some(mut previous) = active.take() {
        if let Err(error) = previous.child.stop(stop_timeout) {
            note(format!("停止旧阅读器时出现问题：{error}"));
        }
        let _ = fs::remove_dir_all(&previous.snapshot_directory);
    }
    *active = Some(Active {
        child,
        snapshot_directory,
    });
    if had_previous {
        note(format!("热更新完成（pid {pid}）。"));
    } else {
        note(format!("阅读器已启动（pid {pid}）。"));
    }
}

/// 把新可执行文件及同目录的 `PDFium` 动态库复制到互不覆盖的代际目录。
/// 运行中的旧进程锁定旧文件，从而不会阻止 Cargo 写入 target/debug。
fn make_snapshot(executable: &Path, run_directory: &Path, generation: u64) -> io::Result<PathBuf> {
    let name = executable
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "构建产物没有文件名"))?;
    let directory = run_directory.join(format!("gen-{generation}"));
    fs::create_dir_all(&directory)?;
    let executable_copy = directory.join(name);
    let result = (|| {
        fs::copy(executable, &executable_copy)?;
        let source_directory = executable.parent().unwrap_or_else(|| Path::new("."));
        let library_name = if cfg!(windows) {
            "pdfium.dll"
        } else {
            "libpdfium.so"
        };
        let library = source_directory.join(library_name);
        if library.is_file() {
            fs::copy(library, directory.join(library_name))?;
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(directory),
        Err(error) => {
            let _ = fs::remove_dir_all(&directory);
            Err(error)
        }
    }
}

fn poll_child(active: Option<&mut Active>) -> Option<io::Result<ChildExit>> {
    let active = active?;
    match active.child.try_wait() {
        Ok(Some(exit)) => Some(Ok(exit)),
        Ok(None) => None,
        Err(error) => Some(Err(error)),
    }
}

fn describe_exit(exit: ChildExit) -> String {
    exit.code
        .map_or_else(|| "退出码未知".to_owned(), |code| format!("退出码 {code}"))
}

fn note(message: impl AsRef<str>) {
    println!("[dev] {}", message.as_ref());
    let _ = io::stdout().flush();
}

#[cfg(test)]
#[path = "supervisor/tests.rs"]
mod tests;
