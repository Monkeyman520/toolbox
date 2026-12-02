use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::cli::{
    BinaryMode, HostTarget, InstallArgs, InstallScope, PrintConfigArgs, PrintHostTarget,
    UninstallArgs,
};
use crate::config::home_dir;
use crate::error::{ErrorCode, HashlineError, HashlineResult, TOOL_NAMES};
use crate::fs_util::atomic_write_file;

const PLUGIN_JSON_TEMPLATE: &str = include_str!("../../../plugins/hashline/plugin.json");
const AGENT_MD_TEMPLATE: &str = include_str!("../../../plugins/hashline/agents/hashline.md");
const SKILL_MD_TEMPLATE: &str = include_str!("../../../plugins/hashline/skills/hashline/SKILL.md");
const RULES_MD_TEMPLATE: &str = include_str!("../../../plugins/hashline/rules/AGENTS.md");
const BIN_STEM: &str = "hashline";

#[derive(Debug, Clone)]
pub struct InstallReport {
    pub host: String,
    pub path: PathBuf,
    pub action: String,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default)]
struct MiseEnv {
    mise_data_dir: Option<PathBuf>,
    local_app_data: Option<PathBuf>,
    xdg_data_home: Option<PathBuf>,
    home: Option<PathBuf>,
}

impl MiseEnv {
    fn from_process() -> Self {
        Self {
            mise_data_dir: non_empty_env_path("MISE_DATA_DIR"),
            local_app_data: non_empty_env_path("LOCALAPPDATA"),
            xdg_data_home: non_empty_env_path("XDG_DATA_HOME"),
            home: home_dir(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedBinary {
    pub path: PathBuf,
    pub mode_label: &'static str,
    pub warning: Option<String>,
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn mise_data_dir(env: &MiseEnv, is_windows: bool) -> Option<PathBuf> {
    if let Some(dir) = &env.mise_data_dir {
        return Some(dir.clone());
    }
    if is_windows {
        env.local_app_data
            .as_ref()
            .map(|d| d.join("mise"))
            .or_else(|| {
                env.home
                    .as_ref()
                    .map(|h| h.join("AppData").join("Local").join("mise"))
            })
    } else {
        env.xdg_data_home
            .as_ref()
            .map(|d| d.join("mise"))
            .or_else(|| {
                env.home
                    .as_ref()
                    .map(|h| h.join(".local").join("share").join("mise"))
            })
    }
}

fn normalize_path_segments(path: &Path, is_windows: bool) -> Vec<String> {
    let raw = path.to_string_lossy();
    let trimmed = if is_windows {
        raw.strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .or_else(|| raw.strip_prefix(r"\\?\").map(ToOwned::to_owned))
            .unwrap_or_else(|| raw.into_owned())
    } else {
        raw.into_owned()
    };

    trimmed
        .split(['/', '\\'])
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .map(|seg| {
            if is_windows {
                seg.to_ascii_lowercase()
            } else {
                seg.to_string()
            }
        })
        .collect()
}

fn is_under_mise_installs(exe: &Path, data_dir: &Path, is_windows: bool) -> bool {
    let installs_dir = data_dir.join("installs");
    let exe_segs = normalize_path_segments(exe, is_windows);
    let installs_segs = normalize_path_segments(&installs_dir, is_windows);
    !installs_segs.is_empty()
        && exe_segs.len() > installs_segs.len()
        && exe_segs[..installs_segs.len()] == installs_segs[..]
}

fn probe_mise_shim(shims_dir: &Path, bin_stem: &str, is_windows: bool) -> Option<PathBuf> {
    let candidates: Vec<String> = if is_windows {
        vec![
            format!("{bin_stem}.exe"),
            format!("{bin_stem}.cmd"),
            bin_stem.to_string(),
        ]
    } else {
        vec![bin_stem.to_string()]
    };

    candidates
        .into_iter()
        .map(|name| shims_dir.join(name))
        .find(|candidate| candidate.is_file())
}

fn resolve_binary_with_env(
    explicit: Option<&Path>,
    mode: BinaryMode,
    current_exe: &Path,
    bin_stem: &str,
    env: &MiseEnv,
    is_windows: bool,
) -> HashlineResult<ResolvedBinary> {
    if let Some(p) = explicit {
        return Ok(ResolvedBinary {
            path: p.to_path_buf(),
            mode_label: "explicit (--binary)",
            warning: None,
        });
    }

    match mode {
        BinaryMode::Command => Ok(ResolvedBinary {
            path: PathBuf::from(bin_stem),
            mode_label: "command",
            warning: None,
        }),
        BinaryMode::Exact => Ok(ResolvedBinary {
            path: current_exe.to_path_buf(),
            mode_label: "exact",
            warning: None,
        }),
        BinaryMode::Shim => {
            let data_dir = mise_data_dir(env, is_windows).ok_or_else(|| {
                HashlineError::new(
                    ErrorCode::Config,
                    "Could not determine mise data directory; set `MISE_DATA_DIR` and run `mise reshim`.",
                )
            })?;
            let shims_dir = data_dir.join("shims");
            if let Some(shim) = probe_mise_shim(&shims_dir, bin_stem, is_windows) {
                Ok(ResolvedBinary {
                    path: shim,
                    mode_label: "shim",
                    warning: None,
                })
            } else {
                Err(HashlineError::new(
                    ErrorCode::Config,
                    format!(
                        "mise shim for `{bin_stem}` was not found under `{}`; run `mise reshim` and retry (or pass `--binary-mode exact` / `--binary-mode command`).",
                        shims_dir.display()
                    ),
                ))
            }
        }
        BinaryMode::Auto => {
            if let Some(data_dir) = mise_data_dir(env, is_windows)
                && is_under_mise_installs(current_exe, &data_dir, is_windows)
            {
                let shims_dir = data_dir.join("shims");
                if let Some(shim) = probe_mise_shim(&shims_dir, bin_stem, is_windows) {
                    return Ok(ResolvedBinary {
                        path: shim,
                        mode_label: "auto (mise shim)",
                        warning: None,
                    });
                }
                return Ok(ResolvedBinary {
                    path: current_exe.to_path_buf(),
                    mode_label: "auto (exact fallback)",
                    warning: Some(format!(
                        "Detected mise install at `{}`, but no shim was found under `{}`. Run `mise reshim` and re-run `{bin_stem} install` so future `mise upgrade` runs stay linked.",
                        current_exe.display(),
                        shims_dir.display()
                    )),
                });
            }

            Ok(ResolvedBinary {
                path: current_exe.to_path_buf(),
                mode_label: "auto (exact)",
                warning: None,
            })
        }
    }
}

fn resolve_binary(explicit: Option<&Path>, mode: BinaryMode) -> HashlineResult<ResolvedBinary> {
    if let Some(p) = explicit {
        return Ok(ResolvedBinary {
            path: p.to_path_buf(),
            mode_label: "explicit (--binary)",
            warning: None,
        });
    }
    if mode == BinaryMode::Command {
        return Ok(ResolvedBinary {
            path: PathBuf::from(BIN_STEM),
            mode_label: "command",
            warning: None,
        });
    }
    let current_exe = std::env::current_exe().map_err(|err| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to resolve current hashline executable: {err}"),
        )
    })?;
    let env = MiseEnv::from_process();
    resolve_binary_with_env(None, mode, &current_exe, BIN_STEM, &env, cfg!(windows))
}

fn render_plugin_json() -> HashlineResult<String> {
    let mut manifest: Value = serde_json::from_str(PLUGIN_JSON_TEMPLATE).map_err(|err| {
        HashlineError::new(
            ErrorCode::Config,
            format!("Invalid embedded plugin.json template: {err}"),
        )
    })?;
    manifest["version"] = json!(env!("CARGO_PKG_VERSION"));
    Ok(format!(
        "{}\n",
        serde_json::to_string_pretty(&manifest).unwrap()
    ))
}

fn quote_shell_arg(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.contains(' ') || raw.contains('\t') {
        format!("\"{raw}\"")
    } else {
        raw.into_owned()
    }
}

fn require_home() -> HashlineResult<PathBuf> {
    home_dir().ok_or_else(|| {
        HashlineError::new(ErrorCode::Config, "Could not resolve user home directory.")
    })
}

fn current_cwd() -> HashlineResult<PathBuf> {
    std::env::current_dir().map_err(|err| {
        HashlineError::new(ErrorCode::Access, format!("Could not resolve cwd: {err}"))
    })
}

pub fn run_install(args: &InstallArgs) -> HashlineResult<Vec<InstallReport>> {
    let resolved = resolve_binary(args.binary.as_deref(), args.binary_mode)?;
    let binary = &resolved.path;
    let targets: Vec<HostTarget> = match args.host {
        HostTarget::All => vec![
            HostTarget::Antigravity,
            HostTarget::ClaudeCode,
            HostTarget::Codex,
            HostTarget::Cursor,
            HostTarget::GeminiCli,
            HostTarget::Opencode,
        ],
        single => vec![single],
    };

    let mut reports = Vec::new();
    for target in targets {
        let mut rep = match target {
            HostTarget::Antigravity => install_antigravity(
                args.scope,
                args.target_dir.as_deref(),
                binary,
                args.strict_hook,
            )?,
            HostTarget::ClaudeCode => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                install_json_mcp_servers(&path, "claude-code", binary)?
            }
            HostTarget::Cursor => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                install_json_mcp_servers(&path, "cursor", binary)?
            }
            HostTarget::GeminiCli => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                install_json_mcp_servers(&path, "gemini-cli", binary)?
            }
            HostTarget::Codex => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                install_codex_toml(&path, binary)?
            }
            HostTarget::Opencode => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                install_opencode_json(&path, binary)?
            }
            HostTarget::All => unreachable!(),
        };

        let mut header_notes = vec![
            format!("Version: v{}", env!("CARGO_PKG_VERSION")),
            format!("Binary mode: {}", resolved.mode_label),
            format!("Binary: {}", binary.display()),
        ];
        if let Some(warning) = &resolved.warning {
            header_notes.push(format!("Warning: {warning}"));
        }
        header_notes.extend(rep.notes);
        header_notes.push(
            "Upgrade note: Routine code upgrades apply automatically after `mise upgrade`. Re-run `hashline install` (or configure `mise` `postinstall`) whenever embedded plugin templates (`SKILL.md`, `AGENTS.md`, `agents/*.md`, `hooks.json`) change."
                .to_string(),
        );
        rep.notes = header_notes;
        reports.push(rep);
    }
    Ok(reports)
}

