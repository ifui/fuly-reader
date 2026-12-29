#!/usr/bin/env bash
set -euo pipefail

# 组装 fuly-reader 的最小 Linux ARM64 PDF 预览包。
# 需要：WSL/Linux、cargo、cargo-zigbuild、zig、python3、ARM64 PDFium 运行时。
# 产物写到 target/packages：目录、tar.gz 与 tar.gz.sha256。

usage() {
    cat <<'EOF'
用法：scripts/package-linux-arm64.sh [选项]
  --output-root DIR       输出目录（默认仓库 target/packages）
  --pdfium-runtime DIR    ARM64 PDFium 运行时（默认 target/pdfium-runtime/linux-arm64）
  --no-build              复用已构建的 ARM64 release 主程序与测试
  --no-test               打包前不运行 ARM64 自检（真机或 QEMU）
  --help                  显示本帮助
环境变量：FREADER_GLIBC 目标 glibc 下限（默认 2.23）；
          FREADER_QEMU_AARCH64/FREADER_QEMU_SYSROOT 供 x86_64 上 QEMU 自检。
EOF
}

repo="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
manifest="$repo/Cargo.toml"
target_triple="aarch64-unknown-linux-gnu"
glibc="${FREADER_GLIBC:-2.23}"
output_root="$repo/target/packages"
pdfium_runtime="$repo/target/pdfium-runtime/linux-arm64"
no_build=0
no_test=0
package_name="freader-minimal-linux-arm64"

while (( $# > 0 )); do
    case "$1" in
        --output-root) [[ $# -ge 2 ]] || { usage >&2; exit 2; }; output_root="$2"; shift 2 ;;
        --pdfium-runtime) [[ $# -ge 2 ]] || { usage >&2; exit 2; }; pdfium_runtime="$2"; shift 2 ;;
        --no-build) no_build=1; shift ;;
        --no-test) no_test=1; shift ;;
        --help|-h) usage; exit 0 ;;
        *) printf '未知参数：%s\n' "$1" >&2; usage >&2; exit 2 ;;
    esac
done

[[ "$(uname -s)" == "Linux" ]] || { echo '此打包脚本需在 WSL/Linux 中运行。' >&2; exit 2; }
[[ -f "$manifest" ]] || { echo "找不到 Cargo.toml：$manifest" >&2; exit 2; }
command -v python3 >/dev/null 2>&1 || { echo '缺少命令：python3' >&2; exit 2; }
command -v readelf >/dev/null 2>&1 || { echo '缺少命令：readelf' >&2; exit 2; }
output_root="$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$output_root")"
pdfium_runtime="$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "$pdfium_runtime")"
mkdir -p "$output_root"

required_package_files=(
    LICENSE NOTICE
    packaging/linux/README.txt packaging/linux/START-HERE.sh
    packaging/linux/TEST-ARM64.sh packaging/linux/demo.pdf
)
for rel in "${required_package_files[@]}"; do
    [[ -f "$repo/$rel" ]] || { echo "打包所需文件不存在：$repo/$rel" >&2; exit 2; }
done
fui_root="$repo/../fui"
for name in LICENSE NOTICE TRADEMARKS.md; do
    [[ -f "$fui_root/$name" ]] || { echo "FUI 声明缺少文件：$fui_root/$name" >&2; exit 2; }
done
for rel in lib/libpdfium.so LICENSE VERSION revinfo.json licenses/pdfium.txt; do
    [[ -f "$pdfium_runtime/$rel" ]] || { echo "PDFium 运行时缺少文件：$pdfium_runtime/$rel" >&2; exit 2; }
done

