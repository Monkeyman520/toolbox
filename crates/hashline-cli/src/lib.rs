pub mod anchor_table;
pub mod auto_read_all;
pub mod batch;
pub mod cli;
pub mod config;
pub mod copy_move;
pub mod diff;
pub mod edit;
pub mod error;
pub mod fidelity;
pub mod fs_util;
pub mod grep;
pub mod hasher;
pub mod hook;
pub mod install;
pub mod mcp;
pub mod outline;
pub mod read;
pub mod registry;
pub mod replace_match;
pub mod store;
pub mod undo;
pub mod write;

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::config::{
    AutoReadAllMode, AutoReadWriteMode, Config, load_config, resolve_state_dir, save_config,
};
use crate::error::{ErrorCode, HashlineError, HashlineResult};
use crate::fs_util::HostContext;
use crate::registry::AnchorRegistry;
use crate::store::HashStore;

pub struct HashlineEngine {
    pub host: HostContext,
    pub state_dir: PathBuf,
    pub config: Mutex<Config>,
    pub store: Mutex<HashStore>,
    pub registry: Mutex<AnchorRegistry>,
}

impl HashlineEngine {
    pub fn open(
        cwd: Option<PathBuf>,
        root: Option<PathBuf>,
        restrict_root: bool,
        explicit_state_dir: Option<&Path>,
        session_key: impl Into<String>,
    ) -> HashlineResult<Self> {
        let effective_cwd = match cwd {
            Some(c) => c,
            None => std::env::current_dir().map_err(|e| {
                HashlineError::new(ErrorCode::Access, format!("Failed to resolve cwd: {e}"))
            })?,
        };
        let effective_root = if restrict_root {
            Some(root.unwrap_or_else(|| effective_cwd.clone()))
        } else {
            root
        };
        let host = HostContext::new(effective_cwd, effective_root)?;
        let state_dir = resolve_state_dir(explicit_state_dir)?;
        let (config, _corrupted) = load_config(&state_dir)?;
        let store = HashStore::open(&state_dir)?;
        let _ = store.prune_expired_undo(config.undo_retention_days);
        let missing = store.prune_missing_snapshots().unwrap_or_default();
        let mut registry = AnchorRegistry::new(&state_dir, session_key)?;
        for m in missing {
            registry.free_path(&m);
        }

        Ok(Self {
            host,
            state_dir,
            config: Mutex::new(config),
            store: Mutex::new(store),
            registry: Mutex::new(registry),
        })
    }

    pub fn update_config_kv(&self, pairs: &[String], reset: bool) -> HashlineResult<Config> {
        let mut cfg = self
            .config
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Config lock poisoned"))?;
        if reset {
            *cfg = Config::default();
        }
        for raw in pairs {
            let Some((k, v)) = raw.split_once('=') else {
                return Err(HashlineError::new(
                    ErrorCode::Config,
                    format!("Expected `key=value`, got `{raw}`."),
                ));
            };
            apply_config_setting(&mut cfg, k.trim(), v.trim())?;
        }
        cfg.clamp();
        save_config(&self.state_dir, &cfg)?;
        Ok(cfg.clone())
    }

    pub fn clear_anchors(&self) -> HashlineResult<()> {
        let mut reg = self
            .registry
            .lock()
            .map_err(|_| HashlineError::new(ErrorCode::Registry, "Registry lock poisoned"))?;
        reg.clear();
        Ok(())
    }
}

fn parse_bool(val: &str, key: &str) -> HashlineResult<bool> {
    match val.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        _ => Err(HashlineError::new(
            ErrorCode::Config,
            format!("Invalid boolean for `{key}`: `{val}`."),
        )),
    }
}

