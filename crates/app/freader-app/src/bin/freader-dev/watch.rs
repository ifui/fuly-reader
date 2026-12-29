//! 无第三方依赖的源码快照：只需比较文件集合、长度与修改时间，不读取文件内容。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileStamp {
    length: u64,
    modified: Option<SystemTime>,
}

pub(crate) type Snapshot = BTreeMap<PathBuf, FileStamp>;

/// 扫描阅读器自身源码、工作区清单、内嵌资源与 FUI 路径依赖。
pub(crate) fn snapshot(root: &Path) -> Snapshot {
    let mut files = Snapshot::new();
    for name in ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"] {
        add_file(&root.join(name), &mut files);
    }
    visit_all(&root.join(".cargo"), &mut files);
    visit_all(&root.join("assets"), &mut files);
    visit_crates(&root.join("crates"), false, false, &mut files);

    // FUI 是路径依赖：改它的生产源码也应触发热重启。
    if let Some(parent) = root.parent() {
        visit_crates(&parent.join("fui/crates"), false, false, &mut files);
    }
    files
}

fn visit_all(directory: &Path, files: &mut Snapshot) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if !ignored_directory(&entry.file_name()) {
                visit_all(&path, files);
            }
        } else if kind.is_file() && !temporary_file(&entry.file_name()) {
            add_file(&path, files);
        }
    }
}

/// 只取各 crate 的 `src`、清单、构建脚本与 README，跳过测试、示例及构建产物。
fn visit_crates(directory: &Path, inside_src: bool, is_crate: bool, files: &mut Snapshot) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let path = entry.path();
        // 开发工具修改后需要重新运行命令才能更新监督器自身，不能靠重建阅读器热更新。
        if development_tool(&path) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if ignored_directory(&name)
                || (!inside_src
                    && is_crate
                    && matches!(
                        name.to_str(),
                        Some("tests" | "examples" | "benches" | "fixtures")
                    ))
            {
                continue;
            }
            let child_is_crate = path.join("Cargo.toml").is_file();
            visit_crates(&path, inside_src || name == "src", child_is_crate, files);
        } else if kind.is_file() {
            let relevant = inside_src
                || (is_crate
                    && matches!(name.to_str(), Some("Cargo.toml" | "build.rs" | "README.md")));
            if relevant && !temporary_file(&name) {
                add_file(&path, files);
            }
        }
    }
}

fn ignored_directory(name: &std::ffi::OsStr) -> bool {
    matches!(name.to_str(), Some(".git" | "target" | "node_modules"))
}

fn temporary_file(name: &std::ffi::OsStr) -> bool {
    let Some(name) = name.to_str() else {
        return false;
    };
    name.ends_with('~')
        || name.starts_with(".#")
        || name.starts_with('#') && name.ends_with('#')
        || matches!(
            Path::new(name).extension().and_then(|value| value.to_str()),
            Some("swp" | "swx" | "swo")
        )
}

fn development_tool(path: &Path) -> bool {
    let Some(name) = path.file_name() else {
        return false;
    };
    if name != "freader-dev" && name != "freader-dev.rs" {
        return false;
    }
    path.parent().and_then(Path::file_name).is_some_and(|parent| parent == "bin")
        && path
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .is_some_and(|parent| parent == "src")
}

fn add_file(path: &Path, files: &mut Snapshot) {
    let Ok(metadata) = fs::metadata(path) else {
        return;
    };
    if metadata.is_file() {
        files.insert(
            path.to_path_buf(),
            FileStamp {
                length: metadata.len(),
                modified: metadata.modified().ok(),
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "freader-dev-watch-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn write(&self, relative: &str, content: &str) {
            let path = self.0.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(path, content).unwrap();
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn fixture() -> TestDir {
        let dir = TestDir::new();
        dir.write("Cargo.toml", "[workspace]");
        dir.write("Cargo.lock", "version = 4");
        dir.write("assets/brand/icon.dat", "icon");
        dir.write("crates/app/freader-app/Cargo.toml", "[package]");
        dir.write("crates/app/freader-app/build.rs", "fn main() {}");
        dir.write("crates/app/freader-app/README.md", "readme");
        dir.write("crates/app/freader-app/src/main.rs", "fn main() {}");
        dir.write("crates/app/freader-app/src/viewer/data.txt", "data");
        dir.write("crates/app/freader-app/src/main.rs~", "ignored");
        dir.write(
            "crates/app/freader-app/src/bin/freader-dev.rs",
            "ignored supervisor",
        );
        dir.write(
            "crates/app/freader-app/src/bin/freader-dev/supervisor.rs",
            "ignored supervisor implementation",
        );
        dir.write("crates/app/freader-app/tests/ignored.rs", "ignored");
        dir.write("crates/app/freader-app/examples/ignored.rs", "ignored");
        dir.write("crates/core/freader-core/src/lib.rs", "core");
        dir.write("target/debug/ignored.rs", "ignored");
        dir.write("docs/ignored.md", "ignored");
        dir.write(".cargo/config.toml", "[build]");
        dir
    }

    #[test]
    fn scans_sources_assets_and_manifests_but_not_build_output_or_tests() {
        let dir = fixture();
        let files = snapshot(&dir.0);
        let mut names: Vec<_> = files
            .keys()
            .map(|path| path.strip_prefix(&dir.0).unwrap().to_string_lossy().replace('\\', "/"))
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                ".cargo/config.toml",
                "Cargo.lock",
                "Cargo.toml",
                "assets/brand/icon.dat",
                "crates/app/freader-app/Cargo.toml",
                "crates/app/freader-app/README.md",
                "crates/app/freader-app/build.rs",
                "crates/app/freader-app/src/main.rs",
                "crates/app/freader-app/src/viewer/data.txt",
                "crates/core/freader-core/src/lib.rs",
            ]
        );
    }

    #[test]
    fn detects_create_modify_and_delete() {
        let dir = fixture();
        let before = snapshot(&dir.0);

        dir.write("crates/app/freader-app/src/new.rs", "fn new() {}");
        let added = snapshot(&dir.0);
        assert_ne!(before, added);

        dir.write("crates/app/freader-app/src/new.rs", "fn new() { }");
        let modified = snapshot(&dir.0);
        assert_ne!(added, modified);

        fs::remove_file(dir.0.join("crates/app/freader-app/src/new.rs")).unwrap();
        assert_eq!(before, snapshot(&dir.0));
    }
}
