use std::collections::HashSet;

use serde_json::{Map, Value};

/// Maximum rendered character length for a single tool declaration inside `declare const tools`.
pub const MAX_TOOL_DECL_CHARS: usize = 16_000;

/// Maximum number of local `$ref` expansions performed while compiling a single schema.
pub const MAX_REF_EXPANSIONS: usize = 64;

/// Maximum recursion depth while compiling nested JSON Schemas.
pub const MAX_SCHEMA_DEPTH: usize = 24;

/// Options controlling JSON Schema -> TypeScript declaration rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderOptions {
    pub include_descriptions: bool,
    pub include_constraint_tags: bool,
    pub max_depth: usize,
    pub max_ref_expansions: usize,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            include_descriptions: true,
            include_constraint_tags: true,
            max_depth: MAX_SCHEMA_DEPTH,
            max_ref_expansions: MAX_REF_EXPANSIONS,
        }
    }
}

/// Input specification describing a single built-in or upstream MCP tool to render.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDeclarationSpec {
    pub canonical_name: String,
    pub raw_name: String,
    pub namespace: String,
    pub description: Option<String>,
    pub input_schema: Value,
    pub output_schema: Option<Value>,
    pub custom_return_type: Option<String>,
}

/// Ergonomic alias for [`ToolDeclarationSpec`].
pub type ToolDeclarationInput = ToolDeclarationSpec;

/// Pre-rendered TypeScript declaration artifacts for a single tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedToolDeclaration {
    pub canonical_name: String,
    pub namespace: String,
    /// Rendered member declaration for `declare const tools: { ... }` (2-space indented,
    /// including `//` description & constraint tags, guaranteed `<= MAX_TOOL_DECL_CHARS`).
    pub signature: String,
    /// Concise single-line summary for `ALL_TOOLS` and `searchTools` results.
    pub compact_summary: String,
    /// Full documentation (namespace, description, and `.d.ts` signature) for `describeTool`.
    pub full_doc: String,
    /// Character count of `signature` (`signature.chars().count()`).
    pub char_len: usize,
    /// `true` if the `16_000`-char guard stripped constraint tags or degraded schemas to `unknown`.
    pub degraded: bool,
}

/// Compiles a JSON Schema node into a TypeScript type expression.
pub fn schema_to_ts(schema: &Value, root: &Value, options: RenderOptions) -> String {
    let mut state = RenderState::new(root, options);
    render_schema(schema, &mut state, 0)
}

/// Compiles a [`ToolDeclarationSpec`] into its bounded `.d.ts` member signature, compact summary,
/// and full `describeTool` documentation.
pub fn render_tool_declaration(spec: &ToolDeclarationSpec) -> RenderedToolDeclaration {
    let full_opts = RenderOptions::default();
    let stripped_opts = RenderOptions {
        include_constraint_tags: false,
        ..full_opts
    };

    let (signature, degraded) = render_bounded_signature(spec, full_opts, stripped_opts);
    let char_len = signature.chars().count();
    let compact_summary = build_compact_summary(spec);
    let full_doc = build_full_doc(spec, &signature);

    RenderedToolDeclaration {
        canonical_name: spec.canonical_name.clone(),
        namespace: spec.namespace.clone(),
        signature,
        compact_summary,
        full_doc,
        char_len,
        degraded,
    }
}

/// Returns `true` if `key` can be emitted unquoted as a TypeScript object/method property name.
pub fn is_valid_ts_identifier(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// Formats an object property key, quoting it as a JSON string literal when not a valid identifier.
pub fn format_property_key(key: &str) -> String {
    if is_valid_ts_identifier(key) {
        key.to_string()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| format!("{key:?}"))
    }
}

fn render_bounded_signature(
    spec: &ToolDeclarationSpec,
    full_opts: RenderOptions,
    stripped_opts: RenderOptions,
) -> (String, bool) {
    // Step 1: Full render with descriptions + constraint tags.
    let step1 = render_signature_attempt(spec, full_opts, false, false, None);
    if step1.chars().count() <= MAX_TOOL_DECL_CHARS {
        return (step1, false);
    }

    // Step 2: Re-render with constraint tags stripped.
    let step2 = render_signature_attempt(spec, stripped_opts, false, false, None);
    if step2.chars().count() <= MAX_TOOL_DECL_CHARS {
        return (step2, true);
    }

    // Step 3: Degrade oversized args and/or output schema to `unknown`.
    let args_len = render_args_type(&spec.input_schema, stripped_opts, 2)
        .chars()
        .count();
    let ret_len = spec
        .output_schema
        .as_ref()
        .filter(|_| spec.custom_return_type.is_none())
        .map(|s| render_schema_at(s, s, stripped_opts, 2).chars().count())
        .unwrap_or(0);

    if args_len >= ret_len {
        let degraded_args = render_signature_attempt(spec, stripped_opts, true, false, None);
        if degraded_args.chars().count() <= MAX_TOOL_DECL_CHARS {
            return (degraded_args, true);
        }
    } else {
        let degraded_ret = render_signature_attempt(spec, stripped_opts, false, true, None);
        if degraded_ret.chars().count() <= MAX_TOOL_DECL_CHARS {
            return (degraded_ret, true);
        }
    }

    let degraded_both = render_signature_attempt(spec, stripped_opts, true, true, None);
    if degraded_both.chars().count() <= MAX_TOOL_DECL_CHARS {
        return (degraded_both, true);
    }

    // Final safety clamp: truncate an extraordinarily long tool description so the 16k invariant
    // always holds while remaining valid TypeScript.
    let bare_method = render_signature_attempt(spec, stripped_opts, true, true, Some(0));
    let bare_chars = bare_method.chars().count();
    if bare_chars >= MAX_TOOL_DECL_CHARS {
        // Extreme fallback when even canonical_name + return type is huge.
        let minimal = format!(
            "  {}(args?: unknown): Promise<unknown>;",
            format_property_key(&spec.canonical_name)
        );
        return (minimal, true);
    }

    let remaining_for_desc = MAX_TOOL_DECL_CHARS.saturating_sub(bare_chars + 16);
    let clamped =
        render_signature_attempt(spec, stripped_opts, true, true, Some(remaining_for_desc));
    if clamped.chars().count() <= MAX_TOOL_DECL_CHARS {
        (clamped, true)
    } else {
        (bare_method, true)
    }
}