fn apply_config_setting(cfg: &mut Config, key: &str, val: &str) -> HashlineResult<()> {
    match key {
        "autoRead" => cfg.auto_read = parse_bool(val, key)?,
        "autoReadWrite" => {
            cfg.auto_read_write = match val.to_ascii_lowercase().as_str() {
                "full" => AutoReadWriteMode::Full,
                "summary" => AutoReadWriteMode::Summary,
                "off" => AutoReadWriteMode::Off,
                _ => {
                    return Err(HashlineError::new(
                        ErrorCode::Config,
                        format!("Invalid `autoReadWrite`: `{val}` (expected full|summary|off)."),
                    ));
                }
            }
        }
        "autoReadAll" => {
            cfg.auto_read_all = match val.to_ascii_lowercase().as_str() {
                "off" | "false" => AutoReadAllMode::Off,
                "outline" => AutoReadAllMode::Outline,
                "full" | "on" | "true" => AutoReadAllMode::Full,
                _ => {
                    return Err(HashlineError::new(
                        ErrorCode::Config,
                        format!("Invalid `autoReadAll`: `{val}` (expected off|outline|full)."),
                    ));
                }
            }
        }
        "autoReadAllRequireGit" => cfg.auto_read_all_require_git = parse_bool(val, key)?,
        "autoReadAllIgnore" => {
            cfg.auto_read_all_ignore = if val.is_empty() {
                Vec::new()
            } else {
                val.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            };
        }
        "autoReadAllMaxBytes" => {
            let lower = val.to_ascii_lowercase();
            if lower.is_empty() || matches!(lower.as_str(), "default" | "none" | "null") {
                cfg.auto_read_all_max_bytes = None;
            } else {
                let parsed = val.parse::<usize>().map_err(|_| {
                    HashlineError::new(
                        ErrorCode::Config,
                        format!(
                            "Invalid integer for `autoReadAllMaxBytes`: `{val}` (expected bytes or default|none|null)."
                        ),
                    )
                })?;
                cfg.auto_read_all_max_bytes = Some(parsed);
            }
        }
        "anchorGrepEnabled" => cfg.anchor_grep_enabled = parse_bool(val, key)?,
        "copyMoveEnabled" => cfg.copy_move_enabled = parse_bool(val, key)?,
        "replaceMatchEnabled" => cfg.replace_match_enabled = parse_bool(val, key)?,
        "outlineEnabled" => cfg.outline_enabled = parse_bool(val, key)?,
        "requirePath" => cfg.require_path = parse_bool(val, key)?,
        "strictInput" => cfg.strict_input = parse_bool(val, key)?,
        "diffContextLines" => {
            cfg.diff_context_lines = val.parse::<usize>().map_err(|_| {
                HashlineError::new(
                    ErrorCode::Config,
                    format!("Invalid integer for `diffContextLines`: `{val}`."),
                )
            })?;
        }
        "undoRetentionDays" => {
            cfg.undo_retention_days = val.parse::<u32>().map_err(|_| {
                HashlineError::new(
                    ErrorCode::Config,
                    format!("Invalid integer for `undoRetentionDays`: `{val}`."),
                )
            })?;
        }
        "grepTimeoutMs" => {
            cfg.grep_timeout_ms = val.parse::<u64>().map_err(|_| {
                HashlineError::new(
                    ErrorCode::Config,
                    format!("Invalid integer for `grepTimeoutMs`: `{val}`."),
                )
            })?;
        }
        "defaultAnchors" => cfg.default_anchors = parse_bool(val, key)?,
        other => {
            return Err(HashlineError::new(
                ErrorCode::Config,
                format!("Unknown configuration key `{other}`."),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod core_ops_tests {
    use std::fs;
    use tempfile::TempDir;

    use crate::HashlineEngine;
    use crate::batch::{BatchOp, BatchRequest, execute_batch};
    use crate::copy_move::{CopyMoveRequest, execute_copy, execute_move};
    use crate::edit::{InsertRequest, ReplaceRequest, execute_insert, execute_replace};
    use crate::error::ErrorCode;
    use crate::read::{ReadRequest, execute_read};
    use crate::replace_match::{ReplaceMatchRequest, execute_replace_match};
    use crate::undo::{UndoRequest, execute_undo};
    use crate::write::{WriteRequest, execute_write};

    fn test_engine(ws: &TempDir, state: &TempDir, sess: &str) -> HashlineEngine {
        HashlineEngine::open(
            Some(ws.path().to_path_buf()),
            Some(ws.path().to_path_buf()),
            true,
            Some(state.path()),
            sess,
        )
        .unwrap()
    }

    fn anchors_from_read(out: &crate::error::ToolOutput) -> Vec<String> {
        out.structured_content["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["anchor"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn read_replace_insert_stale_drift_and_persistent_undo() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let file = ws.path().join("demo.ts");
        fs::write(&file, "line1\r\nconst x = 1;\r\nline1\r\n").unwrap();

        let eng = test_engine(&ws, &state, "s1");
        let r = execute_read(
            &eng,
            &ReadRequest {
                path: "demo.ts".into(),
                offset: None,
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        let a = anchors_from_read(&r);
        assert_eq!(a.len(), 3);
        assert_ne!(a[0], a[2]); // identical lines get unique anchors

        // Replace middle line
        let rep = execute_replace(
            &eng,
            &ReplaceRequest {
                remove_from: a[1].clone(),
                remove_to: a[1].clone(),
                text: "const x = 2;".into(),
                path: None,
            },
        )
        .unwrap();
        assert_eq!(rep.structured_content["classification"], "applied");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "line1\r\nconst x = 2;\r\nline1\r\n"
        );

        // Insert after line 1
        let ins = execute_insert(
            &eng,
            &InsertRequest {
                anchor: a[0].clone(),
                direction: "after".into(),
                text: "// inserted".into(),
                path: None,
            },
        )
        .unwrap();
        assert_eq!(ins.structured_content["verb"], "inserted");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "line1\r\n// inserted\r\nconst x = 2;\r\nline1\r\n"
        );

        // Simulate external drift on line 1 -> [E_RANGE_STALE] with fresh anchors
        fs::write(&file, "DRIFTED\r\n// inserted\r\nconst x = 2;\r\nline1\r\n").unwrap();
        let err = execute_replace(
            &eng,
            &ReplaceRequest {
                remove_from: a[0].clone(),
                remove_to: a[0].clone(),
                text: "nope".into(),
                path: None,
            },
        )
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::RangeStale);

        // Undo refused with [E_UNDO_STALE] while drifted, then succeeds when reverted to post-edit state
        let undo_stale = execute_undo(
            &eng,
            &UndoRequest {
                path: "demo.ts".into(),
            },
        )
        .unwrap_err();
        assert_eq!(undo_stale.code, ErrorCode::UndoStale);

        // Restore exact post-edit bytes, open a BRAND NEW engine (simulating restart), and undo!
        fs::write(&file, "line1\r\n// inserted\r\nconst x = 2;\r\nline1\r\n").unwrap();
        let eng2 = test_engine(&ws, &state, "s2-after-restart");
        let undone = execute_undo(
            &eng2,
            &UndoRequest {
                path: "demo.ts".into(),
            },
        )
        .unwrap();
        assert_eq!(undone.structured_content["verb"], "undone");
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "line1\r\nconst x = 2;\r\nline1\r\n"
        );
    }

    #[test]
    fn replace_match_isolation_write_echo_copy_move_and_atomic_batch() {
        let ws = TempDir::new().unwrap();
        let state = TempDir::new().unwrap();
        let fa = ws.path().join("a.rs");
        let fb = ws.path().join("b.rs");
        fs::write(
            &fa,
            "let ctx = createContext(Context);\nlet b = 2;\nlet c = 3;\n",
        )
        .unwrap();
        fs::write(&fb, "fn target() {}\n").unwrap();

        let eng = test_engine(&ws, &state, "s-batch");
        let ra = execute_read(
            &eng,
            &ReadRequest {
                path: "a.rs".into(),
                offset: None,
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        let aa = anchors_from_read(&ra);

        // Embedded match rejected without allowEmbeddedMatch
        let emb_err = execute_replace_match(
            &eng,
            &ReplaceMatchRequest {
                replace_from: aa[0].clone(),
                replace_to: aa[0].clone(),
                needle: "Context".into(),
                replacement: "Ctx".into(),
                allow_embedded_match: false,
                path: None,
            },
        )
        .unwrap_err();
        assert_eq!(emb_err.code, ErrorCode::MatchNotIsolated);

        // Isolated match succeeds
        let ok_rm = execute_replace_match(
            &eng,
            &ReplaceMatchRequest {
                replace_from: aa[0].clone(),
                replace_to: aa[0].clone(),
                needle: "createContext".into(),
                replacement: "makeContext".into(),
                allow_embedded_match: false,
                path: None,
            },
        )
        .unwrap();
        assert_eq!(ok_rm.structured_content["classification"], "applied");

        // Re-read a.rs & read b.rs for batch + cross-file copy/move
        let ra2 = execute_read(
            &eng,
            &ReadRequest {
                path: "a.rs".into(),
                offset: None,
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        let aa2 = anchors_from_read(&ra2);
        let rb = execute_read(
            &eng,
            &ReadRequest {
                path: "b.rs".into(),
                offset: None,
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        let ab = anchors_from_read(&rb);

        // Overlapping batch rejected unwritten
        let overlap_err = execute_batch(
            &eng,
            &BatchRequest {
                operations: vec![
                    BatchOp::Replace {
                        remove_from: aa2[0].clone(),
                        remove_to: aa2[1].clone(),
                        text: "x".into(),
                        path: None,
                    },
                    BatchOp::Replace {
                        remove_from: aa2[1].clone(),
                        remove_to: aa2[2].clone(),
                        text: "y".into(),
                        path: None,
                    },
                ],
            },
        )
        .unwrap_err();
        assert_eq!(overlap_err.code, ErrorCode::BatchOverlap);

        // Valid batch with disjoint replace + before/after composition on same anchor
        let batch_ok = execute_batch(
            &eng,
            &BatchRequest {
                operations: vec![
                    BatchOp::Insert {
                        anchor: aa2[1].clone(),
                        direction: "before".into(),
                        text: "// before b".into(),
                        path: None,
                    },
                    BatchOp::Insert {
                        anchor: aa2[1].clone(),
                        direction: "after".into(),
                        text: "// after b".into(),
                        path: None,
                    },
                    BatchOp::Replace {
                        remove_from: aa2[2].clone(),
                        remove_to: aa2[2].clone(),
                        text: "let c = 30;".into(),
                        path: None,
                    },
                ],
            },
        )
        .unwrap();
        assert_eq!(batch_ok.structured_content["operationsCount"], 3);
        let a_after = fs::read_to_string(&fa).unwrap();
        assert!(a_after.contains("// before b\nlet b = 2;\n// after b\nlet c = 30;\n"));

        // Single undo reverts the whole batch!
        execute_undo(
            &eng,
            &UndoRequest {
                path: "a.rs".into(),
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&fa).unwrap(),
            "let ctx = makeContext(Context);\nlet b = 2;\nlet c = 3;\n"
        );

        // Cross-file copy & move
        let ra3 = execute_read(
            &eng,
            &ReadRequest {
                path: "a.rs".into(),
                offset: None,
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        let aa3 = anchors_from_read(&ra3);
        execute_copy(
            &eng,
            &CopyMoveRequest {
                source_from: aa3[1].clone(),
                source_to: aa3[1].clone(),
                anchor: ab[0].clone(),
                direction: "after".into(),
                path: None,
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&fb).unwrap(),
            "fn target() {}\nlet b = 2;\n"
        );

        let rb2 = execute_read(
            &eng,
            &ReadRequest {
                path: "b.rs".into(),
                offset: None,
                limit: None,
                anchors: None,
            },
        )
        .unwrap();
        let ab2 = anchors_from_read(&rb2);
        execute_move(
            &eng,
            &CopyMoveRequest {
                source_from: aa3[2].clone(),
                source_to: aa3[2].clone(),
                anchor: ab2[1].clone(),
                direction: "after".into(),
                path: None,
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&fa).unwrap(),
            "let ctx = makeContext(Context);\nlet b = 2;\n"
        );
        assert_eq!(
            fs::read_to_string(&fb).unwrap(),
            "fn target() {}\nlet b = 2;\nlet c = 3;\n"
        );

        // Write hash-echo refused without modifying file
        let echo_err = execute_write(
            &eng,
            &WriteRequest {
                path: "b.rs".into(),
                content: format!("{}│stolen\n", ab2[0]),
            },
        )
        .unwrap_err();
        assert_eq!(echo_err.code, ErrorCode::WriteHashEcho);
        assert!(fs::read_to_string(&fb).unwrap().contains("let c = 3;"));

        // Clean write succeeds and returns full auto-read anchors
        let w_ok = execute_write(
            &eng,
            &WriteRequest {
                path: "new_dir/fresh.txt".into(),
                content: "alpha\nbeta\n".into(),
            },
        )
        .unwrap();
        assert_eq!(
            w_ok.structured_content["lines"].as_array().unwrap().len(),
            2
        );
    }
}
