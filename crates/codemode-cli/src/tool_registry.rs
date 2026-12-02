use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::OnceCell;

use crate::declarations::{RenderedToolDeclaration, ToolDeclarationSpec, render_tool_declaration};
use crate::dts::{DynamicDtsInput, DynamicDtsOutput, NamespaceSummary, render_dynamic_dts};
use crate::shell::CancelToken;
use crate::tool_search::{
    SearchDocument, SearchResultItem, ToolSearchIndex, extract_schema_param_text,
};
use crate::upstream_mcp::{
    McpServersConfig, UpstreamCallResult, UpstreamDiscoveryStatus, UpstreamError, UpstreamManager,
    UpstreamServerConfig, UpstreamServerDiscovery, UpstreamToolDef,
};

/// Canonical namespace name for built-in local CodeMode primitives.
pub const BUILTIN_NAMESPACE: &str = "builtin";

const BUILTIN_DESCRIPTION: &str = "Built-in local CodeMode filesystem and shell primitives";

const JS_RESERVED_WORDS: &[&str] = &[
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

/// Normalizes an arbitrary server/tool name into a valid JavaScript/TypeScript identifier.
///
/// Illegal identifier characters are replaced with `_`, leading digits are prefixed with `_`,
/// empty inputs become `"_"`, and JS/TS reserved words receive a trailing `_`.
pub fn to_codemode_identifier(raw: &str) -> String {
    if raw.is_empty() {
        return "_".to_string();
    }

    let mut out = String::with_capacity(raw.len() + 1);
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }

    if out.is_empty() {
        return "_".to_string();
    }

    if out.as_bytes()[0].is_ascii_digit() {
        out.insert(0, '_');
    }

    if JS_RESERVED_WORDS.contains(&out.as_str()) {
        out.push('_');
    }

    out
}

/// Built-in local tool kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuiltinToolKind {
    Read,
    Write,
    Edit,
    Bash,
}

impl BuiltinToolKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Edit => "edit",
            Self::Bash => "bash",
        }
    }
}

/// Execution target for a registered tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolTarget {
    Builtin(BuiltinToolKind),
    Upstream {
        namespace: String,
        raw_tool_name: String,
        has_output_schema: bool,
    },
}

/// Global filtering options controlling which built-in and upstream tools are exposed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolFilterPolicy {
    pub no_builtin_tools: bool,
    pub allow_tools: Option<Vec<String>>,
}

impl ToolFilterPolicy {
    /// Parses repeatable or comma-separated `--allow-tools` CLI patterns into a normalized list.
    pub fn from_cli(no_builtin_tools: bool, raw_allow_tools: &[String]) -> Self {
        let mut patterns = Vec::new();
        for item in raw_allow_tools {
            for part in item.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() {
                    patterns.push(trimmed.to_string());
                }
            }
        }
        let allow_tools = if patterns.is_empty() {
            None
        } else {
            Some(patterns)
        };
        Self {
            no_builtin_tools,
            allow_tools,
        }
    }

    fn matches_global_allow(&self, canonical_name: &str, raw_name: &str, namespace: &str) -> bool {
        let Some(ref patterns) = self.allow_tools else {
            return true;
        };
        patterns
            .iter()
            .any(|pat| matches_tool_pattern(pat, canonical_name, raw_name, namespace))
    }
}

fn matches_tool_pattern(
    pattern: &str,
    canonical_name: &str,
    raw_name: &str,
    namespace: &str,
) -> bool {
    let pat = pattern.trim();
    if pat.is_empty() {
        return false;
    }
    if pat == "*" {
        return true;
    }
    if let Some(prefix) = pat.strip_suffix('*') {
        return canonical_name.starts_with(prefix)
            || raw_name.starts_with(prefix)
            || format!("{namespace}/{raw_name}").starts_with(prefix);
    }
    canonical_name == pat || raw_name == pat || format!("{namespace}/{raw_name}") == pat
}

fn passes_server_filters(
    server_cfg: Option<&UpstreamServerConfig>,
    canonical_name: &str,
    raw_name: &str,
    namespace: &str,
) -> bool {
    let Some(cfg) = server_cfg else {
        return true;
    };
    if let Some(ref allow) = cfg.allow_tools
        && !allow
            .iter()
            .any(|pat| matches_tool_pattern(pat, canonical_name, raw_name, namespace))
    {
        return false;
    }
    if let Some(ref deny) = cfg.deny_tools
        && deny
            .iter()
            .any(|pat| matches_tool_pattern(pat, canonical_name, raw_name, namespace))
    {
        return false;
    }
    true
}

