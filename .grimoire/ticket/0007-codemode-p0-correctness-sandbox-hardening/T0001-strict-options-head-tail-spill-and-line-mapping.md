# Strict `// @options:` Validation, Head+Tail Temp Spill & 1:1 Source-Map Line Mapping

**Ticket ID:** T0001
**Source:** [0007-codemode-p0-correctness-sandbox-hardening.md](../../spec/0007-codemode-p0-correctness-sandbox-hardening.md) (`REQ-C05`, `REQ-C06`, `REQ-C12`, `REQ-C13`, `REQ-C14`; amends [0002-antigravity-codemode-plugin.md](../../spec/0002-antigravity-codemode-plugin.md) `REQ-S03`, `REQ-S05`)
**Status:** Done

## Goal

Harden script preprocessing and output-budget truncation in `options.rs` and `transpile.rs` so that:
- `// @options:` pragmas are strictly validated on line 1 only (rejecting misplaced pragmas, unknown keys, non-positive `timeout_ms`, negative `max_output_tokens`, and empty scripts), with line 1 blanked to preserve line numbering;
- Default budgets rise to `10_000` output tokens (`0..=32_000` clamp supporting `max_output_tokens: 0` as a 0-token spill budget) and `256 MiB` QuickJS heap;
- Oversized output uses UTF-8-safe Head + Tail truncation (`…N tokens truncated…`) and spills complete text to an OS temp file (`codemode-output-<id>.txt`) with graceful write-error fallback;
- TypeScript transpilation wraps user scripts in `"use strict"` mode and emits an exact line-mapping artifact so both compile errors and QuickJS runtime stack traces align 1:1 with user input lines.

## Affected Surfaces

- `crates/codemode-cli/src/options.rs` (pragma parsing/validation, blanked-source output, defaults/clamping, Head+Tail truncation + temp-file spill helper)
- `crates/codemode-cli/src/transpile.rs` (`"use strict"` async IIFE wrapping, `oxc_codegen` source-map generation, user line-number remapping helper)
- `crates/codemode-cli/src/sandbox.rs` (minimal call-site compatibility shim only if `options.rs`/`transpile.rs` helper signatures change, keeping workspace compiling green before `T0003`)

## Approach

- In `options.rs`:
  - Update `DEFAULT_MAX_OUTPUT_TOKENS = 10_000`, `DEFAULT_MEMORY_LIMIT_BYTES = 256 * 1024 * 1024`, keep `DEFAULT_MAX_OUTPUT_TOKENS_CEILING = 32_000`, and clamp `max_output_tokens` to `0..=self.max_output_tokens_ceiling`.
  - Parse `// @options:` strictly on line 1 (allowing leading horizontal whitespace on line 1); scan lines `2..` for misplaced `// @options:` pragmas and return a clear `OptionsError` identifying the offending line.
  - Validate the JSON payload strictly: reject non-object JSON, unknown keys (`deny_unknown_fields` or explicit key inspection), non-integer or `<= 0` `timeout_ms`, and non-integer or `< 0` `max_output_tokens`.
  - Blank the parsed line-1 options line (preserving line endings/count) and reject empty scripts (where the remaining source contains only whitespace).
  - Add a Head+Tail truncation + temp-file spill utility (`truncate_and_spill` or `truncate_head_tail`):
    - Character budget = `max_output_tokens.saturating_mul(4)`.
    - When `total_chars <= budget`, return untruncated with no spill file.
    - When `max_output_tokens == 0`, omit all body text, insert `…<N> tokens truncated…`, and spill full output to `std::env::temp_dir().join(format!("codemode-output-{id}.txt"))`.
    - When `max_output_tokens > 0` and exceeded, retain leading ~50% and trailing ~50% on UTF-8 char boundaries separated by `\n…<N> tokens truncated…\n`, spill full output to temp file, and return `SpillOutcome { text, truncated, full_output_path, full_output_error }` (appending `[Full output: <path> (read with offset/limit)]` or a graceful write-error notice).
- In `transpile.rs`:
  - Wrap the preprocessed source in `(async () => {\n"use strict";\n{code}\n})()` (or place `"use strict";` on the wrapper line so wrapper offset stays constant) and generate a source map via `oxc_codegen` (`CodegenOptions { source_map_path: ... }`).
  - Return a `TranspiledScript { code: String, line_map: ... }` (keeping compile diagnostic line numbers 1:1 with original user input) plus a helper `remap_stack_lines(stack: &str) -> String` / `map_generated_line(line: usize, col: usize) -> Option<usize>` that maps QuickJS generated positions back to 1-based user input lines even when `interface`/`type` blocks were erased.

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** `T0003` (consumes strict pragma output, Head+Tail spill helper, `"use strict"` transpilation, and runtime stack line remapper).
- **Coordination risks:** Zero file overlap with `T0002`; can run in parallel with `T0002`. Keep any compatibility update in `sandbox.rs` minimal so `T0003` merges cleanly.

## Acceptance

- [ ] `// @options:` on line 1 (with optional leading spaces) parses valid `timeout_ms` (`>= 1`) and `max_output_tokens` (`>= 0`); line-1 pragma is replaced by a blank line in preprocessed source.
- [ ] `// @options:` appearing on line 2 or later fails pre-compilation with an error mentioning line 1 and the offending line number.
- [ ] Unknown fields (`{"foo": 1}`), non-positive/float `timeout_ms` (`0`, `-5`, `1.5`, `"100"`), negative/float `max_output_tokens` (`-1`, `1.5`), and empty scripts (whitespace-only or pragma-only) all fail pre-compilation with actionable errors.
- [ ] `DEFAULT_MAX_OUTPUT_TOKENS == 10_000`, `DEFAULT_MAX_OUTPUT_TOKENS_CEILING == 32_000`, `DEFAULT_MEMORY_LIMIT_BYTES == 256 * 1024 * 1024`, env overrides still work, and `max_output_tokens: 0` resolves to `0` (not clamped up to `1`).
- [ ] Head+Tail truncation preserves both leading and trailing UTF-8 text (including multi-byte characters) separated by `…<N> tokens truncated…`, writes the complete untruncated output to a readable `codemode-output-<id>.txt` file, and degrades cleanly with `full_output_error` when temp-file creation fails.
- [ ] `max_output_tokens == 0` truncates all text to `…<N> tokens truncated…` and spills full output to disk.
- [ ] Transpiled JS runs in `"use strict"` mode, compile/syntax errors report exact 1:1 user line numbers (with and without line-1 `// @options:`), and the source-map line mapper maps generated lines after erased multi-line TypeScript `interface`/`type` blocks back to exact 1:1 user line numbers.
- [ ] `cargo test -p codemode-cli` and `cargo clippy -p codemode-cli --all-targets` pass with zero warnings.

## Out of Scope

- Unified `ExecutionResult`, sandbox runtime job loop, or `exit()` / `console` / lockdown changes (`T0003`, `T0004`).
- `tools.bash` 1 MiB streaming spill (`T0002`).