app_path=""
test_path=""
if (( no_build == 0 )); then
    for command in cargo zig sha256sum; do
        command -v "$command" >/dev/null 2>&1 || { echo "缺少构建命令：$command" >&2; exit 2; }
    done
    cargo zigbuild --help >/dev/null 2>&1 || { echo '缺少 cargo-zigbuild（cargo zigbuild）。' >&2; exit 2; }
    target_spec="$target_triple.$glibc"
    work_dir="$repo/target/zig-runs"
    mkdir -p "$work_dir"
    echo "正在构建 Linux ARM64 主程序（glibc $glibc）…"
    cargo zigbuild --manifest-path "$manifest" --release -p freader-app --locked \
        --target "$target_spec" --message-format=json >"$work_dir/package-app.json"
    echo '正在构建 ARM64 PDFium 引擎自检…'
    cargo zigbuild --manifest-path "$manifest" --release -p freader-pdf --test pdf_engine --locked \
        --target "$target_spec" --message-format=json >"$work_dir/package-test.json"
    app_path="$(python3 - "$work_dir/package-app.json" freader <<'PY'
import json, sys
found = []
with open(sys.argv[1], encoding="utf-8") as handle:
    for line in handle:
        try:
            item = json.loads(line)
        except ValueError:
            continue
        if item.get("reason") == "compiler-artifact" and item.get("executable") and item.get("target", {}).get("name") == sys.argv[2]:
            found.append(item["executable"])
print(found[-1] if found else "")
PY
    )"
    test_path="$(python3 - "$work_dir/package-test.json" pdf_engine <<'PY'
import json, sys
found = []
with open(sys.argv[1], encoding="utf-8") as handle:
    for line in handle:
        try:
            item = json.loads(line)
        except ValueError:
            continue
        if item.get("reason") == "compiler-artifact" and item.get("executable") and item.get("target", {}).get("name") == sys.argv[2]:
            found.append(item["executable"])
print(found[-1] if found else "")
PY
    )"
else
    app_path="$repo/target/$target_triple/release/freader"
    # 优先复用上次 cargo zigbuild 成功的 --message-format=json 记录；没有记录时再找 deps。
    if [[ -f "$repo/target/zig-runs/package-test.json" ]]; then
        test_path="$(python3 - "$repo/target/zig-runs/package-test.json" <<'PY'
import json, sys
found = []
with open(sys.argv[1], encoding="utf-8") as handle:
    for line in handle:
        try:
            item = json.loads(line)
        except ValueError:
            continue
        if item.get("reason") == "compiler-artifact" and item.get("executable") and item.get("target", {}).get("name") == "pdf_engine":
            found.append(item["executable"])
print(found[-1] if found else "")
PY
        )"
    else
        test_path="$(find "$repo/target/$target_triple/release/deps" -maxdepth 1 -type f -name 'pdf_engine-*' -executable 2>/dev/null | sort | tail -1 || true)"
    fi
fi
[[ -f "$app_path" ]] || { echo "找不到已构建的主程序：${app_path:-未解析到}" >&2; exit 2; }
[[ -x "$app_path" ]] || { echo "主程序不是可执行文件：$app_path" >&2; exit 2; }
[[ -f "$test_path" ]] || { echo "找不到已构建的引擎测试：${test_path:-未解析到}" >&2; exit 2; }
[[ -x "$test_path" ]] || { echo "引擎测试不是可执行文件：$test_path" >&2; exit 2; }

metadata="$(cargo metadata --manifest-path "$manifest" --format-version 1 --no-deps --locked)"
version="$(python3 - "$metadata" <<'PY'
import json, sys
for package in json.loads(sys.argv[1])["packages"]:
    if package["name"] == "freader-app":
        print(package["version"])
        break
else:
    raise SystemExit("cargo metadata 中没有 freader-app")
PY
)"
pdfium_version="$(python3 - "$pdfium_runtime/VERSION" <<'PY'
import sys
parts = {}
for line in open(sys.argv[1], encoding="utf-8"):
    if "=" in line:
        key, value = line.strip().split("=", 1)
        parts[key] = value
