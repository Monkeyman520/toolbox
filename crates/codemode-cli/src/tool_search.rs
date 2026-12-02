use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default maximum number of results returned by `searchTools`.
pub const DEFAULT_SEARCH_LIMIT: usize = 8;

const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

const WEIGHT_NAME: f64 = 3.5;
const WEIGHT_NAMESPACE: f64 = 2.0;
const WEIGHT_DESCRIPTION: f64 = 1.5;
const WEIGHT_PARAMS: f64 = 1.0;

const MAX_PARAM_EXTRACT_DEPTH: usize = 8;

/// A single tool document indexed for BM25 runtime discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchDocument {
    pub name: String,
    pub raw_name: String,
    pub namespace: String,
    pub description: String,
    pub summary: String,
    pub param_text: String,
}

/// Compact tool entry returned by `ALL_TOOLS` and `searchTools`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SearchResultItem {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone)]
struct IndexedDoc {
    name: String,
    name_lower: String,
    raw_name_lower: String,
    namespace: String,
    summary: String,
    weighted_tf: HashMap<String, f64>,
    doc_len: f64,
}

/// Lightweight in-process BM25 inverted index over callable CodeMode tools.
#[derive(Debug, Clone, Default)]
pub struct ToolSearchIndex {
    docs: Vec<IndexedDoc>,
    doc_freq: HashMap<String, usize>,
    avg_doc_len: f64,
}

impl ToolSearchIndex {
    pub fn new(documents: Vec<SearchDocument>) -> Self {
        let mut docs = Vec::with_capacity(documents.len());
        let mut doc_freq: HashMap<String, usize> = HashMap::new();
        let mut total_len = 0.0f64;

        for doc in documents {
            let mut weighted_tf: HashMap<String, f64> = HashMap::new();
            let mut doc_len = 0.0f64;

            let mut add_field = |text: &str, weight: f64| {
                for token in tokenize(text) {
                    *weighted_tf.entry(token).or_insert(0.0) += weight;
                    doc_len += weight;
                }
            };

            add_field(&doc.name, WEIGHT_NAME);
            if doc.raw_name != doc.name {
                add_field(&doc.raw_name, WEIGHT_NAME * 0.85);
            }
            add_field(&doc.namespace, WEIGHT_NAMESPACE);
            add_field(&doc.description, WEIGHT_DESCRIPTION);
            add_field(&doc.param_text, WEIGHT_PARAMS);

            for term in weighted_tf.keys() {
                *doc_freq.entry(term.clone()).or_insert(0) += 1;
            }
            total_len += doc_len;

            docs.push(IndexedDoc {
                name_lower: doc.name.to_ascii_lowercase(),
                raw_name_lower: doc.raw_name.to_ascii_lowercase(),
                name: doc.name,
                namespace: doc.namespace,
                summary: doc.summary,
                weighted_tf,
                doc_len,
            });
        }

        let avg_doc_len = if docs.is_empty() {
            1.0
        } else {
            (total_len / docs.len() as f64).max(1.0)
        };

        Self {
            docs,
            doc_freq,
            avg_doc_len,
        }
    }