fn render_signature_attempt(
    spec: &ToolDeclarationSpec,
    options: RenderOptions,
    degrade_args: bool,
    degrade_return: bool,
    max_desc_chars: Option<usize>,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    let indent = "  ";

    let raw_desc = spec.description.as_deref().or_else(|| {
        spec.input_schema
            .as_object()
            .and_then(|o| o.get("description"))
            .and_then(Value::as_str)
    });

    if options.include_descriptions
        && let Some(desc) = raw_desc
    {
        match max_desc_chars {
            Some(0) => {}
            Some(limit) => {
                let truncated = truncate_chars_with_ellipsis(desc.trim(), limit);
                push_comment_lines(&mut lines, indent, &truncated);
            }
            None => push_comment_lines(&mut lines, indent, desc),
        }
    }

    if options.include_constraint_tags {
        let top_tags = collect_constraint_tags(&spec.input_schema, &spec.input_schema);
        if !top_tags.is_empty() {
            lines.push(format!("{indent}// {}", top_tags.join(" ")));
        }
    }

    let args_optional = is_args_optional(&spec.input_schema, &spec.input_schema);
    let args_ts = if degrade_args {
        "unknown".to_string()
    } else {
        render_args_type(&spec.input_schema, options, 2)
    };

    let return_ts = if let Some(custom) = &spec.custom_return_type {
        format!("Promise<{custom}>")
    } else if let Some(output_schema) = &spec.output_schema {
        if degrade_return {
            "Promise<unknown>".to_string()
        } else {
            let compiled = render_schema_at(output_schema, output_schema, options, 2);
            format!("Promise<{compiled}>")
        }
    } else {
        "Promise<CallToolResult>".to_string()
    };

    let method_name = format_property_key(&spec.canonical_name);
    let param_sig = if args_optional {
        format!("args?: {args_ts}")
    } else {
        format!("args: {args_ts}")
    };
    lines.push(format!("{indent}{method_name}({param_sig}): {return_ts};"));

    lines.join("\n")
}

fn render_args_type(input_schema: &Value, options: RenderOptions, indent: usize) -> String {
    if let Some(obj) = input_schema.as_object()
        && obj.is_empty()
    {
        return "Record<string, unknown>".to_string();
    }
    render_schema_at(input_schema, input_schema, options, indent)
}

fn render_schema_at(schema: &Value, root: &Value, options: RenderOptions, indent: usize) -> String {
    let mut state = RenderState::new(root, options);
    render_schema(schema, &mut state, indent)
}

fn is_args_optional(schema: &Value, root: &Value) -> bool {
    let mut visited = HashSet::new();
    let mut current = schema;
    while let Some(ref_str) = current
        .as_object()
        .and_then(|o| o.get("$ref"))
        .and_then(Value::as_str)
    {
        if !visited.insert(ref_str.to_string()) {
            return true;
        }
        match resolve_local_ref(root, ref_str) {
            Some(target) => current = target,
            None => return true,
        }
    }

    let Some(obj) = current.as_object() else {
        return true;
    };

    if obj.contains_key("allOf") || obj.contains_key("anyOf") || obj.contains_key("oneOf") {
        // Conservatively require args when combinators could require fields.
        if let Some(req) = obj.get("required").and_then(Value::as_array)
            && !req.is_empty()
        {
            return false;
        }
        return false;
    }

    let has_required = obj
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|arr| !arr.is_empty());
    if has_required {
        return false;
    }

    // Object with no required properties (or empty schema) can be omitted.
    match obj.get("type") {
        None => !obj.contains_key("const") && !obj.contains_key("enum"),
        Some(Value::String(t)) => t == "object",
        Some(Value::Array(types)) => types.iter().any(|v| v.as_str() == Some("object")),
        _ => true,
    }
}

fn build_compact_summary(spec: &ToolDeclarationSpec) -> String {
    let desc_first = spec
        .description
        .as_deref()
        .and_then(|d| {
            d.lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(|line| truncate_chars_with_ellipsis(line, 140))
        })
        .unwrap_or_default();

    let params_preview = build_compact_params_preview(&spec.input_schema, &spec.input_schema);
    let ret_preview = if let Some(custom) = &spec.custom_return_type {
        format!("Promise<{custom}>")
    } else if spec.output_schema.is_some() {
        "Promise<StructuredOutput>".to_string()
    } else {
        "Promise<CallToolResult>".to_string()
    };

    if desc_first.is_empty() {
        format!("{params_preview} -> {ret_preview}")
    } else {
        format!("{desc_first} | {params_preview} -> {ret_preview}")
    }
}

fn build_compact_params_preview(schema: &Value, root: &Value) -> String {
    let resolved = follow_refs_shallow(schema, root);
    let Some(obj) = resolved.as_object() else {
        return "args?: unknown".to_string();
    };
    let Some(props) = obj.get("properties").and_then(Value::as_object) else {
        return if is_args_optional(schema, root) {
            "args?: Record<string, unknown>".to_string()
        } else {
            "args: unknown".to_string()
        };
    };
    if props.is_empty() {
        return "args?: {}".to_string();
    }

    let required: HashSet<&str> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort();

    let max_shown = 8usize;
    let mut parts: Vec<String> = Vec::with_capacity(keys.len().min(max_shown) + 1);
    for key in keys.iter().take(max_shown) {
        let formatted = format_property_key(key);
        if required.contains(key.as_str()) {
            parts.push(formatted);
        } else {
            parts.push(format!("{formatted}?"));
        }
    }
    if keys.len() > max_shown {
        parts.push(format!("...+{} more", keys.len() - max_shown));
    }

    format!("args: {{ {} }}", parts.join(", "))
}

fn build_full_doc(spec: &ToolDeclarationSpec, signature: &str) -> String {
    let mut out = String::new();
    out.push_str(&format!("Tool: {}\n", spec.canonical_name));
    out.push_str(&format!("Namespace: {}\n", spec.namespace));
    if spec.raw_name != spec.canonical_name {
        out.push_str(&format!("Raw name: {}\n", spec.raw_name));
    }
    if let Some(desc) = spec
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str(&format!("Description: {desc}\n"));
    }
    out.push_str("\n```ts\ndeclare const tools: {\n");
    out.push_str(signature);
    out.push_str("\n};\n```");
    out
}

struct RenderState<'a> {
    root: &'a Value,
    options: RenderOptions,
    depth: usize,
    ref_expansions: usize,
    active_refs: Vec<String>,
}

impl<'a> RenderState<'a> {
    fn new(root: &'a Value, options: RenderOptions) -> Self {
        Self {
            root,
            options,
            depth: 0,
            ref_expansions: 0,
            active_refs: Vec::new(),
        }
    }
}

