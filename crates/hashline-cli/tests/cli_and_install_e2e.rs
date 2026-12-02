use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::Value;
use tempfile::TempDir;

#[test]
fn scenario_4_antigravity_plugin_hooks_and_multihost_install_uninstall() {
    let bin = env!("CARGO_BIN_EXE_hashline");
    let tmp = TempDir::new().unwrap();

    // 1. Antigravity plugin install (strict hook) + config.json untouched invariant
    let mock_cfg_json = tmp.path().join("config.json");
    let orig_cfg_json = r#"{"plugins":{"codemode":{"enabled":true}}}"#;
    fs::write(&mock_cfg_json, orig_cfg_json).unwrap();
    let agy_plugin_dir = tmp.path().join("plugins").join("hashline");

    let status = Command::new(bin)
        .args([
            "install",
            "--host",
            "antigravity",
            "--target-dir",
            agy_plugin_dir.to_str().unwrap(),
            "--strict-hook",
        ])
        .status()
        .expect("run install antigravity");
    assert!(status.success());

    assert!(agy_plugin_dir.join("plugin.json").exists());
    assert!(agy_plugin_dir.join("hooks.json").exists());
    assert!(agy_plugin_dir.join("mcp_config.json").exists());
    assert!(agy_plugin_dir.join("agents").join("hashline.md").exists());
    assert!(
        agy_plugin_dir
            .join("skills")
            .join("hashline")
            .join("SKILL.md")
            .exists()
    );
    assert!(agy_plugin_dir.join("rules").join("AGENTS.md").exists());

    let mcp_cfg: Value =
        serde_json::from_str(&fs::read_to_string(agy_plugin_dir.join("mcp_config.json")).unwrap())
            .unwrap();
    assert_eq!(
        mcp_cfg["mcpServers"]["hashline"]["tools"]["read"]["eager"],
        true
    );

    let hooks_cfg: Value =
        serde_json::from_str(&fs::read_to_string(agy_plugin_dir.join("hooks.json")).unwrap())
            .unwrap();
    assert_eq!(hooks_cfg["hashline-strict-guard"]["enabled"], true);
    assert_eq!(fs::read_to_string(&mock_cfg_json).unwrap(), orig_cfg_json);

    // 2. Subprocess PreToolUse hook verification
    let run_hook = |payload: &str| -> Value {
        let mut child = Command::new(bin)
            .args(["hook", "pre-tool-use"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("spawn hook");
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        serde_json::from_slice(&out.stdout).unwrap()
    };

    let denied = run_hook(r#"{"toolCall":{"id":"1","name":"edit_file","args":{}}}"#);
    assert_eq!(denied["decision"], "deny");
    let allowed = run_hook(r#"{"toolCall":{"id":"2","name":"mcp_hashline_replace","args":{}}}"#);
    assert_eq!(allowed["decision"], "allow");
    let allowed_ctrl = run_hook(r#"{"toolCall":{"id":"3","name":"ask_question","args":{}}}"#);
    assert_eq!(allowed_ctrl["decision"], "allow");

    // 3. Multi-host install & uninstall preserving unrelated entries/comments
    let codex_cfg = tmp.path().join("codex.toml");
    fs::write(
        &codex_cfg,
        "# user comment\n[mcp_servers.keep]\ncommand = \"keep\"\n",
    )
    .unwrap();
    assert!(
        Command::new(bin)
            .args([
                "install",
                "--host",
                "codex",
                "--config-path",
                codex_cfg.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    let codex_after = fs::read_to_string(&codex_cfg).unwrap();
    assert!(codex_after.contains("# user comment"));
    assert!(codex_after.contains("[mcp_servers.keep]"));
    assert!(codex_after.contains("[mcp_servers.hashline]"));
    assert!(
        Command::new(bin)
            .args([
                "uninstall",
                "--host",
                "codex",
                "--config-path",
                codex_cfg.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    let codex_clean = fs::read_to_string(&codex_cfg).unwrap();
    assert!(codex_clean.contains("# user comment"));
    assert!(codex_clean.contains("[mcp_servers.keep]"));
    assert!(!codex_clean.contains("hashline"));

    for (host, key) in [
        ("claude-code", "mcpServers"),
        ("cursor", "mcpServers"),
        ("gemini-cli", "mcpServers"),
        ("opencode", "mcp"),
    ] {
        let p = tmp.path().join(format!("{host}.json"));
        fs::write(&p, format!(r#"{{"{key}":{{"other":{{"command":"x"}}}}}}"#)).unwrap();
        assert!(
            Command::new(bin)
                .args([
                    "install",
                    "--host",
                    host,
                    "--config-path",
                    p.to_str().unwrap()
                ])
                .status()
                .unwrap()
                .success()
        );
        let v: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        assert!(v[key]["other"].is_object());
        assert!(v[key]["hashline"].is_object());

        assert!(
            Command::new(bin)
                .args([
                    "uninstall",
                    "--host",
                    host,
                    "--config-path",
                    p.to_str().unwrap()
                ])
                .status()
                .unwrap()
                .success()
        );
        let v2: Value = serde_json::from_str(&fs::read_to_string(&p).unwrap()).unwrap();
        assert!(v2[key]["other"].is_object());
        assert!(v2[key].get("hashline").is_none());
    }

    // 4. print-config outputs valid generic JSON
    let pc = Command::new(bin)
        .args(["print-config", "--host", "generic"])
        .output()
        .unwrap();
    assert!(pc.status.success());
    let pc_json: Value = serde_json::from_slice(&pc.stdout).unwrap();
    assert_eq!(pc_json["mcpServers"]["hashline"]["args"][0], "mcp");

    // 5. Antigravity uninstall removes plugin dir cleanly
    assert!(
        Command::new(bin)
            .args([
                "uninstall",
                "--host",
                "antigravity",
                "--target-dir",
                agy_plugin_dir.to_str().unwrap(),
            ])
            .status()
            .unwrap()
            .success()
    );
    assert!(!agy_plugin_dir.exists());
    assert_eq!(fs::read_to_string(&mock_cfg_json).unwrap(), orig_cfg_json);
}

#[test]
fn cli_batch_supports_range_alias_recovery_and_misdirected_replace_guidance() {
    let bin = env!("CARGO_BIN_EXE_hashline");
    let ws = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let file = ws.path().join("cli_demo.rs");
    fs::write(&file, "let x = 1;\nlet y = 2;\n").unwrap();

    let read_out = Command::new(bin)
        .args([
            "--cwd",
            ws.path().to_str().unwrap(),
            "--state-dir",
            state.path().to_str().unwrap(),
            "--session",
            "cli-p0",
            "--json",
            "read",
            "cli_demo.rs",
        ])
        .output()
        .unwrap();
    assert!(read_out.status.success());
    let rv: Value = serde_json::from_slice(&read_out.stdout).unwrap();
    let lines = rv["lines"].as_array().unwrap();
    let a0 = lines[0]["anchor"].as_str().unwrap().to_string();
    let a1 = lines[1]["anchor"].as_str().unwrap().to_string();

    // Bare-array CLI batch with aliased replace_from/replace_to succeeds with [W_BAD_SHAPE].
    let payload = serde_json::json!([
        { "op": "replace", "replace_from": a0, "replace_to": a0, "text": "let x = 10;" }
    ])
    .to_string();
    let batch_out = Command::new(bin)
        .args([
            "--cwd",
            ws.path().to_str().unwrap(),
            "--state-dir",
            state.path().to_str().unwrap(),
            "--session",
            "cli-p0",
            "--json",
            "batch",
            "--input",
            &payload,
        ])
        .output()
        .unwrap();
    assert!(batch_out.status.success());
    let bv: Value = serde_json::from_slice(&batch_out.stdout).unwrap();
    assert_eq!(bv["ok"], true);
    assert!(
        bv["files"][0]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("[W_BAD_SHAPE]"))
    );
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "let x = 10;\nlet y = 2;\n"
    );

    // Misdirected replace op in CLI batch fails with E_BAD_SHAPE pointing to replace_match.
    let bad_payload = serde_json::json!({
        "operations": [
            { "op": "replace", "remove_from": a1, "remove_to": a1, "match": "y", "replacement": "z" }
        ]
    })
    .to_string();
    let bad_out = Command::new(bin)
        .args([
            "--cwd",
            ws.path().to_str().unwrap(),
            "--state-dir",
            state.path().to_str().unwrap(),
            "--session",
            "cli-p0",
            "--json",
            "batch",
            "--input",
            &bad_payload,
        ])
        .output()
        .unwrap();
    assert!(!bad_out.status.success());
    let err_v: Value = serde_json::from_slice(&bad_out.stdout).unwrap();
    assert_eq!(err_v["error"]["code"], "E_BAD_SHAPE");
    assert!(
        err_v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("replace_match")
    );
}

#[test]
fn cli_config_sets_clamps_and_resets_auto_read_all_max_bytes() {
    let bin = env!("CARGO_BIN_EXE_hashline");
    let state = TempDir::new().unwrap();

    // Set below min -> clamps to 204800 (200 KiB)
    let out_low = Command::new(bin)
        .args([
            "--state-dir",
            state.path().to_str().unwrap(),
            "config",
            "--set",
            "autoReadAllMaxBytes=1024",
        ])
        .output()
        .unwrap();
    assert!(out_low.status.success());
    let v_low: Value = serde_json::from_slice(&out_low.stdout).unwrap();
    assert_eq!(v_low["autoReadAllMaxBytes"], 204_800);

    // Set above max -> clamps to 2097152 (2 MiB)
    let out_high = Command::new(bin)
        .args([
            "--state-dir",
            state.path().to_str().unwrap(),
            "config",
            "--set",
            "autoReadAllMaxBytes=9999999",
        ])
        .output()
        .unwrap();
    assert!(out_high.status.success());
    let v_high: Value = serde_json::from_slice(&out_high.stdout).unwrap();
    assert_eq!(v_high["autoReadAllMaxBytes"], 2_097_152);

    // Reset via `default` -> null
    let out_default = Command::new(bin)
        .args([
            "--state-dir",
            state.path().to_str().unwrap(),
            "config",
            "--set",
            "autoReadAllMaxBytes=default",
        ])
        .output()
        .unwrap();
    assert!(out_default.status.success());
    let v_def: Value = serde_json::from_slice(&out_default.stdout).unwrap();
    assert!(v_def["autoReadAllMaxBytes"].is_null());
}

#[test]
fn cli_config_grep_timeout_ms_and_grep_timeout_flag() {
    let bin = env!("CARGO_BIN_EXE_hashline");
    let ws = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    fs::write(ws.path().join("sample.rs"), "fn needle_target() {}\n").unwrap();

    // Config clamping: below 500 -> 500, above 300000 -> 300000
    let low = Command::new(bin)
        .args([
            "--state-dir",
            state.path().to_str().unwrap(),
            "config",
            "--set",
            "grepTimeoutMs=10",
        ])
        .output()
        .unwrap();
    assert!(low.status.success());
    let v_low: Value = serde_json::from_slice(&low.stdout).unwrap();
    assert_eq!(v_low["grepTimeoutMs"], 500);

    let high = Command::new(bin)
        .args([
            "--state-dir",
            state.path().to_str().unwrap(),
            "config",
            "--set",
            "grepTimeoutMs=999999",
        ])
        .output()
        .unwrap();
    assert!(high.status.success());
    let v_high: Value = serde_json::from_slice(&high.stdout).unwrap();
    assert_eq!(v_high["grepTimeoutMs"], 300_000);

    // CLI `hashline grep --timeout-ms` succeeds cleanly.
    let grep_out = Command::new(bin)
        .args([
            "--cwd",
            ws.path().to_str().unwrap(),
            "--state-dir",
            state.path().to_str().unwrap(),
            "--json",
            "grep",
            "--timeout-ms",
            "500",
            "needle_target",
        ])
        .output()
        .unwrap();
    assert!(grep_out.status.success());
    let gv: Value = serde_json::from_slice(&grep_out.stdout).unwrap();
    assert_eq!(gv["ok"], true);
    assert_eq!(gv["matches"], 1);
}
