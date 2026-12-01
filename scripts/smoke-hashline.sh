#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

BIN="${1:-}"
if [[ -z "$BIN" ]]; then
  cargo build -p hashline-cli
  BIN="${ROOT_DIR}/target/debug/hashline"
fi

if [[ ! -x "$BIN" ]]; then
  echo "error: hashline binary not executable: ${BIN}" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

STATE_DIR="${TMP_DIR}/state"
WORK_DIR="${TMP_DIR}/ws"
mkdir -p "$STATE_DIR" "$WORK_DIR"

cat > "${WORK_DIR}/demo.rs" <<'EOF'
pub fn hello() {
    println!("old");
}
EOF

echo "==> [1/4] Read -> Replace -> Undo CLI smoke"
READ_OUT="$("$BIN" --cwd "$WORK_DIR" --state-dir "$STATE_DIR" --session smoke read demo.rs)"
A1="$(printf '%s\n' "$READ_OUT" | sed -n '2p' | cut -d '│' -f1)"
"$BIN" --cwd "$WORK_DIR" --state-dir "$STATE_DIR" --session smoke replace --remove-from "$A1" --remove-to "$A1" --text '    println!("new");' >/dev/null
grep -q 'println!("new")' "${WORK_DIR}/demo.rs"
"$BIN" --cwd "$WORK_DIR" --state-dir "$STATE_DIR" --session smoke undo demo.rs >/dev/null
grep -q 'println!("old")' "${WORK_DIR}/demo.rs"

echo "==> [2/4] Grep & Outline CLI smoke"
"$BIN" --cwd "$WORK_DIR" --state-dir "$STATE_DIR" --session smoke grep hello | grep -q 'pub fn hello'
"$BIN" --cwd "$WORK_DIR" --state-dir "$STATE_DIR" --session smoke outline demo.rs | grep -q 'pub fn hello'

echo "==> [3/4] MCP stdio initialize handshake"
INIT_RESP="$(printf '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}\n' | "$BIN" --cwd "$WORK_DIR" --state-dir "$STATE_DIR" mcp)"
printf '%s\n' "$INIT_RESP" | grep -q '"name":"hashline"'

echo "==> [4/4] print-config generic snippet"
"$BIN" print-config --host generic | grep -q '"mcpServers"'

echo "==> All hashline smoke tests PASSED!"
