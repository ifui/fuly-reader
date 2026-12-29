#!/usr/bin/env bash
set -euo pipefail

# fuly-reader 最小 PDF 应用（Linux ARM64）启动入口。
here="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
if [[ "$(uname -s)" != "Linux" || "$(uname -m)" != "aarch64" ]]; then
    printf '%s\n' '此预览包需要 ARM64（aarch64）Linux。'
    exit 2
fi
export FREADER_PDFIUM_PATH="${FREADER_PDFIUM_PATH:-$here/libpdfium.so}"

if (( $# == 0 )); then
    exec "$here/freader" "$here/demo.pdf"
fi
exec "$here/freader" "$@"
