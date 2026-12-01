#!/usr/bin/env bash
set -euo pipefail

# End-to-end CLI smoke test for fsm-cli covering raw, embedded, rename resilience,
# hard size cap, tamper -> sparse merge -> --chunks -> --patch, --resume, and --verify-output.

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

BIN="${1:-}"
if [[ -z "$BIN" ]]; then
  cargo build -p fsm-cli
  BIN="${ROOT_DIR}/target/debug/fsm-cli"
fi

if [[ ! -x "$BIN" ]]; then
  echo "error: fsm-cli binary not executable: ${BIN}" >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

SRC="${TMP_DIR}/sample.bin"
dd if=/dev/urandom of="$SRC" bs=1024 count=5632 status=none # 5.5 MiB

echo "==> [1/6] Raw split, verify, and strict verified merge"
mkdir -p "${TMP_DIR}/raw"
"$BIN" split "$SRC" -o "${TMP_DIR}/raw" -s 512K --format raw -w 2
"$BIN" verify "${TMP_DIR}/raw/sample.bin.meta.json" -w 2
"$BIN" merge "${TMP_DIR}/raw/sample.bin.meta.json" -o "${TMP_DIR}/raw_out.bin" --strict --verify-output
cmp -s "$SRC" "${TMP_DIR}/raw_out.bin"

echo "==> [2/6] Embedded split (-s 1M hard cap + --with-file-hash)"
mkdir -p "${TMP_DIR}/emb"
"$BIN" split "$SRC" -o "${TMP_DIR}/emb" -s 1M --format embedded --with-file-hash -w 2
for f in "${TMP_DIR}/emb"/*.fsm; do
  sz="$(wc -c < "$f")"
  if [[ "$sz" -gt 1048576 ]]; then
    echo "error: ${f} exceeded 1 MiB cap (${sz} bytes)" >&2
    exit 1
  fi
done

echo "==> [3/6] Rename-resilient embedded verify & merge"
mkdir -p "${TMP_DIR}/renamed"
cp "${TMP_DIR}/emb"/*.fsm "${TMP_DIR}/renamed/"
i=0
for f in "${TMP_DIR}/renamed"/*.fsm; do
  mv "$f" "${TMP_DIR}/renamed/mystery_${i}.blob"
  i=$((i + 1))
done
"$BIN" verify "${TMP_DIR}/renamed" -w 2
"$BIN" merge "${TMP_DIR}/renamed" -o "${TMP_DIR}/emb_out.bin" --strict --verify-output
cmp -s "$SRC" "${TMP_DIR}/emb_out.bin"

echo "==> [4/6] Tamper chunk -> verify fail -> sparse merge -> --chunks -> --patch"
printf 'corrupt' > "${TMP_DIR}/raw/sample.bin.part0010"
if "$BIN" verify "${TMP_DIR}/raw/sample.bin.meta.json" >/dev/null 2>&1; then
  echo "error: expected verify to fail on tampered chunk 10" >&2
  exit 1
fi
"$BIN" merge "${TMP_DIR}/raw/sample.bin.meta.json" -o "${TMP_DIR}/sparse_out.bin" --sparse
"$BIN" split "$SRC" -o "${TMP_DIR}/raw" --chunks 10
"$BIN" merge "${TMP_DIR}/raw/sample.bin.meta.json" -o "${TMP_DIR}/sparse_out.bin" --patch 10 --strict --verify-output
cmp -s "$SRC" "${TMP_DIR}/sparse_out.bin"

echo "==> [5/6] Resumable merge (--resume --strict) pause and recovery"
printf 'corrupt' > "${TMP_DIR}/raw/sample.bin.part0005"
if "$BIN" merge "${TMP_DIR}/raw/sample.bin.meta.json" -o "${TMP_DIR}/resumed.bin" --resume --strict >/dev/null 2>&1; then
  echo "error: expected --resume --strict to pause on bad chunk 5" >&2
  exit 1
fi
test -f "${TMP_DIR}/resumed.bin.merging.tmp"
test -f "${TMP_DIR}/resumed.bin.merging.state.json"
"$BIN" split "$SRC" -o "${TMP_DIR}/raw" --chunks 5
"$BIN" merge "${TMP_DIR}/raw/sample.bin.meta.json" -o "${TMP_DIR}/resumed.bin" --resume --strict --verify-output
cmp -s "$SRC" "${TMP_DIR}/resumed.bin"
test ! -f "${TMP_DIR}/resumed.bin.merging.state.json"

echo "==> [6/6] Embedded --verify-output without --with-file-hash must fail"
mkdir -p "${TMP_DIR}/nohash"
"$BIN" split "$SRC" -o "${TMP_DIR}/nohash" -s 2M --format embedded
if "$BIN" merge "${TMP_DIR}/nohash" -o "${TMP_DIR}/nohash_out.bin" --verify-output >/dev/null 2>&1; then
  echo "error: expected --verify-output without original_sha256 to fail" >&2
  exit 1
fi

echo "==> All fsm-cli smoke tests PASSED!"
