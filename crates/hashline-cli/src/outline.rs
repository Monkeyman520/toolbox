use std::fs;
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobMatcher};
use ignore::WalkBuilder;
use serde_json::{Value, json};
use tree_sitter::{Language, Node, Parser};

use crate::HashlineEngine;
use crate::auto_read_all::is_excluded_path;
use crate::error::{
    AnchorRow, ErrorCode, HashlineError, HashlineResult, ToolOutput, format_anchor_row,
};
use crate::fs_util::{TextFile, load_text_file};

pub const MAX_OUTLINE_ROWS: usize = 400;
pub const MAX_OUTLINE_BYTES: usize = 50 * 1024;
pub const MAX_OUTLINE_DIR_FILE_BYTES: u64 = 200 * 1024;
pub const MAX_OUTLINE_DIR_SOURCE_LINES: usize = 400_000;
pub const MAX_OUTLINE_LINE_CHARS: usize = 200;
const FALLBACK_HEAD_LINES: usize = 12;
const FALLBACK_TAIL_LINES: usize = 6;

#[derive(Debug, Clone)]
pub struct OutlineRequest {
    pub path: String,
    pub depth: usize,
    pub anchors: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct OutlineSymbol {
    pub start_line: usize, // 0-based declaration line
    pub end_line: usize,   // 0-based inclusive end line
    pub children: Vec<OutlineSymbol>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutlineLang {
    JavaScript,
    TypeScript,
    Tsx,
    Python,
    Go,
    Rust,
    Java,
    Php,
    C,
    Cpp,
    Markdown,
    Json,
    Yaml,
    Toml,
}

impl OutlineLang {
    pub const fn label(self) -> &'static str {
        match self {
            Self::JavaScript => "JavaScript",
            Self::TypeScript => "TypeScript",
            Self::Tsx => "TSX",
            Self::Python => "Python",
            Self::Go => "Go",
            Self::Rust => "Rust",
            Self::Java => "Java",
            Self::Php => "PHP",
            Self::C => "C",
            Self::Cpp => "C++",
            Self::Markdown => "Markdown",
            Self::Json => "JSON",
            Self::Yaml => "YAML",
            Self::Toml => "TOML",
        }
    }

    fn ts_language(self) -> Option<Language> {
        match self {
            Self::JavaScript => Some(tree_sitter_javascript::LANGUAGE.into()),
            Self::TypeScript => Some(tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()),
            Self::Tsx => Some(tree_sitter_typescript::LANGUAGE_TSX.into()),
            Self::Python => Some(tree_sitter_python::LANGUAGE.into()),
            Self::Go => Some(tree_sitter_go::LANGUAGE.into()),
            Self::Rust => Some(tree_sitter_rust::LANGUAGE.into()),
            Self::Java => Some(tree_sitter_java::LANGUAGE.into()),
            Self::Php => Some(tree_sitter_php::LANGUAGE_PHP.into()),
            Self::C => Some(tree_sitter_c::LANGUAGE.into()),
            Self::Cpp => Some(tree_sitter_cpp::LANGUAGE.into()),
            Self::Markdown | Self::Json | Self::Yaml | Self::Toml => None,
        }
    }
}

pub fn detect_language(path: &Path) -> Option<OutlineLang> {
    if let Some(name) = path.file_name().and_then(|n| n.to_str())
        && name.eq_ignore_ascii_case("artisan")
    {
        return Some(OutlineLang::Php);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    match ext.as_str() {
        "js" | "mjs" | "cjs" | "jsx" => Some(OutlineLang::JavaScript),
        "ts" | "mts" | "cts" => Some(OutlineLang::TypeScript),
        "tsx" => Some(OutlineLang::Tsx),
        "py" | "pyi" => Some(OutlineLang::Python),
        "go" => Some(OutlineLang::Go),
        "rs" => Some(OutlineLang::Rust),
        "java" => Some(OutlineLang::Java),
        "php" => Some(OutlineLang::Php),
        "c" | "h" => Some(OutlineLang::C),
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" => Some(OutlineLang::Cpp),
        "md" | "markdown" => Some(OutlineLang::Markdown),
        "json" => Some(OutlineLang::Json),
        "yaml" | "yml" => Some(OutlineLang::Yaml),
        "toml" => Some(OutlineLang::Toml),
        _ => None,
    }
}

pub struct SingleFileOutline {
    pub rendered: String,
    pub display_path: String,
    pub language_label: String,
    pub total_lines: usize,
    pub rows_rendered: usize,
    pub served_rows: Vec<AnchorRow>,
    pub truncated: bool,
    pub complete: bool,
    pub notices: Vec<String>,
    pub snapshot_id: String,
}

pub fn execute_outline(
    engine: &HashlineEngine,
    req: &OutlineRequest,
) -> HashlineResult<ToolOutput> {
    let depth = req.depth.min(10);
    let with_anchors = req.anchors.unwrap_or_else(|| {
        engine
            .config
            .lock()
            .map(|c| c.default_anchors)
            .unwrap_or(true)
    });
    let raw_path = req.path.trim();
    if raw_path.is_empty() {
        return Err(HashlineError::new(
            ErrorCode::BadShape,
            "`path` must not be empty.",
        ));
    }

    // Existing path is NEVER interpreted as a glob (so `app/[id].ts` works literally).
    let literal_candidate = engine.host.resolve_path(raw_path)?;
    if literal_candidate.exists() {
        if literal_candidate.is_file() {
            let item = outline_single_file(
                engine,
                &literal_candidate,
                depth,
                MAX_OUTLINE_ROWS,
                MAX_OUTLINE_BYTES,
                with_anchors,
            )?;
            let mut full_text = item.rendered.clone();
            if !item.notices.is_empty() {
                full_text.push('\n');
                full_text.push_str(&item.notices.join("\n"));
            }
            let structured = json!({
                "kind": "outline",
                "path": item.display_path,
                "anchors": with_anchors,
                "language": item.language_label,
                "text": item.rendered,
                "totalLines": item.total_lines,
                "depth": depth,
                "lines": item.served_rows,
                "truncated": item.truncated,
                "complete": item.complete,
                "snapshotId": item.snapshot_id,
                "notices": item.notices,
                "metrics": {
                    "rows": item.rows_rendered,
                    "truncated": item.truncated
                }
            });
            return Ok(ToolOutput::ok_text(full_text, structured));
        }
        if literal_candidate.is_dir() {
            return outline_many(engine, &literal_candidate, None, depth, with_anchors);
        }
    }

    if is_glob_pattern(raw_path) {
        let gm = compile_outline_glob(raw_path)?;
        let prefix = literal_glob_prefix(raw_path);
        let search_dir = if prefix.as_os_str().is_empty() {
            engine.host.cwd.clone()
        } else {
            let p = engine.host.resolve_path(&prefix.to_string_lossy())?;
            if p.exists() {
                p
            } else {
                engine.host.cwd.clone()
            }
        };
        return outline_many(engine, &search_dir, Some(&gm), depth, with_anchors);
    }

    Err(HashlineError::new(
        ErrorCode::NotFound,
        format!("Path does not exist: `{raw_path}`."),
    ))
}

fn outline_many(
    engine: &HashlineEngine,
    base_dir: &Path,
    glob: Option<&GlobMatcher>,
    depth: usize,
    with_anchors: bool,
) -> HashlineResult<ToolOutput> {
    let custom_ignores = engine
        .config
        .lock()
        .map(|c| c.auto_read_all_ignore.clone())
        .unwrap_or_default();

    let mut matched_files: Vec<PathBuf> = Vec::new();
    let mut builder = WalkBuilder::new(base_dir);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .parents(true)
        .sort_by_file_path(|a, b| a.cmp(b))
        .filter_entry(|e| e.file_name() != ".git");

    for entry in builder.build().flatten() {
        if entry.file_type().map(|ft| ft.is_symlink()).unwrap_or(false) {
            continue;
        }
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.into_path();
        if let Some(gm) = glob {
            let rel_cwd = path.strip_prefix(&engine.host.cwd).unwrap_or(&path);
            let rel_base = path.strip_prefix(base_dir).unwrap_or(&path);
            if !gm.is_match(rel_cwd) && !gm.is_match(rel_base) {
                continue;
            }
        }
        if detect_language(&path).is_none() {
            continue;
        }
        let rel = engine.host.display_path(&path);
        if is_excluded_path(&rel, &custom_ignores) {
            continue;
        }
        matched_files.push(path);
    }

    if matched_files.is_empty() {
        return Err(HashlineError::new(
            ErrorCode::NotFound,
            "No supported source files matched the outline path/glob.",
        ));
    }

    let mut sections: Vec<String> = Vec::new();
    let mut file_entries: Vec<Value> = Vec::new();
    let mut notices: Vec<String> = Vec::new();
    let mut remaining_rows = MAX_OUTLINE_ROWS;
    let mut remaining_bytes = MAX_OUTLINE_BYTES;
    let mut scanned_source_lines = 0usize;
    let mut total_lines_sum = 0usize;
    let mut total_rows_rendered = 0usize;
    let mut any_truncated = false;
    let mut all_complete = true;
    let mut skipped_count = 0usize;

    let total_files = matched_files.len();
    for (idx, file_path) in matched_files.iter().enumerate() {
        if remaining_rows == 0
            || remaining_bytes < 128
            || scanned_source_lines >= MAX_OUTLINE_DIR_SOURCE_LINES
        {
            skipped_count += total_files - idx;
            any_truncated = true;
            all_complete = false;
            break;
        }

        let meta = match fs::metadata(file_path) {
            Ok(m) if m.is_file() => m,
            _ => continue,
        };
        if meta.len() > MAX_OUTLINE_DIR_FILE_BYTES {
            notices.push(format!(
                "[outline skipped `{}`: {:.1}KB exceeds 200KB batch cap]",
                engine.host.display_path(file_path),
                meta.len() as f64 / 1024.0
            ));
            all_complete = false;
            continue;
        }

        let files_left = (total_files - idx).max(1);
        let fair_rows = (remaining_rows / files_left).max(20).min(remaining_rows);
        let fair_bytes = (remaining_bytes / files_left)
            .max(1024)
            .min(remaining_bytes);

        match outline_single_file(
            engine,
            file_path,
            depth,
            fair_rows,
            fair_bytes,
            with_anchors,
        ) {
            Ok(item) => {
                scanned_source_lines += item.total_lines;
                total_lines_sum += item.total_lines;
                total_rows_rendered += item.rows_rendered;
                remaining_rows = remaining_rows.saturating_sub(item.rows_rendered);
                remaining_bytes = remaining_bytes.saturating_sub(item.rendered.len() + 2);
                if item.truncated {
                    any_truncated = true;
                }
                if !item.complete {
                    all_complete = false;
                }
                let mut block = item.rendered;
                if !item.notices.is_empty() {
                    block.push('\n');
                    block.push_str(&item.notices.join("\n"));
                }
                sections.push(block);
                file_entries.push(json!({
                    "path": item.display_path,
                    "language": item.language_label,
                    "lines": item.served_rows,
                    "totalLines": item.total_lines,
                    "truncated": item.truncated,
                    "complete": item.complete,
                }));
            }
            Err(err) => {
                notices.push(format!(
                    "[outline skipped `{}`: {}]",
                    engine.host.display_path(file_path),
                    err.message
                ));
                all_complete = false;
            }
        }
    }

    if skipped_count > 0 {
        notices.push(format!(
            "[outline budget reached: {skipped_count} additional file(s) not outlined; narrow `path` or `glob` to inspect them.]"
        ));
    }

    let body = sections.join("\n\n");
    let mut full_text = body.clone();
    if !notices.is_empty() {
        if !full_text.is_empty() {
            full_text.push('\n');
        }
        full_text.push_str(&notices.join("\n"));
    }

    let structured = json!({
        "kind": "outline",
        "path": engine.host.display_path(base_dir),
        "anchors": with_anchors,
        "text": body,
        "totalLines": total_lines_sum,
        "depth": depth,
        "files": file_entries,
        "truncated": any_truncated,
        "complete": all_complete && !any_truncated,
        "notices": notices,
        "metrics": {
            "rows": total_rows_rendered,
            "truncated": any_truncated
        }
    });

    Ok(ToolOutput::ok_text(full_text, structured))
}

pub fn outline_single_file(
    engine: &HashlineEngine,
    path: &Path,
    depth: usize,
    max_rows: usize,
    max_bytes: usize,
    with_anchors: bool,
) -> HashlineResult<SingleFileOutline> {
    let tf = load_text_file(path)?;
    let display = engine.host.display_path(path);

    let (anchors, reclaimed) = if with_anchors {
        let store = engine
            .store
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Store lock poisoned"))?;
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.ensure_file_anchors(&store, path, &tf.lines, tf.fingerprint.content_hash)?
    } else {
        (Vec::new(), Vec::new())
    };
    let anchor_slice = with_anchors.then_some(anchors.as_slice());

    let lang = detect_language(path);
    let lang_label = lang.map(|l| l.label()).unwrap_or("Text").to_string();

    let mut notices = Vec::new();
    if tf.had_utf8_errors {
        notices.push(
            "Note: file contained invalid UTF-8 bytes shown as U+FFFD; editing will rewrite it as UTF-8."
                .to_string(),
        );
    }
    let reclaimed_any = !reclaimed.is_empty();
    if reclaimed_any {
        let names: Vec<String> = reclaimed
            .iter()
            .map(|p| engine.host.display_path(p))
            .collect();
        notices.push(format!(
            "[W_ANCHOR_RECLAIMED] Anchor quota reclaimed from: {}.",
            names.join(", ")
        ));
    }

    let (symbols, has_syntax_errors, fallback_reason) = match lang {
        None => (
            Vec::new(),
            false,
            Some("unsupported language for structural outline; showing head/tail preview"),
        ),
        Some(OutlineLang::Markdown) => {
            let syms = extract_markdown_headings(&tf.lines);
            let reason = if syms.is_empty() {
                Some("no markdown headings found; showing head/tail preview")
            } else {
                None
            };
            (syms, false, reason)
        }
        Some(OutlineLang::Json) => {
            let (syms, has_err) = extract_json_symbols(&tf.lines);
            let reason = if syms.is_empty() {
                Some("no JSON keys found; showing head/tail preview")
            } else {
                None
            };
            (syms, has_err, reason)
        }
        Some(OutlineLang::Yaml) => {
            let (syms, has_err) = extract_yaml_symbols(&tf.lines);
            let reason = if syms.is_empty() {
                Some("no YAML keys found; showing head/tail preview")
            } else {
                None
            };
            (syms, has_err, reason)
        }
        Some(OutlineLang::Toml) => {
            let (syms, has_err) = extract_toml_symbols(&tf.lines);
            let reason = if syms.is_empty() {
                Some("no TOML keys or tables found; showing head/tail preview")
            } else {
                None
            };
            (syms, has_err, reason)
        }
        Some(ts_lang) => {
            let (syms, has_err) = parse_tree_sitter_symbols(ts_lang, &tf);
            let reason = if syms.is_empty() {
                Some("no top-level symbols found; showing head/tail preview")
            } else {
                None
            };
            (syms, has_err, reason)
        }
    };

    if has_syntax_errors {
        notices.push(format!(
            "Note: parser reported syntax errors in `{display}`; some symbols may be missing."
        ));
    }

    let header = format!(
        "=== {display} ({lang_label}) — {} lines ===",
        tf.lines.len()
    );
    let mut out_lines = vec![header.clone()];
    let mut used_bytes = header.len() + 1;
    let mut rows_rendered = 0usize;
    let mut served_rows = Vec::new();
    let mut served_indices = Vec::new();
    let mut truncated = false;
    let mut complete = !reclaimed_any;

    if let Some(reason) = fallback_reason {
        notices.push(format!("Note: {reason}."));
        let total = tf.lines.len();
        let mut preview_indices = Vec::new();
        if total <= FALLBACK_HEAD_LINES + FALLBACK_TAIL_LINES {
            preview_indices.extend(0..total);
        } else {
            preview_indices.extend(0..FALLBACK_HEAD_LINES);
            preview_indices.push(usize::MAX); // ellipsis sentinel
            preview_indices.extend((total - FALLBACK_TAIL_LINES)..total);
            complete = false;
        }
        for idx in preview_indices {
            if idx == usize::MAX {
                out_lines.push("...".to_string());
                continue;
            }
            if rows_rendered >= max_rows || used_bytes >= max_bytes {
                truncated = true;
                complete = false;
                break;
            }
            let (row_str, served) =
                render_outline_row(idx, anchor_slice.map(|a| a[idx].as_str()), &tf.lines[idx]);
            if rows_rendered > 0 && used_bytes + row_str.len() + 1 > max_bytes {
                truncated = true;
                complete = false;
                break;
            }
            used_bytes += row_str.len() + 1;
            rows_rendered += 1;
            out_lines.push(row_str);
            if let Some(ar) = served {
                if with_anchors {
                    served_indices.push(idx);
                }
                served_rows.push(ar);
            } else {
                complete = false;
            }
        }
    } else {
        #[allow(clippy::too_many_arguments)]
        fn emit_symbols(
            syms: &[OutlineSymbol],
            cur_depth: usize,
            max_depth: usize,
            tf: &TextFile,
            anchors: Option<&[String]>,
            max_rows: usize,
            max_bytes: usize,
            out_lines: &mut Vec<String>,
            used_bytes: &mut usize,
            rows_rendered: &mut usize,
            served_rows: &mut Vec<AnchorRow>,
            served_indices: &mut Vec<usize>,
            truncated: &mut bool,
            complete: &mut bool,
        ) {
            for sym in syms {
                if *rows_rendered >= max_rows {
                    *truncated = true;
                    *complete = false;
                    return;
                }
                if sym.start_line >= tf.lines.len() {
                    continue;
                }
                let (row_str, served) = render_outline_row(
                    sym.start_line,
                    anchors.map(|a| a[sym.start_line].as_str()),
                    &tf.lines[sym.start_line],
                );
                if *rows_rendered > 0 && *used_bytes + row_str.len() + 1 > max_bytes {
                    *truncated = true;
                    *complete = false;
                    return;
                }
                *used_bytes += row_str.len() + 1;
                *rows_rendered += 1;
                out_lines.push(row_str);
                if let Some(ar) = served {
                    if anchors.is_some() {
                        served_indices.push(sym.start_line);
                    }
                    served_rows.push(ar);
                } else {
                    *complete = false;
                }

                let span_lines = sym.end_line.saturating_sub(sym.start_line) + 1;
                if span_lines > 1 {
                    let meta = format!("  [limit {span_lines}]");
                    if *used_bytes + meta.len() < max_bytes {
                        *used_bytes += meta.len() + 1;
                        out_lines.push(meta);
                    }
                }

                if !sym.children.is_empty() {
                    if cur_depth < max_depth {
                        emit_symbols(
                            &sym.children,
                            cur_depth + 1,
                            max_depth,
                            tf,
                            anchors,
                            max_rows,
                            max_bytes,
                            out_lines,
                            used_bytes,
                            rows_rendered,
                            served_rows,
                            served_indices,
                            truncated,
                            complete,
                        );
                    } else {
                        let hidden = format!("  [{} nested]", sym.children.len());
                        if *used_bytes + hidden.len() < max_bytes {
                            *used_bytes += hidden.len() + 1;
                            out_lines.push(hidden);
                        }
                    }
                }
            }
        }

        emit_symbols(
            &symbols,
            0,
            depth,
            &tf,
            anchor_slice,
            max_rows,
            max_bytes,
            &mut out_lines,
            &mut used_bytes,
            &mut rows_rendered,
            &mut served_rows,
            &mut served_indices,
            &mut truncated,
            &mut complete,
        );
    }

    if with_anchors && !served_indices.is_empty() {
        let mut reg = engine
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.mark_served(path, &served_indices);
    }

    Ok(SingleFileOutline {
        rendered: out_lines.join("\n"),
        display_path: display,
        language_label: lang_label,
        total_lines: tf.lines.len(),
        rows_rendered,
        served_rows,
        truncated,
        complete: complete && !truncated,
        notices,
        snapshot_id: tf.fingerprint.id,
    })
}

fn render_outline_row(idx: usize, anchor: Option<&str>, line: &str) -> (String, Option<AnchorRow>) {
    if line.chars().count() > MAX_OUTLINE_LINE_CHARS {
        let clipped: String = line.chars().take(MAX_OUTLINE_LINE_CHARS).collect();
        let rendered = match anchor {
            Some(a) => {
                format_anchor_row(a, &format!("{clipped}... [clipped; read before editing]"))
            }
            None => format!("{}: {clipped}... [clipped]", idx + 1),
        };
        // Clipped rows are NOT served for editing (per upstream spec).
        (rendered, None)
    } else {
        let rendered = match anchor {
            Some(a) => format_anchor_row(a, line),
            None => format!("{}: {line}", idx + 1),
        };
        (
            rendered.clone(),
            Some(AnchorRow {
                line: idx + 1,
                text: line.to_string(),
                anchor: anchor.unwrap_or_default().to_string(),
                rendered,
            }),
        )
    }
}

fn parse_tree_sitter_symbols(lang: OutlineLang, tf: &TextFile) -> (Vec<OutlineSymbol>, bool) {
    let Some(ts_lang) = lang.ts_language() else {
        return (Vec::new(), false);
    };
    let mut parser = Parser::new();
    if parser.set_language(&ts_lang).is_err() {
        return (Vec::new(), false);
    }
    let source = tf.lines.join("\n");
    let Some(tree) = parser.parse(&source, None) else {
        return (Vec::new(), false);
    };
    let root = tree.root_node();
    let has_error = root.has_error();
    let mut out = Vec::new();
    collect_ts_children(root, &mut out);
    (out, has_error)
}

fn collect_ts_children(parent: Node<'_>, out: &mut Vec<OutlineSymbol>) {
    let mut cursor = parent.walk();
    for child in parent.named_children(&mut cursor) {
        let kind = child.kind();

        // Unwrap wrapper nodes (export statements, decorated definitions, templates, linkage blocks).
        if matches!(
            kind,
            "export_statement"
                | "decorated_definition"
                | "template_declaration"
                | "declaration_list"
                | "class_body"
                | "interface_body"
                | "object_type"
                | "block"
                | "field_declaration_list"
                | "program"
                | "translation_unit"
                | "source_file"
                | "module"
                | "namespace_body"
                | "enum_body"
        ) {
            // For `decorated_definition` / `export_statement`, recurse to skip decorators/export wrapper
            // so the anchor lands on the declaration line itself.
            if matches!(
                kind,
                "decorated_definition" | "export_statement" | "template_declaration"
            ) {
                collect_ts_children(child, out);
                continue;
            }
            // Only recurse into container blocks if we're at root or inside a type/module (never function bodies).
            if matches!(
                parent.kind(),
                "program" | "source_file" | "translation_unit" | "module" | "php_tag"
            ) {
                collect_ts_children(child, out);
            }
            continue;
        }

        if is_container_symbol(kind) {
            let start_line = declaration_line_skipping_attributes(child);
            let end_line = child.end_position().row;
            let mut children = Vec::new();
            // Recurse ONLY into type/module/impl/class/namespace bodies (never function bodies).
            let mut inner_cur = child.walk();
            for sub in child.named_children(&mut inner_cur) {
                if matches!(
                    sub.kind(),
                    "declaration_list"
                        | "class_body"
                        | "interface_body"
                        | "enum_body"
                        | "field_declaration_list"
                        | "block"
                        | "suite"
                        | "statement_block"
                        | "namespace_body"
                        | "body"
                ) {
                    collect_ts_children(sub, &mut children);
                }
            }
            out.push(OutlineSymbol {
                start_line,
                end_line,
                children,
            });
        } else if is_leaf_symbol(kind) {
            let start_line = declaration_line_skipping_attributes(child);
            let end_line = child.end_position().row;
            out.push(OutlineSymbol {
                start_line,
                end_line,
                children: Vec::new(),
            });
        }
    }
}

fn declaration_line_skipping_attributes(node: Node<'_>) -> usize {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        let k = child.kind();
        if matches!(
            k,
            "decorator"
                | "attribute_item"
                | "inner_attribute_item"
                | "annotation"
                | "marker_annotation"
                | "attribute_list"
                | "comment"
                | "line_comment"
                | "block_comment"
        ) {
            continue;
        }
        return child.start_position().row;
    }
    node.start_position().row
}

fn is_container_symbol(kind: &str) -> bool {
    matches!(
        kind,
        "class_declaration"
            | "abstract_class_declaration"
            | "class_definition"
            | "class_specifier"
            | "struct_item"
            | "struct_specifier"
            | "enum_item"
            | "enum_declaration"
            | "enum_specifier"
            | "trait_item"
            | "trait_declaration"
            | "impl_item"
            | "mod_item"
            | "interface_declaration"
            | "namespace_declaration"
            | "namespace_definition"
            | "record_declaration"
            | "module_declaration"
    )
}

fn is_leaf_symbol(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "function_declaration"
            | "function_definition"
            | "function_signature"
            | "generator_function_declaration"
            | "method_definition"
            | "method_declaration"
            | "method_signature"
            | "constructor_declaration"
            | "type_alias_declaration"
            | "type_item"
            | "type_declaration"
            | "const_item"
            | "static_item"
            | "macro_definition"
            | "lexical_declaration"
            | "variable_declaration"
            | "const_declaration"
            | "var_declaration"
            | "public_field_definition"
            | "field_definition"
    )
}

