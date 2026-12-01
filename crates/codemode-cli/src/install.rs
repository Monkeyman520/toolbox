use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::json;

use crate::cli::{InstallArgs, InstallScope, UninstallArgs};

const PLUGIN_JSON_TEMPLATE: &str = include_str!("../../../plugins/codemode/plugin.json");
const AGENT_MD_TEMPLATE: &str = include_str!("../../../plugins/codemode/agents/codemode.md");
const SKILL_MD_TEMPLATE: &str = include_str!("../../../plugins/codemode/skills/codemode/SKILL.md");
const RULES_MD_TEMPLATE: &str = include_str!("../../../plugins/codemode/rules/AGENTS.md");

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
    let binary_path = match &args.binary {
        Some(path) => path.clone(),
        None => std::env::current_exe().context("failed to resolve current codemode executable")?,
    };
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

    let hook_cmd = format!("{} hook pre-tool-use", quote_shell_arg(&binary_path));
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

    fs::write(target_dir.join("plugin.json"), PLUGIN_JSON_TEMPLATE)?;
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
        "Installed Antigravity plugin `codemode` to {}",
        target_dir.display()
    );
    println!("  Binary: {}", binary_path.display());
    println!(
        "  Strict PreToolUse hook: {}",
        if args.strict_hook {
            "enabled"
        } else {
            "disabled (default hybrid mode)"
        }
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
    use serde_json::Value;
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
            strict_hook: false,
        })
        .unwrap();

        assert!(target.join("plugin.json").is_file());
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
}
