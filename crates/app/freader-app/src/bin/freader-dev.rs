//! `cargo run dev` 的开发入口：监听源码并热重启阅读器。
//!
//! 本程序只负责开发期编排，不链接阅读器；被监听的 `freader` 构建产物
//! 会先复制到独立目录再运行，从而在 Windows 上也能覆盖 `target/debug/freader.exe`。

#[path = "freader-dev/cli.rs"]
mod cli;
#[path = "freader-dev/process.rs"]
mod process;
#[path = "freader-dev/supervisor.rs"]
mod supervisor;
#[path = "freader-dev/watch.rs"]
mod watch;
#[path = "freader-dev/workspace.rs"]
mod workspace;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use cli::Command;

const USAGE: &str = "用法：cargo run dev [-- 阅读器参数...]\n\
\n\
启动一次性构建并持续监听 Rust 源码；保存后增量编译并热重启阅读器。\n\
构建失败或阅读器异常退出时保留监听，修正源码后自动重试。\n\
\n\
选项：\n\
  -h, --help    显示本帮助\n\
  --            其后的参数原样传给 freader（不再解析本程序选项）\n\
\n\
示例：\n\
  cargo run dev\n\
  cargo run dev -- example.pdf\n\
  cargo run --bin freader -- --help    查看阅读器自己的帮助";

fn main() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let Command::Run(reader_args) = cli::parse(args) else {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    };

    let cwd = match std::env::current_dir() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("无法读取当前目录：{error}");
            return ExitCode::from(2);
        }
    };
    let root: PathBuf = match workspace::find_workspace_root(&cwd)
        .or_else(workspace::compile_time_root)
    {
        Some(root) => root,
        None => {
            eprintln!(
                "无法定位 fuly-reader 工作区：请在 fuly-reader 仓库或其子目录运行 cargo run dev。"
            );
            return ExitCode::from(2);
        }
    };

    println!("[dev] 工作区：{}", root.display());
    match supervisor::run(&mut process::CargoHost::new(), &root, reader_args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("[dev] {error}");
            ExitCode::FAILURE
        }
    }
}
