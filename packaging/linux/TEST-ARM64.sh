#!/usr/bin/env bash
set -euo pipefail

# 在真实 ARM64 Linux 上直接运行；x86_64 上可用 QEMU 用户态辅助验证。
# 可选环境变量：
#   FREADER_QEMU_AARCH64  qemu-aarch64 可执行文件路径
#   FREADER_QEMU_SYSROOT  QEMU 的 ARM64 系统库目录（默认 /usr/aarch64-linux-gnu）
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
export FREADER_PDFIUM_PATH="$here/libpdfium.so"
export FREADER_TEST_PDF="$here/tests/fixtures/two_pages.pdf"
export FREADER_LOG_DIR
FREADER_LOG_DIR="$(mktemp -d)"
trap 'rm -rf -- "$FREADER_LOG_DIR"' EXIT

runner=()
host_arch="$(uname -m)"
if [[ "$host_arch" == "aarch64" || "$host_arch" == "arm64" ]]; then
    :
elif [[ -n "${FREADER_QEMU_AARCH64:-}" ]]; then
    runner=("$FREADER_QEMU_AARCH64" -L "${FREADER_QEMU_SYSROOT:-/usr/aarch64-linux-gnu}")
elif command -v qemu-aarch64 >/dev/null 2>&1; then
    runner=(qemu-aarch64 -L "${FREADER_QEMU_SYSROOT:-/usr/aarch64-linux-gnu}")
else
    printf '%s\n' '无法运行 ARM64 二进制：请在 ARM64 Linux 直接运行，或安装 QEMU 并设置 FREADER_QEMU_AARCH64。'
    exit 2
fi

printf '宿主机架构：%s\n' "$host_arch"
printf '主程序版本自检：\n'
"${runner[@]}" "$here/freader" --version
printf 'PDFium 分块渲染自检：\n'
"${runner[@]}" "$here/tests/pdf_engine" --test-threads=1 "$@"
printf '%s\n' 'ARM64 自检结束。GUI 请运行 START-HERE.sh 后按 README.txt 的验收项检查。'