print(".".join(parts[key] for key in ("MAJOR", "MINOR", "BUILD", "PATCH")))
PY
)"
glibc_versions="$(readelf --version-info "$app_path" | grep -oE 'GLIBC_[0-9.]+' | sed 's/^GLIBC_//' | sort -Vu | tail -1 || true)"
python3 - "$glibc" "$glibc_versions" <<'PY' || { echo "主程序所需 glibc(${glibc_versions:-未知}) 超过目标下限 $glibc；请检查 zig 链接配置。" >&2; exit 2; }
import sys
limit = tuple(int(part) for part in sys.argv[1].split("."))
actual = tuple(int(part) for part in sys.argv[2].split(".")) if sys.argv[2] else (0, 0)
raise SystemExit(0 if actual <= limit else 1)
PY

git_head="$(git -C "$repo" rev-parse --short HEAD 2>/dev/null || echo unknown)"
git_state="unknown"
if git -C "$repo" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    if [[ -n "$(git -C "$repo" status --porcelain 2>/dev/null)" ]]; then git_state=dirty; else git_state=clean; fi
fi
built_at="$(date -u '+%Y-%m-%d %H:%M:%S UTC')"
rustc_version="$(rustc --version 2>/dev/null || echo unknown)"
zig_version="$(zig version 2>/dev/null || echo unknown)"
cargo_zigbuild_version="$(cargo-zigbuild --version 2>/dev/null || echo unknown)"

work_dir="$(mktemp -d "$output_root/.build-XXXXXX")"
archive_tmp="$output_root/.freader-linux-arm64-$$.tar.gz"
cleanup() { rm -rf -- "$work_dir" "$archive_tmp"; }
trap cleanup EXIT
staging="$work_dir/$package_name"
mkdir -p "$staging/tests/fixtures" "$staging/licenses/fui" "$staging/licenses/pdfium"

install -m 0755 "$app_path" "$staging/freader"
install -m 0644 "$pdfium_runtime/lib/libpdfium.so" "$staging/libpdfium.so"
install -m 0644 "$repo/packaging/linux/demo.pdf" "$staging/demo.pdf"
install -m 0755 "$repo/packaging/linux/START-HERE.sh" "$staging/START-HERE.sh"
install -m 0755 "$repo/packaging/linux/TEST-ARM64.sh" "$staging/TEST-ARM64.sh"
install -m 0755 "$test_path" "$staging/tests/pdf_engine"
install -m 0644 "$repo/packaging/linux/demo.pdf" "$staging/tests/fixtures/two_pages.pdf"
install -m 0644 "$repo/LICENSE" "$staging/LICENSE"
install -m 0644 "$repo/NOTICE" "$staging/NOTICE"
for name in LICENSE NOTICE TRADEMARKS.md; do
    install -m 0644 "$fui_root/$name" "$staging/licenses/fui/$name"
done
install -m 0644 "$pdfium_runtime/LICENSE" "$staging/licenses/pdfium/LICENSE"
install -m 0644 "$pdfium_runtime/VERSION" "$staging/licenses/pdfium/VERSION"
install -m 0644 "$pdfium_runtime/revinfo.json" "$staging/licenses/pdfium/revinfo.json"
cp -a "$pdfium_runtime/licenses/." "$staging/licenses/pdfium/licenses/"

python3 - "$repo/packaging/linux/README.txt" "$staging/README.txt" \
    "$version" "$built_at" "$git_head" "$git_state" "$pdfium_version" <<'PY'
import pathlib, sys
source, destination, version, built_at, git_head, git_state, pdfium_version = sys.argv[1:]
text = pathlib.Path(source).read_text(encoding="utf-8")
for key, value in {
    "{{VERSION}}": version,
    "{{BUILT_AT}}": built_at,
    "{{SOURCE_HEAD}}": git_head,
    "{{SOURCE_STATE}}": git_state,
    "{{PDFIUM_VERSION}}": pdfium_version,
}.items():
    text = text.replace(key, value)
pathlib.Path(destination).write_text(text, encoding="utf-8", newline="\n")
PY

