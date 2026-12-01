use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

/// Canonical MCP tool names exposed by `hashline mcp` and referenced by
/// Antigravity plugin manifests, Custom Agent allowlists, and hooks.
pub const TOOL_NAMES: &[&str] = &[
    "read",
    "outline",
    "replace",
    "replace_match",
    "insert",
    "copy",
    "move",
    "grep",
    "write",
    "batch",
    "undo_last_change",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    #[serde(rename = "E_CONFIG")]
    Config,
    #[serde(rename = "E_BAD_SHAPE")]
    BadShape,
    #[serde(rename = "E_BAD_REF")]
    BadRef,
    #[serde(rename = "E_SUBSTRING_NOT_FOUND")]
    SubstringNotFound,
    #[serde(rename = "E_MATCH_NOT_ISOLATED")]
    MatchNotIsolated,
    #[serde(rename = "E_STALE_ANCHOR")]
    StaleAnchor,
    #[serde(rename = "E_RANGE_STALE")]
    RangeStale,
    #[serde(rename = "E_NOT_FOUND")]
    NotFound,
    #[serde(rename = "E_ACCESS")]
    Access,
    #[serde(rename = "E_NOT_TEXT")]
    NotText,
    #[serde(rename = "E_UNDO_STALE")]
    UndoStale,
    #[serde(rename = "E_UNDO_UNAVAILABLE")]
    UndoUnavailable,
    #[serde(rename = "E_UNDO_NONE")]
    UndoNone,
    #[serde(rename = "E_FILE_TOO_LARGE")]
    FileTooLarge,
    #[serde(rename = "E_REGISTRY")]
    Registry,
    #[serde(rename = "E_STORE_UNAVAILABLE")]
    StoreUnavailable,
    #[serde(rename = "E_WRITE_HASH_ECHO")]
    WriteHashEcho,
    #[serde(rename = "E_PATH_CHANGED")]
    PathChanged,
    #[serde(rename = "E_BATCH_OVERLAP")]
    BatchOverlap,
    #[serde(rename = "E_OP_ABORTED")]
    OpAborted,
    #[serde(rename = "E_GREP_FAILED")]
    GrepFailed,
    #[serde(rename = "E_GREP_TIMEOUT")]
    GrepTimeout,
}

impl ErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "E_CONFIG",
            Self::BadShape => "E_BAD_SHAPE",
            Self::BadRef => "E_BAD_REF",
            Self::SubstringNotFound => "E_SUBSTRING_NOT_FOUND",
            Self::MatchNotIsolated => "E_MATCH_NOT_ISOLATED",
            Self::StaleAnchor => "E_STALE_ANCHOR",
            Self::RangeStale => "E_RANGE_STALE",
            Self::NotFound => "E_NOT_FOUND",
            Self::Access => "E_ACCESS",
            Self::NotText => "E_NOT_TEXT",
            Self::UndoStale => "E_UNDO_STALE",
            Self::UndoUnavailable => "E_UNDO_UNAVAILABLE",
            Self::UndoNone => "E_UNDO_NONE",
            Self::FileTooLarge => "E_FILE_TOO_LARGE",
            Self::Registry => "E_REGISTRY",
            Self::StoreUnavailable => "E_STORE_UNAVAILABLE",
            Self::WriteHashEcho => "E_WRITE_HASH_ECHO",
            Self::PathChanged => "E_PATH_CHANGED",
            Self::BatchOverlap => "E_BATCH_OVERLAP",
            Self::OpAborted => "E_OP_ABORTED",
            Self::GrepFailed => "E_GREP_FAILED",
            Self::GrepTimeout => "E_GREP_TIMEOUT",
        }
    }
}

#[derive(Debug, Clone, Error)]
#[error("[{code_str}] {message}", code_str = self.code.as_str())]
pub struct HashlineError {
    pub code: ErrorCode,
    pub message: String,
    pub details: Option<Value>,
}

impl HashlineError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(code: ErrorCode, message: impl Into<String>, details: Value) -> Self {
        Self {
            code,
            message: message.into(),
            details: Some(details),
        }
    }

    pub fn formatted_text(&self) -> String {
        format!("[{}] {}", self.code.as_str(), self.message)
    }

    pub fn to_structured_content(&self) -> Value {
        let mut err = json!({
            "code": self.code.as_str(),
            "message": self.formatted_text(),
        });
        if let Some(details) = &self.details {
            err["details"] = details.clone();
        }
        json!({
            "ok": false,
            "kind": "error",
            "error": err,
        })
    }
}

pub type HashlineResult<T> = std::result::Result<T, HashlineError>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Image {
        data: String,
        #[serde(rename = "mimeType")]
        mime_type: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolOutput {
    pub content: Vec<ContentBlock>,
    #[serde(rename = "structuredContent")]
    pub structured_content: Value,
    #[serde(rename = "isError")]
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok_text(text: String, mut structured: Value) -> Self {
        if let Some(obj) = structured.as_object_mut() {
            obj.insert("ok".to_string(), Value::Bool(true));
        }
        Self {
            content: vec![ContentBlock::Text { text }],
            structured_content: structured,
            is_error: false,
        }
    }

    pub fn ok_blocks(content: Vec<ContentBlock>, mut structured: Value) -> Self {
        if let Some(obj) = structured.as_object_mut() {
            obj.insert("ok".to_string(), Value::Bool(true));
        }
        Self {
            content,
            structured_content: structured,
            is_error: false,
        }
    }

    pub fn from_error(err: &HashlineError) -> Self {
        Self {
            content: vec![ContentBlock::Text {
                text: err.formatted_text(),
            }],
            structured_content: err.to_structured_content(),
            is_error: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AnchorRow {
    pub line: usize,
    pub text: String,
    pub anchor: String,
    pub rendered: String,
}

pub const HASH_SEP: char = '│';

pub fn format_anchor_row(anchor: &str, text: &str) -> String {
    format!("{anchor}{HASH_SEP}{text}")
}