fn extract_markdown_headings(lines: &[String]) -> Vec<OutlineSymbol> {
    let mut headings: Vec<(usize, usize)> = Vec::new(); // (level, line_idx)
    let mut in_fence = false;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&hashes) && trimmed.as_bytes().get(hashes) == Some(&b' ') {
            headings.push((hashes, idx));
        }
    }

    let total = lines.len();
    let mut result = Vec::new();
    for (i, &(_, line_idx)) in headings.iter().enumerate() {
        let end_line = headings
            .get(i + 1)
            .map(|&(_, next_l)| next_l.saturating_sub(1))
            .unwrap_or_else(|| total.saturating_sub(1));
        result.push(OutlineSymbol {
            start_line: line_idx,
            end_line,
            children: Vec::new(),
        });
    }
    result
}

const MAX_JSON_PARSE_DEPTH: usize = 128;

struct JsonScanner<'a> {
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    has_error: bool,
}

impl<'a> JsonScanner<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            bytes: src.as_bytes(),
            pos: 0,
            line: 0,
            has_error: false,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.advance();
            } else {
                break;
            }
        }
    }

    fn parse_string(&mut self) -> bool {
        if self.peek() != Some(b'"') {
            self.has_error = true;
            return false;
        }
        self.advance();
        while let Some(b) = self.advance() {
            match b {
                b'\\' => {
                    if self.advance().is_none() {
                        self.has_error = true;
                        return false;
                    }
                }
                b'"' => return true,
                b'\n' | b'\r' => {
                    self.has_error = true;
                }
                _ => {}
            }
        }
        self.has_error = true;
        false
    }

    fn parse_primitive(&mut self) -> usize {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n' | b',' | b'}' | b']' | b':') {
                break;
            }
            self.advance();
        }
        let token = &self.bytes[start..self.pos];
        if token.is_empty() {
            self.has_error = true;
            return self.line;
        }
        if !matches!(token, b"true" | b"false" | b"null")
            && std::str::from_utf8(token)
                .ok()
                .and_then(|s| s.parse::<f64>().ok())
                .is_none()
        {
            self.has_error = true;
        }
        self.line
    }

    fn parse_value(&mut self, depth: usize) -> (usize, Vec<OutlineSymbol>) {
        self.skip_ws();
        if depth > MAX_JSON_PARSE_DEPTH {
            self.has_error = true;
            return (self.line, Vec::new());
        }
        match self.peek() {
            Some(b'{') => self.parse_object(depth),
            Some(b'[') => self.parse_array(depth),
            Some(b'"') => {
                self.parse_string();
                (self.line, Vec::new())
            }
            Some(_) => (self.parse_primitive(), Vec::new()),
            None => {
                self.has_error = true;
                (self.line, Vec::new())
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> (usize, Vec<OutlineSymbol>) {
        self.advance(); // '{'
        let mut syms: Vec<OutlineSymbol> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.advance();
            return (self.line, syms);
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                self.has_error = true;
                if self.peek() == Some(b'}') {
                    self.advance();
                }
                break;
            }
            let key_line = self.line;
            if !self.parse_string() {
                break;
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                self.has_error = true;
                break;
            }
            self.advance();
            let (val_end, children) = self.parse_value(depth + 1);
            push_dedup_line_symbol(
                &mut syms,
                OutlineSymbol {
                    start_line: key_line,
                    end_line: val_end.max(key_line),
                    children,
                },
            );
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.advance();
                    self.skip_ws();
                    if self.peek() == Some(b'}') {
                        // Trailing comma is invalid JSON; flag syntax error and close cleanly.
                        self.has_error = true;
                        self.advance();
                        break;
                    }
                }
                Some(b'}') => {
                    self.advance();
                    break;
                }
                _ => {
                    self.has_error = true;
                    break;
                }
            }
        }
        (self.line, syms)
    }

    fn parse_array(&mut self, depth: usize) -> (usize, Vec<OutlineSymbol>) {
        self.advance(); // '['
        let mut collected: Vec<OutlineSymbol> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.advance();
            return (self.line, collected);
        }
        loop {
            let (_, elem_children) = self.parse_value(depth + 1);
            for sym in elem_children {
                push_dedup_line_symbol(&mut collected, sym);
            }
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.advance();
                    self.skip_ws();
                    if self.peek() == Some(b']') {
                        self.has_error = true;
                        self.advance();
                        break;
                    }
                }
                Some(b']') => {
                    self.advance();
                    break;
                }
                _ => {
                    self.has_error = true;
                    break;
                }
            }
        }
        (self.line, collected)
    }
}

