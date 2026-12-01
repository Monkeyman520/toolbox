# Upgrade `fidelity.rs` Diff-Aligned Pairing, Unicode Coverage & Noise Suppression

**Ticket ID:** T0003
**Source:** [0004-hashline-p0-usability-fidelity.md](../../spec/0004-hashline-p0-usability-fidelity.md) (`REQ-P04`–`REQ-P07`, refining [0003-hashline-edit-agent-tool.md](../../spec/0003-hashline-edit-agent-tool.md) `REQ-T03`/`REQ-T05`)
**Status:** Done

## Goal

Eliminate per-call regex recompilation and false-positive `[H_*]` hints in `fidelity.rs` by caching regexes with `OnceLock`, aligning old/new lines via diff + similarity pairing instead of index zipping, expanding special/confusable/invisible Unicode classification with intentional-fix filtering, and suppressing `[H_LITERAL_ESCAPE]` noise on routine source-code escapes.

## Affected Surfaces

- `crates/hashline-cli/src/fidelity.rs` (`collect_edit_hints`, regex `OnceLock`, diff/similarity line pairing using existing `similar` crate, expanded Unicode/invisible classifier, intentional-fix filtering for Unicode and trailing whitespace, and `[H_LITERAL_ESCAPE]` context filtering)
- `crates/hashline-cli/tests/mcp_e2e.rs` (end-to-end verification of clean vs noisy `[H_*]` hints through `replace`/`insert`)

## Approach

- **Regex caching (`REQ-P04`):** Move `literal_re` out of `collect_edit_hints` into a `fn literal_escape_re() -> &'static Regex` backed by `OnceLock<Regex>` matching the existing pattern at the top of `fidelity.rs`.
- **Diff & similarity line pairing (`REQ-P05`):**
  - Use `similar::TextDiff::from_slices(&old_refs, &new_refs)` to skip equal/unchanged lines and collect contiguous `(deleted_old, inserted_new)` changed hunks.
  - Within each changed hunk, pair old and new rows greedily by character/skeleton similarity above a reasonable threshold (ignoring pairs that represent unrelated inserted/deleted lines), recording each paired new line's index for anchor lookup.
- **Expanded Unicode / invisible taxonomy & intentional-fix filtering (`REQ-P06`):**
  - Expand `is_special_unicode` (and canonical-replacement mapping for confusables vs invisible/zero-width chars) to cover:
    - Fullwidth & typographic/thin spaces (`\u{3000}`, `\u{2000}..=\u{200A}`, `\u{202F}`, `\u{205F}`, `\u{00A0}`, `\u{1680}`).
    - Math minus & non-ASCII hyphens/dashes (`\u{2212}`, `\u{2010}..=\u{2015}`, `\u{00AD}`).
    - Typographic quotes & confusable punctuation (`\u{2018}`, `\u{2019}`, `\u{201C}`, `\u{201D}`, `\u{2026}`, `\u{3002}`, etc.).
    - Invisible, zero-width, and bidi format control characters (`\u{200B}..=\u{200F}`, `\u{202A}..=\u{202E}`, `\u{2060}..=\u{206F}`, `\u{FEFF}`, `\u{034F}`, `\u{061C}`).
  - For each paired `(old, new)` line, check whether normalizing/stripping the affected special Unicode character(s) makes `old` equal to `new` (i.e., that cleanup/substitution is the sole edit on the line). If so, treat it as an intentional fix and suppress `[H_UNICODE_LOST]` / `[H_UNICODE_SWAPPED]`. Otherwise, emit `[H_UNICODE_SWAPPED]` (when replaced by a confusable/ASCII fallback or `U+FFFD` at the aligned diff position) or `[H_UNICODE_LOST]`.
  - For `[H_TRAILING_WHITESPACE]`, emit only on paired lines where `old.trim_end() == new.trim_end()` (or trailing whitespace changed on a matched line) AND `new_tw > 0 && new_tw != old_tw`; suppress when `new_tw == 0` (intentional cleanup).
- **`[H_LITERAL_ESCAPE]` noise suppression (`REQ-P07`):**
  - For each detected literal escape (`\n`, `\t`, `\r`, `\"`, `\uXXXX`) in a new line:
    - Skip if the same escape sequence already appeared in the paired `old` line (for `replace`) or `reference_line` (for `insert`).
    - Skip if the match lies inside a balanced source-code string literal (`"..."` or `'...'`, respecting backslash escapes).
    - Emit `[H_LITERAL_ESCAPE]` (up to the cap of 3) when newly introduced outside normal string literals (e.g., unquoted double-escaped `foo\nbar` or `\"` outside quotes).

## Dependencies and Coordination

- **Blocked by:** None.
- **Blocks:** None.
- **Coordination risks:** Shares `crates/hashline-cli/src/fidelity.rs` with `T0002` (which adds parameter-alias helpers). Keep changes scoped to `collect_edit_hints` and its private Unicode/diff/escape helpers.

## Acceptance

- [ ] No `Regex::new(...)` remains inside `collect_edit_hints`; literal-escape regex is cached in `OnceLock<Regex>`.
- [ ] Replacing a 2-line block with 5 lines (inserting new lines above/between existing lines containing special Unicode or trailing spaces) produces zero false `[H_UNICODE_LOST]`, `[H_UNICODE_SWAPPED]`, or `[H_TRAILING_WHITESPACE]` hints.
- [ ] Collateral loss or ASCII fallback of newly covered characters—including `\u{3000}`, `\u{2009}` (within `\u{2000}..=\u{200A}`), `\u{2212}`, and `\u{200B}`/`\u{202E}`—alongside other edits on the same line emits `[H_UNICODE_LOST]` or `[H_UNICODE_SWAPPED]`.
- [ ] Editing a line *solely* to strip `\u{200B}` or normalize `\u{00A0}`→`' '`, `\u{3000}`→`' '`, `\u{2212}`→`'-'`, or `’`→`'` is recognized as an intentional fix and emits zero `[H_UNICODE_*]` hints.
- [ ] Stripping trailing whitespace (`new_tw == 0`) emits zero `[H_TRAILING_WHITESPACE]` hints, while adding or changing non-zero trailing whitespace (`new_tw > 0 && new_tw != old_tw`) emits `[H_TRAILING_WHITESPACE]`.
- [ ] Normal code edits containing quoted `"\n"`, `'\t'`, `\"`, or escapes already present in the paired/reference line emit zero `[H_LITERAL_ESCAPE]` hints, whereas unquoted double-escaped payloads (e.g., `let a = 1;\nlet b = 2;`) emit `[H_LITERAL_ESCAPE]`.
- [ ] `cargo test -p hashline-cli` and `cargo clippy -p hashline-cli --all-targets` pass with zero warnings.

## Out of Scope

- Changing `edit.rs` to pass post-commit allocated anchors instead of `"new"` placeholder anchors into `collect_edit_hints`.
- Parameter-alias normalization helpers (`T0002`).
