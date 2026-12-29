//! 定位 fuly-reader 工作区与 Cargo 构建产物。

use std::path::{Path, PathBuf};

/// 从当前目录逐级向上寻找 fuly-reader 的 workspace 根。
pub(crate) fn find_workspace_root(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .find(|directory| is_freader_workspace(directory))
        .map(Path::to_path_buf)
}

/// 当前目录不在仓库内时，回退到编译期记录的仓库根。
pub(crate) fn compile_time_root() -> Option<PathBuf> {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .ancestors()
        .find(|directory| is_freader_workspace(directory))
        .map(Path::to_path_buf)
}

fn is_freader_workspace(directory: &Path) -> bool {
    let is_workspace = std::fs::read_to_string(directory.join("Cargo.toml"))
        .is_ok_and(|manifest| manifest.contains("[workspace]"));
    is_workspace && directory.join("crates/app/freader-app/Cargo.toml").is_file()
}

/// 从 `cargo metadata --no-deps --format-version 1` 的 JSON 中读取一个字符串字段。
pub(crate) fn json_string_field(json: &str, key: &str) -> Option<String> {
    let quoted_key = format!("\"{key}\"");
    let mut offset = 0;
    let mut rest = loop {
        let found = offset + json.get(offset..)?.find(&quoted_key)?;
        let after_key = json.get(found + quoted_key.len()..)?.trim_start();
        if let Some(after_colon) = after_key.strip_prefix(':') {
            break after_colon.trim_start();
        }
        offset = found + quoted_key.len();
    };
    rest = rest.strip_prefix('"')?;
    let mut decoded = String::new();
    let mut chars = rest.chars();
    while let Some(character) = chars.next() {
        match character {
            '"' => return Some(decoded),
            '\\' => match chars.next()? {
                '"' => decoded.push('"'),
                '\\' => decoded.push('\\'),
                '/' => decoded.push('/'),
                'b' => decoded.push('\u{0008}'),
                'f' => decoded.push('\u{000c}'),
                'n' => decoded.push('\n'),
                'r' => decoded.push('\r'),
                't' => decoded.push('\t'),
                'u' => decoded.push(decode_unicode_escape(&mut chars)?),
                _ => return None,
            },
            other => decoded.push(other),
        }
    }
    None
}

fn decode_unicode_escape(chars: &mut std::str::Chars<'_>) -> Option<char> {
    let high = read_code_unit(chars)?;
    if (0xD800..=0xDBFF).contains(&high) {
        if chars.next()? != '\\' || chars.next()? != 'u' {
            return None;
        }
        let low = read_code_unit(chars)?;
        if !(0xDC00..=0xDFFF).contains(&low) {
            return None;
        }
        return char::from_u32(0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00));
    }
    char::from_u32(high)
}

fn read_code_unit(chars: &mut std::str::Chars<'_>) -> Option<u32> {
    let digits: String = chars.take(4).collect();
    (digits.len() == 4).then(|| u32::from_str_radix(&digits, 16).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_json_paths_with_windows_backslashes() {
        let json = r#"{"reason":"success","target_directory":"D:\\work\\fuly-reader\\target","nested":{"x":1}}"#;
        assert_eq!(
            json_string_field(json, "target_directory").as_deref(),
            Some(r"D:\work\fuly-reader\target")
        );
        assert_eq!(json_string_field(json, "missing"), None);
    }

    #[test]
    fn decodes_unicode_escapes_and_spacing() {
        let json = r#"{"target_directory" : "\u4e2d\u6587/\ud83d\ude00/path", "after": 1}"#;
        assert_eq!(
            json_string_field(json, "target_directory").as_deref(),
            Some("中文/😀/path")
        );
        assert_eq!(json_string_field(r#"{"v":nope}"#, "v"), None);
    }

    #[test]
    fn finds_nearest_workspace_from_nested_directory() {
        let root = temp_dir("root");
        std::fs::create_dir_all(root.join("crates/app/freader-app")).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        std::fs::write(
            root.join("crates/app/freader-app/Cargo.toml"),
            "[package]\n",
        )
        .unwrap();
        let nested = root.join("crates/app/freader-app/src/bin");
        std::fs::create_dir_all(&nested).unwrap();
        assert_eq!(
            find_workspace_root(&nested).as_deref(),
            Some(root.as_path())
        );
        assert_eq!(find_workspace_root(&temp_dir("outside")), None);
        let _ = std::fs::remove_dir_all(root);
    }

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "freader-dev-workspace-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
    }
}