fn push_dedup_line_symbol(list: &mut Vec<OutlineSymbol>, sym: OutlineSymbol) {
    if let Some(last) = list.last_mut()
        && last.start_line == sym.start_line
    {
        last.end_line = last.end_line.max(sym.end_line);
        for child in sym.children {
            push_dedup_line_symbol(&mut last.children, child);
        }
        return;
    }
    list.push(sym);
}

fn extract_json_symbols(lines: &[String]) -> (Vec<OutlineSymbol>, bool) {
    let source = lines.join("\n");
    if source.trim().is_empty() {
        return (Vec::new(), false);
    }
    let mut scanner = JsonScanner::new(&source);
    let (_, syms) = scanner.parse_value(0);
    scanner.skip_ws();
    if scanner.peek().is_some() {
        scanner.has_error = true;
    }
    (syms, scanner.has_error)
}

#[derive(Debug)]
struct YamlFrame {
    eff_indent: usize,
    empty_value: bool,
    is_seq_item: bool,
    sym: OutlineSymbol,
}

fn extract_yaml_symbols(lines: &[String]) -> (Vec<OutlineSymbol>, bool) {
    let mut roots: Vec<OutlineSymbol> = Vec::new();
    let mut stack: Vec<YamlFrame> = Vec::new();
    let mut block_scalar_indent: Option<usize> = None;
    let mut flow_depth: usize = 0;
    let mut has_error = false;

    let flush_stack = |stack: &mut Vec<YamlFrame>, roots: &mut Vec<OutlineSymbol>| {
        while let Some(frame) = stack.pop() {
            if let Some(parent) = stack.last_mut() {
                parent.sym.end_line = parent.sym.end_line.max(frame.sym.end_line);
                parent.sym.children.push(frame.sym);
            } else {
                roots.push(frame.sym);
            }
        }
    };

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        // Count leading spaces; flag leading tabs as YAML syntax error.
        let mut indent = 0usize;
        for b in line.bytes() {
            match b {
                b' ' => indent += 1,
                b'\t' => {
                    has_error = true;
                    indent += 2;
                }
                _ => break,
            }
        }

        if let Some(bs_indent) = block_scalar_indent {
            if indent > bs_indent {
                for frame in stack.iter_mut() {
                    frame.sym.end_line = idx;
                }
                continue;
            }
            block_scalar_indent = None;
        }

        if trimmed.starts_with('#') {
            continue;
        }

        // Multi-document markers reset top-level nesting.
        if (trimmed == "---"
            || trimmed.starts_with("--- ")
            || trimmed == "..."
            || trimmed.starts_with("... "))
            && flow_depth == 0
        {
            flush_stack(&mut stack, &mut roots);
            continue;
        }

        if flow_depth > 0 {
            for frame in stack.iter_mut() {
                frame.sym.end_line = idx;
            }
            let (delta_open, delta_close, unclosed_quote) = scan_yaml_flow_delimiters(trimmed);
            if unclosed_quote {
                has_error = true;
            }
            flow_depth = flow_depth
                .saturating_add(delta_open)
                .saturating_sub(delta_close);
            continue;
        }

        // Pop any stack frames whose block ended before this line's indentation.
        while let Some(top) = stack.last() {
            let stays_inside = indent > top.eff_indent
                || (indent == top.eff_indent
                    && !top.is_seq_item
                    && top.empty_value
                    && is_yaml_seq_prefix(trimmed));
            if stays_inside {
                break;
            }
            let frame = stack.pop().unwrap();
            if let Some(parent) = stack.last_mut() {
                parent.sym.end_line = parent.sym.end_line.max(frame.sym.end_line);
                parent.sym.children.push(frame.sym);
            } else {
                roots.push(frame.sym);
            }
        }

        let (is_seq_item, rest) = if let Some(after_dash) = strip_yaml_seq_prefix(trimmed) {
            (true, after_dash)
        } else {
            (false, trimmed)
        };

        if let Some(after_colon) = parse_yaml_mapping_key(rest) {
            let eff_indent = if is_seq_item
                && stack.last().is_some_and(|top| {
                    indent == top.eff_indent && !top.is_seq_item && top.empty_value
                }) {
                indent + 1
            } else {
                indent
            };

            let val_clean = strip_yaml_inline_comment(after_colon).trim();
            let starts_block_scalar = is_yaml_block_scalar_indicator(val_clean);
            let empty_value = val_clean.is_empty();

            let (delta_open, delta_close, flow_quote_err) = scan_yaml_flow_delimiters(val_clean);
            if flow_quote_err {
                has_error = true;
            }
            if delta_open > delta_close {
                flow_depth = delta_open - delta_close;
            } else if delta_close > delta_open {
                has_error = true;
            }

            for frame in stack.iter_mut() {
                frame.sym.end_line = idx;
            }
            stack.push(YamlFrame {
                eff_indent,
                empty_value,
                is_seq_item,
                sym: OutlineSymbol {
                    start_line: idx,
                    end_line: idx,
                    children: Vec::new(),
                },
            });

            if starts_block_scalar {
                block_scalar_indent = Some(eff_indent);
            }
        } else {
            // Non-key content line (e.g. plain sequence entry `- item` or continuation scalar).
            let (delta_open, delta_close, quote_err) = scan_yaml_flow_delimiters(trimmed);
            if quote_err {
                has_error = true;
            }
            if delta_open > delta_close {
                flow_depth = delta_open - delta_close;
            }
            for frame in stack.iter_mut() {
                frame.sym.end_line = idx;
            }
        }
    }

    if flow_depth > 0 {
        has_error = true;
    }
    flush_stack(&mut stack, &mut roots);
    (roots, has_error)
}