pub fn run_uninstall(args: &UninstallArgs) -> HashlineResult<Vec<InstallReport>> {
    let targets: Vec<HostTarget> = match args.host {
        HostTarget::All => vec![
            HostTarget::Antigravity,
            HostTarget::ClaudeCode,
            HostTarget::Codex,
            HostTarget::Cursor,
            HostTarget::GeminiCli,
            HostTarget::Opencode,
        ],
        single => vec![single],
    };

    let mut reports = Vec::new();
    for target in targets {
        let rep = match target {
            HostTarget::Antigravity => {
                uninstall_antigravity(args.scope, args.target_dir.as_deref())?
            }
            HostTarget::ClaudeCode => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                uninstall_json_mcp_servers(&path, "claude-code")?
            }
            HostTarget::Cursor => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                uninstall_json_mcp_servers(&path, "cursor")?
            }
            HostTarget::GeminiCli => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                uninstall_json_mcp_servers(&path, "gemini-cli")?
            }
            HostTarget::Codex => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                uninstall_codex_toml(&path)?
            }
            HostTarget::Opencode => {
                let path =
                    resolve_host_config_path(target, args.scope, args.config_path.as_deref())?;
                uninstall_opencode_json(&path)?
            }
            HostTarget::All => unreachable!(),
        };
        reports.push(rep);
    }
    Ok(reports)
}

