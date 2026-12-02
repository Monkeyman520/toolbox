use std::path::{Path, PathBuf};

use oxc_allocator::Allocator;
use oxc_codegen::{Codegen, CodegenOptions};
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use oxc_transformer::{TransformOptions, Transformer};
use thiserror::Error;

/// Number of wrapper lines prepended before user line 1:
/// line 1 of wrapped source is `(async () => { "use strict";`.
const WRAPPER_LINE_OFFSET: usize = 1;

#[derive(Debug, Error)]
pub enum TranspileError {
    #[error("TypeScript/JavaScript syntax error:\n{0}")]
    Syntax(String),

    #[error("TypeScript transform error:\n{0}")]
    Transform(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LineToken {
    dst_col: u32,
    src_line: u32,
    src_col: u32,
}

/// Owned mapping table translating generated QuickJS 1-based `(line, col)` positions back to
/// original 1-based user input line/column numbers across stripped TypeScript declarations and
/// `"use strict"` async IIFE wrapping.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineMap {
    /// Indexed by 0-based generated line; each inner `Vec` is sorted by `dst_col`.
    lines: Vec<Vec<LineToken>>,
    generated_line_count: usize,
    wrapper_line_offset: usize,
}

impl LineMap {
    /// Maps a 1-based generated `(line, col)` position back to a 1-based `(user_line, user_col)`.
    pub fn map_generated_line_col(
        &self,
        gen_line_1based: usize,
        gen_col_1based: usize,
    ) -> Option<(usize, usize)> {
        if gen_line_1based == 0 || gen_line_1based > self.generated_line_count {
            return None;
        }
        let dst_line = gen_line_1based - 1;
        let dst_col = gen_col_1based.saturating_sub(1) as u32;

        let token = self.lookup_token(dst_line, dst_col)?;
        let wrapped_line_1based = token.src_line as usize + 1;
        let user_line = wrapped_line_1based
            .saturating_sub(self.wrapper_line_offset)
            .max(1);
        let user_col = if wrapped_line_1based <= self.wrapper_line_offset {
            1
        } else {
            token.src_col as usize + 1
        };
        Some((user_line, user_col))
    }

    /// Maps a 1-based generated `(line, col)` position back to a 1-based original user line number.
    pub fn map_generated_pos(
        &self,
        gen_line_1based: usize,
        gen_col_1based: usize,
    ) -> Option<usize> {
        self.map_generated_line_col(gen_line_1based, gen_col_1based)
            .map(|(line, _)| line)
    }

    /// Rewrites QuickJS stack frames referencing `filename` (e.g. `(codemode.js:12:5)`,
    /// `at codemode.js:12:5`, or `(codemode.js:12)`) so line numbers align 1:1 with original user
    /// input lines.
    pub fn remap_stack(&self, stack: &str, filename: &str) -> String {
        if filename.is_empty() || stack.is_empty() {
            return stack.to_string();
        }

        let needle = format!("{filename}:");
        let mut out = String::with_capacity(stack.len());
        let mut cursor = 0usize;

        while let Some(rel_idx) = stack[cursor..].find(&needle) {
            let match_start = cursor + rel_idx;

            let valid_left = match_start == 0
                || matches!(
                    stack[..match_start].chars().next_back(),
                    Some('(' | ' ' | '\t' | '\n' | '\r' | '@' | ',')
                );

            let after_needle = match_start + needle.len();
            let rest = &stack[after_needle..];
            let line_digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();

            if !valid_left || line_digits_len == 0 {
                out.push_str(&stack[cursor..after_needle]);
                cursor = after_needle;
                continue;
            }

            let line_str = &rest[..line_digits_len];
            let after_line = &rest[line_digits_len..];

            let (col_opt, consumed_after_needle) =
                if let Some(after_colon) = after_line.strip_prefix(':') {
                    let col_digits_len = after_colon
                        .bytes()
                        .take_while(|b| b.is_ascii_digit())
                        .count();
                    if col_digits_len > 0 {
                        (
                            after_colon[..col_digits_len].parse::<usize>().ok(),
                            line_digits_len + 1 + col_digits_len,
                        )
                    } else {
                        (None, line_digits_len)
                    }
                } else {
                    (None, line_digits_len)
                };

            let after_match_idx = after_needle + consumed_after_needle;
            let valid_right = after_match_idx == stack.len()
                || matches!(
                    stack[after_match_idx..].chars().next(),
                    Some(')' | ' ' | '\t' | '\n' | '\r' | ',')
                );

            if !valid_right {
                out.push_str(&stack[cursor..after_needle]);
                cursor = after_needle;
                continue;
            }

            out.push_str(&stack[cursor..match_start]);

            if let Ok(gen_line) = line_str.parse::<usize>() {
                match col_opt {
                    Some(gen_col) => {
                        if let Some((orig_line, orig_col)) =
                            self.map_generated_line_col(gen_line, gen_col)
                        {
                            out.push_str(&format!("{filename}:{orig_line}:{orig_col}"));
                        } else {
                            out.push_str(&stack[match_start..after_match_idx]);
                        }
                    }
                    None => {
                        if let Some(orig_line) = self.map_generated_pos(gen_line, 1) {
                            out.push_str(&format!("{filename}:{orig_line}"));
                        } else {
                            out.push_str(&stack[match_start..after_match_idx]);
                        }
                    }
                }
            } else {
                out.push_str(&stack[match_start..after_match_idx]);
            }

            cursor = after_match_idx;
        }

        out.push_str(&stack[cursor..]);
        out
    }