fn render_schema(schema: &Value, state: &mut RenderState<'_>, indent: usize) -> String {
    if state.depth >= state.options.max_depth {
        return "unknown".to_string();
    }

    match schema {
        Value::Bool(true) => return "unknown".to_string(),
        Value::Bool(false) => return "never".to_string(),
        Value::Object(_) => {}
        _ => return "unknown".to_string(),
    }

    let obj = schema.as_object().expect("checked above");
    state.depth += 1;
    let rendered = render_schema_object(obj, state, indent);
    state.depth -= 1;
    rendered
}

fn render_schema_object(
    obj: &Map<String, Value>,
    state: &mut RenderState<'_>,
    indent: usize,
) -> String {
    // 1. Local `$ref` expansion with cycle detection & expansion cap.
    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        let ref_ts = expand_ref(ref_str, state, indent);
        if has_sibling_structural_keywords(obj) {
            let mut stripped = obj.clone();
            stripped.remove("$ref");
            let sibling_ts = render_schema_object(&stripped, state, indent);
            return join_intersection(vec![ref_ts, sibling_ts]);
        }
        return ref_ts;
    }

    // 2. `const` literal takes precedence over looser `type` declarations.
    if let Some(const_val) = obj.get("const") {
        return json_value_to_ts_literal(const_val);
    }

    // 3. `enum` union takes precedence over looser `type` declarations.
    if let Some(enum_arr) = obj.get("enum").and_then(Value::as_array) {
        if enum_arr.is_empty() {
            return "never".to_string();
        }
        let variants: Vec<String> = enum_arr.iter().map(json_value_to_ts_literal).collect();
        return join_union(variants);
    }

    // 4. Combinators (`allOf`, `anyOf`, `oneOf`) plus optional base structural facets.
    let has_combinators =
        obj.contains_key("allOf") || obj.contains_key("anyOf") || obj.contains_key("oneOf");

    let mut intersection_parts: Vec<String> = Vec::new();

    // Include base type/object/array facets when either no combinators exist or concrete
    // structural constraints (`properties`, `additionalProperties`, `items`, `prefixItems`) are
    // also defined on this node.
    let has_concrete_structure = obj.contains_key("properties")
        || obj.contains_key("additionalProperties")
        || obj.contains_key("items")
        || obj.contains_key("prefixItems");

    if (!has_combinators || has_concrete_structure)
        && let Some(base) = render_base_type(obj, state, indent)
    {
        intersection_parts.push(base);
    }

    if let Some(all_of) = obj.get("allOf").and_then(Value::as_array) {
        for sub in all_of {
            intersection_parts.push(render_schema(sub, state, indent));
        }
    }

    if let Some(any_of) = obj.get("anyOf").and_then(Value::as_array) {
        let branches: Vec<String> = any_of
            .iter()
            .map(|sub| render_schema(sub, state, indent))
            .collect();
        intersection_parts.push(if branches.is_empty() {
            "never".to_string()
        } else {
            join_union(branches)
        });
    }

    if let Some(one_of) = obj.get("oneOf").and_then(Value::as_array) {
        let branches: Vec<String> = one_of
            .iter()
            .map(|sub| render_schema(sub, state, indent))
            .collect();
        intersection_parts.push(if branches.is_empty() {
            "never".to_string()
        } else {
            join_union(branches)
        });
    }

    if intersection_parts.is_empty() {
        "unknown".to_string()
    } else {
        join_intersection(intersection_parts)
    }
}

fn expand_ref(ref_str: &str, state: &mut RenderState<'_>, indent: usize) -> String {
    if state.active_refs.iter().any(|active| active == ref_str) {
        return if state.options.include_descriptions {
            "unknown /* circular $ref */".to_string()
        } else {
            "unknown".to_string()
        };
    }

    if state.ref_expansions >= state.options.max_ref_expansions {
        return "unknown".to_string();
    }

    let Some(target) = resolve_local_ref(state.root, ref_str) else {
        return "unknown".to_string();
    };

    state.ref_expansions += 1;
    state.active_refs.push(ref_str.to_string());
    let rendered = render_schema(target, state, indent);
    state.active_refs.pop();
    rendered
}

fn has_sibling_structural_keywords(obj: &Map<String, Value>) -> bool {
    const STRUCTURAL_KEYS: &[&str] = &[
        "const",
        "enum",
        "properties",
        "additionalProperties",
        "items",
        "prefixItems",
        "allOf",
        "anyOf",
        "oneOf",
    ];
    STRUCTURAL_KEYS.iter().any(|k| obj.contains_key(*k))
}

fn render_base_type(
    obj: &Map<String, Value>,
    state: &mut RenderState<'_>,
    indent: usize,
) -> Option<String> {
    if let Some(type_val) = obj.get("type") {
        match type_val {
            Value::String(t) => return Some(render_named_type(t, obj, state, indent)),
            Value::Array(types) => {
                if types.is_empty() {
                    return Some("unknown".to_string());
                }
                let variants: Vec<String> = types
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|t| render_named_type(t, obj, state, indent))
                    .collect();
                if variants.is_empty() {
                    return Some("unknown".to_string());
                }
                return Some(join_union(variants));
            }
            _ => return Some("unknown".to_string()),
        }
    }

    // Infer type from structural keywords when `type` is omitted.
    if obj.contains_key("properties")
        || obj.contains_key("additionalProperties")
        || obj.contains_key("required")
    {
        return Some(render_object(obj, state, indent));
    }

    if obj.contains_key("items") || obj.contains_key("prefixItems") {
        return Some(render_array(obj, state, indent));
    }

    None
}

fn render_named_type(
    type_name: &str,
    obj: &Map<String, Value>,
    state: &mut RenderState<'_>,
    indent: usize,
) -> String {
    match type_name {
        "string" => "string".to_string(),
        "number" | "integer" => "number".to_string(),
        "boolean" => "boolean".to_string(),
        "null" => "null".to_string(),
        "array" => render_array(obj, state, indent),
        "object" => render_object(obj, state, indent),
        _ => "unknown".to_string(),
    }
}

