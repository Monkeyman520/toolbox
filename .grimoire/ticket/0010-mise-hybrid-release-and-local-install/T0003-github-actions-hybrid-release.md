# GitHub Actions Hybrid Release Pipeline (`v*` & `<tool>-v*`)

**Ticket ID:** T0003
**Source:** [0010-mise-hybrid-release-and-local-install.md](../../spec/0010-mise-hybrid-release-and-local-install.md) (REQ-V02, REQ-V03, REQ-R01, REQ-R02, REQ-R03, REQ-R04)
**Status:** Done

## Goal

Upgrade `.github/workflows/release.yml` to support both suite releases (`v*`) and independent single-tool releases (`fsm-v*`, `codemode-v*`, `hashline-v*`) with fail-fast tag-vs-`Cargo.toml` version validation, strict `make_latest` and single-asset-per-platform isolation for `mise`, `workflow_dispatch` dry-runs, unified `SHA256SUMS.txt`, and tailored `mise` release notes.

## Affected Surfaces

- `.github/workflows/release.yml`

## Approach

- Trigger on `push.tags`: `v*`, `fsm-v*`, `codemode-v*`, `hashline-v*`, plus `workflow_dispatch` with optional inputs (`packages`, `bundle`).
- Add a pre-matrix `prepare` job (`ubuntu-latest`) that:
  - Parses `github.ref_name` (or `workflow_dispatch` inputs) and computes outputs: `mode` (`suite` | `single` | `dispatch`), `packages`, `bundle`, `bundle_only`, `prerelease`, `make_latest`, `release_version`, `tool_prefix`.
  - For tag triggers, validates `v<VER>` against root `Cargo.toml` `[workspace.package].version` and `<tool>-v<VER>` against the matching `crates/<crate>/Cargo.toml` `[package].version`; fails fast on any mismatch or unrecognized tag format before launching the 6-platform matrix.
  - Sets `make_latest: true` ONLY for stable `v*` tags (`prerelease == false`); forces `make_latest: false` for all `<tool>-v*` tags and all prerelease tags (version containing `-`).
- Update the 6-platform `build` job (`needs: prepare`) to invoke `scripts/build.sh` / `scripts/build.ps1` with the routed `packages` and `--bundle --bundle-only` (in `suite` mode) or single crate (in `single` mode), preserving the existing 6 targets (`x86_64`/`aarch64` × `linux-musl`/`windows-msvc`/`apple-darwin`).
- Update `publish` job (`needs: [prepare, build]`, running only on `refs/tags/*`, skipped on `workflow_dispatch`):
  - Downloads all platform artifacts, merges per-platform `.sha256` entries into one sorted unified `SHA256SUMS.txt` (discarding/overwriting per-platform partial `SHA256SUMS.txt`), and attaches all archives + `.sha256` + unified `SHA256SUMS.txt`.
  - Uses `softprops/action-gh-release@v2` with `prerelease`, `make_latest`, `generate_release_notes: true`, and generated `body` containing copyable `mise` install/upgrade snippets for `Monkeyman520/toolbox` matching `suite` vs `single` mode.

## Dependencies and Coordination

- **Blocked by:** T0001 (requires decoupled crate versions in `Cargo.toml` and multi-package / `--bundle-only` support in `scripts/build.{ps1,sh}`).
- **Blocks:** T0005 (Release SOP documents final tag patterns and workflow inputs).
- **Coordination risks:** Ensure `publish` merges per-platform checksums cleanly so `SHA256SUMS.txt` lists all 6 target archives without duplicates or overwrites.

## Acceptance

- [ ] `.github/workflows/release.yml` listens to `v*`, `fsm-v*`, `codemode-v*`, `hashline-v*` and supports `workflow_dispatch` inputs (`packages`, `bundle`) without publishing a GitHub Release on manual dispatch.
- [ ] `prepare` tag-parsing & version-check logic is verified against `v0.1.0` (suite, `make_latest=true`, `bundle_only=true`), `v0.2.0-rc.1` (suite, `prerelease=true`, `make_latest=false`), `fsm-v0.1.0` / `codemode-v0.1.0` / `hashline-v0.1.0-beta.1` (single, `make_latest=false`), and mismatched tag versions (exits non-zero).
- [ ] `suite` mode builds all 3 tools and uploads strictly the 6 `toolbox-v<suite>-<target>` bundles (+ `.sha256` + unified `SHA256SUMS.txt`), ensuring 1 archive per platform for zero-config `mise`.
- [ ] `single` mode compiles and uploads only the targeted tool's 6 archives (+ `.sha256` + unified `SHA256SUMS.txt`).
- [ ] Release notes include accurate `mise` install/upgrade snippets targeting `github:Monkeyman520/toolbox`.

## Out of Scope

- Publishing to crates.io, Homebrew, Scoop, or `mise-registry`.
- Modifying CI test/lint workflow `.github/workflows/ci.yml`.
