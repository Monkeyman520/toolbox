use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::cli::{BinaryMode, InstallArgs, InstallScope, UninstallArgs};

const PLUGIN_JSON_TEMPLATE: &str = include_str!("../../../plugins/codemode/plugin.json");
const AGENT_MD_TEMPLATE: &str = include_str!("../../../plugins/codemode/agents/codemode.md");
const SKILL_MD_TEMPLATE: &str = include_str!("../../../plugins/codemode/skills/codemode/SKILL.md");
const RULES_MD_TEMPLATE: &str = include_str!("../../../plugins/codemode/rules/AGENTS.md");
const BIN_STEM: &str = "codemode";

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
) -> Result<ResolvedBinary> {
    if let Some(path) = explicit {
        return Ok(ResolvedBinary {
            path: path.to_path_buf(),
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
                anyhow::anyhow!(
                    "could not determine mise data directory; set `MISE_DATA_DIR` and run `mise reshim`"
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
                bail!(
                    "mise shim for `{bin_stem}` was not found under `{}`; run `mise reshim` and retry (or pass `--binary-mode exact` / `--binary-mode command`)",
                    shims_dir.display()
                );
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

pub fn resolve_binary(explicit: Option<&Path>, mode: BinaryMode) -> Result<ResolvedBinary> {
    if let Some(path) = explicit {
        return Ok(ResolvedBinary {
            path: path.to_path_buf(),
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
    let current_exe =
        std::env::current_exe().context("failed to resolve current codemode executable")?;
    let env = MiseEnv::from_process();
    resolve_binary_with_env(None, mode, &current_exe, BIN_STEM, &env, cfg!(windows))
}

fn render_plugin_json() -> Result<String> {
    let mut manifest: Value =
        serde_json::from_str(PLUGIN_JSON_TEMPLATE).context("invalid embedded plugin.json")?;
    manifest["version"] = json!(env!("CARGO_PKG_VERSION"));
    Ok(format!("{}\n", serde_json::to_string_pretty(&manifest)?))
}

pub fn resolve_install_dir(scope: InstallScope, target_dir: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = target_dir {
        return Ok(dir.to_path_buf());
    }

    match scope {
        InstallScope::Global => {
            let home = home_dir().context("could not resolve user home directory")?;
            Ok(home
                .join(".gemini")
                .join("config")
                .join("plugins")
                .join("codemode"))
        }
        InstallScope::Workspace => {
            let cwd = std::env::current_dir().context("could not resolve current directory")?;
            Ok(cwd.join(".agents").join("plugins").join("codemode"))
        }
    }
}

pub fn run_install(args: &InstallArgs) -> Result<PathBuf> {
    let target_dir = resolve_install_dir(args.scope, args.target_dir.as_deref())?;
    let resolved = resolve_binary(args.binary.as_deref(), args.binary_mode)?;
    let binary_path = &resolved.path;
    let binary_str = binary_path.to_string_lossy().into_owned();

    fs::create_dir_all(target_dir.join("agents"))
        .with_context(|| format!("failed to create `{}`", target_dir.display()))?;
    fs::create_dir_all(target_dir.join("skills").join("codemode"))?;
    fs::create_dir_all(target_dir.join("rules"))?;

    let mcp_config = json!({
        "mcpServers": {
            "codemode": {
                "command": binary_str,
                "args": ["mcp"],
                "tools": {
                    "codemode": {
                        "eager": true
                    }
                }
            }
        }
    });

    let hook_cmd = format!("{} hook pre-tool-use", quote_shell_arg(binary_path));
    let hooks_config = json!({
        "codemode-strict-guard": {
            "enabled": args.strict_hook,
            "PreToolUse": [
                {
                    "matcher": "*",
                    "hooks": [
                        {
                            "type": "command",
                            "command": hook_cmd,
                            "timeout": 10
                        }
                    ]
                }
            ]
        }
    });

    fs::write(target_dir.join("plugin.json"), render_plugin_json()?)?;
    fs::write(
        target_dir.join("mcp_config.json"),
        format!("{}\n", serde_json::to_string_pretty(&mcp_config)?),
    )?;
    fs::write(
        target_dir.join("hooks.json"),
        format!("{}\n", serde_json::to_string_pretty(&hooks_config)?),
    )?;
    fs::write(
        target_dir.join("agents").join("codemode.md"),
        AGENT_MD_TEMPLATE,
    )?;
    fs::write(
        target_dir.join("skills").join("codemode").join("SKILL.md"),
        SKILL_MD_TEMPLATE,
    )?;
    fs::write(
        target_dir.join("rules").join("AGENTS.md"),
        RULES_MD_TEMPLATE,
    )?;

    println!(
        "Installed Antigravity plugin `codemode` v{} to {}",
        env!("CARGO_PKG_VERSION"),
        target_dir.display()
    );
    println!("  Binary mode: {}", resolved.mode_label);
    println!("  Binary: {}", binary_path.display());
    println!(
        "  Strict PreToolUse hook: {}",
        if args.strict_hook {
            "enabled"
        } else {
            "disabled (default hybrid mode)"
        }
    );
    if let Some(warning) = &resolved.warning {
        println!("  Warning: {warning}");
    }
    println!(
        "Note: Routine code upgrades apply automatically after `mise upgrade`. If a new version updates embedded plugin templates (`SKILL.md`, `AGENTS.md`, `agents/*.md`, `hooks.json`), re-run `codemode install` (or configure `mise` `postinstall`)."
    );
    println!(
        "Note: `~/.gemini/config/config.json` was not modified; manage plugin activation in Antigravity Customizations or `agy plugin`."
    );

    Ok(target_dir)
}

pub fn run_uninstall(args: &UninstallArgs) -> Result<PathBuf> {
    let target_dir = resolve_install_dir(args.scope, args.target_dir.as_deref())?;
    if !target_dir.exists() {
        println!(
            "Plugin directory `{}` does not exist; nothing to remove.",
            target_dir.display()
        );
        return Ok(target_dir);
    }

    let manifest = target_dir.join("plugin.json");
    if !manifest.is_file() {
        bail!(
            "refusing to remove `{}`: missing `plugin.json` marker",
            target_dir.display()
        );
    }

    fs::remove_dir_all(&target_dir)
        .with_context(|| format!("failed to remove `{}`", target_dir.display()))?;
    println!(
        "Removed Antigravity plugin `codemode` from {}",
        target_dir.display()
    );
    Ok(target_dir)
}

fn quote_shell_arg(path: &Path) -> String {
    let raw = path.to_string_lossy();
    if raw.contains(' ') || raw.contains('\t') {
        format!("\"{raw}\"")
    } else {
        raw.into_owned()
    }
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn install_and_uninstall_target_dir_lifecycle() {
        let tmp = TempDir::new().unwrap();
        let target = tmp.path().join("codemode");
        let fake_bin = tmp.path().join("codemode-bin");

        run_install(&InstallArgs {
            scope: InstallScope::Global,
            target_dir: Some(target.clone()),
            binary: Some(fake_bin.clone()),
            binary_mode: BinaryMode::Auto,
            strict_hook: false,
        })
        .unwrap();

        assert!(target.join("plugin.json").is_file());
        let manifest: Value =
            serde_json::from_str(&fs::read_to_string(target.join("plugin.json")).unwrap()).unwrap();
        assert_eq!(
            manifest["version"].as_str(),
            Some(env!("CARGO_PKG_VERSION"))
        );

        assert!(target.join("agents").join("codemode.md").is_file());
        assert!(
            target
                .join("skills")
                .join("codemode")
                .join("SKILL.md")
                .is_file()
        );
        assert!(target.join("rules").join("AGENTS.md").is_file());

        let mcp: Value =
            serde_json::from_str(&fs::read_to_string(target.join("mcp_config.json")).unwrap())
                .unwrap();
        assert_eq!(
            mcp["mcpServers"]["codemode"]["command"].as_str(),
            Some(fake_bin.to_string_lossy().as_ref())
        );
        assert_eq!(
            mcp["mcpServers"]["codemode"]["tools"]["codemode"]["eager"].as_bool(),
            Some(true)
        );

        let hooks: Value =
            serde_json::from_str(&fs::read_to_string(target.join("hooks.json")).unwrap()).unwrap();
        assert_eq!(
            hooks["codemode-strict-guard"]["enabled"].as_bool(),
            Some(false)
        );

        // Re-install with strict hook enabled
        run_install(&InstallArgs {
            scope: InstallScope::Global,
            target_dir: Some(target.clone()),
            binary: Some(fake_bin),
            binary_mode: BinaryMode::Auto,
            strict_hook: true,
        })
        .unwrap();
        let hooks: Value =
            serde_json::from_str(&fs::read_to_string(target.join("hooks.json")).unwrap()).unwrap();
        assert_eq!(
            hooks["codemode-strict-guard"]["enabled"].as_bool(),
            Some(true)
        );

        run_uninstall(&UninstallArgs {
            scope: InstallScope::Global,
            target_dir: Some(target.clone()),
        })
        .unwrap();
        assert!(!target.exists());
    }

    #[test]
    fn binary_mode_auto_detects_mise_windows_shim_priority() {
        let tmp = TempDir::new().unwrap();
        let mise_data = tmp.path().join("mise");
        let shims = mise_data.join("shims");
        let exe = mise_data
            .join("installs")
            .join("github-monkeyman520-toolbox")
            .join("0.1.0")
            .join("codemode.exe");
        fs::create_dir_all(&shims).unwrap();
        let env = MiseEnv {
            mise_data_dir: Some(mise_data.clone()),
            ..Default::default()
        };

        // 1. Bare shim only
        let bare = shims.join("codemode");
        fs::write(&bare, "").unwrap();
        let res =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "codemode", &env, true).unwrap();
        assert_eq!(res.path, bare);
        assert_eq!(res.mode_label, "auto (mise shim)");
        assert!(res.warning.is_none());

        // 2. .cmd takes precedence over bare
        let cmd = shims.join("codemode.cmd");
        fs::write(&cmd, "").unwrap();
        let res =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "codemode", &env, true).unwrap();
        assert_eq!(res.path, cmd);

        // 3. .exe takes precedence over .cmd and bare
        let exe_shim = shims.join("codemode.exe");
        fs::write(&exe_shim, "").unwrap();
        let res =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "codemode", &env, true).unwrap();
        assert_eq!(res.path, exe_shim);
    }

    #[test]
    fn binary_mode_auto_detects_mise_unix_shim_and_handles_missing_shim() {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let mise_data = home.join(".local").join("share").join("mise");
        let shims = mise_data.join("shims");
        let exe = mise_data
            .join("installs")
            .join("codemode")
            .join("0.1.0")
            .join("codemode");
        let env = MiseEnv {
            home: Some(home),
            ..Default::default()
        };

        // Missing shim in auto mode: falls back to current_exe with warning
        let fallback =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "codemode", &env, false).unwrap();
        assert_eq!(fallback.path, exe);
        assert_eq!(fallback.mode_label, "auto (exact fallback)");
        assert!(
            fallback
                .warning
                .as_deref()
                .unwrap_or_default()
                .contains("mise reshim")
        );

        // Missing shim in strict shim mode: errors with `mise reshim` hint
        let err = resolve_binary_with_env(None, BinaryMode::Shim, &exe, "codemode", &env, false)
            .unwrap_err();
        assert!(err.to_string().contains("mise reshim"));

        // Create Unix shim: both auto and shim resolve to it
        fs::create_dir_all(&shims).unwrap();
        let unix_shim = shims.join("codemode");
        fs::write(&unix_shim, "#!/bin/sh\n").unwrap();

        let auto_res =
            resolve_binary_with_env(None, BinaryMode::Auto, &exe, "codemode", &env, false).unwrap();
        assert_eq!(auto_res.path, unix_shim);
        assert_eq!(auto_res.mode_label, "auto (mise shim)");

        let shim_res =
            resolve_binary_with_env(None, BinaryMode::Shim, &exe, "codemode", &env, false).unwrap();
        assert_eq!(shim_res.path, unix_shim);
        assert_eq!(shim_res.mode_label, "shim");
    }

    #[test]
    fn binary_mode_non_mise_command_exact_and_explicit_override() {
        let tmp = TempDir::new().unwrap();
        let mise_data = tmp.path().join("mise");
        let shims = mise_data.join("shims");
        fs::create_dir_all(&shims).unwrap();
        fs::write(shims.join("codemode"), "").unwrap();

        let local_exe = tmp.path().join("target").join("release").join("codemode");
        let mise_exe = mise_data
            .join("installs")
            .join("codemode")
            .join("0.1.0")
            .join("codemode");
        let explicit = tmp.path().join("custom-codemode");
        let env = MiseEnv {
            mise_data_dir: Some(mise_data),
            ..Default::default()
        };

        // Non-mise path in auto mode preserves exact path
        let non_mise =
            resolve_binary_with_env(None, BinaryMode::Auto, &local_exe, "codemode", &env, false)
                .unwrap();
        assert_eq!(non_mise.path, local_exe);
        assert_eq!(non_mise.mode_label, "auto (exact)");
        assert!(non_mise.warning.is_none());

        // Command mode emits bare command name
        let cmd = resolve_binary_with_env(
            None,
            BinaryMode::Command,
            &mise_exe,
            "codemode",
            &env,
            false,
        )
        .unwrap();
        assert_eq!(cmd.path, PathBuf::from("codemode"));
        assert_eq!(cmd.mode_label, "command");

        // Exact mode emits versioned exe even inside mise installs
        let exact =
            resolve_binary_with_env(None, BinaryMode::Exact, &mise_exe, "codemode", &env, false)
                .unwrap();
        assert_eq!(exact.path, mise_exe);
        assert_eq!(exact.mode_label, "exact");

        // Explicit --binary overrides every mode (including Shim and Command)
        for mode in [
            BinaryMode::Auto,
            BinaryMode::Shim,
            BinaryMode::Command,
            BinaryMode::Exact,
        ] {
            let res =
                resolve_binary_with_env(Some(&explicit), mode, &mise_exe, "codemode", &env, false)
                    .unwrap();
            assert_eq!(res.path, explicit);
            assert_eq!(res.mode_label, "explicit (--binary)");
        }
    }
}
