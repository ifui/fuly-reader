//! 开发入口的参数解析。

use std::ffi::{OsStr, OsString};

/// `cargo run dev` 把 `dev` 作为第一个参数交给本程序；其余参数属于阅读器。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Command {
    Help,
    Run(Vec<OsString>),
}

pub(crate) fn parse<I>(args: I) -> Command
where
    I: IntoIterator<Item = OsString>,
{
    let mut args = args.into_iter();
    let mut first = args.next();
    if first.as_deref() == Some(OsStr::new("dev")) {
        first = args.next();
    }

    let mut reader_args = Vec::new();
    let mut options_ended = false;
    if let Some(arg) = first {
        match arg.to_str() {
            Some("-h" | "--help") => return Command::Help,
            Some("--") => options_ended = true,
            _ => reader_args.push(arg),
        }
    }
    for arg in args {
        if !options_ended && arg == "--" {
            options_ended = true;
        } else {
            reader_args.push(arg);
        }
    }
    Command::Run(reader_args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_strs(args: &[&str]) -> Command {
        parse(args.iter().map(OsString::from))
    }

    fn run(args: &[&str]) -> Vec<OsString> {
        let Command::Run(args) = parse_strs(args) else {
            panic!("应解析为运行命令");
        };
        args
    }

    #[test]
    fn accepts_cargo_run_arguments_and_reader_paths() {
        assert_eq!(run(&[]), Vec::<OsString>::new());
        assert_eq!(run(&["dev"]), Vec::<OsString>::new());
        assert_eq!(
            run(&["dev", "a.pdf", "第二份.pdf"]),
            args(&["a.pdf", "第二份.pdf"])
        );
        assert_eq!(run(&["--", "a.pdf", "--help"]), args(&["a.pdf", "--help"]));
        // 直接运行 freader-dev 时，`--` 之后的参数也必须原样传给阅读器。
        assert_eq!(run(&["dev", "--", "--help"]), args(&["--help"]));
        assert_eq!(run(&["-V"]), args(&["-V"]));
    }

    #[test]
    fn dev_help_does_not_swallow_arguments_after_separator() {
        assert_eq!(parse_strs(&["--help"]), Command::Help);
        assert_eq!(parse_strs(&["dev", "-h"]), Command::Help);
        assert_eq!(run(&["--", "-h"]), args(&["-h"]));
        assert_eq!(run(&["dev", "--", "-h"]), args(&["-h"]));
        assert_eq!(run(&["other", "--help"]), args(&["other", "--help"]));
    }

    fn args(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }
}
