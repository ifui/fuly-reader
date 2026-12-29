#!/usr/bin/env python3
"""下载并校验 fuly-reader CI 使用的固定版本 PDFium 运行时。

只用 Python 标准库；产物写入被忽略的 target/pdfium-runtime/<platform>/。
"""

from __future__ import annotations

import argparse
import hashlib
import os
import platform as host_platform
import shutil
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path, PurePosixPath

CHROMIUM_RELEASE = "8230"
PDFIUM_VERSION = "162.0.8230.0"
BASE_URL = (
    "https://github.com/bblanchon/pdfium-binaries/releases/download/"
    f"chromium/{CHROMIUM_RELEASE}"
)
PLATFORMS = {
    "win-x64": {
        "asset": "pdfium-win-x64.tgz",
        "bytes": 4_169_186,
        "sha256": "87e9e231c61305fb571cd18e2fa19f9d95a2f3604bd2214a82153da9bfaebdfa",
        "library": "bin/pdfium.dll",
    },
    "linux-x64": {
        "asset": "pdfium-linux-x64.tgz",
        "bytes": 4_045_160,
        "sha256": "c6574db9540041abed514ec5ab51a764a281b9c36bee764b81397ac39ead63a8",
        "library": "lib/libpdfium.so",
    },
    "linux-arm64": {
        "asset": "pdfium-linux-arm64.tgz",
        "bytes": 3_907_880,
        "sha256": "2aa7b6864f8640a3d529ccbb9658c57c43a95eb311e0e6eafcf663dd44ae5842",
        "library": "lib/libpdfium.so",
    },
}


def repo_root() -> Path:
    return Path(__file__).resolve().parent.parent


def detect_platform() -> str:
    machine = host_platform.machine().lower()
    system = sys.platform
    if system == "win32" and machine in {"amd64", "x86_64"}:
        return "win-x64"
    if system.startswith("linux"):
        if machine in {"x86_64", "amd64"}:
            return "linux-x64"
        if machine in {"aarch64", "arm64"}:
            return "linux-arm64"
    raise SystemExit(f"不支持自动识别当前平台：{system}/{machine}；请显式传入 --platform")


def digest(path: Path) -> str:
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(chunk)
    return result.hexdigest()


def verify_archive(path: Path, spec: dict[str, str | int]) -> None:
    if not path.is_file():
        raise SystemExit(f"PDFium 压缩包不存在：{path}")
    actual_bytes = path.stat().st_size
    if actual_bytes != spec["bytes"]:
        raise SystemExit(
            f"PDFium 压缩包大小不符：{path}，期望 {spec['bytes']}，实际 {actual_bytes}"
        )
    actual_sha = digest(path)
    if actual_sha != spec["sha256"]:
        raise SystemExit(
            f"PDFium 压缩包 SHA256 不符：{path}，期望 {spec['sha256']}，实际 {actual_sha}"
        )


def fetch_archive(path: Path, spec: dict[str, str | int]) -> None:
    if path.exists():
        verify_archive(path, spec)
        print(f"复用已校验压缩包：{path}")
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    url = f"{BASE_URL}/{spec['asset']}"
    part = path.with_name(path.name + ".part")
    if part.exists():
        part.unlink()
    print(f"下载 PDFium {PDFIUM_VERSION}：{url}")
    request = urllib.request.Request(url, headers={"User-Agent": "fuly-reader-ci/1"})
    copied = 0
    try:
        with (
            urllib.request.urlopen(request, timeout=120) as response,
            part.open("wb") as output,
        ):
            total = int(response.headers.get("Content-Length", "0"))
            while True:
                chunk = response.read(1024 * 1024)
                if not chunk:
                    break
                output.write(chunk)
                copied += len(chunk)
                if copied > spec["bytes"]:
                    raise SystemExit("下载内容超过已锁定压缩包大小，拒绝保存")
            if total and copied != total:
                raise SystemExit(f"下载不完整：Content-Length={total}，实际={copied}")
        verify_archive(part, spec)
        os.replace(part, path)
    except Exception:
        if part.exists():
            part.unlink()
        raise
    print(f"下载并校验完成：{path}（{copied} 字节）")