pub fn render_print_config(args: &PrintConfigArgs) -> HashlineResult<String> {
    let resolved = resolve_binary(args.binary.as_deref(), args.binary_mode)?;
    if let Some(warning) = &resolved.warning {
        eprintln!("warning: {warning}");
    }
    let bin_str = resolved.path.to_string_lossy().into_owned();
    let snippet = match args.host {
        PrintHostTarget::Antigravity => {
            serde_json::to_string_pretty(&antigravity_mcp_json(&bin_str)).unwrap()
        }
        PrintHostTarget::ClaudeCode
        | PrintHostTarget::Cursor
        | PrintHostTarget::GeminiCli
        | PrintHostTarget::Generic => serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "hashline": {
                    "command": bin_str,
                    "args": ["mcp"]
                }
            }
        }))
        .unwrap(),
        PrintHostTarget::Opencode => serde_json::to_string_pretty(&json!({
            "mcp": {
                "hashline": {
                    "type": "local",
                    "command": [bin_str, "mcp"],
                    "enabled": true
                }
            }
        }))
        .unwrap(),
        PrintHostTarget::Codex => {
            let escaped = bin_str.replace('\\', "\\\\").replace('"', "\\\"");
            format!("[mcp_servers.hashline]\ncommand = \"{escaped}\"\nargs = [\"mcp\"]")
        }
    };
    Ok(snippet)
}

fn resolve_antigravity_dir(
    scope: InstallScope,
    target_dir: Option<&Path>,
) -> HashlineResult<PathBuf> {
    if let Some(dir) = target_dir {
        return Ok(dir.to_path_buf());
    }
    match scope {
        InstallScope::Global => Ok(require_home()?
            .join(".gemini")
            .join("config")
            .join("plugins")
            .join("hashline")),
        InstallScope::Workspace => Ok(current_cwd()?
            .join(".agents")
            .join("plugins")
            .join("hashline")),
    }
}