fn render_array(obj: &Map<String, Value>, state: &mut RenderState<'_>, indent: usize) -> String {
    // Draft 2020-12 tuple: `prefixItems: [A, B]` + optional rest `items`.
    if let Some(prefix_items) = obj.get("prefixItems").and_then(Value::as_array) {
        let mut elems: Vec<String> = prefix_items
            .iter()
            .map(|item| render_schema(item, state, indent))
            .collect();
        match obj.get("items") {
            Some(Value::Bool(true)) => elems.push("...unknown[]".to_string()),
            Some(Value::Bool(false)) | None => {}
            Some(rest_schema) => {
                let rest_ts = render_schema(rest_schema, state, indent);
                elems.push(format!("...{}", wrap_array_type(&rest_ts)));
            }
        }
        return format!("[{}]", elems.join(", "));
    }

    match obj.get("items") {
        // Draft 4/7 tuple: array-valued `items: [A, B]` + optional `additionalItems`.
        Some(Value::Array(tuple_items)) => {
            let mut elems: Vec<String> = tuple_items
                .iter()
                .map(|item| render_schema(item, state, indent))
                .collect();
            match obj.get("additionalItems") {
                Some(Value::Bool(true)) => elems.push("...unknown[]".to_string()),
                Some(Value::Bool(false)) | None => {}
                Some(rest_schema) => {
                    let rest_ts = render_schema(rest_schema, state, indent);
                    elems.push(format!("...{}", wrap_array_type(&rest_ts)));
                }
            }
            format!("[{}]", elems.join(", "))
        }
        Some(Value::Bool(false)) => "never[]".to_string(),
        Some(Value::Bool(true)) | None => "unknown[]".to_string(),
        Some(item_schema) => {
            let elem_ts = render_schema(item_schema, state, indent);
            wrap_array_type(&elem_ts)
        }
    }
}

fn wrap_array_type(elem_ts: &str) -> String {
    if is_simple_array_element(elem_ts) {
        format!("{elem_ts}[]")
    } else {
        format!("Array<{elem_ts}>")
    }
}

fn is_simple_array_element(elem_ts: &str) -> bool {
    if elem_ts.is_empty() {
        return false;
    }
    let stripped = elem_ts.trim_end_matches("[]");
    !stripped.is_empty()
        && stripped
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn render_object(obj: &Map<String, Value>, state: &mut RenderState<'_>, indent: usize) -> String {
    let props = obj.get("properties").and_then(Value::as_object);
    let additional = obj.get("additionalProperties");

    let has_props = props.is_some_and(|p| !p.is_empty());
    if !has_props {
        return match additional {
            Some(Value::Bool(true)) => "Record<string, unknown>".to_string(),
            Some(Value::Bool(false)) => "{}".to_string(),
            Some(schema_val) => {
                let val_ts = render_schema(schema_val, state, indent);
                format!("Record<string, {val_ts}>")
            }
            None => {
                if props.is_some() {
                    "{}".to_string()
                } else {
                    "Record<string, unknown>".to_string()
                }
            }
        };
    }

    let props = props.expect("checked non-empty");
    let required: HashSet<&str> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort();

    let child_indent = indent + 2;
    let child_pad = " ".repeat(child_indent);
    let close_pad = " ".repeat(indent);

    struct RenderedProp {
        comments: Vec<String>,
        field_line: String,
    }

    let mut rendered_props: Vec<RenderedProp> = Vec::with_capacity(keys.len());
    let mut any_comments = false;
    let mut any_multiline_value = false;

    for key in keys {
        let prop_schema = &props[key];
        let mut comments: Vec<String> = Vec::new();

        if state.options.include_descriptions
            && let Some(desc) = extract_description(prop_schema, state.root)
        {
            push_comment_lines(&mut comments, &child_pad, desc);
        }

        if state.options.include_constraint_tags {
            let tags = collect_constraint_tags(prop_schema, state.root);
            if !tags.is_empty() {
                comments.push(format!("{child_pad}// {}", tags.join(" ")));
            }
        }

        if !comments.is_empty() {
            any_comments = true;
        }

        let prop_ts = render_schema(prop_schema, state, child_indent);
        if prop_ts.contains('\n') {
            any_multiline_value = true;
        }

        let key_str = format_property_key(key);
        let opt = if required.contains(key.as_str()) {
            ""
        } else {
            "?"
        };
        rendered_props.push(RenderedProp {
            comments,
            field_line: format!("{key_str}{opt}: {prop_ts};"),
        });
    }

    let index_sig: Option<String> = match additional {
        Some(Value::Bool(true)) => Some("[key: string]: unknown;".to_string()),
        Some(Value::Bool(false)) | None => None,
        Some(schema_val) => {
            let val_ts = render_schema(schema_val, state, child_indent);
            if val_ts.contains('\n') {
                any_multiline_value = true;
            }
            Some(format!("[key: string]: {val_ts};"))
        }
    };

    // Prefer compact single-line format when there are no comments, no nested multi-line types,
    // and the inline rendering is short.
    if !any_comments && !any_multiline_value {
        let mut inline_parts: Vec<&str> = rendered_props
            .iter()
            .map(|p| p.field_line.as_str())
            .collect();
        if let Some(ref idx) = index_sig {
            inline_parts.push(idx.as_str());
        }
        let candidate = format!("{{ {} }}", inline_parts.join(" "));
        if candidate.chars().count() <= 100 {
            return candidate;
        }
    }

    let mut lines: Vec<String> = Vec::new();
    lines.push("{".to_string());
    for prop in rendered_props {
        lines.extend(prop.comments);
        lines.push(format!("{child_pad}{}", prop.field_line));
    }
    if let Some(idx) = index_sig {
        lines.push(format!("{child_pad}{idx}"));
    }
    lines.push(format!("{close_pad}}}"));
    lines.join("\n")
}

fn extract_description<'a>(schema: &'a Value, root: &'a Value) -> Option<&'a str> {
    let obj = schema.as_object()?;
    if let Some(desc) = obj.get("description").and_then(Value::as_str)
        && !desc.trim().is_empty()
    {
        return Some(desc);
    }
    let target = follow_refs_shallow(schema, root);
    if !std::ptr::eq(target, schema)
        && let Some(desc) = target
            .as_object()
            .and_then(|o| o.get("description"))
            .and_then(Value::as_str)
        && !desc.trim().is_empty()
    {
        return Some(desc);
    }
    None
}

fn collect_constraint_tags(schema: &Value, root: &Value) -> Vec<String> {
    let Some(obj) = schema.as_object() else {
        return Vec::new();
    };

    let mut tags: Vec<String> = Vec::new();

    // If this node is a `$ref` chain, merge tags from the resolved target (overridden by local keys).
    let target = follow_refs_shallow(schema, root);
    let target_obj = if std::ptr::eq(target, schema) {
        None
    } else {
        target.as_object()
    };

    let is_integer = schema_is_integer(obj) || target_obj.is_some_and(schema_is_integer);
    if is_integer {
        tags.push("@integer".to_string());
    }

    if let Some(min_val) = obj
        .get("minimum")
        .or_else(|| target_obj.and_then(|t| t.get("minimum")))
        .filter(|v| v.is_number())
    {
        tags.push(format!("@minimum {min_val}"));
    }

    if let Some(max_val) = obj
        .get("maximum")
        .or_else(|| target_obj.and_then(|t| t.get("maximum")))
        .filter(|v| v.is_number())
    {
        tags.push(format!("@maximum {max_val}"));
    }

    if let Some(pattern) = obj
        .get("pattern")
        .or_else(|| target_obj.and_then(|t| t.get("pattern")))
        .and_then(Value::as_str)
    {
        tags.push(format!("@pattern {}", sanitize_single_line(pattern)));
    }

    if let Some(default_val) = obj
        .get("default")
        .or_else(|| target_obj.and_then(|t| t.get("default")))
    {
        let encoded =
            serde_json::to_string(default_val).unwrap_or_else(|_| default_val.to_string());
        tags.push(format!("@default {}", sanitize_single_line(&encoded)));
    }

    let is_deprecated = obj.get("deprecated").and_then(Value::as_bool) == Some(true)
        || target_obj
            .and_then(|t| t.get("deprecated"))
            .and_then(Value::as_bool)
            == Some(true);
    if is_deprecated {
        tags.push("@deprecated".to_string());
    }

    tags
}

fn schema_is_integer(obj: &Map<String, Value>) -> bool {
    match obj.get("type") {
        Some(Value::String(t)) => t == "integer",
        Some(Value::Array(arr)) => arr.iter().any(|v| v.as_str() == Some("integer")),
        _ => false,
    }
}

fn push_comment_lines(out: &mut Vec<String>, indent: &str, text: &str) {
    let normalized = text
        .replace("\r\n", "\n")
        .replace(['\r', '\u{2028}', '\u{2029}'], "\n");

    let lines: Vec<&str> = normalized.split('\n').collect();
    let start = lines.iter().position(|l| !l.trim().is_empty());
    let end = lines.iter().rposition(|l| !l.trim().is_empty());

    let (Some(start), Some(end)) = (start, end) else {
        return;
    };

    for line in &lines[start..=end] {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            out.push(format!("{indent}//"));
        } else {
            out.push(format!("{indent}// {trimmed}"));
        }
    }
}

