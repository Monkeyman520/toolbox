use std::collections::BTreeMap;

use crate::declarations::RenderedToolDeclaration;

/// Default inline token budget for the dynamic `.d.ts` tool block emitted by `tools/list`.
pub const DEFAULT_INLINE_BUDGET_TOKENS: usize = 3_000;

const CHARS_PER_TOKEN: usize = 4;

const PRAGMA_HEADER: &str = r#"// Optional first-line pragma:
// @options: {"timeout_ms": 30000, "max_output_tokens": 10000}
"#;

const BUILTIN_RESULT_TYPES: &str = r#"type ReadResult =
  | {
      kind: "text";
      path: string;
      content: string;
      total_lines: number;
      start_line: number;
      end_line: number;
      truncated: boolean;
    }
  | {
      kind: "image";
      path: string;
      mime_type: string;
      data_base64: string;
      byte_length: number;
    };

interface WriteResult {
  path: string;
  bytes_written: number;
}

interface EditResult {
  path: string;
  replaced: boolean;
  bytes_written: number;
}

interface BashResult {
  output: string;
  exit_code: number;
  truncated: boolean;
  wall_time_seconds: number;
  full_output_path?: string;
  full_output_error?: string;
}
"#;

const CALL_TOOL_RESULT_TYPE: &str = r#"interface CallToolResult {
  content: Array<{
    type: string;
    text?: string;
    data?: string;
    mimeType?: string;
    [key: string]: unknown;
  }>;
  isError?: boolean;
  structuredContent?: Record<string, unknown>;
}
"#;

const CORE_HELPERS_AND_DISCOVERY_FOOTER: &str = r#"type ImageInput =
  | string
  | { image_url: string }
  | { type: "image"; data: string; mimeType?: string }
  | { kind?: "image"; data_base64: string; mime_type?: string };

declare function text(value: unknown): void;
declare function image(input: ImageInput, mimeType?: string): void;
declare function store(key: string, value: unknown): void;
declare function load(key: string): unknown;
declare function exit(): never;

declare const console: {
  debug(...args: unknown[]): void;
  log(...args: unknown[]): void;
  info(...args: unknown[]): void;
  warn(...args: unknown[]): void;
  error(...args: unknown[]): void;
};

declare const ALL_TOOLS: ReadonlyArray<{ name: string; description: string }>;
declare function searchTools(
  query: string,
  options?: { limit?: number; namespace?: string },
): Promise<Array<{ name: string; description: string }>>;
declare function describeTool(name: string): Promise<string | undefined>;
declare function describeNamespace(name: string): Promise<
  | {
      name: string;
      description?: string;
      instructions?: string;
      tools: string[];
    }
  | undefined
>;
"#;

/// Static default `.d.ts` declaration block for built-in-only CodeMode sessions.
pub const CODEMODE_DTS: &str = r#"// Optional first-line pragma:
// @options: {"timeout_ms": 30000, "max_output_tokens": 10000}

type ReadResult =
  | {
      kind: "text";
      path: string;
      content: string;
      total_lines: number;
      start_line: number;
      end_line: number;
      truncated: boolean;
    }
  | {
      kind: "image";
      path: string;
      mime_type: string;
      data_base64: string;
      byte_length: number;
    };

interface WriteResult {
  path: string;
  bytes_written: number;
}

interface EditResult {
  path: string;
  replaced: boolean;
  bytes_written: number;
}

interface BashResult {
  output: string;
  exit_code: number;
  truncated: boolean;
  wall_time_seconds: number;
  full_output_path?: string;
  full_output_error?: string;
}

interface CallToolResult {
  content: Array<{
    type: string;
    text?: string;
    data?: string;
    mimeType?: string;
    [key: string]: unknown;
  }>;
  isError?: boolean;
  structuredContent?: Record<string, unknown>;
}

declare const tools: {
  read(args: { path: string; offset?: number; limit?: number }): Promise<ReadResult>;
  write(args: { path: string; content: string }): Promise<WriteResult>;
  edit(args: { path: string; oldText: string; newText: string }): Promise<EditResult>;
  bash(args: { command: string; cwd?: string; timeout_ms?: number }): Promise<BashResult>;
};

type ImageInput =
  | string
  | { image_url: string }
  | { type: "image"; data: string; mimeType?: string }
  | { kind?: "image"; data_base64: string; mime_type?: string };

