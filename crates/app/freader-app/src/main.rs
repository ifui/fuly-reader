//! fuly-reader 主程序入口。

use std::path::PathBuf;
use std::process::ExitCode;

use freader_core::engine::EngineFactory;
use freader_pdf::PdfiumFactory;
use freader_ui::{ReaderApp, SessionLog};

const USAGE: &str = "用法：freader <PDF 文件路径>\n\
选项：\n  -h, --help      显示此帮助\n  -V, --version   显示版本";

enum Cli {
    Help,
    Version,
    Open(PathBuf),
    Invalid(String),
}

fn parse_args() -> Cli {
    let mut paths = Vec::new();
    for arg in std::env::args_os().skip(1) {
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
    match paths.len() {
        0 => Cli::Invalid("缺少 PDF 文件路径。".to_owned()),
        1 => Cli::Open(paths.pop().expect("路径数量已确认")),
        _ => Cli::Invalid("一次只能打开一个 PDF 文件。".to_owned()),
    }
}

fn run_window(app: ReaderApp, log: &SessionLog) -> ExitCode {
    log.record("window_start", "backend=fui");
    match freader_ui::run(app) {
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
        Cli::Open(path) => {
            log.record("cli_result", "result=open");
            path
        }
    };

    let label = source.display().to_string();
    if !source.is_file() {
        log.record("source_check", "result=missing_or_not_regular_file");
        log.record("error_state", "stage=source code=missing_file");
        let app = ReaderApp::error_with_log(label, "文件不存在或不是普通文件。", log.clone());
        return run_window(app, &log);
    }
    log.record("source_check", "result=regular_file");
    match PdfiumFactory::new().build() {
        Ok(engine) => {
            log.record("engine_build", "result=ok backend=pdfium");
            let app = ReaderApp::load_with_log(engine, &source, log.clone());
            run_window(app, &log)
        }
        Err(error) => {
            log.record(
                "engine_build",
                "result=failed backend=pdfium error_kind=engine_build",
            );
            log.record("error_state", "stage=engine code=build_failed");
            let app = ReaderApp::error_with_log(label, error.to_string(), log.clone());
            run_window(app, &log)
        }
    }
}