fn sanitize_single_line(text: &str) -> String {
    text.replace("\r\n", "\\n")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn truncate_chars_with_ellipsis(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let prefix: String = text.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}

fn follow_refs_shallow<'a>(schema: &'a Value, root: &'a Value) -> &'a Value {
    let mut visited = HashSet::new();
    let mut current = schema;
    while let Some(ref_str) = current
        .as_object()
        .and_then(|o| o.get("$ref"))
        .and_then(Value::as_str)
    {
        if !visited.insert(ref_str.to_string()) {
            break;
        }
        match resolve_local_ref(root, ref_str) {
            Some(target) => current = target,
            None => break,
        }
    }
    current
}

/// Resolves a local JSON Pointer (`#` or `#/...`) against `root` per RFC 6901.
pub fn resolve_local_ref<'a>(root: &'a Value, pointer: &str) -> Option<&'a Value> {
    if pointer == "#" {
        return Some(root);
    }
    let rest = pointer.strip_prefix("#/")?;
    let mut current = root;
    for raw_seg in rest.split('/') {
        let decoded = percent_decode(raw_seg);
        let segment = unescape_json_pointer_segment(&decoded);
        match current {
            Value::Object(map) => {
                current = map.get(&segment)?;
            }
            Value::Array(arr) => {
                let idx: usize = segment.parse().ok()?;
                current = arr.get(idx)?;
            }
            _ => return None,
        }
    }
    Some(current)
}

fn unescape_json_pointer_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    let mut chars = segment.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '~' {
            match chars.peek() {
                Some('1') => {
                    chars.next();
                    out.push('/');
                }
                Some('0') => {
                    chars.next();
                    out.push('~');
                }
                _ => out.push('~'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn json_value_to_ts_literal(val: &Value) -> String {
    match val {
        Value::Null => "null".to_string(),
        Value::Bool(b) => {
            if *b {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            let escaped = serde_json::to_string(s).unwrap_or_else(|_| format!("{s:?}"));
            escaped
                .replace('\u{2028}', "\\u2028")
                .replace('\u{2029}', "\\u2029")
        }
        Value::Array(arr) => {
            let elems: Vec<String> = arr.iter().map(json_value_to_ts_literal).collect();
            format!("[{}]", elems.join(", "))
        }
        Value::Object(map) => {
            if map.is_empty() {
                return "{}".to_string();
            }
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by_key(|(k, _)| *k);
            let fields: Vec<String> = entries
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}: {}",
                        format_property_key(k),
                        json_value_to_ts_literal(v)
                    )
                })
                .collect();
            format!("{{ {} }}", fields.join("; "))
        }
    }
}