/// Complete entry for a callable tool inside a registry snapshot.
#[derive(Debug, Clone)]
pub struct RegisteredTool {
    pub canonical_name: String,
    pub raw_name: String,
    pub namespace: String,
    pub description: Option<String>,
    pub target: ToolTarget,
    pub rendered: RenderedToolDeclaration,
    pub param_text: String,
}

/// Namespace metadata returned by `describeNamespace(name)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NamespaceMetadata {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub tools: Vec<String>,
    #[serde(skip)]
    pub offline_error: Option<String>,
}

/// Immutable, session-cached snapshot of all registered namespaces, tools, aliases, and BM25 index.
#[derive(Debug, Clone)]
pub struct ToolRegistrySnapshot {
    pub tools: Vec<RegisteredTool>,
    pub by_canonical: BTreeMap<String, usize>,
    /// All own property keys exposed on `globalThis.tools`:
    /// - every canonical identifier (`read`, `hashline__outline`, ...)
    /// - `<ns>/<rawTool>` and `<ns>__<rawTool>` forms
    /// - unprefixed `<rawTool>` aliases ONLY when unambiguous (built-ins strictly win collisions).
    pub js_bindings: BTreeMap<String, usize>,
    pub namespaces: BTreeMap<String, NamespaceMetadata>,
    pub all_tools: Vec<SearchResultItem>,
    pub search_index: ToolSearchIndex,
    pub include_builtin_types: bool,
    /// Configured upstream namespaces that were offline at initial discovery (for lazy hot-reconnect calls).
    pub offline_namespaces: BTreeMap<String, String>,
}

impl ToolRegistrySnapshot {
    /// Resolves a tool by canonical identifier, unambiguous raw alias, or `<ns>/<rawName>`.
    pub fn resolve(&self, name: &str) -> Option<&RegisteredTool> {
        if let Some(&idx) = self.by_canonical.get(name) {
            return self.tools.get(idx);
        }
        if let Some(&idx) = self.js_bindings.get(name) {
            return self.tools.get(idx);
        }
        None
    }

    /// Returns the full documentation and `.d.ts` signature for `describeTool(name)`.
    pub fn describe_tool(&self, name: &str) -> Option<String> {
        self.resolve(name).map(|t| t.rendered.full_doc.clone())
    }

    /// Returns namespace metadata for `describeNamespace(name)`.
    pub fn describe_namespace(&self, name: &str) -> Option<NamespaceMetadata> {
        self.namespaces.get(name).cloned()
    }

    /// Searches indexed tools using BM25 (`searchTools`).
    pub fn search_tools(
        &self,
        query: &str,
        namespace: Option<&str>,
        limit: Option<usize>,
    ) -> Vec<SearchResultItem> {
        self.search_index.search(query, namespace, limit)
    }

    /// Renders a Prompt-Cache-stable, cross-namespace fairly budgeted `.d.ts` description for `tools/list`.
    pub fn render_tools_list_dts(&self, inline_budget_tokens: usize) -> DynamicDtsOutput {
        let namespaces: Vec<NamespaceSummary> = self
            .namespaces
            .values()
            .map(|ns| NamespaceSummary {
                name: ns.name.clone(),
                description: ns.description.clone(),
                offline_error: ns.offline_error.clone(),
            })
            .collect();
        let rendered_tools: Vec<RenderedToolDeclaration> =
            self.tools.iter().map(|t| t.rendered.clone()).collect();

        render_dynamic_dts(&DynamicDtsInput {
            namespaces,
            tools: rendered_tools,
            include_builtin_types: self.include_builtin_types,
            inline_budget_tokens,
        })
    }

    /// Checks whether `prop` targets an offline configured upstream namespace (`<ns_id>__<tool>` or `<ns>/<tool>`).
    /// Returns `(configured_namespace, tool_suffix)` if matched.
    pub fn match_offline_namespace_call(&self, prop: &str) -> Option<(String, String)> {
        for (ns_id, configured_ns) in &self.offline_namespaces {
            let prefix = format!("{ns_id}__");
            if let Some(suffix) = prop.strip_prefix(&prefix)
                && !suffix.is_empty()
            {
                return Some((configured_ns.clone(), suffix.to_string()));
            }
            let slash_prefix = format!("{configured_ns}/");
            if let Some(suffix) = prop.strip_prefix(&slash_prefix)
                && !suffix.is_empty()
            {
                return Some((configured_ns.clone(), suffix.to_string()));
            }
        }
        None
    }
}

#[derive(Debug, Clone)]
struct LateDiscoveredTool {
    raw_tool_name: String,
    has_output_schema: bool,
}