fn resolve_host_config_path(
    host: HostTarget,
    scope: InstallScope,
    explicit: Option<&Path>,
) -> HashlineResult<PathBuf> {
    if let Some(p) = explicit {
        return Ok(p.to_path_buf());
    }
    match (host, scope) {
        (HostTarget::ClaudeCode, InstallScope::Global) => Ok(require_home()?.join(".claude.json")),
        (HostTarget::ClaudeCode, InstallScope::Workspace) => Ok(current_cwd()?.join(".mcp.json")),
        (HostTarget::Codex, InstallScope::Global) => {
            Ok(require_home()?.join(".codex").join("config.toml"))
        }
        (HostTarget::Codex, InstallScope::Workspace) => {
            Ok(current_cwd()?.join(".codex").join("config.toml"))
        }
        (HostTarget::Cursor, InstallScope::Global) => {
            Ok(require_home()?.join(".cursor").join("mcp.json"))
        }
        (HostTarget::Cursor, InstallScope::Workspace) => {
            Ok(current_cwd()?.join(".cursor").join("mcp.json"))
        }
        (HostTarget::GeminiCli, InstallScope::Global) => {
            Ok(require_home()?.join(".gemini").join("settings.json"))
        }
        (HostTarget::GeminiCli, InstallScope::Workspace) => {
            Ok(current_cwd()?.join(".gemini").join("settings.json"))
        }
        (HostTarget::Opencode, InstallScope::Global) => Ok(require_home()?
            .join(".config")
            .join("opencode")
            .join("opencode.json")),
        (HostTarget::Opencode, InstallScope::Workspace) => Ok(current_cwd()?.join("opencode.json")),
        _ => Err(HashlineError::new(
            ErrorCode::Config,
            "Unsupported host target for config file resolution.",
        )),
    }
}

fn antigravity_mcp_json(binary_str: &str) -> Value {
    let mut eager_tools = Map::new();
    for &tool in TOOL_NAMES {
        eager_tools.insert(tool.to_string(), json!({ "eager": true }));
    }
    json!({
        "mcpServers": {
            "hashline": {
                "command": binary_str,
                "args": ["mcp"],
                "tools": eager_tools
            }
        }
    })
}

fn install_antigravity(
    scope: InstallScope,
    target_dir: Option<&Path>,
    binary: &Path,
    strict_hook: bool,
) -> HashlineResult<InstallReport> {
    let dir = resolve_antigravity_dir(scope, target_dir)?;
    let bin_str = binary.to_string_lossy().into_owned();
    let quoted_bin = quote_shell_arg(binary);

    fs::create_dir_all(dir.join("agents")).map_err(|e| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to create `{}`: {e}", dir.display()),
        )
    })?;
    fs::create_dir_all(dir.join("skills").join("hashline")).map_err(|e| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to create skills dir: {e}"),
        )
    })?;
    fs::create_dir_all(dir.join("rules")).map_err(|e| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to create rules dir: {e}"),
        )
    })?;

    let mcp_cfg = antigravity_mcp_json(&bin_str);
    let hooks_cfg = json!({
        "hashline-strict-guard": {
            "enabled": strict_hook,
            "PreToolUse": [
                {
                    "matcher": "*",
                    "hooks": [
                        {
                            "type": "command",
                            "command": format!("{quoted_bin} hook pre-tool-use"),
                            "timeout": 10
                        }
                    ]
                }
            ],
            "SessionStart": [
                {
                    "type": "command",
                    "command": format!("{quoted_bin} hook session-start"),
                    "timeout": 15
                }
            ]
        }
    });

    let plugin_json = render_plugin_json()?;
    atomic_write_file(&dir.join("plugin.json"), plugin_json.as_bytes(), None)?;
    atomic_write_file(
        &dir.join("mcp_config.json"),
        format!("{}\n", serde_json::to_string_pretty(&mcp_cfg).unwrap()).as_bytes(),
        None,
    )?;
    atomic_write_file(
        &dir.join("hooks.json"),
        format!("{}\n", serde_json::to_string_pretty(&hooks_cfg).unwrap()).as_bytes(),
        None,
    )?;
    atomic_write_file(
        &dir.join("agents").join("hashline.md"),
        AGENT_MD_TEMPLATE.as_bytes(),
        None,
    )?;
    atomic_write_file(
        &dir.join("skills").join("hashline").join("SKILL.md"),
        SKILL_MD_TEMPLATE.as_bytes(),
        None,
    )?;
    atomic_write_file(
        &dir.join("rules").join("AGENTS.md"),
        RULES_MD_TEMPLATE.as_bytes(),
        None,
    )?;

    Ok(InstallReport {
        host: "antigravity".to_string(),
        path: dir,
        action: "installed".to_string(),
        notes: vec![
            format!(
                "Strict PreToolUse hook: {}",
                if strict_hook {
                    "enabled"
                } else {
                    "disabled (default hybrid mode)"
                }
            ),
            "Works across Antigravity App, Antigravity CLI (`agy`), and Antigravity IDE."
                .to_string(),
            "Note: `~/.gemini/config/config.json` was NOT read or modified.".to_string(),
        ],
    })
}