def checked_member_path(member: tarfile.TarInfo) -> PurePosixPath:
    name = member.name.rstrip("/")
    if not name or member.name.startswith("/") or "\\" in member.name:
        raise SystemExit(f"拒绝不安全的 PDFium 归档路径：{member.name!r}")
    path = PurePosixPath(name)
    if any(part in {".", ".."} for part in path.parts):
        raise SystemExit(f"拒绝包含 . 或 .. 的 PDFium 归档路径：{member.name!r}")
    if not (member.isdir() or member.isfile()):
        raise SystemExit(f"PDFium 归档只允许普通文件和目录：{member.name!r}")
    return path


def extract_archive(archive: Path, staging: Path) -> None:
    with tarfile.open(archive, "r:gz") as bundle:
        members = bundle.getmembers()
        for member in members:
            relative = checked_member_path(member)
            destination = staging / relative
            if member.isdir():
                destination.mkdir(parents=True, exist_ok=True)
                continue
            destination.parent.mkdir(parents=True, exist_ok=True)
            source = bundle.extractfile(member)
            if source is None:
                raise SystemExit(f"无法读取 PDFium 归档文件：{member.name}")
            with source, destination.open("wb") as output:
                shutil.copyfileobj(source, output, 1024 * 1024)
            if os.name != "nt":
                os.chmod(destination, member.mode & 0o777)


def validate_runtime(runtime: Path, spec: dict[str, str | int]) -> Path:
    names = {
        "LICENSE",
        "VERSION",
        "revinfo.json",
        "licenses/pdfium.txt",
        spec["library"],
    }
    for name in sorted(names):
        candidate = runtime / name
        if not candidate.is_file():
            raise SystemExit(f"PDFium 运行时缺少文件：{candidate}")
    fields = {}
    for line in (runtime / "VERSION").read_text(encoding="utf-8").splitlines():
        key, separator, value = line.partition("=")
        if separator:
            fields[key.strip()] = value.strip()
    version = ".".join(fields.get(name, "") for name in ("MAJOR", "MINOR", "BUILD", "PATCH"))
    if version != PDFIUM_VERSION:
        raise SystemExit(
            f"PDFium 版本不符：{runtime}，期望 {PDFIUM_VERSION}，实际 {version!r}"
        )
    return runtime / spec["library"]


def install(archive: Path, output_root: Path, platform_id: str, spec: dict[str, str | int]) -> Path:
    output_root.mkdir(parents=True, exist_ok=True)
    runtime = output_root / platform_id
    staging = Path(tempfile.mkdtemp(prefix=f".{platform_id}.staging-", dir=output_root))
    try:
        extract_archive(archive, staging)
        library = validate_runtime(staging, spec)
        if runtime.exists():
            backup = output_root / f".{platform_id}.old-{os.getpid()}"
            if backup.exists():
                shutil.rmtree(backup)
            runtime.replace(backup)
            try:
                staging.replace(runtime)
            except Exception:
                backup.replace(runtime)
                raise
            shutil.rmtree(backup)
        else:
            staging.replace(runtime)
        return output_root / platform_id / library.relative_to(staging)
    finally:
        if staging.exists():
            shutil.rmtree(staging)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--platform",
        choices=["auto", *PLATFORMS],
        default="auto",
        help="目标平台（默认 auto，按当前主机识别）",
    )
    parser.add_argument(
        "--archive",
        type=Path,
        help="使用已下载的压缩包（仍校验大小和 SHA256）；默认从 GitHub 下载到 --download-dir",
    )
    parser.add_argument(
        "--download-dir",
        type=Path,
        default=repo_root() / "target" / "pdfium-download",
        help="压缩包缓存目录",
    )
    parser.add_argument(
        "--output-root",
        type=Path,
        default=repo_root() / "target" / "pdfium-runtime",
        help="运行时解压根目录（最终写入 <root>/<platform>）",
    )
    args = parser.parse_args()
    platform_id = detect_platform() if args.platform == "auto" else args.platform
    spec = PLATFORMS[platform_id]
    archive = args.archive or args.download_dir / spec["asset"]
    verify_archive(archive, spec) if args.archive else fetch_archive(archive, spec)
    library = install(archive, args.output_root, platform_id, spec)
    verified = validate_runtime(args.output_root / platform_id, spec)
    if verified != library:
        raise SystemExit(f"PDFium 安装目录校验不一致：{library} != {verified}")
    print(f"PDFium 运行时已就绪：{platform_id}")
    print(f"PDFIUM_LIBRARY={verified}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
