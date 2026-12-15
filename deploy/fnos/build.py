#!/usr/bin/env python3
"""Stage a Flux Music native fnOS package and call fnpack.

The package is intentionally a native binary package (no Docker): fnOS 1.2.x
expects the lifecycle/script layout below, and a self-contained Rust binary is
much smaller and starts faster than an image-based FPK.

Examples:
    python3 deploy/fnos/build.py --binary target/release/flux_music \
        --platform x86 --version 1.0.0
    python3 deploy/fnos/build.py --binary target/aarch64-unknown-linux-gnu/release/flux_music \
        --platform arm --version 1.0.0 --fnpack /usr/local/bin/fnpack
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent
PROJECT_ROOT = ROOT.parent.parent
DEFAULT_STAGE_ROOT = PROJECT_ROOT / "target" / "fnos-package"
DEFAULT_OUTPUT = PROJECT_ROOT / "dist" / "fnos"
PACKAGE_NAME = "flux_music"
REQUIRED_CMD = (
    "main",
    "install_init",
    "install_callback",
    "uninstall_init",
    "uninstall_callback",
    "upgrade_init",
    "upgrade_callback",
    "config_init",
    "config_callback",
)
EXTRA_CMD = ("config_lib.sh",)
TEXT_FILES = (
    "manifest",
    "app/config.toml.in",
    "app/ui/config",
    "config/privilege",
    "config/resource",
    "wizard/install",
    "wizard/config",
    "wizard/uninstall",
    "wizard/upgrade",
    "cmd/config_lib.sh",
)


def cargo_version() -> str:
    text = (PROJECT_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not match:
        raise SystemExit("cannot read version from Cargo.toml")
    return match.group(1)


def normalize_text(path: Path) -> None:
    data = path.read_bytes().replace(b"\r\n", b"\n").replace(b"\r", b"\n")
    path.write_bytes(data)


def validate_stage(stage: Path) -> None:
    missing = [name for name in ("manifest", "ICON.PNG", "ICON_256.PNG") if not (stage / name).is_file()]
    missing += [f"cmd/{name}" for name in (*REQUIRED_CMD, *EXTRA_CMD) if not (stage / "cmd" / name).is_file()]
    missing += [name for name in ("config/privilege", "config/resource", "app/ui/config", "app/config.toml.in") if not (stage / name).is_file()]
    if missing:
        raise SystemExit("staged package is missing: " + ", ".join(missing))
    for name in ("config/privilege", "config/resource", "app/ui/config"):
        try:
            json.loads((stage / name).read_text(encoding="utf-8"))
        except json.JSONDecodeError as exc:
            raise SystemExit(f"invalid JSON in {name}: {exc}") from exc
    for name in ("wizard/install", "wizard/config", "wizard/uninstall", "wizard/upgrade"):
        try:
            json.loads((stage / name).read_text(encoding="utf-8"))
        except json.JSONDecodeError as exc:
            raise SystemExit(f"invalid JSON in {name}: {exc}") from exc
    for name in (*REQUIRED_CMD, *EXTRA_CMD):
        script = stage / "cmd" / name
        if not script.read_bytes().startswith(b"#!/bin/bash"):
            raise SystemExit(f"cmd/{name} must start with #!/bin/bash")


def build(args: argparse.Namespace) -> Path:
    version = args.version.removeprefix("v")
    if not re.fullmatch(r"[0-9A-Za-z][0-9A-Za-z._+-]*", version):
        raise SystemExit(f"invalid version: {args.version}")
    binary = args.binary.resolve()
    if not binary.is_file():
        raise SystemExit(f"binary not found: {binary}")

    stage = (args.stage_root / args.platform).resolve()
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True, exist_ok=True)

    for name in ("app", "cmd", "config", "wizard", "ICON.PNG", "ICON_256.PNG"):
        src = ROOT / name
        dst = stage / name
        if src.is_dir():
            shutil.copytree(src, dst)
        else:
            shutil.copy2(src, dst)

    manifest = (ROOT / "manifest.in").read_text(encoding="utf-8")
    manifest = manifest.replace("@VERSION@", version).replace("@PLATFORM@", args.platform)
    (stage / "manifest").write_text(manifest, encoding="utf-8")

    shutil.copy2(binary, stage / "app" / "flux_music")
    os.chmod(stage / "app" / "flux_music", 0o755)

    # 官方 App 的服务端转码需要 ffmpeg。把裁剪过的静态 ffmpeg 一起放进 FPK，
    # 安装后不再依赖 NAS 系统里是否装了 ffmpeg。
    ffmpeg = args.ffmpeg
    if ffmpeg is None:
        ffmpeg = PROJECT_ROOT / "dist" / "fnos" / f"ffmpeg-static-{args.platform}"
    ffmpeg = Path(ffmpeg).resolve()
    if ffmpeg.is_file():
        shutil.copy2(ffmpeg, stage / "app" / "ffmpeg")
        os.chmod(stage / "app" / "ffmpeg", 0o755)
        license_file = ROOT / "ffmpeg-LICENSE.txt"
        if license_file.is_file():
            shutil.copy2(license_file, stage / "app" / "ffmpeg-LICENSE.txt")
        print(f"Bundled ffmpeg: {ffmpeg}")
    else:
        print(f"WARNING: ffmpeg not found at {ffmpeg}; 服务端转码将依赖 NAS 系统 ffmpeg")

    for name in (*REQUIRED_CMD, *EXTRA_CMD):
        os.chmod(stage / "cmd" / name, 0o755)

    # Git for Windows may check text files out with CRLF. Shell scripts inside
    # an FPK must be LF or fnOS reports a cryptic appcenter error.
    for name in TEXT_FILES:
        normalize_text(stage / name)
    for name in REQUIRED_CMD:
        normalize_text(stage / "cmd" / name)
    validate_stage(stage)

    fnpack = shutil.which(args.fnpack) if not Path(args.fnpack).is_file() else str(Path(args.fnpack).resolve())
    if not fnpack:
        raise SystemExit(
            "fnpack not found. Install fnpack 1.2.3 first:\n"
            "  https://static2.fnnas.com/fnpack/fnpack-1.2.3-linux-amd64"
        )
    print(f"Packing {PACKAGE_NAME} {version} for fnOS/{args.platform} ...")
    subprocess.run([fnpack, "build"], cwd=stage, check=True)

    candidates = sorted(stage.glob("*.fpk"))
    if not candidates:
        raise SystemExit("fnpack finished without producing an .fpk file")
    output = args.output / f"{PACKAGE_NAME}-{version}-fnos-{args.platform}.fpk"
    output.parent.mkdir(parents=True, exist_ok=True)
    shutil.move(str(candidates[0]), output)
    print(f"FPK: {output}")
    return output


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path, help="Linux flux_music binary")
    parser.add_argument("--platform", required=True, choices=("x86", "arm"), help="fnOS platform value")
    parser.add_argument("--version", default=None, help="package version (defaults to Cargo.toml)")
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT, help="output directory")
    parser.add_argument("--stage-root", type=Path, default=DEFAULT_STAGE_ROOT, help="staging directory")
    parser.add_argument("--fnpack", default="fnpack", help="fnpack executable/path")
    parser.add_argument(
        "--ffmpeg",
        type=Path,
        default=None,
        help="静态 ffmpeg 路径（默认 dist/fnos/ffmpeg-static-<platform>）",
    )
    args = parser.parse_args()
    if args.version is None:
        args.version = cargo_version()
    build(args)
    return 0


if __name__ == "__main__":
    sys.exit(main())