fn uninstall_antigravity(
    scope: InstallScope,
    target_dir: Option<&Path>,
) -> HashlineResult<InstallReport> {
    let dir = resolve_antigravity_dir(scope, target_dir)?;
    let action = if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| {
            HashlineError::new(
                ErrorCode::Access,
                format!("Failed to remove `{}`: {e}", dir.display()),
            )
        })?;
        "uninstalled".to_string()
    } else {
        "not_installed".to_string()
    };
    Ok(InstallReport {
        host: "antigravity".to_string(),
        path: dir,
        action,
        notes: vec!["Note: `~/.gemini/config/config.json` was NOT read or modified.".to_string()],
    })
}

fn read_json_object_or_empty(path: &Path) -> HashlineResult<Map<String, Value>> {
    if !path.exists() {
        return Ok(Map::new());
    }
    let raw = fs::read_to_string(path).map_err(|e| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to read `{}`: {e}", path.display()),
        )
    })?;
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    let val: Value = serde_json::from_str(&raw).map_err(|e| {
        HashlineError::new(
            ErrorCode::Config,
            format!("Existing JSON `{}` is invalid: {e}", path.display()),
        )
    })?;
    val.as_object().cloned().ok_or_else(|| {
        HashlineError::new(
            ErrorCode::Config,
            format!("Existing JSON `{}` root must be an object.", path.display()),
        )
    })
}

fn install_json_mcp_servers(
    path: &Path,
    host_label: &str,
    binary: &Path,
) -> HashlineResult<InstallReport> {
    let mut root = read_json_object_or_empty(path)?;
    let servers = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(map) = servers.as_object_mut() else {
        return Err(HashlineError::new(
            ErrorCode::Config,
            format!("`mcpServers` in `{}` is not a JSON object.", path.display()),
        ));
    };
    map.insert(
        "hashline".to_string(),
        json!({
            "command": binary.to_string_lossy(),
            "args": ["mcp"]
        }),
    );

    let encoded = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root)).unwrap()
    );
    atomic_write_file(path, encoded.as_bytes(), None)?;
    Ok(InstallReport {
        host: host_label.to_string(),
        path: path.to_path_buf(),
        action: "installed".to_string(),
        notes: vec!["Non-destructively merged `mcpServers.hashline`.".to_string()],
    })
}

fn uninstall_json_mcp_servers(path: &Path, host_label: &str) -> HashlineResult<InstallReport> {
    if !path.exists() {
        return Ok(InstallReport {
            host: host_label.to_string(),
            path: path.to_path_buf(),
            action: "not_installed".to_string(),
            notes: Vec::new(),
        });
    }
    let mut root = read_json_object_or_empty(path)?;
    let removed = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .map(|m| m.remove("hashline").is_some())
        .unwrap_or(false);
    if removed {
        let encoded = format!(
            "{}\n",
            serde_json::to_string_pretty(&Value::Object(root)).unwrap()
        );
        atomic_write_file(path, encoded.as_bytes(), None)?;
    }
    Ok(InstallReport {
        host: host_label.to_string(),
        path: path.to_path_buf(),
        action: if removed {
            "uninstalled"
        } else {
            "not_installed"
        }
        .to_string(),
        notes: Vec::new(),
    })
}

fn install_opencode_json(path: &Path, binary: &Path) -> HashlineResult<InstallReport> {
    let mut root = read_json_object_or_empty(path)?;
    let mcp = root
        .entry("mcp".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(map) = mcp.as_object_mut() else {
        return Err(HashlineError::new(
            ErrorCode::Config,
            format!("`mcp` in `{}` is not a JSON object.", path.display()),
        ));
    };
    map.insert(
        "hashline".to_string(),
        json!({
            "type": "local",
            "command": [binary.to_string_lossy(), "mcp"],
            "enabled": true
        }),
    );

    let encoded = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Object(root)).unwrap()
    );
    atomic_write_file(path, encoded.as_bytes(), None)?;
    Ok(InstallReport {
        host: "opencode".to_string(),
        path: path.to_path_buf(),
        action: "installed".to_string(),
        notes: vec!["Non-destructively merged `mcp.hashline`.".to_string()],
    })
}