fn is_yaml_seq_prefix(trimmed: &str) -> bool {
    trimmed == "-" || trimmed.starts_with("- ") || trimmed.starts_with("-\t")
}

fn strip_yaml_seq_prefix(trimmed: &str) -> Option<&str> {
    if let Some(rest) = trimmed.strip_prefix("- ") {
        Some(rest.trim_start())
    } else if let Some(rest) = trimmed.strip_prefix("-\t") {
        Some(rest.trim_start())
    } else {
        None
    }
}

/// Parses a YAML mapping key at the start of `s`.
/// Returns `Some(slice_after_colon)` when `s` starts with a mapping key.
fn parse_yaml_mapping_key(s: &str) -> Option<&str> {
    let bytes = s.as_bytes();
    let first = *bytes.first()?;
    if matches!(
        first,
        b'#' | b'?' | b'&' | b'*' | b'!' | b'%' | b'{' | b'[' | b'-'
    ) {
        return None;
    }
    if first == b'"' || first == b'\'' {
        let quote = first;
        let mut i = 1;
        let mut closed = false;
        while i < bytes.len() {
            if quote == b'"' && bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if quote == b'\'' && bytes[i] == b'\'' && bytes.get(i + 1) == Some(&b'\'') {
                i += 2;
                continue;
            }
            if bytes[i] == quote {
                closed = true;
                i += 1;
                break;
            }
            i += 1;
        }
        if !closed {
            return None;
        }
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t') {
            i += 1;
        }
        if bytes.get(i) == Some(&b':')
            && bytes
                .get(i + 1)
                .is_none_or(|b| matches!(b, b' ' | b'\t' | b'\r'))
        {
            return Some(&s[i + 1..]);
        }
        return None;
    }

    // Unquoted mapping key: look for `:` followed by whitespace or EOL.
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':'
            && i > 0
            && bytes
                .get(i + 1)
                .is_none_or(|b| matches!(b, b' ' | b'\t' | b'\r'))
        {
            return Some(&s[i + 1..]);
        }
        if bytes[i] == b'#' && i > 0 && matches!(bytes[i - 1], b' ' | b'\t') {
            return None;
        }
        i += 1;
    }
    None
}