fn join_union(parts: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for part in parts {
        if !unique.contains(&part) {
            unique.push(part);
        }
    }
    if unique.is_empty() {
        return "never".to_string();
    }
    if unique.len() == 1 {
        return unique.into_iter().next().unwrap();
    }
    unique
        .into_iter()
        .map(|p| {
            if has_top_level_operator(&p, '&') {
                format!("({p})")
            } else {
                p
            }
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn join_intersection(parts: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for part in parts {
        if !unique.contains(&part) {
            unique.push(part);
        }
    }
    // Drop redundant `unknown` when more specific intersection members exist.
    if unique.len() > 1 {
        let filtered: Vec<String> = unique.iter().filter(|p| *p != "unknown").cloned().collect();
        if !filtered.is_empty() {
            unique = filtered;
        }
    }
    if unique.is_empty() {
        return "unknown".to_string();
    }
    if unique.len() == 1 {
        return unique.into_iter().next().unwrap();
    }
    unique
        .into_iter()
        .map(|p| {
            if has_top_level_operator(&p, '|') {
                format!("({p})")
            } else {
                p
            }
        })
        .collect::<Vec<_>>()
        .join(" & ")
}

fn has_top_level_operator(ts: &str, target: char) -> bool {
    let bytes = ts.as_bytes();
    let mut i = 0usize;
    let mut brace_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut angle_depth = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'"' | b'\'' => {
                let quote = b;
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if bytes[i] == quote {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                i += 2;
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                    i += 1;
                }
                i = (i + 2).min(bytes.len());
                continue;
            }
            b'{' => brace_depth += 1,
            b'}' => brace_depth = brace_depth.saturating_sub(1),
            b'[' => bracket_depth += 1,
            b']' => bracket_depth = bracket_depth.saturating_sub(1),
            b'(' => paren_depth += 1,
            b')' => paren_depth = paren_depth.saturating_sub(1),
            b'<' => angle_depth += 1,
            b'>' => angle_depth = angle_depth.saturating_sub(1),
            _ => {
                if brace_depth == 0
                    && bracket_depth == 0
                    && paren_depth == 0
                    && angle_depth == 0
                    && b as char == target
                {
                    return true;
                }
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn compiles_primitives_nullable_const_and_enum() {
        let opts = RenderOptions::default();

        assert_eq!(
            schema_to_ts(&json!({ "type": "string" }), &json!({}), opts),
            "string"
        );
        assert_eq!(
            schema_to_ts(&json!({ "type": "number" }), &json!({}), opts),
            "number"
        );
        assert_eq!(
            schema_to_ts(&json!({ "type": "integer" }), &json!({}), opts),
            "number"
        );
        assert_eq!(
            schema_to_ts(&json!({ "type": "boolean" }), &json!({}), opts),
            "boolean"
        );
        assert_eq!(
            schema_to_ts(&json!({ "type": "null" }), &json!({}), opts),
            "null"
        );
        assert_eq!(
            schema_to_ts(&json!({ "type": ["string", "null"] }), &json!({}), opts),
            "string | null"
        );
        assert_eq!(
            schema_to_ts(&json!({ "const": "ready" }), &json!({}), opts),
            "\"ready\""
        );
        assert_eq!(
            schema_to_ts(&json!({ "const": 42 }), &json!({}), opts),
            "42"
        );
        assert_eq!(
            schema_to_ts(
                &json!({ "enum": ["asc", "desc", 1, true, null] }),
                &json!({}),
                opts
            ),
            "\"asc\" | \"desc\" | 1 | true | null"
        );
    }

    #[test]
    fn compiles_objects_required_optional_quoted_keys_and_additional_properties() {
        let opts = RenderOptions::default();

        // Object with properties + required + quoted keys + additionalProperties: true
        let schema = json!({
            "type": "object",
            "properties": {
                "path": { "type": "string" },
                "content-type": { "type": "string" },
                "123key": { "type": "boolean" }
            },
            "required": ["path", "content-type"],
            "additionalProperties": true
        });
        let ts = schema_to_ts(&schema, &schema, opts);
        assert!(ts.contains("\"123key\"?: boolean;"), "got: {ts}");
        assert!(ts.contains("\"content-type\": string;"), "got: {ts}");
        assert!(ts.contains("path: string;"), "got: {ts}");
        assert!(ts.contains("[key: string]: unknown;"), "got: {ts}");

        // Object with properties + typed additionalProperties schema
        let typed_add = json!({
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"],
            "additionalProperties": { "type": "number" }
        });
        let ts_typed = schema_to_ts(&typed_add, &typed_add, opts);
        assert!(ts_typed.contains("id: string;"), "got: {ts_typed}");
        assert!(
            ts_typed.contains("[key: string]: number;"),
            "got: {ts_typed}"
        );

        // Object with no properties + additionalProperties: true / schema
        assert_eq!(
            schema_to_ts(
                &json!({ "type": "object", "additionalProperties": true }),
                &json!({}),
                opts
            ),
            "Record<string, unknown>"
        );
        assert_eq!(
            schema_to_ts(
                &json!({ "type": "object", "additionalProperties": { "type": "string" } }),
                &json!({}),
                opts
            ),
            "Record<string, string>"
        );
    }

    #[test]
    fn compiles_arrays_and_tuples() {
        let opts = RenderOptions::default();

        assert_eq!(
            schema_to_ts(
                &json!({ "type": "array", "items": { "type": "string" } }),
                &json!({}),
                opts
            ),
            "string[]"
        );
        assert_eq!(
            schema_to_ts(
                &json!({ "type": "array", "items": { "type": ["string", "null"] } }),
                &json!({}),
                opts
            ),
            "Array<string | null>"
        );
        // Draft 2020-12 prefixItems + rest items
        assert_eq!(
            schema_to_ts(
                &json!({
                    "type": "array",
                    "prefixItems": [{ "type": "string" }, { "type": "number" }],
                    "items": { "type": "boolean" }
                }),
                &json!({}),
                opts
            ),
            "[string, number, ...boolean[]]"
        );
        // Draft 7 array-valued items + additionalItems
        assert_eq!(
            schema_to_ts(
                &json!({
                    "type": "array",
                    "items": [{ "const": "point" }, { "type": "number" }],
                    "additionalItems": false
                }),
                &json!({}),
                opts
            ),
            "[\"point\", number]"
        );
    }

    #[test]
    fn compiles_anyof_oneof_and_allof_combinators() {
        let opts = RenderOptions::default();

        let any_of = json!({
            "anyOf": [
                { "type": "string" },
                { "type": "object", "properties": { "id": { "type": "number" } }, "required": ["id"] }
            ]
        });
        assert_eq!(
            schema_to_ts(&any_of, &any_of, opts),
            "string | { id: number; }"
        );

        let one_of = json!({
            "oneOf": [
                { "const": "auto" },
                { "type": "integer" }
            ]
        });
        assert_eq!(schema_to_ts(&one_of, &one_of, opts), "\"auto\" | number");

        let all_of = json!({
            "allOf": [
                { "type": "object", "properties": { "a": { "type": "string" } }, "required": ["a"] },
                { "type": "object", "properties": { "b": { "type": "boolean" } } }
            ]
        });
        assert_eq!(
            schema_to_ts(&all_of, &all_of, opts),
            "{ a: string; } & { b?: boolean; }"
        );

        // Union inside intersection gets parenthesized properly.
        let nested = json!({
            "allOf": [
                { "anyOf": [{ "type": "string" }, { "type": "number" }] },
                { "const": "exact" }
            ]
        });
        assert_eq!(
            schema_to_ts(&nested, &nested, opts),
            "(string | number) & \"exact\""
        );
    }

    #[test]
    fn resolves_local_refs_with_json_pointer_escaping_and_handles_cycles_and_caps() {
        let opts = RenderOptions::default();

        // Escaped pointer (`~1` -> `/`, `~0` -> `~`) and diamond reuse (not a cycle).
        let diamond = json!({
            "$defs": {
                "a/b~c": {
                    "type": "object",
                    "properties": { "v": { "type": "string" } },
                    "required": ["v"]
                }
            },
            "type": "object",
            "properties": {
                "left": { "$ref": "#/$defs/a~1b~0c" },
                "right": { "$ref": "#/$defs/a~1b~0c" }
            },
            "required": ["left", "right"]
        });
        let ts_diamond = schema_to_ts(&diamond, &diamond, opts);
        assert!(
            ts_diamond.contains("left: { v: string; };")
                && ts_diamond.contains("right: { v: string; };"),
            "got: {ts_diamond}"
        );

        // Self-cyclic $ref terminates cleanly.
        let self_cycle = json!({
            "$defs": {
                "Node": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string" },
                        "next": { "$ref": "#/$defs/Node" }
                    },
                    "required": ["name"]
                }
            },
            "$ref": "#/$defs/Node"
        });
        let ts_self = schema_to_ts(&self_cycle, &self_cycle, opts);
        assert!(ts_self.contains("name: string;"), "got: {ts_self}");
        assert!(
            ts_self.contains("next?: unknown /* circular $ref */;"),
            "got: {ts_self}"
        );

        // Mutually cyclic $ref (A -> B -> A) terminates cleanly.
        let mutual = json!({
            "$defs": {
                "A": {
                    "type": "object",
                    "properties": { "b": { "$ref": "#/$defs/B" } }
                },
                "B": {
                    "type": "object",
                    "properties": { "a": { "$ref": "#/$defs/A" } }
                }
            },
            "$ref": "#/$defs/A"
        });
        let ts_mutual = schema_to_ts(&mutual, &mutual, opts);
        assert!(ts_mutual.contains("circular $ref"), "got: {ts_mutual}");

        // Exponential DAG hits MAX_REF_EXPANSIONS without blowing up.
        let mut defs = Map::new();
        for level in 0..15 {
            defs.insert(
                format!("L{level}"),
                json!({
                    "type": "object",
                    "properties": {
                        "x": { "$ref": format!("#/$defs/L{}", level + 1) },
                        "y": { "$ref": format!("#/$defs/L{}", level + 1) }
                    }
                }),
            );
        }
        defs.insert("L15".to_string(), json!({ "type": "string" }));
        let dag = json!({
            "$defs": defs,
            "$ref": "#/$defs/L0"
        });
        let ts_dag = schema_to_ts(&dag, &dag, opts);
        assert!(
            ts_dag.contains("unknown"),
            "expected cap degradation: {ts_dag}"
        );
    }

    #[test]
    fn renders_multiline_descriptions_and_all_six_constraint_tags() {
        let spec = ToolDeclarationSpec {
            canonical_name: "hashline__search".to_string(),
            raw_name: "search".to_string(),
            namespace: "hashline".to_string(),
            description: Some("First line description.\nSecond line details.".to_string()),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "limit": {
                        "type": "integer",
                        "description": "Maximum hits\nto return.",
                        "minimum": 1,
                        "maximum": 500,
                        "default": 20,
                        "deprecated": true
                    },
                    "pattern": {
                        "type": "string",
                        "description": "Regex filter",
                        "pattern": "^[a-z0-9_]+$"
                    }
                },
                "required": ["pattern"]
            }),
            output_schema: Some(json!({
                "type": "object",
                "properties": {
                    "matches": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["matches"]
            })),
            custom_return_type: None,
        };

        let rendered = render_tool_declaration(&spec);
        assert!(!rendered.degraded);
        assert_eq!(rendered.char_len, rendered.signature.chars().count());
        assert!(rendered.signature.contains("  // First line description."));
        assert!(rendered.signature.contains("  // Second line details."));
        assert!(rendered.signature.contains("    // Maximum hits"));
        assert!(rendered.signature.contains("    // to return."));
        assert!(rendered.signature.contains("@integer"));
        assert!(rendered.signature.contains("@minimum 1"));
        assert!(rendered.signature.contains("@maximum 500"));
        assert!(rendered.signature.contains("@default 20"));
        assert!(rendered.signature.contains("@deprecated"));
        assert!(rendered.signature.contains("@pattern ^[a-z0-9_]+$"));
        assert!(
            rendered
                .signature
                .contains("Promise<{ matches: string[]; }>")
        );
        assert!(rendered.full_doc.contains("Namespace: hashline"));
        assert!(rendered.full_doc.contains("Raw name: search"));
        assert!(rendered.compact_summary.contains("First line description."));
    }

    #[test]
    fn size_guard_strips_tags_first_then_degrades_to_unknown() {
        // Case 1: Full render exceeds 16_000 chars due to bulky constraint tags,
        // but stripping tags brings it cleanly under 16_000 chars.
        let mut props = Map::new();
        let long_pattern = format!("^{}$", "a".repeat(160));
        for i in 0..85 {
            props.insert(
                format!("field_{i:03}"),
                json!({
                    "type": "integer",
                    "description": "Short field",
                    "minimum": 0,
                    "maximum": 1000,
                    "pattern": long_pattern,
                    "default": 42,
                    "deprecated": true
                }),
            );
        }
        let tag_heavy = ToolDeclarationSpec {
            canonical_name: "ns__tag_heavy".to_string(),
            raw_name: "tag_heavy".to_string(),
            namespace: "ns".to_string(),
            description: Some("Tool with bulky tags".to_string()),
            input_schema: json!({
                "type": "object",
                "properties": props
            }),
            output_schema: None,
            custom_return_type: None,
        };

        // Confirm full render indeed exceeds 16_000 chars before guard.
        let full_raw =
            render_signature_attempt(&tag_heavy, RenderOptions::default(), false, false, None);
        assert!(
            full_raw.chars().count() > MAX_TOOL_DECL_CHARS,
            "expected full render > 16000, got {}",
            full_raw.chars().count()
        );

        let rendered_stripped = render_tool_declaration(&tag_heavy);
        assert!(rendered_stripped.degraded);
        assert!(rendered_stripped.char_len <= MAX_TOOL_DECL_CHARS);
        assert_eq!(
            rendered_stripped.char_len,
            rendered_stripped.signature.chars().count()
        );
        // Properties and descriptions preserved; tags stripped!
        assert!(rendered_stripped.signature.contains("field_000?: number;"));
        assert!(rendered_stripped.signature.contains("// Short field"));
        assert!(!rendered_stripped.signature.contains("@pattern"));
        assert!(!rendered_stripped.signature.contains("@integer"));

        // Case 2: Massive schema exceeds 16_000 chars even with tags stripped -> degrades to unknown.
        let mut huge_props = Map::new();
        for i in 0..600 {
            huge_props.insert(
                format!("very_long_property_name_{i:04}"),
                json!({
                    "type": "string",
                    "description": "Long description text for property"
                }),
            );
        }
        let huge_spec = ToolDeclarationSpec {
            canonical_name: "ns__huge".to_string(),
            raw_name: "huge".to_string(),
            namespace: "ns".to_string(),
            description: Some("Huge schema tool".to_string()),
            input_schema: json!({
                "type": "object",
                "properties": huge_props
            }),
            output_schema: None,
            custom_return_type: None,
        };

        let rendered_huge = render_tool_declaration(&huge_spec);
        assert!(rendered_huge.degraded);
        assert!(rendered_huge.char_len <= MAX_TOOL_DECL_CHARS);
        assert_eq!(
            rendered_huge.char_len,
            rendered_huge.signature.chars().count()
        );
        assert!(
            rendered_huge
                .signature
                .contains("ns__huge(args?: unknown): Promise<CallToolResult>;"),
            "got: {}",
            rendered_huge.signature
        );
    }

    #[test]
    fn custom_return_type_overrides_output_schema_and_default_uses_call_tool_result() {
        let builtin_read = ToolDeclarationSpec {
            canonical_name: "read".to_string(),
            raw_name: "read".to_string(),
            namespace: "builtin".to_string(),
            description: None,
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer" },
                    "limit": { "type": "integer" }
                },
                "required": ["path"]
            }),
            output_schema: None,
            custom_return_type: Some("ReadResult".to_string()),
        };
        let r = render_tool_declaration(&builtin_read);
        assert!(r.signature.contains("read(args: "), "got: {}", r.signature);
        assert!(
            r.signature.ends_with("): Promise<ReadResult>;"),
            "got: {}",
            r.signature
        );

        let upstream_plain = ToolDeclarationSpec {
            canonical_name: "srv__ping".to_string(),
            raw_name: "ping".to_string(),
            namespace: "srv".to_string(),
            description: None,
            input_schema: json!({ "type": "object", "properties": {} }),
            output_schema: None,
            custom_return_type: None,
        };
        let p = render_tool_declaration(&upstream_plain);
        assert_eq!(
            p.signature,
            "  srv__ping(args?: {}): Promise<CallToolResult>;"
        );
    }

    #[test]
    fn enforces_max_schema_depth_without_stack_overflow() {
        let mut nested = json!({ "type": "string" });
        for _ in 0..32 {
            nested = json!({
                "type": "object",
                "properties": { "child": nested },
                "required": ["child"]
            });
        }
        let ts = schema_to_ts(&nested, &nested, RenderOptions::default());
        assert!(ts.contains("unknown"), "expected depth-cap fallback: {ts}");
    }

    #[test]
    fn size_guard_degrades_oversized_output_schema_and_clamps_huge_description() {
        // Huge output_schema degrades to Promise<unknown> while preserving small input_schema.
        let mut huge_out_props = Map::new();
        for i in 0..600 {
            huge_out_props.insert(
                format!("output_column_{i:04}"),
                json!({
                    "type": "string",
                    "description": "Column description payload"
                }),
            );
        }
        let huge_out_spec = ToolDeclarationSpec {
            canonical_name: "db__query".to_string(),
            raw_name: "query".to_string(),
            namespace: "db".to_string(),
            description: Some("Run SQL query".to_string()),
            input_schema: json!({
                "type": "object",
                "properties": { "sql": { "type": "string" } },
                "required": ["sql"]
            }),
            output_schema: Some(json!({
                "type": "object",
                "properties": huge_out_props
            })),
            custom_return_type: None,
        };
        let rendered_out = render_tool_declaration(&huge_out_spec);
        assert!(rendered_out.degraded);
        assert!(rendered_out.char_len <= MAX_TOOL_DECL_CHARS);
        assert!(
            rendered_out
                .signature
                .contains("db__query(args: { sql: string; }): Promise<unknown>;"),
            "got: {}",
            rendered_out.signature
        );

        // Adversarial 20_000-char tool description still respects 16_000-char ceiling.
        let huge_desc_spec = ToolDeclarationSpec {
            canonical_name: "ns__verbose".to_string(),
            raw_name: "verbose".to_string(),
            namespace: "ns".to_string(),
            description: Some("word ".repeat(4_500)),
            input_schema: json!({ "type": "object", "properties": {} }),
            output_schema: None,
            custom_return_type: None,
        };
        let rendered_desc = render_tool_declaration(&huge_desc_spec);
        assert!(rendered_desc.degraded);
        assert!(rendered_desc.char_len <= MAX_TOOL_DECL_CHARS);
        assert!(
            rendered_desc
                .signature
                .ends_with("ns__verbose(args?: unknown): Promise<CallToolResult>;"),
            "got tail: {}",
            &rendered_desc.signature[rendered_desc.signature.len().saturating_sub(120)..]
        );
    }

    #[test]
    fn generated_tool_signatures_parse_as_valid_typescript_dts() {
        use oxc_allocator::Allocator;
        use oxc_parser::Parser;
        use oxc_span::SourceType;

        let complex_spec = ToolDeclarationSpec {
            canonical_name: "svc__complex".to_string(),
            raw_name: "complex".to_string(),
            namespace: "svc".to_string(),
            description: Some("Multi-line\ndescription with */ comment chars".to_string()),
            input_schema: json!({
                "$defs": {
                    "Node": {
                        "type": "object",
                        "properties": {
                            "label": { "type": "string" },
                            "next": { "$ref": "#/$defs/Node" }
                        },
                        "required": ["label"]
                    }
                },
                "type": "object",
                "properties": {
                    "mode": { "enum": ["fast", "full", 1] },
                    "tuple": {
                        "type": "array",
                        "prefixItems": [{ "const": "v1" }, { "type": ["string", "null"] }],
                        "items": { "type": "number" }
                    },
                    "kebab-key": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": 99,
                        "default": 5,
                        "deprecated": true
                    },
                    "tree": { "$ref": "#/$defs/Node" },
                    "combined": {
                        "allOf": [
                            { "anyOf": [{ "type": "string" }, { "type": "number" }] },
                            { "oneOf": [{ "const": "a" }, { "const": "b" }] }
                        ]
                    }
                },
                "required": ["mode", "kebab-key"],
                "additionalProperties": { "type": "boolean" }
            }),
            output_schema: Some(json!({
                "type": "object",
                "properties": {
                    "ok": { "type": "boolean" },
                    "rows": { "type": "array", "items": { "type": "object", "additionalProperties": true } }
                },
                "required": ["ok"]
            })),
            custom_return_type: None,
        };

        let decl = render_tool_declaration(&complex_spec);
        let source = format!("declare const tools: {{\n{}\n}};\n", decl.signature);
        let allocator = Allocator::default();
        let parsed = Parser::new(&allocator, &source, SourceType::d_ts()).parse();
        assert!(
            parsed.diagnostics.is_empty(),
            "TypeScript .d.ts parse errors: {:?}\nsource:\n{source}",
            parsed.diagnostics
        );
    }
}
