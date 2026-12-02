#!/usr/bin/env bash
set -euo pipefail

# Install one or more toolbox CLIs locally from source via `cargo install --path`.
# Usage:
#   ./scripts/install.sh                                                    # install all tools to $CARGO_HOME/bin
#   ./scripts/install.sh --package codemode-cli,hashline-cli                # install subset to $CARGO_HOME/bin
#   ./scripts/install.sh --package all --install-dir /opt/toolbox           # install into /opt/toolbox/bin
#   ./scripts/install.sh --package all --install-dir ~/.local --setup-plugin

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

RAW_PACKAGES=()
INSTALL_DIR=""
SETUP_PLUGIN=0

usage() {
  cat <<'EOF'
Usage: install.sh [OPTIONS]

Install one or more toolbox CLIs locally from source via `cargo install --path`.

Options:
  --package <pkg[,pkg...]>  Package(s) to install: fsm-cli, codemode-cli, hashline-cli, or all (default: all).
                            Repeatable and supports comma-separated values.
  --install-dir <dir>       Optional Cargo install root passed to `cargo install --root <dir>`.
                            Binaries are installed into <dir>/bin (default: ${CARGO_HOME:-$HOME/.cargo}/bin).
  --setup-plugin            After installing binaries, invoke `codemode install` and/or `hashline install`
                            for selected plugin-capable tools (never modifies ~/.gemini/config/config.json).
  -h, --help                Show this help message.

Examples:
  ./scripts/install.sh
  ./scripts/install.sh --package codemode-cli,hashline-cli --install-dir "$HOME/.local"
  ./scripts/install.sh --package all --install-dir "$HOME/.local" --setup-plugin
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --package)
      RAW_PACKAGES+=("$2")
      shift 2
      ;;
    --install-dir)
      INSTALL_DIR="$2"
      shift 2
      ;;
    --setup-plugin)
      SETUP_PLUGIN=1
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
  RAW_PACKAGES=("all")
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
SELECTED_PATHS=()
SELECTED_PLUGINS=()

if [[ "$SEL_FSM" -eq 1 ]]; then
  SELECTED_CRATES+=("fsm-cli")
  SELECTED_BINS+=("fsm-cli")
  SELECTED_PATHS+=("crates/fsm-cli")
  SELECTED_PLUGINS+=("0")
fi
if [[ "$SEL_CODEMODE" -eq 1 ]]; then
  SELECTED_CRATES+=("codemode-cli")
  SELECTED_BINS+=("codemode")
  SELECTED_PATHS+=("crates/codemode-cli")
  SELECTED_PLUGINS+=("1")
fi
if [[ "$SEL_HASHLINE" -eq 1 ]]; then
  SELECTED_CRATES+=("hashline-cli")
  SELECTED_BINS+=("hashline")
  SELECTED_PATHS+=("crates/hashline-cli")
  SELECTED_PLUGINS+=("1")
fi

if [[ ${#SELECTED_CRATES[@]} -eq 0 ]]; then
  echo "error: no packages selected" >&2
  exit 1
fi

INSTALL_ROOT_FULL=""
if [[ -n "$INSTALL_DIR" ]]; then
  mkdir -p "$INSTALL_DIR"
  INSTALL_ROOT_FULL="$(cd "$INSTALL_DIR" && pwd)"
  BIN_DIR="${INSTALL_ROOT_FULL}/bin"
else
  CARGO_HOME_EFF="${CARGO_HOME:-$HOME/.cargo}"
  BIN_DIR="${CARGO_HOME_EFF}/bin"
fi

EXE_SUFFIX=""
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) EXE_SUFFIX=".exe" ;;
esac

INSTALLED_PATHS=()
for i in "${!SELECTED_CRATES[@]}"; do
  crate="${SELECTED_CRATES[$i]}"
  bin_stem="${SELECTED_BINS[$i]}"
  crate_path="${SELECTED_PATHS[$i]}"

  cargo_args=(install --path "$crate_path" --force)
  if [[ -n "$INSTALL_ROOT_FULL" ]]; then
    cargo_args+=(--root "$INSTALL_ROOT_FULL")
  fi

  echo "==> Installing ${crate} via: cargo ${cargo_args[*]}"
  cargo "${cargo_args[@]}"

  bin_file="${BIN_DIR}/${bin_stem}${EXE_SUFFIX}"
  if [[ ! -f "$bin_file" ]]; then
    echo "error: expected installed binary not found at ${bin_file}" >&2
    exit 1
  fi
  INSTALLED_PATHS+=("$bin_file")
done

if [[ "$SETUP_PLUGIN" -eq 1 ]]; then
  plugin_count=0
  for i in "${!SELECTED_CRATES[@]}"; do
    if [[ "${SELECTED_PLUGINS[$i]}" -eq 1 ]]; then
      plugin_count=$((plugin_count + 1))
      bin_file="${INSTALLED_PATHS[$i]}"
      echo "==> Setting up plugin via: ${bin_file} install"
      "$bin_file" install
    fi
  done
  if [[ "$plugin_count" -eq 0 ]]; then
    echo "==> --setup-plugin specified, but none of the selected packages provide an agent plugin (skipped)."
  fi
fi

echo ""
echo "==> Installation complete"
echo "    Destination bin dir: ${BIN_DIR}"
for i in "${!SELECTED_BINS[@]}"; do
  echo "    - ${SELECTED_BINS[$i]}: ${INSTALLED_PATHS[$i]}"
done

case ":${PATH}:" in
  *":${BIN_DIR}:"*) ;;
  *)
    echo ""
    echo "NOTE: '${BIN_DIR}' is not currently on PATH."
    echo "      Add it to your shell profile or run: export PATH=\"${BIN_DIR}:\$PATH\""
    ;;
esac