    /// Searches indexed tools using BM25 with optional namespace filtering and result cap.
    pub fn search(
        &self,
        query: &str,
        namespace: Option<&str>,
        limit: Option<usize>,
    ) -> Vec<SearchResultItem> {
        let limit = limit.unwrap_or(DEFAULT_SEARCH_LIMIT);
        if limit == 0 || self.docs.is_empty() {
            return Vec::new();
        }

        let query_tokens = tokenize(query);
        if query_tokens.is_empty() {
            let mut fallback: Vec<&IndexedDoc> = self
                .docs
                .iter()
                .filter(|d| namespace.is_none_or(|ns| d.namespace == ns))
                .collect();
            fallback.sort_by(|a, b| a.name.cmp(&b.name));
            fallback.truncate(limit);
            return fallback
                .into_iter()
                .map(|d| SearchResultItem {
                    name: d.name.clone(),
                    description: d.summary.clone(),
                })
                .collect();
        }

        // Deduplicate query terms while preserving deterministic iteration order.
        let mut unique_terms: Vec<String> = Vec::with_capacity(query_tokens.len());
        let mut seen: HashSet<String> = HashSet::with_capacity(query_tokens.len());
        for tok in query_tokens {
            if seen.insert(tok.clone()) {
                unique_terms.push(tok);
            }
        }

        let query_lower = query.trim().to_ascii_lowercase();
        let n = self.docs.len() as f64;
        let mut scored: Vec<(f64, &IndexedDoc)> = Vec::new();

        for doc in &self.docs {
            if namespace.is_some_and(|ns| doc.namespace != ns) {
                continue;
            }

            let mut score = 0.0f64;
            for term in &unique_terms {
                let Some(&tf) = doc.weighted_tf.get(term) else {
                    continue;
                };
                let df = *self.doc_freq.get(term).unwrap_or(&0) as f64;
                // BM25+ style non-negative IDF smoothed for small corpora (e.g., 4-30 tools).
                let idf = ((n - df + 0.5) / (df + 0.5) + 1.0).ln();
                let denom =
                    tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (doc.doc_len / self.avg_doc_len));
                if denom > 0.0 {
                    score += idf * ((tf * (BM25_K1 + 1.0)) / denom);
                }
            }

            // Prefix/substring tie-in so partial queries like "outlin" still match "outline".
            if score == 0.0 && !query_lower.is_empty() {
                if doc.name_lower.contains(&query_lower)
                    || doc.raw_name_lower.contains(&query_lower)
                {
                    score += 0.5;
                } else if unique_terms
                    .iter()
                    .any(|t| t.len() >= 3 && doc.weighted_tf.keys().any(|k| k.starts_with(t)))
                {
                    score += 0.25;
                }
            }

            // Exact canonical/raw name boost so exact tool name queries win ties cleanly.
            if score > 0.0 && !query_lower.is_empty() {
                if doc.name_lower == query_lower || doc.raw_name_lower == query_lower {
                    score += 4.0;
                } else if doc.name_lower.ends_with(&format!("__{query_lower}")) {
                    score += 3.0;
                }
            }

            if score > 0.0 {
                scored.push((score, doc));
            }
        }

        scored.sort_by(|(sa, da), (sb, db)| sb.total_cmp(sa).then_with(|| da.name.cmp(&db.name)));
        scored.truncate(limit);

        scored
            .into_iter()
            .map(|(_, doc)| SearchResultItem {
                name: doc.name.clone(),
                description: doc.summary.clone(),
            })
            .collect()
    }
}

/// Tokenizes identifiers, namespaces, descriptions, and queries into lowercase search terms.
///
/// Splits on whitespace, punctuation (`_`, `-`, `/`, `.`, etc.), camelCase, and acronym boundaries
/// (`getHTTPResponse` -> `["get", "http", "response"]`).
pub fn tokenize(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut current = String::new();

    for i in 0..chars.len() {
        let ch = chars[i];
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                tokens.push(current.to_lowercase());
                current.clear();
            }
            continue;
        }

        if !current.is_empty() {
            let prev = chars[i - 1];
            let next = chars.get(i + 1).copied();
            let camel_boundary = prev.is_lowercase() && ch.is_uppercase();
            let acronym_boundary =
                prev.is_uppercase() && ch.is_uppercase() && next.is_some_and(char::is_lowercase);
            let digit_boundary = (prev.is_ascii_digit() && ch.is_alphabetic())
                || (prev.is_alphabetic() && ch.is_ascii_digit());

            if camel_boundary || acronym_boundary || digit_boundary {
                tokens.push(current.to_lowercase());
                current.clear();
            }
        }

        current.push(ch);
    }

    if !current.is_empty() {
        tokens.push(current.to_lowercase());
    }

    tokens
}

/// Extracts parameter names and parameter descriptions from a JSON Schema for BM25 indexing.
pub fn extract_schema_param_text(schema: &Value) -> String {
    let mut parts = Vec::new();
    collect_schema_text(schema, 0, &mut parts);
    parts.join(" ")
}

