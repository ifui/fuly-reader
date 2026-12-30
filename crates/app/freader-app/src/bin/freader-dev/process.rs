//! 真实子进程后端：调用 Cargo 构建，停止旧窗口并回收子进程。

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use super::supervisor::{ChildExit, Host, ManagedChild};
use super::workspace;

#[cfg(test)]
static NEXT_TEST_DIRECTORY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 测试夹具不依赖用户目录的 TEMP；放在已可写的 Cargo target 下并在用例结束时删除。
#[cfg(test)]
pub(crate) fn test_directory(name: &str) -> PathBuf {
    let executable = std::env::current_exe().expect("无法读取测试程序路径");
    let target_dir = executable
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .expect("测试程序应位于 Cargo target 的 debug/deps 下");
    let unique = NEXT_TEST_DIRECTORY.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let directory = target_dir
        .join("freader-dev")
        .join("tests")
        .join(format!("{name}-{}-{unique}", std::process::id()));
    fs::create_dir_all(&directory).expect("无法创建 target 下的测试目录");
    directory
}

pub(crate) struct CargoHost {
    cargo: OsString,
    target_dir: Option<PathBuf>,
}

impl CargoHost {
    pub(crate) fn new() -> Self {
        let cargo = std::env::var_os("CARGO")
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| OsString::from("cargo"));
        Self {
            cargo,
            target_dir: None,
        }
    }
}

impl Host for CargoHost {
    fn build(&mut self, root: &Path) -> Result<PathBuf, String> {
        let target_dir = cargo_target_directory(&self.cargo, root)?;
        self.target_dir = Some(target_dir.clone());
        let mut command = Command::new(&self.cargo);
        command
            .args(["build", "--package", "freader-app", "--bin", "freader"])
            .current_dir(root);
        configure_build_environment(&mut command, &target_dir)?;
        let status = command.status().map_err(|error| format!("无法启动 Cargo：{error}"))?;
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
        let mut command = Command::new(executable);
        command.args(arguments).current_dir(root);
        if let Some(target_dir) = &self.target_dir {
            let log_dir = target_dir.join("freader-dev").join("logs");
            fs::create_dir_all(&log_dir)?;
            // 开发会话的日志也留在工作区；用户显式指定的日志目录优先。
            if std::env::var_os("FREADER_LOG_DIR").is_none_or(|value| value.is_empty()) {
                command.env("FREADER_LOG_DIR", &log_dir);
            }
        }
        let child = command.spawn()?;
        Ok(Box::new(ReaderProcess { child }))
    }
}

fn configure_build_environment(
    command: &mut Command,
    target_dir: &Path,
) -> Result<PathBuf, String> {
    let temp_dir = target_dir.join("freader-dev").join("build-temp");
    fs::create_dir_all(&temp_dir)
        .map_err(|error| format!("无法创建开发构建临时目录 {}：{error}", temp_dir.display()))?;
    // rustc 默认继承用户的 TEMP/TMP；用户目录不可写时会让热更新构建失败。
    // 只给本次构建的子进程换成工作区 target 下的可写目录，不改用户环境。
    for variable in ["TEMP", "TMP", "TMPDIR"] {
        command.env(variable, &temp_dir);
    }
    Ok(temp_dir)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_build_uses_target_local_temp_directory() {
        let test_root = test_directory("process");
        let build_target = test_root.join("target");
        let mut command = Command::new("cargo");
        for variable in ["TEMP", "TMP", "TMPDIR"] {
            command.env(variable, "调用方临时目录");
        }

        let temp_dir = configure_build_environment(&mut command, &build_target).unwrap();

        assert_eq!(
            temp_dir,
            build_target.join("freader-dev").join("build-temp")
        );
        assert!(temp_dir.is_dir());
        for variable in ["TEMP", "TMP", "TMPDIR"] {
            let value = command
                .get_envs()
                .find(|(key, _)| *key == OsStr::new(variable))
                .and_then(|(_, value)| value);
            assert_eq!(value, Some(temp_dir.as_os_str()));
        }
        fs::remove_dir_all(test_root).unwrap();
    }
}
