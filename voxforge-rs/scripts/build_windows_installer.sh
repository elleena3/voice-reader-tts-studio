#!/usr/bin/env bash
# Linux에서 Windows 설치 파일을 만든다. 필요: mingw-w64(gcc), nsis, curl, unzip, pip, rust target x86_64-pc-windows-gnu
# 사용: scripts/build_windows_installer.sh [출력 폴더=dist]
set -euo pipefail
cd "$(dirname "$0")/.."
OUT="${1:-dist}"
ORT_VER="${ORT_VER:-1.32.0}"
VERSION="$(cargo metadata --no-deps --format-version 1 | python3 -c 'import sys,json;print([p for p in json.load(sys.stdin)["packages"] if p["name"]=="ab-app"][0]["version"])')"
STAGE="$(mktemp -d)"; trap 'rm -rf "$STAGE"' EXIT

CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
  cargo build --release --locked --target x86_64-pc-windows-gnu -p ab-app --features onnx
cp target/x86_64-pc-windows-gnu/release/voxforge.exe target/x86_64-pc-windows-gnu/release/voxforge-gui.exe "$STAGE/"

# Windows용 ONNX Runtime DLL (PyPI 휠에서 추출; MIT)
W="$(mktemp -d)"
pip download "onnxruntime==$ORT_VER" --platform win_amd64 --only-binary=:all: --no-deps --python-version 3.13 -d "$W" >/dev/null
unzip -q -j "$W"/onnxruntime-*.whl 'onnxruntime/capi/onnxruntime.dll' 'onnxruntime/capi/onnxruntime_providers_shared.dll' -d "$STAGE"
rm -rf "$W"

mkdir -p "$STAGE/config" "$STAGE/docs"
cp config/models.toml "$STAGE/config/"; cp README.md "$STAGE/"; cp docs/*.md "$STAGE/docs/"
printf '@echo off\r\nset "PATH=%%~dp0;%%PATH%%"\r\ncd /d "%%USERPROFILE%%"\r\necho VoxForge %s - voxforge --help\r\ncmd /k\r\n' "$VERSION" > "$STAGE/voxforge-shell.cmd"

mkdir -p "$OUT"; NAME="voxforge-setup-$VERSION.exe"
makensis -V2 -DVERSION="$VERSION" -DSTAGE="$STAGE" -DOUTFILE="$(realpath "$OUT")/$NAME" installer/voxforge.nsi
( cd "$OUT" && sha256sum "$NAME" > "$NAME.sha256" )
# 앱의 자동 업데이트가 읽는 안내 파일(설치 파일·.sha256과 같은 폴더에 올린다)
printf '{"version":"%s","installer":"%s","notes":"%s"}\n' "$VERSION" "$NAME" "${RELEASE_NOTES:-VoxForge $VERSION}" > "$OUT/latest.json"
ls -lh "$OUT/$NAME" "$OUT/$NAME.sha256"