declare function text(value: unknown): void;
declare function image(input: ImageInput, mimeType?: string): void;
declare function store(key: string, value: unknown): void;
declare function load(key: string): unknown;
declare function exit(): never;

declare const console: {
  debug(...args: unknown[]): void;
  log(...args: unknown[]): void;
  info(...args: unknown[]): void;
  warn(...args: unknown[]): void;
  error(...args: unknown[]): void;
};

declare const ALL_TOOLS: ReadonlyArray<{ name: string; description: string }>;
declare function searchTools(
  query: string,
  options?: { limit?: number; namespace?: string },
): Promise<Array<{ name: string; description: string }>>;
declare function describeTool(name: string): Promise<string | undefined>;
declare function describeNamespace(name: string): Promise<
  | {
      name: string;
      description?: string;
      instructions?: string;
      tools: string[];
    }
  | undefined
>;
"#;

/// Estimates token usage using `ceil(chars / 4)`, consistent with `options.rs`.
pub fn estimate_tokens(text: &str) -> usize {
    text.chars().count().div_ceil(CHARS_PER_TOKEN)
}

/// Summary metadata for a single registered namespace (built-in or upstream MCP server).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamespaceSummary {
    pub name: String,
    pub description: Option<String>,
    pub offline_error: Option<String>,
}

/// Input to [`render_dynamic_dts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicDtsInput {
    pub namespaces: Vec<NamespaceSummary>,
    pub tools: Vec<RenderedToolDeclaration>,
    pub include_builtin_types: bool,
    pub inline_budget_tokens: usize,
}

/// Result of dynamic, cross-namespace fairly budgeted `.d.ts` rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicDtsOutput {
    pub dts: String,
    pub inlined_tools: Vec<String>,
    pub deferred_tools: Vec<String>,
    pub deferred_by_namespace: BTreeMap<String, usize>,
    pub estimated_tokens: usize,
}