fn strip_yaml_inline_comment(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' if i == 0 || matches!(bytes[i - 1], b' ' | b'\t') => return &s[..i],
                _ => {}
            }
        }
        i += 1;
    }
    s
}

fn is_yaml_block_scalar_indicator(val: &str) -> bool {
    let mut chars = val.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '|' | '>') {
        return false;
    }
    chars.all(|c| matches!(c, '-' | '+' | '1'..='9'))
}

fn scan_yaml_flow_delimiters(s: &str) -> (usize, usize, bool) {
    let bytes = s.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' if i == 0 || matches!(bytes[i - 1], b' ' | b'\t') => break,
                b'{' | b'[' => opens += 1,
                b'}' | b']' => closes += 1,
                _ => {}
            }
        }
        i += 1;
    }
    (opens, closes, in_single || in_double)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TomlMultiline {
    None,
    BasicTriple,
    LiteralTriple,
}

fn extract_toml_symbols(lines: &[String]) -> (Vec<OutlineSymbol>, bool) {
    let source = lines.join("\n");
    if source.trim().is_empty() {
        return (Vec::new(), false);
    }
    let has_error = source.parse::<toml_edit::DocumentMut>().is_err();

    let mut roots: Vec<OutlineSymbol> = Vec::new();
    let mut current_table: Option<OutlineSymbol> = None;
    let mut multiline = TomlMultiline::None;
    let mut bracket_depth: usize = 0;
    let mut brace_depth: usize = 0;

    let extend_active_end =
        |idx: usize, roots: &mut Vec<OutlineSymbol>, current_table: &mut Option<OutlineSymbol>| {
            if let Some(table) = current_table.as_mut() {
                table.end_line = idx;
                if let Some(last_child) = table.children.last_mut() {
                    last_child.end_line = idx;
                }
            } else if let Some(last_root) = roots.last_mut() {
                last_root.end_line = idx;
            }
        };

    for (idx, line) in lines.iter().enumerate() {
        let inside_value = multiline != TomlMultiline::None || bracket_depth > 0 || brace_depth > 0;

        if inside_value {
            extend_active_end(idx, &mut roots, &mut current_table);
            scan_toml_value_state(line, &mut multiline, &mut bracket_depth, &mut brace_depth);
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        if is_toml_table_header(trimmed) {
            if let Some(prev) = current_table.take() {
                roots.push(prev);
            }
            current_table = Some(OutlineSymbol {
                start_line: idx,
                end_line: idx,
                children: Vec::new(),
            });
            continue;
        }

        if let Some(rhs) = split_toml_key_value(trimmed) {
            let sym = OutlineSymbol {
                start_line: idx,
                end_line: idx,
                children: Vec::new(),
            };
            if let Some(table) = current_table.as_mut() {
                table.end_line = idx;
                table.children.push(sym);
            } else {
                roots.push(sym);
            }
            scan_toml_value_state(rhs, &mut multiline, &mut bracket_depth, &mut brace_depth);
        } else if let Some(table) = current_table.as_mut() {
            table.end_line = idx;
        }
    }

    if let Some(prev) = current_table.take() {
        roots.push(prev);
    }

    (roots, has_error)
}

fn is_toml_table_header(trimmed: &str) -> bool {
    if !trimmed.starts_with('[') {
        return false;
    }
    let is_array_table = trimmed.starts_with("[[");
    let start = if is_array_table { 2 } else { 1 };
    let bytes = trimmed.as_bytes();
    let mut in_double = false;
    let mut in_single = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b']' => {
                    if is_array_table {
                        if bytes.get(i + 1) != Some(&b']') {
                            return false;
                        }
                        let inner = trimmed[start..i].trim();
                        let tail = trimmed[i + 2..].trim();
                        return !inner.is_empty() && (tail.is_empty() || tail.starts_with('#'));
                    }
                    let inner = trimmed[start..i].trim();
                    let tail = trimmed[i + 1..].trim();
                    return !inner.is_empty() && (tail.is_empty() || tail.starts_with('#'));
                }
                b'#' => return false,
                _ => {}
            }
        }
        i += 1;
    }
    false
}