/// Session-scoped unified tool registry combining built-in primitives and upstream MCP servers.
pub struct ToolRegistry {
    upstream: Option<Arc<UpstreamManager>>,
    policy: ToolFilterPolicy,
    snapshot_cell: OnceCell<Arc<ToolRegistrySnapshot>>,
    /// Secondary cache populated only when a previously offline server reconnects lazily mid-session.
    /// Does not mutate `snapshot_cell`, preserving `tools/list` Prompt-Cache stability.
    late_discovered: Mutex<HashMap<String, Vec<LateDiscoveredTool>>>,
}

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("has_upstreams", &self.upstream.is_some())
            .field("policy", &self.policy)
            .finish()
    }
}

impl ToolRegistry {
    /// Creates a built-in-only registry with default filtering (all 4 local primitives enabled).
    pub fn builtin_only() -> Self {
        Self::new(None, ToolFilterPolicy::default())
    }

    /// Creates a registry with optional upstream MCP servers and filter policy.
    ///
    /// Strictly non-blocking: does not spawn processes or open network connections during construction.
    pub fn new(config: Option<McpServersConfig>, policy: ToolFilterPolicy) -> Self {
        let upstream = config
            .filter(|c| !c.is_empty())
            .map(|c| Arc::new(UpstreamManager::new(c)));
        Self {
            upstream,
            policy,
            snapshot_cell: OnceCell::new(),
            late_discovered: Mutex::new(HashMap::new()),
        }
    }

    /// Creates a registry pre-populated with a fixed snapshot (useful for unit tests without live upstreams).
    pub fn from_snapshot(snapshot: Arc<ToolRegistrySnapshot>) -> Self {
        let cell = OnceCell::new();
        let _ = cell.set(snapshot);
        Self {
            upstream: None,
            policy: ToolFilterPolicy::default(),
            snapshot_cell: cell,
            late_discovered: Mutex::new(HashMap::new()),
        }
    }

    /// Returns whether any upstream MCP servers are configured.
    pub fn has_upstreams(&self) -> bool {
        self.upstream.is_some()
    }

    /// Returns the filter policy for this registry.
    pub fn policy(&self) -> &ToolFilterPolicy {
        &self.policy
    }

    /// Returns the session-cached [`ToolRegistrySnapshot`], performing bounded concurrent upstream
    /// discovery once on first use.
    pub async fn snapshot(&self) -> Arc<ToolRegistrySnapshot> {
        Arc::clone(
            self.snapshot_cell
                .get_or_init(|| async {
                    let (discoveries, configs) = match &self.upstream {
                        Some(mgr) => (mgr.discover_all().await, mgr.configured_servers().clone()),
                        None => (Vec::new(), BTreeMap::new()),
                    };
                    Arc::new(build_snapshot(&discoveries, &configs, &self.policy))
                })
                .await,
        )
    }

    /// Builds a synchronous snapshot directly from pre-built discoveries (useful for unit tests
    /// and built-in-only fast paths without async discovery).
    pub fn build_snapshot_from_discoveries(
        discoveries: &[UpstreamServerDiscovery],
        configs: &BTreeMap<String, UpstreamServerConfig>,
        policy: &ToolFilterPolicy,
    ) -> Arc<ToolRegistrySnapshot> {
        Arc::new(build_snapshot(discoveries, configs, policy))
    }