fn uninstall_opencode_json(path: &Path) -> HashlineResult<InstallReport> {
    if !path.exists() {
        return Ok(InstallReport {
            host: "opencode".to_string(),
            path: path.to_path_buf(),
            action: "not_installed".to_string(),
            notes: Vec::new(),
        });
    }
    let mut root = read_json_object_or_empty(path)?;
    let removed = root
        .get_mut("mcp")
        .and_then(Value::as_object_mut)
        .map(|m| m.remove("hashline").is_some())
        .unwrap_or(false);
    if removed {
        let encoded = format!(
            "{}\n",
            serde_json::to_string_pretty(&Value::Object(root)).unwrap()
        );
        atomic_write_file(path, encoded.as_bytes(), None)?;
    }
    Ok(InstallReport {
        host: "opencode".to_string(),
        path: path.to_path_buf(),
        action: if removed {
            "uninstalled"
        } else {
            "not_installed"
        }
        .to_string(),
        notes: Vec::new(),
    })
}

fn install_codex_toml(path: &Path, binary: &Path) -> HashlineResult<InstallReport> {
    let existing = if path.exists() {
        fs::read_to_string(path).map_err(|e| {
            HashlineError::new(
                ErrorCode::Access,
                format!("Failed to read `{}`: {e}", path.display()),
            )
        })?
    } else {
        String::new()
    };

    let mut doc = existing.parse::<DocumentMut>().map_err(|e| {
        HashlineError::new(
            ErrorCode::Config,
            format!("Existing TOML `{}` is invalid: {e}", path.display()),
        )
    })?;

    if !doc.contains_key("mcp_servers") {
        let mut tbl = Table::new();
        tbl.set_implicit(true);
        doc["mcp_servers"] = Item::Table(tbl);
    }

    let mut entry = Table::new();
    entry["command"] = value(binary.to_string_lossy().into_owned());
    let mut arr = Array::new();
    arr.push("mcp");
    entry["args"] = value(arr);
    doc["mcp_servers"]["hashline"] = Item::Table(entry);

    atomic_write_file(path, doc.to_string().as_bytes(), None)?;
    Ok(InstallReport {
        host: "codex".to_string(),
        path: path.to_path_buf(),
        action: "installed".to_string(),
        notes: vec![
            "Non-destructively merged `[mcp_servers.hashline]` preserving TOML comments."
                .to_string(),
        ],
    })
}