fn collect_schema_text(node: &Value, depth: usize, out: &mut Vec<String>) {
    if depth > MAX_PARAM_EXTRACT_DEPTH {
        return;
    }
    let Some(obj) = node.as_object() else {
        return;
    };

    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        let mut keys: Vec<&String> = props.keys().collect();
        keys.sort();
        for key in keys {
            out.push(key.clone());
            if let Some(prop_val) = props.get(key) {
                if let Some(desc) = prop_val.get("description").and_then(Value::as_str) {
                    out.push(desc.to_string());
                }
                collect_schema_text(prop_val, depth + 1, out);
            }
        }
    }

    for sub_key in ["items", "additionalProperties"] {
        if let Some(sub) = obj.get(sub_key) {
            if let Some(arr) = sub.as_array() {
                for item in arr {
                    collect_schema_text(item, depth + 1, out);
                }
            } else {
                collect_schema_text(sub, depth + 1, out);
            }
        }
    }

    for list_key in ["prefixItems", "anyOf", "oneOf", "allOf"] {
        if let Some(arr) = obj.get(list_key).and_then(Value::as_array) {
            for item in arr {
                collect_schema_text(item, depth + 1, out);
            }
        }
    }

    for defs_key in ["$defs", "definitions"] {
        if let Some(defs) = obj.get(defs_key).and_then(Value::as_object) {
            let mut keys: Vec<&String> = defs.keys().collect();
            keys.sort();
            for key in keys {
                if let Some(def_val) = defs.get(key) {
                    collect_schema_text(def_val, depth + 1, out);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn tokenize_handles_snake_kebab_camel_and_acronyms() {
        assert_eq!(
            tokenize("hashline__replace_match"),
            vec!["hashline", "replace", "match"]
        );
        assert_eq!(
            tokenize("getHTTPResponse-v2"),
            vec!["get", "http", "response", "v", "2"]
        );
        assert_eq!(
            tokenize("allowEmbeddedMatch/oldText"),
            vec!["allow", "embedded", "match", "old", "text"]
        );
    }

    #[test]
    fn bm25_ranks_exact_and_parameter_matches_accurately() {
        let index = ToolSearchIndex::new(vec![
            SearchDocument {
                name: "read".to_string(),
                raw_name: "read".to_string(),
                namespace: "builtin".to_string(),
                description: "Read a file from disk".to_string(),
                summary: "read - Read a file from disk".to_string(),
                param_text: "path offset limit".to_string(),
            },
            SearchDocument {
                name: "hashline__outline".to_string(),
                raw_name: "outline".to_string(),
                namespace: "hashline".to_string(),
                description: "Return a tree-sitter structural outline of a file or directory"
                    .to_string(),
                summary: "hashline__outline - structural outline".to_string(),
                param_text: "path depth nesting level".to_string(),
            },
            SearchDocument {
                name: "hashline__replace_match".to_string(),
                raw_name: "replace_match".to_string(),
                namespace: "hashline".to_string(),
                description: "Replace isolated substring occurrences".to_string(),
                summary: "hashline__replace_match - replace substring".to_string(),
                param_text: "allowEmbeddedMatch replace_from replace_to".to_string(),
            },
            SearchDocument {
                name: "github__list_issues".to_string(),
                raw_name: "list_issues".to_string(),
                namespace: "github".to_string(),
                description: "List repository issues with outline summary".to_string(),
                summary: "github__list_issues - list issues".to_string(),
                param_text: "owner repo state".to_string(),
            },
        ]);

        let outline_hits = index.search("outline", None, None);
        assert!(!outline_hits.is_empty());
        assert_eq!(outline_hits[0].name, "hashline__outline");

        // CamelCase parameter field matching
        let param_hits = index.search("embedded match", None, Some(2));
        assert_eq!(param_hits.len(), 1);
        assert_eq!(param_hits[0].name, "hashline__replace_match");

        // Namespace filter
        let ns_hits = index.search("outline", Some("github"), Some(8));
        assert_eq!(ns_hits.len(), 1);
        assert_eq!(ns_hits[0].name, "github__list_issues");

        // Limit cap
        let limited = index.search("hashline", None, Some(1));
        assert_eq!(limited.len(), 1);
    }

    #[test]
    fn empty_query_returns_deterministic_bounded_list() {
        let index = ToolSearchIndex::new(vec![
            SearchDocument {
                name: "zeta".to_string(),
                raw_name: "zeta".to_string(),
                namespace: "ns".to_string(),
                description: "z".to_string(),
                summary: "z".to_string(),
                param_text: String::new(),
            },
            SearchDocument {
                name: "alpha".to_string(),
                raw_name: "alpha".to_string(),
                namespace: "ns".to_string(),
                description: "a".to_string(),
                summary: "a".to_string(),
                param_text: String::new(),
            },
        ]);
        let hits = index.search("   ", None, Some(1));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "alpha");
        assert!(index.search("alpha", None, Some(0)).is_empty());
    }

    #[test]
    fn extract_schema_param_text_reads_nested_properties() {
        let schema = json!({
            "type": "object",
            "properties": {
                "filePath": { "type": "string", "description": "Target path to inspect" },
                "options": {
                    "type": "object",
                    "properties": {
                        "maxDepth": { "type": "integer", "description": "Traversal depth" }
                    }
                }
            }
        });
        let extracted = extract_schema_param_text(&schema);
        assert!(extracted.contains("filePath"));
        assert!(extracted.contains("Target path to inspect"));
        assert!(extracted.contains("maxDepth"));
        assert!(extracted.contains("Traversal depth"));
    }
}
