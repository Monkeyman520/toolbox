#!/usr/bin/env bash
set -euo pipefail

# Build and package release toolbox binaries + SHA-256 checksums into dist/.
# Usage:
#   ./scripts/build.sh                                                      # build fsm-cli for host target (default)
#   ./scripts/build.sh --package codemode-cli,hashline-cli                  # build subset in a single cargo build
#   ./scripts/build.sh --package codemode-cli --package hashline-cli        # repeatable --package flag
#   ./scripts/build.sh --package all --bundle                               # build all individual archives + toolbox bundle
#   ./scripts/build.sh --package all --bundle-only --target x86_64-unknown-linux-musl

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

TARGET=""
OUT_DIR="dist"
RAW_PACKAGES=()
BUNDLE=0
BUNDLE_ONLY=0

usage() {
  cat <<'EOF'
Usage: build.sh [OPTIONS]

Options:
  --package <pkg[,pkg...]>  Package(s) to build: fsm-cli, codemode-cli, hashline-cli, or all.
                            Repeatable and supports comma-separated values (default: fsm-cli).
  --bundle                  Also package flat toolbox-v<suite>-<target> bundle (requires all 3 packages).
  --bundle-only             Package only the flat toolbox-v<suite>-<target> bundle (implies --bundle).
  --target <target-triple>  Rust target triple (default: host target).
  --out-dir <dir>           Output directory for archives and checksums (default: dist).
  -h, --help                Show this help message.

Supported release matrix:
  x86_64-unknown-linux-musl
  aarch64-unknown-linux-musl
  x86_64-pc-windows-msvc
  aarch64-pc-windows-msvc
  x86_64-apple-darwin
  aarch64-apple-darwin
EOF
}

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
      RAW_PACKAGES+=("$2")
      shift 2
      ;;
    --bundle)
      BUNDLE=1
      shift
      ;;
    --bundle-only)
      BUNDLE=1
      BUNDLE_ONLY=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

if [[ ${#RAW_PACKAGES[@]} -eq 0 ]]; then
  RAW_PACKAGES=("fsm-cli")
fi

SEL_FSM=0
SEL_CODEMODE=0
SEL_HASHLINE=0

for raw in "${RAW_PACKAGES[@]}"; do
  IFS=',' read -r -a parts <<< "$raw"
  for part in "${parts[@]}"; do
    token="$(printf '%s' "$part" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    [[ -z "$token" ]] && continue
    case "$token" in
      fsm-cli)      SEL_FSM=1 ;;
      codemode-cli) SEL_CODEMODE=1 ;;
      hashline-cli) SEL_HASHLINE=1 ;;
      all)
        SEL_FSM=1
        SEL_CODEMODE=1
        SEL_HASHLINE=1
        ;;
      *)
        echo "error: unknown package '${token}' (expected fsm-cli, codemode-cli, hashline-cli, or all)" >&2
        exit 1
        ;;
    esac
  done
done

SELECTED_CRATES=()
SELECTED_BINS=()
SELECTED_MANIFESTS=()

if [[ "$SEL_FSM" -eq 1 ]]; then
  SELECTED_CRATES+=("fsm-cli")
  SELECTED_BINS+=("fsm-cli")
  SELECTED_MANIFESTS+=("crates/fsm-cli/Cargo.toml")
fi
if [[ "$SEL_CODEMODE" -eq 1 ]]; then
  SELECTED_CRATES+=("codemode-cli")
  SELECTED_BINS+=("codemode")
  SELECTED_MANIFESTS+=("crates/codemode-cli/Cargo.toml")
fi
if [[ "$SEL_HASHLINE" -eq 1 ]]; then
  SELECTED_CRATES+=("hashline-cli")
  SELECTED_BINS+=("hashline")
  SELECTED_MANIFESTS+=("crates/hashline-cli/Cargo.toml")
fi

