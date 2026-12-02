# fsm-cli

**File Split & Merge CLI** (`fsm-cli`) is a cross-platform, single-binary Rust utility for splitting, verifying, and fault-tolerantly merging large files (tens to hundreds of gigabytes) with bounded memory (`8 MiB` fixed streaming buffers) and hardware-accelerated SHA-256 / CRC32 checks.

## Installation

### Via `mise`

```bash
# Suite bundle (installs fsm-cli, codemode, and hashline)
mise use -g github:Monkeyman520/toolbox@latest
```

Or pin `fsm-cli` independently in `mise.toml`:

```toml
[tool_alias]
fsm-cli = "github:Monkeyman520/toolbox"

[tools]
fsm-cli = { version = "0.1.0", version_prefix = "fsm-v" }
```

### Local Source Install (`cargo install --path`)

```bash
# Linux / macOS
./scripts/install.sh --package fsm-cli --install-dir "$HOME/.local"

# Windows PowerShell
./scripts/install.ps1 -Package fsm-cli -InstallDir D:\tools\toolbox
```

## Features

- **Dual chunk formats:**
  - `raw` (default): bare payload chunks (`.part0001`) driven by an atomically written `<filename>.meta.json`.
  - `embedded`: self-describing `FSM1` framed chunks (`.part0001.fsm`) with CRC32-protected Protobuf headers — verifiable and mergeable even without `meta.json` or after arbitrary chunk renaming.
- **Hard physical size cap (`embedded`):** `-s/--chunk-size` automatically subtracts worst-case frame header overhead so every `.fsm` file is strictly `<=` the requested limit.
- **Parallel & idempotent:** multi-threaded `-w/--workers` splitting and verification, skipping already-valid chunks unless `--force` is passed.
- **Fault-tolerant recovery:** zero-byte or cross-platform `--sparse` placeholders (including Windows NTFS `FSCTL_SET_SPARSE`), resumable merges (`--resume`), selective re-splitting (`--chunks`), and in-place partial patching (`--patch`).
- **End-to-end integrity:** per-chunk header CRC32, per-chunk SHA-256, and optional whole-file SHA-256 (`--with-file-hash` + `--verify-output`).

## Quick Examples

### Split

```bash
# Raw mode (default: 500M chunks, output to current directory)
fsm-cli split backup.tar.gz -o ./chunks -s 500M

# Embedded self-describing mode with 100M hard file cap and whole-file SHA-256
fsm-cli split backup.tar.gz -o ./chunks --format embedded -s 100M --with-file-hash

# Re-split only chunks 2, 5, and 10-12 (auto-inherits chunk size & hash settings)
fsm-cli split backup.tar.gz -o ./chunks --chunks 2,5,10-12
```

### Verify

```bash
# Raw mode (pass meta.json)
fsm-cli verify ./chunks/backup.tar.gz.meta.json

# Embedded mode (pass directory; works even if files were renamed)
fsm-cli verify ./chunks

# Disambiguate a directory containing embedded chunks from multiple files
fsm-cli verify ./chunks --filter backup.tar.gz
```

### Merge, Resume, and Patch

```bash
# Strict merge with whole-file SHA-256 verification
fsm-cli merge ./chunks/backup.tar.gz.meta.json -o backup.tar.gz --strict --verify-output

# Fault-tolerant sparse merge (skips missing/corrupt regions as sparse holes)
fsm-cli merge ./chunks -o backup.tar.gz --sparse

# In-place patch after re-splitting chunk 10
fsm-cli merge ./chunks -o backup.tar.gz --patch 10 --strict --verify-output

# Resumable strict merge across interruptions
fsm-cli merge ./chunks/backup.tar.gz.meta.json -o backup.tar.gz --resume --strict --verify-output
```

## Exit Codes

| Code | Meaning |
| --- | --- |
| `0` | Operation succeeded (and verification passed when requested) |
| `1` | Verification failure, strict violation, missing `original_sha256` under `--verify-output`, invalid arguments, or I/O error |

## Further Reading

- [Protocol Specification](../../docs/protocol.md)
- [Operational Usage Guide](../../docs/usage.md)