    /// Calls an upstream MCP tool by namespace and raw tool name, delegating lazy connect and
    /// automatic hot reconnect to [`UpstreamManager`].
    pub async fn call_upstream_tool(
        &self,
        namespace: &str,
        raw_tool_name: &str,
        args: Value,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<UpstreamCallResult, UpstreamError> {
        let Some(ref mgr) = self.upstream else {
            return Err(UpstreamError::UnknownNamespace {
                namespace: namespace.to_string(),
            });
        };
        mgr.call_tool(namespace, raw_tool_name, args, cancel, timeout)
            .await
    }

    /// Attempts lazy reconnect + tool resolution for a call targeting an upstream namespace that was
    /// offline during initial session discovery.
    ///
    /// Returns `(call_result, has_output_schema)` so the sandbox can apply the exact same
    /// `outputSchema` + `structuredContent` unwrap semantics as initially discovered tools.
    pub async fn call_offline_upstream_tool(
        &self,
        namespace: &str,
        tool_suffix: &str,
        args: Value,
        cancel: Option<&CancelToken>,
        timeout: Duration,
    ) -> Result<(UpstreamCallResult, bool), UpstreamError> {
        let Some(ref mgr) = self.upstream else {
            return Err(UpstreamError::UnknownNamespace {
                namespace: namespace.to_string(),
            });
        };

        let server_cfg = mgr.configured_servers().get(namespace);
        let ns_id = to_codemode_identifier(namespace);

        // Try cached late discovery first; otherwise probe namespace lazily.
        let mut resolved = self.find_late_discovered(namespace, &ns_id, tool_suffix);
        if resolved.is_none() {
            let disc = mgr.discover_namespace(namespace).await?;
            match disc.status {
                UpstreamDiscoveryStatus::Ready => {
                    let entries: Vec<LateDiscoveredTool> = disc
                        .tools
                        .iter()
                        .map(|t| LateDiscoveredTool {
                            raw_tool_name: t.name.clone(),
                            has_output_schema: t.output_schema.is_some(),
                        })
                        .collect();
                    {
                        let mut guard = self
                            .late_discovered
                            .lock()
                            .expect("late_discovered lock poisoned");
                        guard.insert(namespace.to_string(), entries);
                    }
                    resolved = self.find_late_discovered(namespace, &ns_id, tool_suffix);
                }
                UpstreamDiscoveryStatus::Offline { error } => {
                    return Err(UpstreamError::Transport {
                        namespace: namespace.to_string(),
                        message: error,
                    });
                }
                UpstreamDiscoveryStatus::Disabled | UpstreamDiscoveryStatus::NotProbed => {
                    return Err(UpstreamError::Transport {
                        namespace: namespace.to_string(),
                        message: format!("upstream MCP namespace `{namespace}` is disabled"),
                    });
                }
            }
        }

        let Some(tool) = resolved else {
            return Err(UpstreamError::Protocol {
                namespace: namespace.to_string(),
                message: format!(
                    "tool `{tool_suffix}` not found on upstream namespace `{namespace}`"
                ),
            });
        };

        // Enforce global and per-server allow/deny filters even on lazily reconnected tools.
        let canonical = format!("{ns_id}__{}", to_codemode_identifier(&tool.raw_tool_name));
        if !passes_server_filters(server_cfg, &canonical, &tool.raw_tool_name, namespace)
            || !self
                .policy
                .matches_global_allow(&canonical, &tool.raw_tool_name, namespace)
        {
            return Err(UpstreamError::Protocol {
                namespace: namespace.to_string(),
                message: format!("tool `{canonical}` is disabled by allow/deny filter policy"),
            });
        }

        let res = mgr
            .call_tool(namespace, &tool.raw_tool_name, args, cancel, timeout)
            .await?;
        Ok((res, tool.has_output_schema))
    }

    fn find_late_discovered(
        &self,
        namespace: &str,
        ns_id: &str,
        tool_suffix: &str,
    ) -> Option<LateDiscoveredTool> {
        let guard = self
            .late_discovered
            .lock()
            .expect("late_discovered lock poisoned");
        let list = guard.get(namespace)?;
        let normalized_suffix = to_codemode_identifier(tool_suffix);
        list.iter()
            .find(|t| {
                t.raw_tool_name == tool_suffix
                    || to_codemode_identifier(&t.raw_tool_name) == normalized_suffix
                    || format!("{ns_id}__{}", to_codemode_identifier(&t.raw_tool_name))
                        == tool_suffix
            })
            .cloned()
    }

    /// Gracefully shuts down all managed upstream Stdio and Streamable HTTP clients.
    pub async fn shutdown(&self) {
        if let Some(ref mgr) = self.upstream {
            mgr.shutdown().await;
        }
    }
}

fn builtin_tool_specs() -> Vec<(BuiltinToolKind, ToolDeclarationSpec)> {
    vec![
        (
            BuiltinToolKind::Read,
            ToolDeclarationSpec {
                canonical_name: "read".to_string(),
                raw_name: "read".to_string(),
                namespace: BUILTIN_NAMESPACE.to_string(),
                description: Some(
                    "Read a text file (with optional 1-based offset and line limit) or an image file"
                        .to_string(),
                ),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "File path (relative to cwd or absolute)" },
                        "offset": { "type": "integer", "minimum": 1, "description": "1-based starting line number" },
                        "limit": { "type": "integer", "minimum": 1, "description": "Maximum number of lines to read" }
                    },
                    "required": ["path"]
                }),
                output_schema: None,
                custom_return_type: Some("ReadResult".to_string()),
            },
        ),
        (
            BuiltinToolKind::Write,
            ToolDeclarationSpec {
                canonical_name: "write".to_string(),
                raw_name: "write".to_string(),
                namespace: BUILTIN_NAMESPACE.to_string(),
                description: Some(
                    "Create or overwrite a file, automatically creating parent directories"
                        .to_string(),
                ),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Destination file path" },
                        "content": { "type": "string", "description": "Full text content to write" }
                    },
                    "required": ["path", "content"]
                }),
                output_schema: None,
                custom_return_type: Some("WriteResult".to_string()),
            },
        ),
        (
            BuiltinToolKind::Edit,
            ToolDeclarationSpec {
                canonical_name: "edit".to_string(),
                raw_name: "edit".to_string(),
                namespace: BUILTIN_NAMESPACE.to_string(),
                description: Some(
                    "Replace a unique exact substring occurrence in an existing file".to_string(),
                ),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Target file path" },
                        "oldText": { "type": "string", "description": "Exact unique text to replace" },
                        "newText": { "type": "string", "description": "Replacement text" }
                    },
                    "required": ["path", "oldText", "newText"]
                }),
                output_schema: None,
                custom_return_type: Some("EditResult".to_string()),
            },
        ),
        (
            BuiltinToolKind::Bash,
            ToolDeclarationSpec {
                canonical_name: "bash".to_string(),
                raw_name: "bash".to_string(),
                namespace: BUILTIN_NAMESPACE.to_string(),
                description: Some("Execute a shell command and capture stdout/stderr".to_string()),
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "command": { "type": "string", "description": "Shell command line to run" },
                        "cwd": { "type": "string", "description": "Optional working directory override" },
                        "timeout_ms": { "type": "integer", "minimum": 1, "description": "Optional command timeout in ms" }
                    },
                    "required": ["command"]
                }),
                output_schema: None,
                custom_return_type: Some("BashResult".to_string()),
            },
        ),
    ]
}