    fn lookup_token(&self, dst_line: usize, dst_col: u32) -> Option<LineToken> {
        if let Some(tokens) = self.lines.get(dst_line)
            && !tokens.is_empty()
        {
            let idx = tokens.partition_point(|t| t.dst_col <= dst_col);
            return if idx > 0 {
                Some(tokens[idx - 1])
            } else {
                Some(tokens[0])
            };
        }

        // Fall back to the nearest preceding mapped line if this generated line has no tokens
        // (for example, a standalone closing brace emitted by codegen).
        let search_end = dst_line.min(self.lines.len());
        for prev in (0..search_end).rev() {
            if let Some(&last) = self.lines[prev].last() {
                return Some(last);
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
pub struct TranspiledScript {
    pub code: String,
    pub line_map: LineMap,
}

/// Strips TypeScript annotations in-process, wraps the script body in a `"use strict"` async IIFE
/// suitable for evaluation inside QuickJS with top-level `await` and `return`, and builds a
/// [`LineMap`] from `oxc_codegen`'s source map for 1:1 runtime stack-trace line remapping.
pub fn transpile_script(code: &str) -> Result<TranspiledScript, TranspileError> {
    let wrapped = format!("(async () => {{ \"use strict\";\n{code}\n}})()");
    let user_line_count = count_lines(code).max(1);
    let allocator = Allocator::default();
    let source_type = SourceType::ts();

    let parsed = Parser::new(&allocator, &wrapped, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        let msgs = parsed
            .diagnostics
            .iter()
            .map(|e| format_diagnostic(&wrapped, user_line_count, &e.message, e.labels.as_slice()))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(TranspileError::Syntax(msgs));
    }

    let mut program = parsed.program;
    let semantic_ret = SemanticBuilder::new().build(&program);
    let scoping = semantic_ret.semantic.into_scoping();

    let options = TransformOptions::default();
    let tx = Transformer::new(&allocator, Path::new("codemode.ts"), &options)
        .build_with_scoping(scoping, &mut program);

    if !tx.diagnostics.is_empty() {
        let msgs = tx
            .diagnostics
            .iter()
            .map(|e| format_diagnostic(&wrapped, user_line_count, &e.message, e.labels.as_slice()))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(TranspileError::Transform(msgs));
    }

    let codegen_ret = Codegen::new()
        .with_options(CodegenOptions {
            source_map_path: Some(PathBuf::from("codemode.ts")),
            ..CodegenOptions::default()
        })
        .build(&program);

    let generated_line_count = count_lines(&codegen_ret.code).max(1);
    let mut lines: Vec<Vec<LineToken>> = Vec::new();

    if let Some(map) = codegen_ret.map {
        for tok in map.get_tokens() {
            let dst_line = tok.get_dst_line() as usize;
            if dst_line >= lines.len() {
                lines.resize_with(dst_line + 1, Vec::new);
            }
            lines[dst_line].push(LineToken {
                dst_col: tok.get_dst_col(),
                src_line: tok.get_src_line(),
                src_col: tok.get_src_col(),
            });
        }
        for line_tokens in &mut lines {
            line_tokens.sort_by_key(|t| t.dst_col);
        }
    }

    Ok(TranspiledScript {
        code: codegen_ret.code,
        line_map: LineMap {
            lines,
            generated_line_count,
            wrapper_line_offset: WRAPPER_LINE_OFFSET,
        },
    })
}

/// Strips TypeScript annotations in-process and wraps the script body in a `"use strict"` async
/// IIFE suitable for evaluation inside QuickJS with top-level `await` and `return`.
pub fn transpile_async_body(code: &str) -> Result<String, TranspileError> {
    transpile_script(code).map(|t| t.code)
}

fn count_lines(s: &str) -> usize {
    if s.is_empty() {
        return 0;
    }
    s.bytes().filter(|&b| b == b'\n').count() + 1
}

fn format_diagnostic(
    wrapped_source: &str,
    user_line_count: usize,
    message: &str,
    labels: &[oxc_diagnostics::LabeledSpan],
) -> String {
    if let Some(first) = labels.first() {
        let offset = (first.offset() as usize).min(wrapped_source.len());
        let prefix = &wrapped_source[..offset];
        let raw_line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        // Adjust for the single wrapper line `(async () => { "use strict";\n`.
        let user_line = raw_line
            .saturating_sub(WRAPPER_LINE_OFFSET)
            .clamp(1, user_line_count);
        let col = prefix
            .rfind('\n')
            .map(|pos| offset.saturating_sub(pos))
            .unwrap_or(offset + 1);
        format!("line {user_line}, col {col}: {message}")
    } else {
        message.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::options::parse_script_options;
    use rquickjs::context::EvalOptions;
    use rquickjs::{CatchResultExt, Context, Runtime, Value};

    #[test]
    fn strips_typescript_interfaces_generics_and_casts_in_strict_mode() {
        let ts = r#"
interface Entry {
  name: string;
  count: number;
}
type ResultMap = Record<string, Entry>;
const make = <T>(v: T): T => v;
const item = make<Entry>({ name: "ok", count: 2 } as Entry);
return item.name;
"#;
        let transpiled = transpile_script(ts).unwrap();
        let js = &transpiled.code;
        assert!(
            js.contains("\"use strict\""),
            "expected strict mode directive in:\n{js}"
        );
        assert!(!js.contains("interface Entry"));
        assert!(!js.contains("type ResultMap"));
        assert!(!js.contains("as Entry"));
        assert!(js.contains("return item.name"));
        assert_eq!(transpile_async_body(ts).unwrap(), transpiled.code);
    }

    #[test]
    fn transpiled_code_enforces_strict_mode_at_runtime() {
        let transpiled = transpile_script("undeclaredVar = 42;").unwrap();
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(|js_ctx| {
            let mut opts = EvalOptions::default();
            opts.strict = false;
            opts.filename = Some("codemode.js".to_string());
            let promise: rquickjs::Promise<'_> = js_ctx
                .eval_with_options(transpiled.code.as_bytes(), opts)
                .unwrap();
            let err = promise.finish::<Value<'_>>().catch(&js_ctx).unwrap_err();
            let msg = format!("{err:?}");
            assert!(
                msg.contains("ReferenceError") || msg.contains("undeclaredVar"),
                "expected strict-mode ReferenceError, got {msg}"
            );
        });
    }

    #[test]
    fn reports_syntax_error_with_exact_user_line_with_and_without_options_pragma() {
        let bad = "const a = 1;\nconst b = ;\nreturn a;";
        let err = transpile_async_body(bad).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("line 2"), "expected line 2 in `{msg}`");

        let bad_line1 = "const a = ;";
        let err1 = transpile_async_body(bad_line1).unwrap_err();
        assert!(
            err1.to_string().contains("line 1"),
            "expected line 1 in `{}`",
            err1
        );

        let with_pragma =
            "// @options: {\"timeout_ms\": 1000}\nconst a = 1;\nconst b = ;\nreturn a;";
        let parsed = parse_script_options(with_pragma).unwrap();
        let err_pragma = transpile_script(&parsed.preprocessed_code).unwrap_err();
        assert!(
            err_pragma.to_string().contains("line 3"),
            "expected line 3 with line-1 pragma in `{}`",
            err_pragma
        );
    }

    #[test]
    fn maps_generated_lines_and_quickjs_stack_after_erased_typescript_blocks() {
        let raw_script = concat!(
            "// @options: {\"timeout_ms\": 5000}\n", // line 1
            "interface Foo {\n",                     // line 2
            "  alpha: string;\n",                    // line 3
            "  beta: number;\n",                     // line 4
            "}\n",                                   // line 5
            "type Bar = {\n",                        // line 6
            "  foo: Foo;\n",                         // line 7
            "};\n",                                  // line 8
            "function explode(b: Bar): never {\n",   // line 9
            "  throw new Error(\"boom\");\n",        // line 10
            "}\n",                                   // line 11
            "const val: Bar = { foo: { alpha: \"a\", beta: 1 } };\n", // line 12
            "explode(val);\n",                       // line 13
        );
        let parsed = parse_script_options(raw_script).unwrap();
        let transpiled = transpile_script(&parsed.preprocessed_code).unwrap();

        // Find the generated line containing `throw new Error("boom")` and verify direct mapping.
        let gen_throw_line = transpiled
            .code
            .lines()
            .enumerate()
            .find_map(|(i, l)| l.contains("throw new Error").then_some(i + 1))
            .expect("generated throw line");
        assert!(
            gen_throw_line < 10,
            "expected TS erasure to shift generated line earlier, got {gen_throw_line}"
        );
        assert_eq!(
            transpiled.line_map.map_generated_pos(gen_throw_line, 1),
            Some(10)
        );

        // Execute in QuickJS with filename `codemode.js` and verify real stack trace remapping!
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        let remapped_stack = ctx.with(|js_ctx| {
            let mut opts = EvalOptions::default();
            opts.strict = false;
            opts.filename = Some("codemode.js".to_string());
            let promise: rquickjs::Promise<'_> = js_ctx
                .eval_with_options(transpiled.code.as_bytes(), opts)
                .unwrap();
            let caught = promise.finish::<Value<'_>>().catch(&js_ctx).unwrap_err();
            let raw_stack = match caught {
                rquickjs::CaughtError::Exception(exc) => exc.stack().unwrap_or_default(),
                other => panic!("expected JS exception, got {other:?}"),
            };
            transpiled.line_map.remap_stack(&raw_stack, "codemode.js")
        });

        assert!(
            remapped_stack.contains("codemode.js:10"),
            "expected remapped throw site on line 10, got:\n{remapped_stack}"
        );
        assert!(
            remapped_stack.contains("codemode.js:13"),
            "expected remapped call site on line 13, got:\n{remapped_stack}"
        );
    }

    #[test]
    fn remap_stack_handles_line_only_and_bare_frames_and_ignores_other_filenames() {
        let ts = "interface Ignored {\n  x: number;\n}\nconst a = 1;\nthrow new Error('x');\n";
        let transpiled = transpile_script(ts).unwrap();
        let gen_throw_line = transpiled
            .code
            .lines()
            .enumerate()
            .find_map(|(i, l)| l.contains("throw new Error").then_some(i + 1))
            .unwrap();

        let fake_stack = format!(
            "    at boom (codemode.js:{gen_throw_line}:9)\n    at codemode.js:{gen_throw_line}:9\n    at wrapper (codemode.js:{gen_throw_line})\n    at other (my_codemode.js:{gen_throw_line}:9)\n    at native (native)"
        );
        let remapped = transpiled.line_map.remap_stack(&fake_stack, "codemode.js");
        let lines: Vec<&str> = remapped.lines().collect();
        assert!(lines[0].contains("(codemode.js:5:"), "line 0: {}", lines[0]);
        assert!(
            lines[1].contains("at codemode.js:5:"),
            "line 1: {}",
            lines[1]
        );
        assert_eq!(lines[2], "    at wrapper (codemode.js:5)");
        assert_eq!(
            lines[3],
            format!("    at other (my_codemode.js:{gen_throw_line}:9)")
        );
        assert_eq!(lines[4], "    at native (native)");
    }

    #[test]
    fn maps_line_one_throw_without_pragma_and_rejects_out_of_range_positions() {
        let transpiled = transpile_script("throw new Error(\"first\");").unwrap();
        let gen_line = transpiled
            .code
            .lines()
            .enumerate()
            .find_map(|(i, l)| l.contains("throw new Error").then_some(i + 1))
            .unwrap();
        assert_eq!(transpiled.line_map.map_generated_pos(gen_line, 1), Some(1));
        assert_eq!(transpiled.line_map.map_generated_pos(0, 1), None);
        assert_eq!(transpiled.line_map.map_generated_pos(999, 1), None);
    }
}
