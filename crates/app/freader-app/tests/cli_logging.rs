//! 可执行程序级日志测试：通过真实子进程验证启动、CLI 结果和结束事件落盘。

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "freader-app-log-{}-{}-{name}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("创建 CLI 日志测试目录");
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn help_and_invalid_arguments_write_and_finish_session_logs() {
    let directory = TestDir::new("cli");
    let binary = env!("CARGO_BIN_EXE_freader");

    let help = Command::new(binary)
        .arg("--help")
        .env("FREADER_LOG_DIR", &directory.path)
        .output()
        .expect("运行 --help");
    assert!(help.status.success());
    assert!(!help.stdout.is_empty());

    let invalid = Command::new(binary)
        .arg("--未知选项")
        .env("FREADER_LOG_DIR", &directory.path)
        .output()
        .expect("运行无效参数");
    assert_eq!(invalid.status.code(), Some(2));
    assert!(!invalid.stderr.is_empty());

    let mut contents = fs::read_dir(&directory.path)
        .expect("列出 CLI 日志目录")
        .filter_map(Result::ok)
        .map(|entry| fs::read_to_string(entry.path()).expect("读取 CLI 会话日志"))
        .collect::<Vec<_>>();
    assert_eq!(contents.len(), 2, "两次进程启动应各生成一份日志");
    contents.sort();
    let help_log = contents
        .iter()
        .find(|text| text.contains("event=cli_result result=help"))
        .expect("应有帮助命令行日志");
    let invalid_log = contents
        .iter()
        .find(|text| text.contains("event=cli_result result=invalid"))
        .expect("应有无效参数日志");
    for text in [help_log, invalid_log] {
        assert!(text.starts_with("schema=fuly-reader-session/1\n"));
        assert!(text.contains("event=app_start"));
        assert!(text.contains("event=session_end"));
    }
    assert!(help_log.contains("reason=cli_help"));
    assert!(invalid_log.contains("reason=cli_invalid"));
    assert!(!help_log.contains("event=engine_open"));
}
