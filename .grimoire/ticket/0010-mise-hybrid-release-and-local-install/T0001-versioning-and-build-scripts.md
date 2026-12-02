# Decoupled Crate Versioning & Multi-Package/Bundle Build Scripts

**Ticket ID:** T0001
**Source:** [0010-mise-hybrid-release-and-local-install.md](../../spec/0010-mise-hybrid-release-and-local-install.md) (REQ-V01, REQ-B01, REQ-B02, REQ-B03)
**Status:** Done

## Goal

Decouple sub-crate versions from the suite version in `Cargo.toml` manifests (all starting at `0.1.0`) and upgrade `scripts/build.ps1` and `scripts/build.sh` so both local builds and CI support single/subset/all package selection in one `cargo build` invocation, flat `toolbox` suite bundling, per-crate versioned archives, `.sha256` files, and deterministic `SHA256SUMS.txt`.

## Affected Surfaces

- `Cargo.toml` (`[workspace.package].version = "0.1.0"` as suite version)
- `crates/fsm-cli/Cargo.toml` (`version = "0.1.0"`, replacing `version.workspace = true`)
- `crates/codemode-cli/Cargo.toml` (`version = "0.1.0"`, replacing `version.workspace = true`)
- `crates/hashline-cli/Cargo.toml` (`version = "0.1.0"`, replacing `version.workspace = true`)
- `scripts/build.ps1`
- `scripts/build.sh`

## Approach

- Replace `version.workspace = true` in the 3 member crate manifests with explicit `version = "0.1.0"` while keeping `[workspace.package].version = "0.1.0"` in root `Cargo.toml`.
- Update `scripts/build.ps1` (`-Package` accepting string array / comma-separated values / `all`, plus `-Bundle` and `-BundleOnly`) and `scripts/build.sh` (`--package` repeatable or comma-separated / `all`, plus `--bundle` and `--bundle-only`).
- Deduplicate and validate selected packages; keep default package as `fsm-cli` when omitted; fail fast if `-Bundle`/`--bundle` or `-BundleOnly`/`--bundle-only` is requested without all 3 crates selected.
- Execute a **single** `cargo build --release -p ... [--target <triple>]` invocation across all selected crates.
- Read each crate's `[package].version` for individual archives (`<bin>-v<crate-version>-<target>.(zip|tar.gz)`) and root `[workspace.package].version` for the flat suite bundle (`toolbox-v<suite-version>-<target>.(zip|tar.gz)` containing `fsm-cli(.exe)`, `codemode(.exe)`, `hashline(.exe)` directly at archive root).
- Generate `<archive>.sha256` for each archive created and write/update sorted `SHA256SUMS.txt` in `OutDir` covering the generated archives.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** T0003 (`release.yml` invokes updated `build.{ps1,sh}` flags and validates decoupled `Cargo.toml` versions), T0005 (docs reference final build script flags).
- **Coordination risks:** Package selector tokens (`fsm-cli`, `codemode-cli`, `hashline-cli`, `all`) should stay aligned with T0002 (`scripts/install.{ps1,sh}`).

## Acceptance

- [ ] Root `Cargo.toml` keeps `[workspace.package].version = "0.1.0"` and all 3 sub-crates declare explicit `version = "0.1.0"`; `cargo test --workspace` passes.
- [ ] `scripts/build.ps1` and `scripts/build.sh` accept single, comma-separated / array / repeatable subset, and `all` selections and run a single merged `cargo build --release -p ...` call.
- [ ] `-Bundle`/`--bundle` produces `toolbox-v<suite-version>-<target>.(zip|tar.gz)` with all 3 binaries directly at archive root (no extra top-level folder), and `-BundleOnly`/`--bundle-only` emits only the bundle (+ `.sha256` + `SHA256SUMS.txt`) without individual archives.
- [ ] Passing `-Bundle`/`--bundle` with a partial subset (e.g., `codemode-cli,hashline-cli`) exits non-zero with a clear error message.
- [ ] Individual archives use each crate's own version from `crates/<crate>/Cargo.toml`, and every archive has a verified `<archive>.sha256` entry reflected in `SHA256SUMS.txt`.

## Out of Scope

- Changing `.github/workflows/release.yml` (covered by T0003).
- Adding local `cargo install --path` scripts (covered by T0002).