fn build_snapshot(
    discoveries: &[UpstreamServerDiscovery],
    configs: &BTreeMap<String, UpstreamServerConfig>,
    policy: &ToolFilterPolicy,
) -> ToolRegistrySnapshot {
    let mut tools: Vec<RegisteredTool> = Vec::new();
    let mut namespaces: BTreeMap<String, NamespaceMetadata> = BTreeMap::new();
    let mut used_canonical: HashSet<String> = HashSet::new();
    let mut offline_namespaces: BTreeMap<String, String> = BTreeMap::new();

    // 1. Register built-in local tools unless disabled via --no-builtin-tools.
    let mut builtin_tools_list = Vec::new();
    if !policy.no_builtin_tools {
        for (kind, spec) in builtin_tool_specs() {
            if !policy.matches_global_allow(&spec.canonical_name, &spec.raw_name, BUILTIN_NAMESPACE)
            {
                continue;
            }
            let rendered = render_tool_declaration(&spec);
            let param_text = extract_schema_param_text(&spec.input_schema);
            used_canonical.insert(spec.canonical_name.clone());
            builtin_tools_list.push(spec.canonical_name.clone());
            tools.push(RegisteredTool {
                canonical_name: spec.canonical_name,
                raw_name: spec.raw_name,
                namespace: BUILTIN_NAMESPACE.to_string(),
                description: spec.description,
                target: ToolTarget::Builtin(kind),
                rendered,
                param_text,
            });
        }

        if !builtin_tools_list.is_empty() {
            namespaces.insert(
                BUILTIN_NAMESPACE.to_string(),
                NamespaceMetadata {
                    name: BUILTIN_NAMESPACE.to_string(),
                    description: Some(BUILTIN_DESCRIPTION.to_string()),
                    instructions: None,
                    tools: builtin_tools_list,
                    offline_error: None,
                },
            );
        }
    }

    // 2. Register upstream MCP namespaces deterministically sorted by namespace name.
    let mut sorted_discoveries: Vec<&UpstreamServerDiscovery> = discoveries.iter().collect();
    sorted_discoveries.sort_by(|a, b| a.namespace.cmp(&b.namespace));

    for disc in sorted_discoveries {
        if matches!(disc.status, UpstreamDiscoveryStatus::Disabled) {
            continue;
        }

        let server_cfg = configs.get(&disc.namespace);
        let ns_id = to_codemode_identifier(&disc.namespace);
        let mut ns_tool_names: Vec<String> = Vec::new();

        let offline_error = match &disc.status {
            UpstreamDiscoveryStatus::Offline { error } => {
                offline_namespaces.insert(ns_id.clone(), disc.namespace.clone());
                Some(error.clone())
            }
            _ => None,
        };

        let mut sorted_tools: Vec<&UpstreamToolDef> = disc.tools.iter().collect();
        sorted_tools.sort_by(|a, b| a.name.cmp(&b.name));

        for tool_def in sorted_tools {
            let tool_id = to_codemode_identifier(&tool_def.name);
            let base_canonical = format!("{ns_id}__{tool_id}");
            let canonical_name = disambiguate_canonical(&base_canonical, &mut used_canonical);

            if !passes_server_filters(server_cfg, &canonical_name, &tool_def.name, &disc.namespace)
                || !policy.matches_global_allow(&canonical_name, &tool_def.name, &disc.namespace)
            {
                used_canonical.remove(&canonical_name);
                continue;
            }

            let spec = ToolDeclarationSpec {
                canonical_name: canonical_name.clone(),
                raw_name: tool_def.name.clone(),
                namespace: disc.namespace.clone(),
                description: tool_def.description.clone(),
                input_schema: tool_def.input_schema.clone(),
                output_schema: tool_def.output_schema.clone(),
                custom_return_type: None,
            };
            let rendered = render_tool_declaration(&spec);
            let param_text = extract_schema_param_text(&tool_def.input_schema);
            ns_tool_names.push(canonical_name.clone());

            tools.push(RegisteredTool {
                canonical_name,
                raw_name: tool_def.name.clone(),
                namespace: disc.namespace.clone(),
                description: tool_def.description.clone(),
                target: ToolTarget::Upstream {
                    namespace: disc.namespace.clone(),
                    raw_tool_name: tool_def.name.clone(),
                    has_output_schema: tool_def.output_schema.is_some(),
                },
                rendered,
                param_text,
            });
        }

        let effective_instructions = match (&disc.instructions, &offline_error) {
            (Some(inst), Some(err)) => Some(format!("{inst}\n[offline] {err}")),
            (None, Some(err)) => Some(format!("[offline] {err}")),
            (Some(inst), None) => Some(inst.clone()),
            (None, None) => None,
        };

        namespaces.insert(
            disc.namespace.clone(),
            NamespaceMetadata {
                name: disc.namespace.clone(),
                description: disc.description.clone(),
                instructions: effective_instructions,
                tools: ns_tool_names,
                offline_error,
            },
        );
    }

    // 3. Build canonical map and unambiguous raw-name / namespaced-raw alias table (Decision A1).
    let mut by_canonical: BTreeMap<String, usize> = BTreeMap::new();
    let mut js_bindings: BTreeMap<String, usize> = BTreeMap::new();
    let mut builtin_keys: HashSet<String> = HashSet::new();

    for (idx, tool) in tools.iter().enumerate() {
        by_canonical.insert(tool.canonical_name.clone(), idx);
        js_bindings.insert(tool.canonical_name.clone(), idx);
        if matches!(tool.target, ToolTarget::Builtin(_)) {
            builtin_keys.insert(tool.canonical_name.clone());
        }
    }

    // Always bind unambiguous namespaced raw keys (`<ns>/<rawName>` and `<ns>__<rawName>`).
    for (idx, tool) in tools.iter().enumerate() {
        if matches!(tool.target, ToolTarget::Upstream { .. }) {
            let slash_key = format!("{}/{}", tool.namespace, tool.raw_name);
            js_bindings.entry(slash_key).or_insert(idx);

            let dunder_raw_key = format!("{}__{}", tool.namespace, tool.raw_name);
            js_bindings.entry(dunder_raw_key).or_insert(idx);
        }
    }

    // Count unprefixed raw names among upstream tools to detect ambiguity across servers.
    let mut upstream_raw_counts: HashMap<&str, usize> = HashMap::new();
    for tool in &tools {
        if matches!(tool.target, ToolTarget::Upstream { .. }) {
            *upstream_raw_counts
                .entry(tool.raw_name.as_str())
                .or_insert(0) += 1;
        }
    }

    // Expose unprefixed `<rawName>` alias ONLY if:
    // - not occupied by a built-in tool (built-ins strictly win collisions)
    // - not occupied by any canonical tool name
    // - unique across all enabled upstream tools
    for (idx, tool) in tools.iter().enumerate() {
        if matches!(tool.target, ToolTarget::Upstream { .. }) {
            let raw = tool.raw_name.as_str();
            let count = upstream_raw_counts.get(raw).copied().unwrap_or(0);
            if count == 1
                && !builtin_keys.contains(raw)
                && !by_canonical.contains_key(raw)
                && !js_bindings.contains_key(raw)
            {
                js_bindings.insert(tool.raw_name.clone(), idx);
            }
        }
    }

    // 4. Build ALL_TOOLS list and BM25 search index.
    let mut all_tools = Vec::with_capacity(tools.len());
    let mut search_docs = Vec::with_capacity(tools.len());
    for tool in &tools {
        all_tools.push(SearchResultItem {
            name: tool.canonical_name.clone(),
            description: tool.rendered.compact_summary.clone(),
        });
        search_docs.push(SearchDocument {
            name: tool.canonical_name.clone(),
            raw_name: tool.raw_name.clone(),
            namespace: tool.namespace.clone(),
            description: tool.description.clone().unwrap_or_default(),
            summary: tool.rendered.compact_summary.clone(),
            param_text: tool.param_text.clone(),
        });
    }

    let search_index = ToolSearchIndex::new(search_docs);
    let include_builtin_types = !policy.no_builtin_tools
        && tools
            .iter()
            .any(|t| matches!(t.target, ToolTarget::Builtin(_)));

    ToolRegistrySnapshot {
        tools,
        by_canonical,
        js_bindings,
        namespaces,
        all_tools,
        search_index,
        include_builtin_types,
        offline_namespaces,
    }
}