exe_hash="$(sha256sum "$staging/freader" | cut -d' ' -f1)"
pdfium_hash="$(sha256sum "$staging/libpdfium.so" | cut -d' ' -f1)"
cat > "$staging/BUILD-INFO.txt" <<EOF
format=1
package=$package_name
version=$version
target=linux-arm64
built_at=$built_at
source_commit=$git_head
source_state=$git_state
rustc=$rustc_version
zig=$zig_version
cargo_zigbuild=$cargo_zigbuild_version
glibc_link_floor=$glibc
glibc_max_referenced=$glibc_versions
pdfium_version=$pdfium_version
pdfium_source=bblanchon/pdfium-binaries chromium/8230
freader_sha256=$exe_hash
pdfium_sha256=$pdfium_hash
EOF

(cd "$staging" && find . -type f ! -name SHA256SUMS.txt -print0 | LC_ALL=C sort -z | xargs -0 sha256sum) \
    | sed 's#  \./#  #' > "$staging/SHA256SUMS.txt"

if (( no_test == 0 )); then
    echo '正在运行 ARM64 版本与 PDFium 自检…'
    if [[ "$(uname -m)" == "aarch64" || "$(uname -m)" == "arm64" ]]; then
        "$staging/TEST-ARM64.sh"
    elif [[ -n "${FREADER_QEMU_AARCH64:-}" || -n "$(command -v qemu-aarch64 2>/dev/null || true)" ]]; then
        FREADER_QEMU_AARCH64="${FREADER_QEMU_AARCH64:-}" "$staging/TEST-ARM64.sh"
    else
        echo '没有 ARM64 真机或可用的 QEMU；无法自检，本次不能称为已通过 ARM64 测试。' >&2
        exit 2
    fi
else
    echo '已按 --no-test 跳过 ARM64 自检。'
fi

archive="$output_root/$package_name.tar.gz"
python3 - "$work_dir" "$package_name" "$archive_tmp" <<'PY'
import os
import stat
import sys
import tarfile

work_dir, package_name, archive_path = sys.argv[1:]
root = os.path.join(work_dir, package_name)
executables = {"freader", "START-HERE.sh", "TEST-ARM64.sh", "tests/pdf_engine"}
entries = [root]
for current, directories, files in os.walk(root):
    directories.sort()
    files.sort()
    entries.extend(os.path.join(current, name) for name in directories)
    entries.extend(os.path.join(current, name) for name in files)
entries = sorted(set(entries))

with tarfile.open(archive_path, "w:gz", format=tarfile.PAX_FORMAT) as archive:
    for path in entries:
        relative = os.path.relpath(path, work_dir).replace(os.sep, "/")
        info = tarfile.TarInfo(relative)
        metadata = os.lstat(path)
        info.uid = 0
        info.gid = 0
        info.uname = ""
        info.gname = ""
        info.mtime = int(metadata.st_mtime)
        if stat.S_ISDIR(metadata.st_mode):
            info.type = tarfile.DIRTYPE
            info.mode = 0o755
            info.size = 0
            archive.addfile(info)
        elif stat.S_ISREG(metadata.st_mode):
            inner = os.path.relpath(path, root).replace(os.sep, "/")
            info.type = tarfile.REGTYPE
            info.mode = 0o755 if inner in executables else 0o644
            info.size = metadata.st_size
            with open(path, "rb") as source:
                archive.addfile(info, source)
        else:
            raise SystemExit(f"压缩包中出现不支持的文件类型：{relative}")
PY
(cd "$output_root" && mv -f "$archive_tmp" "$package_name.tar.gz" && \
    sha256sum "$package_name.tar.gz" > "$package_name.tar.gz.sha256")
rm -rf -- "$output_root/$package_name"
mv "$staging" "$output_root/$package_name"
echo "便携包目录：$output_root/$package_name"
echo "压缩包：$archive"
echo "SHA256：$archive.sha256"
cat "$archive.sha256"