fn uninstall_codex_toml(path: &Path) -> HashlineResult<InstallReport> {
    if !path.exists() {
        return Ok(InstallReport {
            host: "codex".to_string(),
            path: path.to_path_buf(),
            action: "not_installed".to_string(),
            notes: Vec::new(),
        });
    }
    let existing = fs::read_to_string(path).map_err(|e| {
        HashlineError::new(
            ErrorCode::Access,
            format!("Failed to read `{}`: {e}", path.display()),
        )
    })?;
    let mut doc = existing.parse::<DocumentMut>().map_err(|e| {
        HashlineError::new(
            ErrorCode::Config,
            format!("Existing TOML `{}` is invalid: {e}", path.display()),
        )
    })?;
    let removed = doc
        .get_mut("mcp_servers")
        .and_then(Item::as_table_like_mut)
        .map(|t| t.remove("hashline").is_some())
        .unwrap_or(false);
    if removed {
        atomic_write_file(path, doc.to_string().as_bytes(), None)?;
    }
    Ok(InstallReport {
        host: "codex".to_string(),
        path: path.to_path_buf(),
        action: if removed {
            "uninstalled"
        } else {
            "not_installed"
        }
        .to_string(),
        notes: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn antigravity_install_and_uninstall_preserve_config_json() {
        let tmp = TempDir::new().unwrap();
        let cfg_json = tmp.path().join("config.json");
        fs::write(&cfg_json, r#"{"plugins":{"existing":{"enabled":true}}}"#).unwrap();
        let plugin_dir = tmp.path().join("plugins").join("hashline");

        let reps = run_install(&InstallArgs {
            host: HostTarget::Antigravity,
            scope: InstallScope::Global,
            target_dir: Some(plugin_dir.clone()),
            config_path: None,
            binary: Some(PathBuf::from("/usr/local/bin/hashline")),
            binary_mode: BinaryMode::Auto,
            strict_hook: false,
        })
        .unwrap();
        assert_eq!(reps[0].action, "installed");
        assert!(
            reps[0]
                .notes
                .iter()
                .any(|n| n.contains(env!("CARGO_PKG_VERSION")))
        );
        assert!(
            reps[0]
                .notes
                .iter()
                .any(|n| n.contains("Binary mode: explicit (--binary)"))
        );
        assert!(plugin_dir.join("plugin.json").exists());
        let manifest: Value =
            serde_json::from_str(&fs::read_to_string(plugin_dir.join("plugin.json")).unwrap())
                .unwrap();
        assert_eq!(
            manifest["version"].as_str(),
            Some(env!("CARGO_PKG_VERSION"))
        );
        assert!(plugin_dir.join("hooks.json").exists());
        assert!(plugin_dir.join("mcp_config.json").exists());
        assert!(plugin_dir.join("agents").join("hashline.md").exists());
        assert!(
            plugin_dir
                .join("skills")
                .join("hashline")
                .join("SKILL.md")
                .exists()
        );
        assert!(plugin_dir.join("rules").join("AGENTS.md").exists());

        let hooks: Value =
            serde_json::from_str(&fs::read_to_string(plugin_dir.join("hooks.json")).unwrap())
                .unwrap();
        assert_eq!(hooks["hashline-strict-guard"]["enabled"], false);

        // config.json untouched!
        assert_eq!(
            fs::read_to_string(&cfg_json).unwrap(),
            r#"{"plugins":{"existing":{"enabled":true}}}"#
        );

        let un = run_uninstall(&UninstallArgs {
            host: HostTarget::Antigravity,
            scope: InstallScope::Global,
            target_dir: Some(plugin_dir.clone()),
            config_path: None,
        })
        .unwrap();
        assert_eq!(un[0].action, "uninstalled");
        assert!(!plugin_dir.exists());
    }

    #[test]
    fn multi_host_json_and_toml_merge_and_uninstall_preserve_unrelated_entries() {
        let tmp = TempDir::new().unwrap();
        let bin = PathBuf::from("/opt/bin/hashline");

        // Codex TOML with comments & existing server
        let codex_path = tmp.path().join("config.toml");
        fs::write(
            &codex_path,
            "# keep my comment\n[mcp_servers.other]\ncommand = \"other\"\nargs = []\n",
        )
        .unwrap();
        run_install(&InstallArgs {
            host: HostTarget::Codex,
            scope: InstallScope::Workspace,
            target_dir: None,
            config_path: Some(codex_path.clone()),
            binary: Some(bin.clone()),
            binary_mode: BinaryMode::Auto,
            strict_hook: false,
        })
        .unwrap();
        let after_codex = fs::read_to_string(&codex_path).unwrap();
        assert!(after_codex.contains("# keep my comment"));
        assert!(after_codex.contains("[mcp_servers.other]"));
        assert!(after_codex.contains("[mcp_servers.hashline]"));

        run_uninstall(&UninstallArgs {
            host: HostTarget::Codex,
            scope: InstallScope::Workspace,
            target_dir: None,
            config_path: Some(codex_path.clone()),
        })
        .unwrap();
        let cleaned_codex = fs::read_to_string(&codex_path).unwrap();
        assert!(cleaned_codex.contains("# keep my comment"));
        assert!(cleaned_codex.contains("[mcp_servers.other]"));
        assert!(!cleaned_codex.contains("hashline"));

        // OpenCode JSON
        let oc_path = tmp.path().join("opencode.json");
        fs::write(
            &oc_path,
            r#"{"theme":"dark","mcp":{"keep":{"type":"local","command":["x"]}}}"#,
        )
        .unwrap();
        run_install(&InstallArgs {
            host: HostTarget::Opencode,
            scope: InstallScope::Workspace,
            target_dir: None,
            config_path: Some(oc_path.clone()),
            binary: Some(bin.clone()),
            binary_mode: BinaryMode::Auto,
            strict_hook: false,
        })
        .unwrap();
        let oc_val: Value = serde_json::from_str(&fs::read_to_string(&oc_path).unwrap()).unwrap();
        assert_eq!(oc_val["theme"], "dark");
        assert!(oc_val["mcp"]["keep"].is_object());
        assert_eq!(oc_val["mcp"]["hashline"]["type"], "local");

        run_uninstall(&UninstallArgs {
            host: HostTarget::Opencode,
            scope: InstallScope::Workspace,
            target_dir: None,
            config_path: Some(oc_path.clone()),
        })
        .unwrap();
        let oc_after: Value = serde_json::from_str(&fs::read_to_string(&oc_path).unwrap()).unwrap();
        assert!(oc_after["mcp"]["keep"].is_object());
        assert!(oc_after["mcp"].get("hashline").is_none());

        // Claude / Cursor / Gemini JSON
        for host in [
            HostTarget::ClaudeCode,
            HostTarget::Cursor,
            HostTarget::GeminiCli,
        ] {
            let p = tmp.path().join(format!("{host:?}.json"));
            fs::write(&p, r#"{"mcpServers":{"existing":{"command":"foo"}}}"#).unwrap();
            run_install(&InstallArgs {
                host,
                scope: InstallScope::Workspace,
                target_dir: None,
                config_path: Some(p.clone()),
                binary: Some(bin.clone()),
                binary_mode: BinaryMode::Auto,
                strict_hook: false,
            })
            .unwrap();
            let v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
            assert!(v["mcpServers"]["existing"].is_object());
            assert_eq!(v["mcpServers"]["hashline"]["args"][0], "mcp");
            run_uninstall(&UninstallArgs {
                host,
                scope: InstallScope::Workspace,
                target_dir: None,
                config_path: Some(p.clone()),
            })
            .unwrap();
            let v2: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
            assert!(v2["mcpServers"]["existing"].is_object());
            assert!(v2["mcpServers"].get("hashline").is_none());
        }
    }

    #[test]
    fn binary_mode_auto_detects_mise_windows_shim_priority() {
        let tmp = TempDir::new().unwrap();
        let mise_data = tmp.path().join("mise");
        let shims = mise_data.join("shims");
        let exe = mise_data
            .join("installs")
            .join("hashline")
            .join("0.1.0")
            .join("hashline.exe");
        fs::create_dir_all(&shims).unwrap();
        let env = MiseEnv {
            mise_data_dir: Some(mise_data),
            ..Default::default()
        };

        // 1. Bare shim only
        let bare = shims.join("hashline");
        fs::write(&bare, "").unwrap();
        let res =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "hashline", &env, true).unwrap();
        assert_eq!(res.path, bare);
        assert_eq!(res.mode_label, "auto (mise shim)");
        assert!(res.warning.is_none());

        // 2. .cmd beats bare
        let cmd = shims.join("hashline.cmd");
        fs::write(&cmd, "").unwrap();
        let res =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "hashline", &env, true).unwrap();
        assert_eq!(res.path, cmd);

        // 3. .exe beats .cmd and bare
        let exe_shim = shims.join("hashline.exe");
        fs::write(&exe_shim, "").unwrap();
        let res =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "hashline", &env, true).unwrap();
        assert_eq!(res.path, exe_shim);
    }

    #[test]
    fn binary_mode_auto_unix_shim_missing_shim_and_print_config_command_mode() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let mise_data = home.join(".local").join("share").join("mise");
        let shims = mise_data.join("shims");
        let exe = mise_data
            .join("installs")
            .join("github-monkeyman520-toolbox")
            .join("0.1.0")
            .join("hashline");
        let env = MiseEnv {
            home: Some(home),
            ..Default::default()
        };

        // Missing shim in auto falls back with warning; strict shim errors with `mise reshim`
        let fallback =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "hashline", &env, false).unwrap();
        assert_eq!(fallback.path, exe);
        assert_eq!(fallback.mode_label, "auto (exact fallback)");
        assert!(
            fallback
                .warning
                .as_deref()
                .unwrap_or_default()
                .contains("mise reshim")
        );

        let err = resolve_binary_with_env(None, BinaryMode::Shim, &exe, "hashline", &env, false)
            .unwrap_err();
        assert!(err.message.contains("mise reshim"));

        // Present Unix shim resolves cleanly in auto and shim
        fs::create_dir_all(&shims).unwrap();
        let unix_shim = shims.join("hashline");
        fs::write(&unix_shim, "#!/bin/sh\n").unwrap();

        let auto_res =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "hashline", &env, false).unwrap();
        assert_eq!(auto_res.path, unix_shim);
        assert_eq!(auto_res.mode_label, "auto (mise shim)");

        let shim_res =
            resolve_binary_with_env(None, BinaryMode::Shim, &exe, "hashline", &env, false).unwrap();
        assert_eq!(shim_res.path, unix_shim);
        assert_eq!(shim_res.mode_label, "shim");

        // Non-mise path preserves exact path in auto mode
        let local_exe = tmp.path().join("bin").join("hashline");
        let non_mise =
            resolve_binary_with_env(None, BinaryMode::Auto, &local_exe, "hashline", &env, false)
                .unwrap();
        assert_eq!(non_mise.path, local_exe);
        assert_eq!(non_mise.mode_label, "auto (exact)");

        // Exact & explicit override
        let exact = resolve_binary_with_env(None, BinaryMode::Exact, &exe, "hashline", &env, false)
            .unwrap();
        assert_eq!(exact.path, exe);
        assert_eq!(exact.mode_label, "exact");

        let explicit = PathBuf::from("/custom/hashline");
        let over = resolve_binary_with_env(
            Some(&explicit),
            BinaryMode::Shim,
            &exe,
            "hashline",
            &env,
            false,
        )
        .unwrap();
        assert_eq!(over.path, explicit);
        assert_eq!(over.mode_label, "explicit (--binary)");

        // print-config respects --binary-mode command
        let rendered = render_print_config(&PrintConfigArgs {
            host: PrintHostTarget::Generic,
            binary: None,
            binary_mode: BinaryMode::Command,
        })
        .unwrap();
        let parsed: Value = serde_json::from_str(&rendered).unwrap();
        assert_eq!(parsed["mcpServers"]["hashline"]["command"], "hashline");
    }
}
