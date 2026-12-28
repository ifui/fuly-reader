//! fuly-reader 主程序入口。

use std::path::PathBuf;
use std::process::ExitCode;

use freader_core::engine::EngineFactory;
use freader_pdf::PdfiumFactory;
use freader_ui::ReaderApp;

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

fn main() -> ExitCode {
    let source = match parse_args() {
        Cli::Help => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Cli::Version => {
            println!("freader {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Cli::Invalid(message) => {
            eprintln!("{message}\n{USAGE}");
            return ExitCode::from(2);
        }
        Cli::Open(path) => path,
    };

    let label = source.display().to_string();
    let app = if !source.is_file() {
        ReaderApp::error(label, "文件不存在或不是普通文件。")
    } else {
        match PdfiumFactory::new().build() {
            Ok(engine) => ReaderApp::load(engine, &source),
            Err(error) => ReaderApp::error(label, error.to_string()),
        }
    };
    match freader_ui::run(app) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("无法启动阅读窗口：{error}");
            ExitCode::FAILURE
        }
    }
}