fn disambiguate_canonical(base: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}_{n}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        n += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream_mcp::UpstreamTransportConfig;

    fn sample_hashline_discovery() -> UpstreamServerDiscovery {
        UpstreamServerDiscovery {
            namespace: "hashline".to_string(),
            description: Some("Hash-anchored file editing".to_string()),
            instructions: Some("Always read before editing.".to_string()),
            status: UpstreamDiscoveryStatus::Ready,
            tools: vec![
                UpstreamToolDef {
                    name: "read".to_string(),
                    description: Some("Read file with 5-char anchors".to_string()),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" } },
                        "required": ["path"]
                    }),
                    output_schema: None,
                },
                UpstreamToolDef {
                    name: "write".to_string(),
                    description: Some("Write file with hash-echo guard".to_string()),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" }, "content": { "type": "string" } },
                        "required": ["path", "content"]
                    }),
                    output_schema: None,
                },
                UpstreamToolDef {
                    name: "outline".to_string(),
                    description: Some("Tree-sitter structural outline".to_string()),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "path": { "type": "string" }, "depth": { "type": "integer" } },
                        "required": ["path"]
                    }),
                    output_schema: None,
                },
                UpstreamToolDef {
                    name: "replace-match".to_string(),
                    description: Some("Replace isolated substring".to_string()),
                    input_schema: json!({
                        "type": "object",
                        "properties": { "match": { "type": "string" } },
                        "required": ["match"]
                    }),
                    output_schema: None,
                },
            ],
        }
    }

    #[test]
    fn to_codemode_identifier_normalizes_edge_cases() {
        assert_eq!(
            to_codemode_identifier("hashline__outline"),
            "hashline__outline"
        );
        assert_eq!(
            to_codemode_identifier("my-srv.v1/do stuff"),
            "my_srv_v1_do_stuff"
        );
        assert_eq!(to_codemode_identifier("123tool"), "_123tool");
        assert_eq!(to_codemode_identifier("delete"), "delete_");
        assert_eq!(to_codemode_identifier(""), "_");
    }

    #[test]
    fn builtin_wins_raw_collision_while_unambiguous_raw_aliases_resolve() {
        let snap = ToolRegistry::build_snapshot_from_discoveries(
            &[sample_hashline_discovery()],
            &BTreeMap::new(),
            &ToolFilterPolicy::default(),
        );

        // Built-in `read` and `write` strictly win collisions with hashline's `read` and `write`.
        assert_eq!(
            snap.resolve("read").unwrap().target,
            ToolTarget::Builtin(BuiltinToolKind::Read)
        );
        assert_eq!(
            snap.resolve("write").unwrap().target,
            ToolTarget::Builtin(BuiltinToolKind::Write)
        );

        // Namespaced hashline tools resolve to upstream.
        assert_eq!(
            snap.resolve("hashline__read").unwrap().target,
            ToolTarget::Upstream {
                namespace: "hashline".to_string(),
                raw_tool_name: "read".to_string(),
                has_output_schema: false,
            }
        );
        assert_eq!(
            snap.resolve("hashline/read").unwrap().canonical_name,
            "hashline__read"
        );

        // Unambiguous raw alias `outline` and raw hyphenated `replace-match` resolve cleanly.
        assert_eq!(
            snap.resolve("outline").unwrap().canonical_name,
            "hashline__outline"
        );
        assert_eq!(
            snap.resolve("hashline__replace_match").unwrap().raw_name,
            "replace-match"
        );
        assert_eq!(
            snap.resolve("replace-match").unwrap().canonical_name,
            "hashline__replace_match"
        );
        assert_eq!(
            snap.resolve("hashline__replace-match")
                .unwrap()
                .canonical_name,
            "hashline__replace_match"
        );
    }

    #[test]
    fn ambiguous_upstream_raw_names_do_not_bind_unprefixed_alias() {
        let d1 = UpstreamServerDiscovery {
            namespace: "alpha".to_string(),
            description: None,
            instructions: None,
            status: UpstreamDiscoveryStatus::Ready,
            tools: vec![UpstreamToolDef {
                name: "search".to_string(),
                description: Some("Alpha search".to_string()),
                input_schema: json!({"type": "object"}),
                output_schema: None,
            }],
        };
        let d2 = UpstreamServerDiscovery {
            namespace: "beta".to_string(),
            description: None,
            instructions: None,
            status: UpstreamDiscoveryStatus::Ready,
            tools: vec![UpstreamToolDef {
                name: "search".to_string(),
                description: Some("Beta search".to_string()),
                input_schema: json!({"type": "object"}),
                output_schema: None,
            }],
        };

        let snap = ToolRegistry::build_snapshot_from_discoveries(
            &[d1, d2],
            &BTreeMap::new(),
            &ToolFilterPolicy::default(),
        );

        assert!(snap.resolve("search").is_none());
        assert_eq!(snap.resolve("alpha__search").unwrap().namespace, "alpha");
        assert_eq!(snap.resolve("beta__search").unwrap().namespace, "beta");
        assert_eq!(snap.resolve("alpha/search").unwrap().namespace, "alpha");
    }

    #[test]
    fn intra_namespace_normalized_collision_is_deterministically_disambiguated() {
        let d = UpstreamServerDiscovery {
            namespace: "svc".to_string(),
            description: None,
            instructions: None,
            status: UpstreamDiscoveryStatus::Ready,
            tools: vec![
                UpstreamToolDef {
                    name: "foo-bar".to_string(),
                    description: None,
                    input_schema: json!({"type": "object"}),
                    output_schema: None,
                },
                UpstreamToolDef {
                    name: "foo_bar".to_string(),
                    description: None,
                    input_schema: json!({"type": "object"}),
                    output_schema: None,
                },
            ],
        };

        let snap = ToolRegistry::build_snapshot_from_discoveries(
            &[d],
            &BTreeMap::new(),
            &ToolFilterPolicy {
                no_builtin_tools: true,
                allow_tools: None,
            },
        );
        let names: Vec<&str> = snap
            .tools
            .iter()
            .map(|t| t.canonical_name.as_str())
            .collect();
        assert_eq!(names, vec!["svc__foo_bar", "svc__foo_bar_2"]);
    }

    #[test]
    fn pure_mcp_mode_and_allow_deny_filters_prune_tools_and_search() {
        let mut configs = BTreeMap::new();
        configs.insert(
            "hashline".to_string(),
            UpstreamServerConfig {
                transport: UpstreamTransportConfig::Stdio {
                    command: "hashline".to_string(),
                    args: vec![],
                    env: BTreeMap::new(),
                    cwd: None,
                },
                enabled: true,
                timeout_ms: 5000,
                description: None,
                allow_tools: None,
                deny_tools: Some(vec!["write".to_string()]),
            },
        );

        let policy =
            ToolFilterPolicy::from_cli(true, &["hashline__outline,hashline__write".to_string()]);
        let snap = ToolRegistry::build_snapshot_from_discoveries(
            &[sample_hashline_discovery()],
            &configs,
            &policy,
        );

        assert!(!snap.include_builtin_types);
        assert!(snap.resolve("read").is_none());
        assert!(snap.describe_namespace("builtin").is_none());
        assert_eq!(snap.all_tools.len(), 1);
        assert_eq!(snap.all_tools[0].name, "hashline__outline");
        assert!(snap.resolve("hashline__write").is_none());
        let hits = snap.search_tools("outline", None, None);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "hashline__outline");
    }

    #[test]
    fn describe_tool_describe_namespace_and_prompt_cache_stable_dts() {
        let offline = UpstreamServerDiscovery {
            namespace: "down-svc".to_string(),
            description: Some("Down service".to_string()),
            instructions: None,
            status: UpstreamDiscoveryStatus::Offline {
                error: "connection refused".to_string(),
            },
            tools: vec![],
        };
        let snap = ToolRegistry::build_snapshot_from_discoveries(
            &[sample_hashline_discovery(), offline],
            &BTreeMap::new(),
            &ToolFilterPolicy::default(),
        );

        let doc = snap.describe_tool("outline").expect("outline doc");
        assert!(doc.contains("hashline__outline"));
        assert!(doc.contains("Tree-sitter structural outline"));
        assert!(snap.describe_tool("nonexistent").is_none());

        let hl_ns = snap.describe_namespace("hashline").expect("hashline ns");
        assert_eq!(
            hl_ns.instructions.as_deref(),
            Some("Always read before editing.")
        );
        assert_eq!(hl_ns.tools.len(), 4);

        let down_ns = snap.describe_namespace("down-svc").expect("down-svc ns");
        assert!(down_ns.instructions.unwrap().contains("connection refused"));
        assert!(down_ns.tools.is_empty());
        assert_eq!(
            snap.match_offline_namespace_call("down_svc__ping"),
            Some(("down-svc".to_string(), "ping".to_string()))
        );
        assert!(snap.describe_namespace("missing").is_none());

        let dts1 = snap.render_tools_list_dts(3000);
        let dts2 = snap.render_tools_list_dts(3000);
        assert_eq!(dts1.dts, dts2.dts);
    }
}
