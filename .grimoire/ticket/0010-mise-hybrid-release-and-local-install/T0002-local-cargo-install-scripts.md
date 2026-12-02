# Local `cargo install --path` Cross-Platform Install Scripts

**Ticket ID:** T0002
**Source:** [0010-mise-hybrid-release-and-local-install.md](../../spec/0010-mise-hybrid-release-and-local-install.md) (REQ-L01)
**Status:** Done

## Goal

Provide dedicated cross-platform `scripts/install.ps1` and `scripts/install.sh` scripts so developers can locally build and install any single tool, subset, or all workspace tools using `cargo install --path crates/<pkg> --force`, optionally targeting a custom install root via `--root <dir>` and optionally invoking plugin installation for `codemode` / `hashline`.

## Affected Surfaces

- `scripts/install.ps1` (new)
- `scripts/install.sh` (new)

## Approach

- Mirror the package selection UX of `scripts/build.{ps1,sh}` (`fsm-cli`, `codemode-cli`, `hashline-cli`, `all`; default `all` or explicit help text — document clearly in `--help`).
- Support `-InstallDir <dir>` (PowerShell) / `--install-dir <dir>` (Bash):
  - When provided, resolve/create directory as needed and invoke `cargo install --path crates/<crate> --root <dir> --force` (binaries placed in `<dir>/bin/<bin>(.exe)`).
  - When omitted, invoke `cargo install --path crates/<crate> --force` (defaulting to `$CARGO_HOME/bin`, i.e., `~/.cargo/bin`).
- Support `-SetupPlugin` (PowerShell) / `--setup-plugin` (Bash): after installing binaries, invoke the newly installed `<bin_dir>/codemode(.exe) install` and/or `<bin_dir>/hashline(.exe) install` for whichever plugin-capable tools were selected (never modifying `~/.gemini/config/config.json`, per [ADR-0002](../../adr/0002-antigravity-plugin-coexistence-and-host-boundaries.md)).
- Print a concise summary listing the resolved `bin` directory, installed binary paths, and a `PATH` reminder whenever a custom `--install-dir` bin directory is not currently on `PATH`.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** T0005 (documentation covers final `scripts/install.{ps1,sh}` CLI flags).
- **Coordination risks:** Keep package token naming aligned with T0001 (`scripts/build.{ps1,sh}`); invoke default `<tool> install` for `-SetupPlugin`/`--setup-plugin` so it works seamlessly with T0004's `--binary-mode auto`.

## Acceptance

- [ ] `scripts/install.ps1` and `scripts/install.sh` support single, subset multi-select, and `all` package installation via `cargo install --path crates/<crate> --force`.
- [ ] Passing `-InstallDir <temp_root>` / `--install-dir <temp_root>` invokes `cargo install --path ... --root <temp_root> --force` and produces working executables under `<temp_root>/bin/` whose `--version` succeeds.
- [ ] Omitting `-InstallDir` / `--install-dir` targets default Cargo bin (`$CARGO_HOME/bin`).
- [ ] Passing `-SetupPlugin` / `--setup-plugin` invokes plugin installation for selected `codemode-cli` / `hashline-cli` binaries and prints clear installed paths; selecting only `fsm-cli` with `-SetupPlugin` handles the no-op cleanly without error.
- [ ] Output prints installed binary paths and alerts the user if a custom `<dir>/bin` is missing from `PATH`.

## Out of Scope

- Flat-copy installation bypassing Cargo's `<root>/bin/` layout.
- Packaging `.zip`/`.tar.gz` release archives (covered by T0001).
