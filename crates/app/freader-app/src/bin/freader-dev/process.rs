//! 真实子进程后端：调用 Cargo 构建，停止旧窗口并回收子进程。

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::supervisor::{ChildExit, Host, ManagedChild};
use super::workspace;

pub(crate) struct CargoHost {
    cargo: OsString,
}

impl CargoHost {
    pub(crate) fn new() -> Self {
        let cargo = std::env::var_os("CARGO")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| OsString::from("cargo"));
        Self { cargo }
    }
}

impl Host for CargoHost {
    fn build(&mut self, root: &Path) -> Result<PathBuf, String> {
        let target_dir = cargo_target_directory(&self.cargo, root)?;
        let status = Command::new(&self.cargo)
            .args(["build", "--package", "freader-app", "--bin", "freader"])
            .current_dir(root)
            .status()
            .map_err(|error| format!("无法启动 Cargo：{error}"))?;
        if !status.success() {
            return Err(format!("Cargo 构建失败（{status}）"));
        }

        let mut profile_dir = target_dir.join("debug");
        // 与 cargo run 一致，显式指定构建目标时产物位于三元组子目录。
        if let Some(target) =
            std::env::var_os("CARGO_BUILD_TARGET").filter(|value| !value.is_empty())
        {
            profile_dir = target_dir.join(target).join("debug");
        }
        let executable = profile_dir.join(format!("freader{}", std::env::consts::EXE_SUFFIX));
        if executable.is_file() {
            Ok(executable)
        } else {
            Err(format!(
                "Cargo 报告成功，但找不到可执行文件：{}",
                executable.display()
            ))
        }
    }

    fn spawn(
        &mut self,
        executable: &Path,
        root: &Path,
        arguments: &[OsString],
    ) -> io::Result<Box<dyn ManagedChild>> {
        let child = Command::new(executable).args(arguments).current_dir(root).spawn()?;
        Ok(Box::new(ReaderProcess { child }))
    }
}

fn cargo_target_directory(cargo: &OsStr, root: &Path) -> Result<PathBuf, String> {
    let output = Command::new(cargo)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("无法运行 cargo metadata：{error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("cargo metadata 失败：{}", stderr.trim()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let target = workspace::json_string_field(&stdout, "target_directory")
        .ok_or_else(|| "无法从 cargo metadata 读取 target_directory".to_owned())?;
    Ok(PathBuf::from(target))
}

struct ReaderProcess {
    child: Child,
}

impl ReaderProcess {
    fn exit_from_status(status: ExitStatus) -> ChildExit {
        ChildExit {
            code: status.code(),
            success: status.success(),
        }
    }
}

impl ManagedChild for ReaderProcess {
    fn id(&self) -> u32 {
        self.child.id()
    }

    fn try_wait(&mut self) -> io::Result<Option<ChildExit>> {
        Ok(self.child.try_wait()?.map(Self::exit_from_status))
    }

    fn stop(&mut self, timeout: Duration) -> io::Result<()> {
        if self.try_wait()?.is_some() {
            return Ok(());
        }
        request_close(self.child.id());

        let deadline = Instant::now() + timeout;
        loop {
            if self.try_wait()?.is_some() {
                return Ok(());
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        // 窗口未响应关闭请求时兜底，不能留下一个占用旧快照的孤儿进程。
        self.child.kill()?;
        self.child.wait()?;
        Ok(())
    }
}

fn request_close(pid: u32) {
    #[cfg(windows)]
    {
        // taskkill 在部分受控终端中会拒绝请求；走 CloseMainWindow 只关闭主窗口，
        // 让阅读器自行保存并清理。无窗口的进程仍由超时后的 kill 兜底。
        let script = format!(
            "$process = Get-Process -Id {pid} -ErrorAction SilentlyContinue; \
             if ($process) {{ [void]$process.CloseMainWindow() }}"
        );
        let _ = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        // SIGTERM 让窗口正常结束；发送工具不可用时仍会走超时后的 kill。
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}
