use std::path::Path;

use oxc_allocator::Allocator;
use oxc_codegen::Codegen;
use oxc_parser::Parser;
use oxc_semantic::SemanticBuilder;
use oxc_span::SourceType;
use oxc_transformer::{TransformOptions, Transformer};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum TranspileError {
    #[error("TypeScript/JavaScript syntax error:\n{0}")]
    Syntax(String),

    #[error("TypeScript transform error:\n{0}")]
    Transform(String),
}

/// Strips TypeScript annotations in-process and wraps the script body in an async IIFE
/// suitable for evaluation inside QuickJS with top-level `await` and `return`.
pub fn transpile_async_body(code: &str) -> Result<String, TranspileError> {
    let wrapped = format!("(async () => {{\n{code}\n}})()");
    let allocator = Allocator::default();
    let source_type = SourceType::ts();

    let parsed = Parser::new(&allocator, &wrapped, source_type).parse();
    if !parsed.diagnostics.is_empty() {
        let msgs = parsed
            .diagnostics
            .iter()
            .map(|e| format_diagnostic(&wrapped, &e.message, e.labels.as_slice()))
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
            .map(|e| format_diagnostic(&wrapped, &e.message, e.labels.as_slice()))
            .collect::<Vec<_>>()
            .join("\n");
        return Err(TranspileError::Transform(msgs));
    }

    Ok(Codegen::new().build(&program).code)
}

fn format_diagnostic(
    wrapped_source: &str,
    message: &str,
    labels: &[oxc_diagnostics::LabeledSpan],
) -> String {
    if let Some(first) = labels.first() {
        let offset = (first.offset() as usize).min(wrapped_source.len());
        let prefix = &wrapped_source[..offset];
        let raw_line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        // Adjust for the single wrapper line `(async () => {\n`.
        let user_line = raw_line.saturating_sub(1).max(1);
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

    #[test]
    fn strips_typescript_interfaces_generics_and_casts() {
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
        let js = transpile_async_body(ts).unwrap();
        assert!(!js.contains("interface Entry"));
        assert!(!js.contains("type ResultMap"));
        assert!(!js.contains("as Entry"));
        assert!(js.contains("return item.name"));
    }

    #[test]
    fn reports_syntax_error_with_user_line() {
        let bad = "const a = 1;\nconst b = ;\nreturn a;";
        let err = transpile_async_body(bad).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("line 2"), "expected line 2 in `{msg}`");
    }
}
