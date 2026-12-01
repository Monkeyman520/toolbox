# `fsm-cli` Operational Usage Guide

## 1. Choosing Between `raw` and `embedded`

| Capability | `raw` | `embedded` |
| --- | --- | --- |
| External metadata file | Requires `<filename>.meta.json` | Not required (`FSM1` header per chunk) |
| Survives chunk renaming | No (filenames listed in `meta.json`) | Yes (index & offsets discovered from headers) |
| Hard physical size cap (`-s`) | Exact payload size | Automatically subtracts frame header overhead |
| Whole-file SHA-256 | Always computed and stored in `meta.json` | Optional via `--with-file-hash` |
| Best for | Local staging, scripts expecting raw byte slices | Cloud drives, multi-hop transfers, untrusted storage |

## 2. Splitting Under Hard Upload Limits

When transferring through storage with a strict per-file limit (e.g., `100M`, `1G`, `4G`), use `--format embedded` so headers never push a chunk over the cap:

```bash
fsm-cli split database.dump -o ./out --format embedded -s 100M --with-file-hash -w 4
```

- Supported size units: `B`, `K`, `M`, `G`, `T` (binary powers of `1024`, case-insensitive, decimals such as `1.5G` supported).
- Re-running the same `split` command skips already-valid chunks (idempotent). Pass `--force` to rewrite all chunks unconditionally.

## 3. Verifying & Repairing Corrupt or Missing Chunks

```bash
# Auto-detects raw (.json) or embedded (directory)
fsm-cli verify ./out
```

When verification detects missing, truncated, header-corrupt, or hash-mismatched chunks, `fsm-cli verify` prints each failing chunk in ascending index order, emits a runnable repair command, and exits with code `1`:

```bash
# Re-split only the reported chunks (auto-inherits chunk size & hash settings)
fsm-cli split database.dump -o ./out --chunks 3,10-12
```

If an `embedded` directory contains chunks from multiple source files, pass `--filter <original_filename>` to `verify` and `merge`.

## 4. Fault-Tolerant Sparse Merge + In-Place Patching

If one or more chunks are currently unavailable or corrupt, you can still materialize the output file without waiting for re-transmission, then patch only the repaired chunks in place later:

```bash
# 1. Materialize file with sparse holes for missing/corrupt chunks
fsm-cli merge ./out -o database.dump --sparse

# 2. Re-fetch or re-split the bad chunk (e.g., chunk 10)
fsm-cli split /source/database.dump -o ./out --chunks 10

# 3. Patch only chunk 10 in place and verify whole-file SHA-256
fsm-cli merge ./out -o database.dump --patch 10 --strict --verify-output
```

Notes on `--sparse` and `--patch`:
- On Windows NTFS, `--sparse` invokes `FSCTL_SET_SPARSE` on the temporary file so skipped ranges occupy zero disk blocks while reading back as `0x00`.
- `--patch --strict` pre-validates every requested chunk **before** opening the target file for writing, preventing partial corruption on failure.
- Non-strict `--patch` overwrites invalid chunks with physical `0x00` bytes (never sparse-skipping over pre-existing bytes).
- `--patch` and `--resume` are mutually exclusive.

## 5. Resuming Interrupted Merges

For very large merges where I/O or chunk transfers may fail mid-stream:

```bash
# First run stops on a bad chunk, preserving .merging.tmp and .merging.state.json
fsm-cli merge ./out/database.dump.meta.json -o database.dump --resume --strict

# After fixing the bad chunk, re-run the exact same command:
fsm-cli merge ./out/database.dump.meta.json -o database.dump --resume --strict --verify-output
```

Already-completed `OK` chunks are skipped, any previously recorded `PLACEHOLDER` chunks are re-checked and filled if repaired, and `.merging.state.json` is deleted automatically once the final file is atomically persisted.

## 6. Whole-File Verification (`--verify-output`)

`--verify-output` streams the final merged or patched file with an `8 MiB` buffer and checks its SHA-256 against `original_sha256`.

- In `raw` mode, `original_sha256` is always stored in `meta.json`.
- In `embedded` mode, `original_sha256` is only present when split with `--with-file-hash`. Running `--verify-output` when `original_sha256` is absent fails immediately with exit code `1` rather than silently skipping verification.
