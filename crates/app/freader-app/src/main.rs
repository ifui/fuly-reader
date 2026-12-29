//! fuly-reader 主程序入口。

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use freader_core::engine::EngineFactory;
use freader_pdf::PdfiumFactory;
use freader_ui::{OpenDocument, ReaderWorkspace, SessionLog};

const USAGE: &str = "用法：freader [PDF 文档路径 ...]\n\
选项：\n  -h, --help      显示此帮助\n  -V, --version   显示版本";

#[derive(Debug, PartialEq, Eq)]
enum Cli {
    Help,
    Version,
    Open(Vec<PathBuf>),
    Invalid(String),
}

fn parse_args() -> Cli {
    parse_args_from(std::env::args_os().skip(1))
}

fn parse_args_from<I>(args: I) -> Cli
where
    I: IntoIterator<Item = OsString>,
{
    let mut paths = Vec::new();
    for arg in args {
        if arg == "-h" || arg == "--help" {
            return Cli::Help;
        }
        if arg == "-V" || arg == "--version" {
            return Cli::Version;
        }
        let text = arg.to_string_lossy();
        if text.starts_with('-') {
            return Cli::Invalid(format!("未知选项：{text}"));
        }
        paths.push(PathBuf::from(arg));
    }
    Cli::Open(paths)
}

fn pdfium_opener() -> OpenDocument {
    let factory = PdfiumFactory::new();
    Arc::new(move |_path| factory.clone().build().map_err(|error| error.to_string()))
}

fn run_window(app: ReaderWorkspace, log: &SessionLog) -> ExitCode {
    log.record("window_start", "backend=fui");
    match freader_ui::run_workspace(app) {
        Ok(()) => {
            log.record("window_run", "result=closed");
            log.finish("window_closed");
            ExitCode::SUCCESS
        }
        Err(error) => {
            log.record("window_run", "result=failed error_kind=fui_run");
            eprintln!("无法启动阅读窗口：{error}");
            log.finish("window_error");
            ExitCode::FAILURE
        }
    }
}

fn main() -> ExitCode {
    let log = SessionLog::start_default();
    if !log.is_available() {
        eprintln!("警告：无法创建会话日志；阅读器仍可使用，但无法导出诊断日志。");
    }
    let source = match parse_args() {
        Cli::Help => {
            log.record("cli_result", "result=help");
            println!("{USAGE}");
            log.finish("cli_help");
            return ExitCode::SUCCESS;
        }
        Cli::Version => {
            log.record("cli_result", "result=version");
            println!("freader {}", env!("CARGO_PKG_VERSION"));
            log.finish("cli_version");
            return ExitCode::SUCCESS;
        }
        Cli::Invalid(message) => {
            log.record("cli_result", "result=invalid");
            eprintln!("{message}\n{USAGE}");
            log.finish("cli_invalid");
            return ExitCode::from(2);
        }
        Cli::Open(paths) => {
            let count = paths.len();
            log.record(
                "cli_result",
                &format!("result=open requested_paths={count}"),
            );
            paths
        }
    };

    let mut app = ReaderWorkspace::new(log.clone(), pdfium_opener());
    if source.is_empty() {
        log.record("source_check", "result=no_paths");
    }
    for path in source {
        if !path.is_file() {
            log.record("source_check", "result=missing_or_not_regular_file");
            log.record("error_state", "stage=source code=missing_file");
            let label = path.display().to_string();
            app.show_error(label, "文件不存在或不是普通文件。");
        } else {
            log.record("source_check", "result=regular_file");
            app.open_path(path);
        }
    }
    run_window(app, &log)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cli(args: &[&str]) -> Cli {
        parse_args_from(args.iter().map(OsString::from))
    }

    #[test]
    fn cli_accepts_empty_multi_file_and_option_forms() {
        assert_eq!(cli(&[]), Cli::Open(Vec::new()));
        let expected = Cli::Open(vec![PathBuf::from("a.pdf"), PathBuf::from("第二份.pdf")]);
        assert_eq!(cli(&["a.pdf", "第二份.pdf"]), expected);
        assert_eq!(cli(&["--help"]), Cli::Help);
        assert_eq!(cli(&["-V"]), Cli::Version);
        assert_eq!(
            cli(&["--unknown"]),
            Cli::Invalid("未知选项：--unknown".to_owned())
        );
    }
}