if [[ ${#SELECTED_CRATES[@]} -eq 0 ]]; then
  echo "error: no packages selected" >&2
  exit 1
fi

if [[ "$BUNDLE" -eq 1 && ${#SELECTED_CRATES[@]} -ne 3 ]]; then
  echo "error: --bundle / --bundle-only requires all 3 packages (fsm-cli, codemode-cli, hashline-cli); got: ${SELECTED_CRATES[*]}" >&2
  exit 1
fi

read_cargo_section_version() {
  local manifest="$1"
  local section="$2"
  local ver
  ver="$(awk -v sec="[$section]" '
    /^[[:space:]]*\[.*\][[:space:]]*$/ {
      line = $0
      gsub(/^[[:space:]]+|[[:space:]]+$/, "", line)
      in_sec = (line == sec)
      next
    }
    in_sec && /^[[:space:]]*version[[:space:]]*=/ {
      split($0, a, "\"")
      print a[2]
      exit
    }
  ' "$manifest")"
  if [[ -z "$ver" ]]; then
    echo "error: could not determine version in [${section}] of ${manifest}" >&2
    exit 1
  fi
  printf '%s' "$ver"
}

SUITE_VERSION="$(read_cargo_section_version "Cargo.toml" "workspace.package")"
HOST_TRIPLE="$(rustc -vV | awk '/^host:/{print $2}')"
EFFECTIVE_TARGET="${TARGET:-$HOST_TRIPLE}"

mkdir -p "$OUT_DIR"
OUT_DIR_FULL="$(cd "$OUT_DIR" && pwd)"

CARGO_ARGS=(build --release)
for crate in "${SELECTED_CRATES[@]}"; do
  CARGO_ARGS+=(-p "$crate")
done

TARGET_ROOT="${CARGO_TARGET_DIR:-target}"
if [[ -n "$TARGET" ]]; then
  CARGO_ARGS+=(--target "$TARGET")
  BIN_DIR="${TARGET_ROOT}/${TARGET}/release"
else
  BIN_DIR="${TARGET_ROOT}/release"
fi

echo "==> Building [${SELECTED_CRATES[*]}] for target ${EFFECTIVE_TARGET}"
cargo "${CARGO_ARGS[@]}"

package_archive() {
  local archive_base="$1"
  shift
  local bin_names=("$@")
  local archive_path=""

  if [[ "$EFFECTIVE_TARGET" == *"windows"* ]]; then
    archive_path="${OUT_DIR_FULL}/${archive_base}.zip"
    rm -f "$archive_path"
    (cd "$BIN_DIR" && zip -q -j "$archive_path" "${bin_names[@]}")
  else
    archive_path="${OUT_DIR_FULL}/${archive_base}.tar.gz"
    rm -f "$archive_path"
    tar -czf "$archive_path" -C "$BIN_DIR" "${bin_names[@]}"
  fi

  local leaf
  leaf="$(basename "$archive_path")"
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "$OUT_DIR_FULL" && sha256sum "$leaf" > "${leaf}.sha256")
  else
    (cd "$OUT_DIR_FULL" && shasum -a 256 "$leaf" > "${leaf}.sha256")
  fi

  echo "==> Packaged: ${archive_path}"
  echo "==> Checksum: ${archive_path}.sha256"
}

BUILT_BINS=()
for i in "${!SELECTED_CRATES[@]}"; do
  bin_stem="${SELECTED_BINS[$i]}"
  manifest="${SELECTED_MANIFESTS[$i]}"

  bin_name="$bin_stem"
  if [[ "$EFFECTIVE_TARGET" == *"windows"* ]]; then
    bin_name="${bin_stem}.exe"
  fi

  bin_path="${BIN_DIR}/${bin_name}"
  if [[ ! -f "$bin_path" ]]; then
    echo "error: expected binary not found at ${bin_path}" >&2
    exit 1
  fi
  BUILT_BINS+=("$bin_name")

  if [[ "$BUNDLE_ONLY" -eq 0 ]]; then
    crate_ver="$(read_cargo_section_version "$manifest" "package")"
    package_archive "${bin_stem}-v${crate_ver}-${EFFECTIVE_TARGET}" "$bin_name"
  fi
done

if [[ "$BUNDLE" -eq 1 ]]; then
  package_archive "toolbox-v${SUITE_VERSION}-${EFFECTIVE_TARGET}" "${BUILT_BINS[@]}"
fi

SUMS_PATH="${OUT_DIR_FULL}/SHA256SUMS.txt"
tmp_sums="${SUMS_PATH}.tmp"
: > "$tmp_sums"
shopt -s nullglob
for sha_file in "${OUT_DIR_FULL}"/*.sha256; do
  archive_leaf="$(basename "$sha_file" .sha256)"
  if [[ -f "${OUT_DIR_FULL}/${archive_leaf}" ]]; then
    cat "$sha_file" >> "$tmp_sums"
  fi
done
shopt -u nullglob
LC_ALL=C sort -k2 "$tmp_sums" > "$SUMS_PATH"
rm -f "$tmp_sums"
echo "==> Checksums summary: ${SUMS_PATH}"
