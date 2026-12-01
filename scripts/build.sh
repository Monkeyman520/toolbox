#!/usr/bin/env bash
set -euo pipefail

# Build and package release toolbox binaries + SHA-256 checksums into dist/.
# Usage:
#   ./scripts/build.sh                                      # build fsm-cli for host target (default)
#   ./scripts/build.sh --package codemode-cli               # build codemode for host target
#   ./scripts/build.sh --package all --target x86_64-unknown-linux-musl

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

TARGET=""
OUT_DIR="dist"
PACKAGE="fsm-cli"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      TARGET="$2"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="$2"
      shift 2
      ;;
    --package)
      PACKAGE="$2"
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 [--package <fsm-cli|codemode-cli|hashline-cli|all>] [--target <target-triple>] [--out-dir <dir>]"
      echo "Supported release matrix:"
      echo "  x86_64-unknown-linux-musl"
      echo "  aarch64-unknown-linux-musl"
      echo "  x86_64-pc-windows-msvc"
      echo "  aarch64-pc-windows-msvc"
      echo "  x86_64-apple-darwin"
      echo "  aarch64-apple-darwin"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

VERSION="$(awk -F '"' '/^version *=/{print $2; exit}' Cargo.toml)"
HOST_TRIPLE="$(rustc -vV | awk '/^host:/{print $2}')"
EFFECTIVE_TARGET="${TARGET:-$HOST_TRIPLE}"

mkdir -p "$OUT_DIR"

build_and_package() {
  local crate_name="$1"
  local bin_stem="$2"
  local bin_dir=""

  if [[ -n "$TARGET" ]]; then
    echo "==> Building ${crate_name} v${VERSION} for target ${TARGET}"
    cargo build --release -p "$crate_name" --target "$TARGET"
    bin_dir="target/${TARGET}/release"
  else
    echo "==> Building ${crate_name} v${VERSION} for host (${HOST_TRIPLE})"
    cargo build --release -p "$crate_name"
    bin_dir="target/release"
  fi

  local bin_name="$bin_stem"
  if [[ "$EFFECTIVE_TARGET" == *"windows"* ]]; then
    bin_name="${bin_stem}.exe"
  fi

  local bin_path="${bin_dir}/${bin_name}"
  if [[ ! -f "$bin_path" ]]; then
    echo "error: expected binary not found at ${bin_path}" >&2
    exit 1
  fi

  local archive_base="${bin_stem}-v${VERSION}-${EFFECTIVE_TARGET}"
  local archive_path=""
  if [[ "$EFFECTIVE_TARGET" == *"windows"* ]]; then
    archive_path="${OUT_DIR}/${archive_base}.zip"
    (cd "$bin_dir" && zip -q -j "${ROOT_DIR}/${archive_path}" "$bin_name")
  else
    archive_path="${OUT_DIR}/${archive_base}.tar.gz"
    tar -czf "$archive_path" -C "$bin_dir" "$bin_name"
  fi

  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$OUT_DIR" && sha256sum "$(basename "$archive_path")" > "$(basename "$archive_path").sha256")
  else
    (cd "$OUT_DIR" && shasum -a 256 "$(basename "$archive_path")" > "$(basename "$archive_path").sha256")
  fi

  echo "==> Packaged: ${archive_path}"
  echo "==> Checksum: ${archive_path}.sha256"
}

case "$PACKAGE" in
  fsm-cli)
    build_and_package "fsm-cli" "fsm-cli"
    ;;
  codemode-cli)
    build_and_package "codemode-cli" "codemode"
    ;;
  hashline-cli)
    build_and_package "hashline-cli" "hashline"
    ;;
  all)
    build_and_package "fsm-cli" "fsm-cli"
    build_and_package "codemode-cli" "codemode"
    build_and_package "hashline-cli" "hashline"
    ;;
  *)
    echo "Unknown package: ${PACKAGE} (expected fsm-cli, codemode-cli, hashline-cli, or all)" >&2
    exit 1
    ;;
esac