/// Renders a deterministic, Prompt-Cache-stable `.d.ts` block for `tools/list` under a
/// cross-namespace fair round-robin inline token budget.
pub fn render_dynamic_dts(input: &DynamicDtsInput) -> DynamicDtsOutput {
    // 1. Deduplicate and order namespaces deterministically: "builtin" first, then lexicographical.
    let mut ns_meta: BTreeMap<String, NamespaceSummary> = BTreeMap::new();
    for ns in &input.namespaces {
        ns_meta.entry(ns.name.clone()).or_insert_with(|| ns.clone());
    }
    for tool in &input.tools {
        ns_meta
            .entry(tool.namespace.clone())
            .or_insert_with(|| NamespaceSummary {
                name: tool.namespace.clone(),
                description: None,
                offline_error: None,
            });
    }

    let mut namespace_order: Vec<String> = Vec::with_capacity(ns_meta.len());
    if ns_meta.contains_key("builtin") {
        namespace_order.push("builtin".to_string());
    }
    for name in ns_meta.keys() {
        if name != "builtin" {
            namespace_order.push(name.clone());
        }
    }

    // 2. Group tools by namespace and sort within each namespace by rendered char cost ascending,
    //    tie-breaking by `canonical_name` ascending.
    let mut tools_by_ns: BTreeMap<&str, Vec<&RenderedToolDeclaration>> = BTreeMap::new();
    for tool in &input.tools {
        tools_by_ns
            .entry(tool.namespace.as_str())
            .or_default()
            .push(tool);
    }
    for list in tools_by_ns.values_mut() {
        list.sort_by(|a, b| {
            a.signature
                .chars()
                .count()
                .cmp(&b.signature.chars().count())
                .then_with(|| a.canonical_name.cmp(&b.canonical_name))
        });
    }

    let has_upstream = namespace_order.iter().any(|ns| ns != "builtin");
    let include_call_tool_result = has_upstream
        || input
            .tools
            .iter()
            .any(|t| t.signature.contains("CallToolResult"));
    let show_ns_headers = namespace_order.len() > 1 || has_upstream;

    let budget_chars = input.inline_budget_tokens.saturating_mul(CHARS_PER_TOKEN);
    let mut inlined_counts: Vec<usize> = vec![0; namespace_order.len()];
    let mut exhausted: Vec<bool> = vec![false; namespace_order.len()];

    // 3. Fair round-robin admission: each pass tries to inline the next lowest-cost un-inlined
    //    tool from every namespace until no remaining tool in any namespace fits the budget.
    loop {
        let mut progressed = false;
        for (ns_idx, ns_name) in namespace_order.iter().enumerate() {
            if exhausted[ns_idx] {
                continue;
            }
            let ns_tools = tools_by_ns
                .get(ns_name.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let next_idx = inlined_counts[ns_idx];
            if next_idx >= ns_tools.len() {
                exhausted[ns_idx] = true;
                continue;
            }

            inlined_counts[ns_idx] += 1;
            let candidate = assemble_dts(
                &namespace_order,
                &ns_meta,
                &tools_by_ns,
                &inlined_counts,
                input.include_builtin_types,
                include_call_tool_result,
                show_ns_headers,
            );
            if candidate.chars().count() <= budget_chars {
                progressed = true;
            } else {
                inlined_counts[ns_idx] -= 1;
                exhausted[ns_idx] = true;
            }
        }
        if !progressed {
            break;
        }
    }

    let dts = assemble_dts(
        &namespace_order,
        &ns_meta,
        &tools_by_ns,
        &inlined_counts,
        input.include_builtin_types,
        include_call_tool_result,
        show_ns_headers,
    );

    let mut inlined_tools: Vec<String> = Vec::new();
    let mut deferred_tools: Vec<String> = Vec::new();
    let mut deferred_by_namespace: BTreeMap<String, usize> = BTreeMap::new();

    for (ns_idx, ns_name) in namespace_order.iter().enumerate() {
        let ns_tools = tools_by_ns
            .get(ns_name.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let count = inlined_counts[ns_idx];
        for tool in &ns_tools[..count] {
            inlined_tools.push(tool.canonical_name.clone());
        }
        let remaining = &ns_tools[count..];
        if !remaining.is_empty() {
            deferred_by_namespace.insert(ns_name.clone(), remaining.len());
            let mut rem_names: Vec<String> =
                remaining.iter().map(|t| t.canonical_name.clone()).collect();
            rem_names.sort();
            deferred_tools.extend(rem_names);
        }
    }

    let estimated_tokens = estimate_tokens(&dts);
    DynamicDtsOutput {
        dts,
        inlined_tools,
        deferred_tools,
        deferred_by_namespace,
        estimated_tokens,
    }
}

fn assemble_dts(
    namespace_order: &[String],
    ns_meta: &BTreeMap<String, NamespaceSummary>,
    tools_by_ns: &BTreeMap<&str, Vec<&RenderedToolDeclaration>>,
    inlined_counts: &[usize],
    include_builtin_types: bool,
    include_call_tool_result: bool,
    show_ns_headers: bool,
) -> String {
    let mut out = String::new();
    out.push_str(PRAGMA_HEADER);
    out.push('\n');

    if include_builtin_types {
        out.push_str(BUILTIN_RESULT_TYPES);
        out.push('\n');
    }

    if include_call_tool_result {
        out.push_str(CALL_TOOL_RESULT_TYPE);
        out.push('\n');
    }

    let total_inlined: usize = inlined_counts.iter().sum();
    if total_inlined == 0 {
        out.push_str("declare const tools: {};\n\n");
    } else {
        out.push_str("declare const tools: {\n");
        for (ns_idx, ns_name) in namespace_order.iter().enumerate() {
            let count = inlined_counts[ns_idx];
            if count == 0 {
                continue;
            }
            let ns_tools = tools_by_ns
                .get(ns_name.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if show_ns_headers {
                out.push_str(&format!("  // --- {ns_name} ---\n"));
            }
            for tool in &ns_tools[..count] {
                out.push_str(&tool.signature);
                out.push('\n');
            }
        }
        out.push_str("};\n\n");
    }

    // Build deferred / upstream / offline summary comment block when relevant.
    let mut deferred_parts: Vec<String> = Vec::new();
    let mut total_deferred = 0usize;
    let mut total_tools = 0usize;
    for (ns_idx, ns_name) in namespace_order.iter().enumerate() {
        let ns_len = tools_by_ns.get(ns_name.as_str()).map(Vec::len).unwrap_or(0);
        total_tools += ns_len;
        let rem = ns_len.saturating_sub(inlined_counts[ns_idx]);
        if rem > 0 {
            total_deferred += rem;
            deferred_parts.push(format!("{ns_name}: {rem}"));
        }
    }

    let offline_parts: Vec<String> = namespace_order
        .iter()
        .filter_map(|name| {
            let meta = ns_meta.get(name)?;
            let err = meta.offline_error.as_deref()?;
            let short_err = sanitize_short_inline_note(err, 100);
            Some(format!("{name} ({short_err})"))
        })
        .collect();

    let upstream_names: Vec<&str> = namespace_order
        .iter()
        .map(String::as_str)
        .filter(|ns| *ns != "builtin")
        .collect();

    let mut summary_lines: Vec<String> = Vec::new();
    if total_deferred > 0 {
        summary_lines.push(format!(
            "// Deferred tools (callable via tools.<name>(args)): {total_deferred} total ({})",
            deferred_parts.join(", ")
        ));
    } else if !upstream_names.is_empty() {
        summary_lines.push(format!(
            "// Upstream namespaces: {} (all {total_tools} tools inlined).",
            upstream_names.join(", ")
        ));
    }

    if !offline_parts.is_empty() {
        summary_lines.push(format!(
            "// Offline namespaces (retry lazily on call): {}",
            offline_parts.join(", ")
        ));
    }

    if !summary_lines.is_empty() {
        summary_lines.push(
            "// Use ALL_TOOLS, searchTools(query), describeTool(name), or describeNamespace(name) to inspect all callable tools."
                .to_string(),
        );
        for line in summary_lines {
            out.push_str(&line);
            out.push('\n');
        }
        out.push('\n');
    }

    out.push_str(CORE_HELPERS_AND_DISCOVERY_FOOTER);
    out
}

fn sanitize_short_inline_note(raw: &str, max_chars: usize) -> String {
    let single_line = raw
        .replace("\r\n", " ")
        .replace(['\n', '\r', '\u{2028}', '\u{2029}'], " ");
    let collapsed: Vec<&str> = single_line.split_whitespace().collect();
    let joined = collapsed.join(" ");
    if joined.chars().count() <= max_chars {
        joined
    } else if max_chars <= 3 {
        joined.chars().take(max_chars).collect()
    } else {
        let prefix: String = joined.chars().take(max_chars - 3).collect();
        format!("{prefix}...")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::declarations::{ToolDeclarationSpec, render_tool_declaration};
    use serde_json::json;

    fn make_tool(
        namespace: &str,
        name: &str,
        desc: Option<&str>,
        extra_fields: usize,
    ) -> RenderedToolDeclaration {
        let canonical = if namespace == "builtin" {
            name.to_string()
        } else {
            format!("{namespace}__{name}")
        };
        let mut props = serde_json::Map::new();
        for i in 0..extra_fields {
            props.insert(format!("arg_{i}"), json!({ "type": "string" }));
        }
        render_tool_declaration(&ToolDeclarationSpec {
            canonical_name: canonical,
            raw_name: name.to_string(),
            namespace: namespace.to_string(),
            description: desc.map(str::to_string),
            input_schema: json!({
                "type": "object",
                "properties": props
            }),
            output_schema: None,
            custom_return_type: None,
        })
    }

    #[test]
    fn estimate_tokens_matches_ceil_chars_div_4() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("你好世界"), 1);
        assert_eq!(estimate_tokens("你好世界!"), 2);
    }

    #[test]
    fn static_codemode_dts_retains_builtins_and_p2_discovery_globals() {
        assert!(CODEMODE_DTS.contains(
            "read(args: { path: string; offset?: number; limit?: number }): Promise<ReadResult>;"
        ));
        assert!(CODEMODE_DTS.contains("exit(): never;"));
        assert!(CODEMODE_DTS.contains("interface CallToolResult"));
        assert!(CODEMODE_DTS.contains("declare const ALL_TOOLS:"));
        assert!(CODEMODE_DTS.contains("declare function searchTools("));
        assert!(CODEMODE_DTS.contains("declare function describeTool("));
        assert!(CODEMODE_DTS.contains("declare function describeNamespace("));
    }

    #[test]
    fn fair_round_robin_budget_gives_both_large_and_small_namespaces_coverage_and_is_cache_stable()
    {
        // 25 tools in large namespace `alpha` (varying sizes), 3 tools in small namespace `zeta`.
        let mut tools = Vec::new();
        for i in 0..25 {
            tools.push(make_tool(
                "alpha",
                &format!("op_{i:02}"),
                Some("Alpha tool"),
                (i % 5) + 1,
            ));
        }
        for i in 0..3 {
            tools.push(make_tool(
                "zeta",
                &format!("cmd_{i:02}"),
                Some("Zeta tool"),
                i + 1,
            ));
        }

        let input = DynamicDtsInput {
            namespaces: vec![
                NamespaceSummary {
                    name: "zeta".to_string(),
                    description: Some("Small namespace".to_string()),
                    offline_error: None,
                },
                NamespaceSummary {
                    name: "alpha".to_string(),
                    description: Some("Large namespace".to_string()),
                    offline_error: None,
                },
            ],
            tools,
            include_builtin_types: false,
            inline_budget_tokens: 700,
        };

        let out1 = render_dynamic_dts(&input);
        let out2 = render_dynamic_dts(&input);

        // Prompt-Cache stability: byte-identical across repeated calls.
        assert_eq!(out1, out2);
        assert_eq!(out1.dts, out2.dts);

        // Strictly respects inline token budget.
        assert!(
            out1.estimated_tokens <= input.inline_budget_tokens,
            "estimated {} > budget {}",
            out1.estimated_tokens,
            input.inline_budget_tokens
        );
        assert_eq!(out1.estimated_tokens, estimate_tokens(&out1.dts));

        // Representative tools from BOTH namespaces are inlined!
        let inlined_alpha: Vec<&String> = out1
            .inlined_tools
            .iter()
            .filter(|n| n.starts_with("alpha__"))
            .collect();
        let inlined_zeta: Vec<&String> = out1
            .inlined_tools
            .iter()
            .filter(|n| n.starts_with("zeta__"))
            .collect();
        assert!(
            !inlined_alpha.is_empty(),
            "expected at least one alpha tool inlined: {:?}",
            out1.inlined_tools
        );
        assert!(
            !inlined_zeta.is_empty(),
            "expected at least one zeta tool inlined: {:?}",
            out1.inlined_tools
        );

        // Lowest-cost tool from each namespace was picked first (1-field ops).
        assert!(inlined_alpha.iter().any(|n| *n == "alpha__op_00"));
        assert!(inlined_zeta.iter().any(|n| *n == "zeta__cmd_00"));

        // Accounting: inlined + deferred == total 28 tools, and deferred_by_namespace matches.
        assert_eq!(out1.inlined_tools.len() + out1.deferred_tools.len(), 28);
        let sum_by_ns: usize = out1.deferred_by_namespace.values().sum();
        assert_eq!(sum_by_ns, out1.deferred_tools.len());
        assert!(
            !out1.deferred_tools.is_empty(),
            "expected some deferred tools under tight 700-token budget"
        );

        // Deferred summary and discovery pointers present in output.
        assert!(out1.dts.contains("Deferred tools"), "dts:\n{}", out1.dts);
        assert!(out1.dts.contains("ALL_TOOLS"));
        assert!(out1.dts.contains("searchTools(query)"));
        assert!(out1.dts.contains("describeTool(name)"));
        assert!(out1.dts.contains("describeNamespace(name)"));
    }

    #[test]
    fn orders_builtin_first_then_lexicographical_and_reports_offline_namespaces() {
        let input = DynamicDtsInput {
            namespaces: vec![
                NamespaceSummary {
                    name: "zebra".to_string(),
                    description: None,
                    offline_error: None,
                },
                NamespaceSummary {
                    name: "broken".to_string(),
                    description: None,
                    offline_error: Some("connection refused\non port 9999".to_string()),
                },
                NamespaceSummary {
                    name: "builtin".to_string(),
                    description: Some("Local primitives".to_string()),
                    offline_error: None,
                },
            ],
            tools: vec![
                make_tool("zebra", "run", None, 1),
                make_tool("builtin", "read", None, 1),
            ],
            include_builtin_types: true,
            inline_budget_tokens: DEFAULT_INLINE_BUDGET_TOKENS,
        };

        let out = render_dynamic_dts(&input);
        assert_eq!(out.inlined_tools, vec!["read", "zebra__run"]);
        assert!(out.deferred_tools.is_empty());
        assert!(out.deferred_by_namespace.is_empty());

        let pos_builtin = out.dts.find("// --- builtin ---").expect("builtin header");
        let pos_zebra = out.dts.find("// --- zebra ---").expect("zebra header");
        assert!(pos_builtin < pos_zebra);
        assert!(
            out.dts
                .contains("// Offline namespaces (retry lazily on call): broken (connection refused on port 9999)"),
            "dts:\n{}",
            out.dts
        );
        assert!(out.dts.contains("ReadResult"));
        assert!(out.dts.contains("CallToolResult"));
    }

    #[test]
    fn deterministic_regardless_of_input_tool_and_namespace_order() {
        let t1 = make_tool("beta", "b_tool", Some("B"), 1);
        let t2 = make_tool("alpha", "a_small", Some("A1"), 1);
        let t3 = make_tool("alpha", "a_big", Some("A2"), 4);

        let out_a = render_dynamic_dts(&DynamicDtsInput {
            namespaces: vec![
                NamespaceSummary {
                    name: "beta".to_string(),
                    description: None,
                    offline_error: None,
                },
                NamespaceSummary {
                    name: "alpha".to_string(),
                    description: None,
                    offline_error: None,
                },
            ],
            tools: vec![t1.clone(), t3.clone(), t2.clone()],
            include_builtin_types: false,
            inline_budget_tokens: DEFAULT_INLINE_BUDGET_TOKENS,
        });

        let out_b = render_dynamic_dts(&DynamicDtsInput {
            namespaces: vec![
                NamespaceSummary {
                    name: "alpha".to_string(),
                    description: None,
                    offline_error: None,
                },
                NamespaceSummary {
                    name: "beta".to_string(),
                    description: None,
                    offline_error: None,
                },
            ],
            tools: vec![t2, t1, t3],
            include_builtin_types: false,
            inline_budget_tokens: DEFAULT_INLINE_BUDGET_TOKENS,
        });

        assert_eq!(out_a, out_b);
    }

    #[test]
    fn handles_zero_budget_and_empty_tools_gracefully() {
        let out_empty = render_dynamic_dts(&DynamicDtsInput {
            namespaces: vec![],
            tools: vec![],
            include_builtin_types: false,
            inline_budget_tokens: DEFAULT_INLINE_BUDGET_TOKENS,
        });
        assert!(out_empty.dts.contains("declare const tools: {};"));
        assert!(out_empty.inlined_tools.is_empty());
        assert!(out_empty.deferred_tools.is_empty());

        let out_zero = render_dynamic_dts(&DynamicDtsInput {
            namespaces: vec![],
            tools: vec![make_tool("alpha", "ping", None, 0)],
            include_builtin_types: false,
            inline_budget_tokens: 0,
        });
        assert!(out_zero.inlined_tools.is_empty());
        assert_eq!(out_zero.deferred_tools, vec!["alpha__ping"]);
        assert_eq!(out_zero.deferred_by_namespace.get("alpha"), Some(&1));
        assert!(out_zero.dts.contains("declare const tools: {};"));
    }

    #[test]
    fn static_and_dynamic_dts_parse_as_valid_typescript_dts() {
        use oxc_allocator::Allocator;
        use oxc_parser::Parser;
        use oxc_span::SourceType;

        let allocator = Allocator::default();
        let parsed_static = Parser::new(&allocator, CODEMODE_DTS, SourceType::d_ts()).parse();
        assert!(
            parsed_static.diagnostics.is_empty(),
            "static CODEMODE_DTS parse errors: {:?}",
            parsed_static.diagnostics
        );

        let mut tools = Vec::new();
        for i in 0..10 {
            tools.push(make_tool("alpha", &format!("t{i}"), Some("Alpha"), 2));
        }
        tools.push(make_tool("beta", "b0", Some("Beta"), 1));

        let dynamic = render_dynamic_dts(&DynamicDtsInput {
            namespaces: vec![
                NamespaceSummary {
                    name: "alpha".to_string(),
                    description: Some("Alpha server".to_string()),
                    offline_error: None,
                },
                NamespaceSummary {
                    name: "beta".to_string(),
                    description: Some("Beta server".to_string()),
                    offline_error: None,
                },
                NamespaceSummary {
                    name: "down".to_string(),
                    description: None,
                    offline_error: Some("timed out after 5000ms".to_string()),
                },
            ],
            tools,
            include_builtin_types: true,
            inline_budget_tokens: 750,
        });

        let parsed_dyn = Parser::new(&allocator, &dynamic.dts, SourceType::d_ts()).parse();
        assert!(
            parsed_dyn.diagnostics.is_empty(),
            "dynamic dts parse errors: {:?}\ndts:\n{}",
            parsed_dyn.diagnostics,
            dynamic.dts
        );
    }
}