fn split_toml_key_value(trimmed: &str) -> Option<&str> {
    let bytes = trimmed.as_bytes();
    let mut in_double = false;
    let mut in_single = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'=' if i > 0 => return Some(&trimmed[i + 1..]),
                b'#' => return None,
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn scan_toml_value_state(
    s: &str,
    multiline: &mut TomlMultiline,
    bracket_depth: &mut usize,
    brace_depth: &mut usize,
) {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut in_basic_single = false;
    let mut in_literal_single = false;

    while i < bytes.len() {
        match *multiline {
            TomlMultiline::BasicTriple => {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i..].starts_with(b"\"\"\"") {
                    *multiline = TomlMultiline::None;
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            TomlMultiline::LiteralTriple => {
                if bytes[i..].starts_with(b"'''") {
                    *multiline = TomlMultiline::None;
                    i += 3;
                    continue;
                }
                i += 1;
                continue;
            }
            TomlMultiline::None => {}
        }

        if in_basic_single {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_basic_single = false;
            }
            i += 1;
            continue;
        }
        if in_literal_single {
            if bytes[i] == b'\'' {
                in_literal_single = false;
            }
            i += 1;
            continue;
        }

        if bytes[i..].starts_with(b"\"\"\"") {
            *multiline = TomlMultiline::BasicTriple;
            i += 3;
            continue;
        }
        if bytes[i..].starts_with(b"'''") {
            *multiline = TomlMultiline::LiteralTriple;
            i += 3;
            continue;
        }

        match bytes[i] {
            b'"' => in_basic_single = true,
            b'\'' => in_literal_single = true,
            b'#' => break,
            b'[' => *bracket_depth += 1,
            b']' => *bracket_depth = bracket_depth.saturating_sub(1),
            b'{' => *brace_depth += 1,
            b'}' => *brace_depth = brace_depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
}

fn is_glob_pattern(s: &str) -> bool {
    s.contains('*') || s.contains('?') || s.contains('[') || s.contains('{')
}

fn compile_outline_glob(raw: &str) -> HashlineResult<GlobMatcher> {
    let trimmed = raw.trim().trim_start_matches('/');
    let glob = GlobBuilder::new(trimmed)
        .literal_separator(false)
        .build()
        .map_err(|err| {
            HashlineError::new(
                ErrorCode::BadShape,
                format!("Invalid outline glob `{raw}`: {err}"),
            )
        })?;
    Ok(glob.compile_matcher())
}

fn literal_glob_prefix(raw: &str) -> PathBuf {
    let mut prefix = PathBuf::new();
    for seg in raw.split(['/', '\\']) {
        if is_glob_pattern(seg) {
            break;
        }
        if !seg.is_empty() {
            prefix.push(seg);
        }
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::{ReplaceRequest, execute_replace};
    use tempfile::TempDir;

    #[test]
    fn outlines_rust_and_ts_and_allows_direct_edit_on_declaration_anchor() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::write(
            ws.path().join("lib.rs"),
            "pub struct Foo {\n    pub x: i32,\n}\n\nimpl Foo {\n    pub fn greet(&self) {\n        fn inner_helper() {}\n    }\n}\n",
        )
        .unwrap();
        fs::write(
            ws.path().join("app.ts"),
            "export class Greeter {\n  hello(name: string): string {\n    return name;\n  }\n}\n",
        )
        .unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            Some(ws.path().to_path_buf()),
            true,
            Some(state.path()),
            "outline-sess",
        )
        .unwrap();

        let out = execute_outline(
            &eng,
            &OutlineRequest {
                path: "lib.rs".into(),
                depth: 2,
                anchors: None,
            },
        )
        .unwrap();

        let rows = out.structured_content["lines"].as_array().unwrap();
        // Should contain `pub struct Foo`, `impl Foo`, `pub fn greet`, and NEVER `fn inner_helper` inside function body!
        let texts: Vec<&str> = rows.iter().map(|r| r["text"].as_str().unwrap()).collect();
        assert!(texts.iter().any(|t| t.contains("pub struct Foo")));
        assert!(texts.iter().any(|t| t.contains("pub fn greet")));
        assert!(!texts.iter().any(|t| t.contains("inner_helper")));

        // Edit directly using the outline anchor without calling read!
        let struct_anchor = rows[0]["anchor"].as_str().unwrap().to_string();
        execute_replace(
            &eng,
            &ReplaceRequest {
                remove_from: struct_anchor.clone(),
                remove_to: struct_anchor,
                text: "pub struct Bar {".into(),
                path: None,
            },
        )
        .unwrap();
        assert!(
            fs::read_to_string(ws.path().join("lib.rs"))
                .unwrap()
                .starts_with("pub struct Bar {")
        );
    }

    #[test]
    fn literal_bracket_filename_is_not_treated_as_glob_and_unknown_falls_back() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::create_dir(ws.path().join("app")).unwrap();
        fs::write(ws.path().join("app/[id].ts"), "export function page() {}\n").unwrap();
        fs::write(ws.path().join("notes.xyz"), "line 1\nline 2\n").unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            None,
            false,
            Some(state.path()),
            "outline-lit",
        )
        .unwrap();

        let lit = execute_outline(
            &eng,
            &OutlineRequest {
                path: "app/[id].ts".into(),
                depth: 2,
                anchors: None,
            },
        )
        .unwrap();
        assert_eq!(lit.structured_content["language"], "TypeScript");

        let fb = execute_outline(
            &eng,
            &OutlineRequest {
                path: "notes.xyz".into(),
                depth: 2,
                anchors: None,
            },
        )
        .unwrap();
        assert!(
            fb.structured_content["notices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap().contains("unsupported language"))
        );
    }

    #[test]
    fn unanchored_outline_uses_line_numbers_skips_allocations_and_honors_precedence() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        fs::write(
            ws.path().join("demo.rs"),
            "pub struct Alpha {\n    pub x: i32,\n}\n\nimpl Alpha {\n    pub fn run(&self) -> i32 {\n        self.x\n    }\n}\n",
        )
        .unwrap();
        fs::write(
            ws.path().join("long.rs"),
            format!("pub fn {}() {{}}\n", "a".repeat(260)),
        )
        .unwrap();
        fs::write(ws.path().join("plain.xyz"), "hello\nworld\n").unwrap();

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            None,
            false,
            Some(state.path()),
            "outline-unanchored",
        )
        .unwrap();

        // Per-call anchors=false overrides defaultAnchors=true.
        let out = execute_outline(
            &eng,
            &OutlineRequest {
                path: "demo.rs".into(),
                depth: 2,
                anchors: Some(false),
            },
        )
        .unwrap();
        assert_eq!(out.structured_content["anchors"], false);
        let text = out.structured_content["text"].as_str().unwrap();
        assert!(!text.contains('│'), "unexpected anchor prefix:\n{text}");
        assert!(text.contains("1: pub struct Alpha {"));
        assert!(text.contains("5: impl Alpha {"));
        assert!(text.contains("6:     pub fn run(&self) -> i32 {"));
        assert!(text.contains("  [limit 3]"));
        assert_eq!(eng.registry.lock().unwrap().allocated_count(), 0);

        // Clipped line in unanchored mode uses `<line>: ... [clipped]` (not edit guidance).
        let clipped = execute_outline(
            &eng,
            &OutlineRequest {
                path: "long.rs".into(),
                depth: 2,
                anchors: Some(false),
            },
        )
        .unwrap();
        let ctext = clipped.structured_content["text"].as_str().unwrap();
        assert!(!ctext.contains('│'));
        assert!(ctext.contains("1: pub fn "));
        assert!(ctext.contains("... [clipped]"));
        assert!(!ctext.contains("read before editing"));

        // Fallback preview & directory outline in unanchored mode allocate zero anchors.
        let fb = execute_outline(
            &eng,
            &OutlineRequest {
                path: "plain.xyz".into(),
                depth: 2,
                anchors: Some(false),
            },
        )
        .unwrap();
        let fb_text = fb.structured_content["text"].as_str().unwrap();
        assert!(!fb_text.contains('│'));
        assert!(fb_text.contains("1: hello"));
        assert!(fb_text.contains("2: world"));

        let dir_out = execute_outline(
            &eng,
            &OutlineRequest {
                path: ".".into(),
                depth: 2,
                anchors: Some(false),
            },
        )
        .unwrap();
        assert_eq!(dir_out.structured_content["anchors"], false);
        assert!(
            !dir_out.structured_content["text"]
                .as_str()
                .unwrap()
                .contains('│')
        );
        assert_eq!(eng.registry.lock().unwrap().allocated_count(), 0);

        // Config defaultAnchors=false governs omitted anchors, while anchors=true overrides it.
        eng.update_config_kv(&["defaultAnchors=false".into()], false)
            .unwrap();
        let cfg_off = execute_outline(
            &eng,
            &OutlineRequest {
                path: "demo.rs".into(),
                depth: 2,
                anchors: None,
            },
        )
        .unwrap();
        assert_eq!(cfg_off.structured_content["anchors"], false);
        assert_eq!(eng.registry.lock().unwrap().allocated_count(), 0);

        let override_on = execute_outline(
            &eng,
            &OutlineRequest {
                path: "demo.rs".into(),
                depth: 2,
                anchors: Some(true),
            },
        )
        .unwrap();
        assert_eq!(override_on.structured_content["anchors"], true);
        assert!(
            override_on.structured_content["text"]
                .as_str()
                .unwrap()
                .contains('│')
        );
        assert!(eng.registry.lock().unwrap().allocated_count() > 0);
    }

    #[test]
    fn outlines_json_yaml_toml_with_depth_spans_edits_and_resilience() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();

        fs::write(
            ws.path().join("package.json"),
            r#"{
  "name": "toolbox",
  "scripts": {
    "build": "cargo build",
    "test": "cargo test"
  },
  "tasks": [
    {
      "label": "check",
      "command": "cargo clippy"
    }
  ]
}
"#,
        )
        .unwrap();

        fs::write(
            ws.path().join("ci.yml"),
            r#"name: CI
on:
  push:
    branches:
      - main
jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - name: Checkout
        uses: actions/checkout@v4
      - name: Script
        run: |
          echo "fake_key: not_a_symbol"
          cargo test
---
second_doc:
  nested_key: true
"#,
        )
        .unwrap();

        fs::write(
            ws.path().join("Cargo.toml"),
            r#"# workspace manifest
top_key = "hello"

[package]
name = "demo"
description = """
[not_a_table]
fake_key = 123
"""

[dependencies]
serde = { version = "1", features = [
  "derive"
] }

[[bin]]
name = "demo-bin"
path = "src/main.rs"
"#,
        )
        .unwrap();

        // Excluded lockfiles must still be skipped by directory outline.
        fs::write(ws.path().join("package-lock.json"), r#"{"name": "lock"}"#).unwrap();
        fs::write(ws.path().join("Cargo.lock"), "version = 3\n").unwrap();

        // Empty / scalar / malformed edge cases.
        fs::write(ws.path().join("scalar.json"), "42\n").unwrap();
        fs::write(
            ws.path().join("bad.json"),
            "{\n  \"ok\": 1,\n  \"broken\": \n}\n",
        )
        .unwrap();
        fs::write(ws.path().join("bad.toml"), "[broken\nvalid_key = 1\n").unwrap();
        fs::write(ws.path().join("bad.yaml"), "root:\n\tbad_tab: 1\n").unwrap();

        assert_eq!(
            detect_language(Path::new("a.JSON")),
            Some(OutlineLang::Json)
        );
        assert_eq!(
            detect_language(Path::new("a.yaml")),
            Some(OutlineLang::Yaml)
        );
        assert_eq!(detect_language(Path::new("a.YML")), Some(OutlineLang::Yaml));
        assert_eq!(
            detect_language(Path::new("a.TOML")),
            Some(OutlineLang::Toml)
        );

        let eng = HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            None,
            false,
            Some(state.path()),
            "outline-structured",
        )
        .unwrap();

        // 1. JSON: depth=0 hides nested children with `[N nested]`; depth=2 shows nested keys.
        let json_d0 = execute_outline(
            &eng,
            &OutlineRequest {
                path: "package.json".into(),
                depth: 0,
                anchors: Some(false),
            },
        )
        .unwrap();
        assert_eq!(json_d0.structured_content["language"], "JSON");
        let j0_text = json_d0.structured_content["text"].as_str().unwrap();
        assert!(j0_text.contains("3:   \"scripts\": {"));
        assert!(j0_text.contains("  [limit 4]"));
        assert!(j0_text.contains("  [2 nested]"));
        assert!(!j0_text.contains("\"build\""));

        let json_d2 = execute_outline(
            &eng,
            &OutlineRequest {
                path: "package.json".into(),
                depth: 2,
                anchors: Some(false),
            },
        )
        .unwrap();
        let j2_text = json_d2.structured_content["text"].as_str().unwrap();
        assert!(j2_text.contains("4:     \"build\": \"cargo build\","));
        assert!(j2_text.contains("9:       \"label\": \"check\","));

        // 2. YAML: respects depth, multi-doc `---`, sequence-of-mappings, ignores block scalar body.
        let yaml_out = execute_outline(
            &eng,
            &OutlineRequest {
                path: "ci.yml".into(),
                depth: 4,
                anchors: Some(false),
            },
        )
        .unwrap();
        assert_eq!(yaml_out.structured_content["language"], "YAML");
        let y_text = yaml_out.structured_content["text"].as_str().unwrap();
        assert!(y_text.contains("1: name: CI"));
        assert!(y_text.contains("6: jobs:"));
        assert!(y_text.contains("10:       - name: Checkout"));
        assert!(y_text.contains("17: second_doc:"));
        assert!(y_text.contains("18:   nested_key: true"));
        assert!(
            !y_text.contains("fake_key"),
            "block scalar content must not be outlined:\n{y_text}"
        );

        // 3. TOML: top-level key, [table], [[array.of.tables]], multi-line string ignored, anchored edit works.
        let toml_out = execute_outline(
            &eng,
            &OutlineRequest {
                path: "Cargo.toml".into(),
                depth: 2,
                anchors: Some(true),
            },
        )
        .unwrap();
        assert_eq!(toml_out.structured_content["language"], "TOML");
        let t_text = toml_out.structured_content["text"].as_str().unwrap();
        assert!(t_text.contains("top_key = \"hello\""));
        assert!(t_text.contains("[package]"));
        assert!(t_text.contains("[dependencies]"));
        assert!(t_text.contains("[[bin]]"));
        assert!(
            !t_text.contains("[not_a_table]") && !t_text.contains("fake_key"),
            "TOML multiline string interior must not be outlined:\n{t_text}"
        );
        // Directly edit a TOML outline anchor without calling read!
        let toml_rows = toml_out.structured_content["lines"].as_array().unwrap();
        let top_row = toml_rows
            .iter()
            .find(|r| r["text"].as_str().unwrap().contains("top_key"))
            .unwrap();
        let top_anchor = top_row["anchor"].as_str().unwrap().to_string();
        execute_replace(
            &eng,
            &ReplaceRequest {
                remove_from: top_anchor.clone(),
                remove_to: top_anchor,
                text: "top_key = \"updated\"".into(),
                path: None,
            },
        )
        .unwrap();
        assert!(
            fs::read_to_string(ws.path().join("Cargo.toml"))
                .unwrap()
                .contains("top_key = \"updated\"")
        );

        // 4. Directory outline includes JSON/YAML/TOML and excludes lockfiles.
        let dir_out = execute_outline(
            &eng,
            &OutlineRequest {
                path: ".".into(),
                depth: 1,
                anchors: Some(false),
            },
        )
        .unwrap();
        let outlined_paths: Vec<&str> = dir_out.structured_content["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap())
            .collect();
        assert!(outlined_paths.contains(&"package.json"));
        assert!(outlined_paths.contains(&"ci.yml"));
        assert!(outlined_paths.contains(&"Cargo.toml"));
        assert!(!outlined_paths.contains(&"package-lock.json"));
        assert!(!outlined_paths.contains(&"Cargo.lock"));

        // 5. Scalar JSON falls back cleanly; malformed JSON/TOML/YAML emit syntax-error notice without failing.
        let scalar = execute_outline(
            &eng,
            &OutlineRequest {
                path: "scalar.json".into(),
                depth: 2,
                anchors: Some(false),
            },
        )
        .unwrap();
        assert!(
            scalar.structured_content["notices"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n.as_str().unwrap().contains("no JSON keys found"))
        );

        for malformed in ["bad.json", "bad.toml", "bad.yaml"] {
            let res = execute_outline(
                &eng,
                &OutlineRequest {
                    path: malformed.into(),
                    depth: 2,
                    anchors: Some(false),
                },
            )
            .unwrap();
            assert!(
                res.structured_content["notices"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|n| n.as_str().unwrap().contains("syntax errors")),
                "expected syntax error notice for {malformed}, got: {:?}",
                res.structured_content["notices"]
            );
        }
    }
}
