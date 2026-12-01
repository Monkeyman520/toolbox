use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;

fn codemode_bin() -> &'static str {
    env!("CARGO_BIN_EXE_codemode")
}

#[test]
fn e2e_parallel_read_filter_edit_bash_no_context_tax_exec_and_mcp() {
    let dir = TempDir::new().unwrap();
    let filler = "RAW_BODY_SHOULD_NOT_LEAK_".repeat(80);
    for i in 0..10 {
        let name = format!("file{i:02}.txt");
        let body = if i == 2 || i == 7 {
            format!("header-{i}\nOLD_MARKER_{i}\n{filler}\n")
        } else {
            format!("header-{i}\nCLEAN_{i}\n{filler}\n")
        };
        fs::write(dir.path().join(name), body).unwrap();
    }

    let script = r#"
interface UpdateReport {
  checked: number;
  updated: string[];
  bashExit: number;
}

const names: string[] = Array.from({ length: 10 }, (_, i) => `file${String(i).padStart(2, "0")}.txt`);
const reads = await Promise.all(names.map((path) => tools.read({ path })));

const updated: string[] = [];
for (let i = 0; i < reads.length; i++) {
  const r = reads[i];
  if (r.kind === "text" && r.content.includes("OLD_MARKER_")) {
    await tools.edit({
      path: r.path,
      oldText: `OLD_MARKER_${i}`,
      newText: `NEW_MARKER_${i}`,
    });
    updated.push(r.path);
  }
}

const check = await tools.bash({ command: "echo verified-ok" });
const report: UpdateReport = {
  checked: reads.length,
  updated,
  bashExit: check.exit_code,
};
return report;
"#;

    let out = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args(["--code", script])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "exec failed: stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(!stdout.contains("RAW_BODY_SHOULD_NOT_LEAK_"));

    let parsed: Value = serde_json::from_str(&stdout).unwrap();
    let text = parsed["blocks"][0]["text"].as_str().unwrap();
    let report: Value = serde_json::from_str(text).unwrap();
    assert_eq!(report["checked"], 10);
    assert_eq!(report["updated"], json!(["file02.txt", "file07.txt"]));
    assert_eq!(report["bashExit"], 0);

    assert!(
        fs::read_to_string(dir.path().join("file02.txt"))
            .unwrap()
            .contains("NEW_MARKER_2")
    );
    assert!(
        fs::read_to_string(dir.path().join("file07.txt"))
            .unwrap()
            .contains("NEW_MARKER_7")
    );

    // Also verify the full MCP Stdio JSON-RPC round-trip and strict stdout framing hygiene.
    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);

    let send_and_recv = |stdin: &mut std::process::ChildStdin,
                         reader: &mut BufReader<std::process::ChildStdout>,
                         msg: Value|
     -> Value {
        writeln!(stdin, "{}", serde_json::to_string(&msg).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        let n = reader.read_line(&mut line).unwrap();
        assert!(n > 0, "unexpected EOF from MCP server");
        serde_json::from_str(line.trim()).expect("stdout must contain strictly valid JSON-RPC")
    };

    let init = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26" }
        }),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "codemode");

    // Send notification (must not produce any stdout response)
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })
    )
    .unwrap();
    stdin.flush().unwrap();

    let list = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    );
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 1);
    assert_eq!(list["result"]["tools"][0]["name"], "codemode");

    let call = send_and_recv(
        &mut stdin,
        &mut reader,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": "const f = await tools.read({ path: 'file02.txt' }); return f.kind === 'text' && f.content.includes('NEW_MARKER_2');"
                }
            }
        }),
    );
    assert_eq!(call["result"]["isError"], false);
    assert_eq!(call["result"]["content"][0]["text"], "true");

    drop(stdin);
    let status = child.wait().unwrap();
    assert!(status.success(), "MCP server should exit cleanly on EOF");
}

#[test]
fn e2e_sandbox_isolation_and_timeout_enforcement() {
    let dir = TempDir::new().unwrap();

    // 1. Timeout on infinite loop via `// @options:`
    let started = Instant::now();
    let out = Command::new(codemode_bin())
        .args(["exec", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "// @options: {\"timeout_ms\": 200}\nwhile (true) {}",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("timed out"),
        "expected timeout message, got: {stderr}"
    );
    assert!(started.elapsed() < Duration::from_secs(4));

    // 2. Isolation probes via MCP server (server must stay alive after errors)
    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    for (idx, probe) in [
        "return require('fs');",
        "return process.exit(1);",
        "return fetch('http://127.0.0.1');",
    ]
    .iter()
    .enumerate()
    {
        let req = json!({
            "jsonrpc": "2.0",
            "id": idx + 1,
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": probe } }
        });
        writeln!(stdin, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let resp: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(resp["result"]["isError"], true, "probe `{probe}` must fail");
    }

    // Subsequent valid call succeeds on the same MCP server
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": "return 'alive';" } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["result"]["isError"], false);
    assert_eq!(resp["result"]["content"][0]["text"], "alive");

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn e2e_ambiguous_edit_truncation_and_image_block() {
    let dir = TempDir::new().unwrap();
    let dup_file = dir.path().join("dup.txt");
    fs::write(&dup_file, "foo\nmiddle\nfoo\n").unwrap();
    let png = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR";
    fs::write(dir.path().join("tiny.png"), png).unwrap();

    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    let code = r#"// @options: {"max_output_tokens": 200}
let editErr = "";
try {
  await tools.edit({ path: "dup.txt", oldText: "foo", newText: "bar" });
} catch (e) {
  editErr = String(e);
}
const img = await tools.read({ path: "tiny.png" });
image(img);
text(editErr + "\n" + "A".repeat(200_000));
"#;

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": code } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["result"]["isError"], false);

    let content = resp["result"]["content"].as_array().unwrap();
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "image");
    assert_eq!(content[0]["mimeType"], "image/png");
    assert_eq!(content[1]["type"], "text");
    let text = content[1]["text"].as_str().unwrap();
    assert!(text.contains("matched 2 times"));
    assert!(text.contains("output truncated to max_output_tokens=200"));
    assert!(text.len() < 2000);

    // File must remain untouched after ambiguous edit failure.
    assert_eq!(fs::read_to_string(&dup_file).unwrap(), "foo\nmiddle\nfoo\n");

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn e2e_plugin_install_uninstall_and_pre_tool_use_hook() {
    let dir = TempDir::new().unwrap();
    let target = dir.path().join("codemode");

    // Install default hybrid mode
    let install_out = Command::new(codemode_bin())
        .args(["install", "--target-dir"])
        .arg(&target)
        .output()
        .unwrap();
    assert!(
        install_out.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&install_out.stderr)
    );

    let plugin_json: Value =
        serde_json::from_str(&fs::read_to_string(target.join("plugin.json")).unwrap()).unwrap();
    assert_eq!(plugin_json["name"], "codemode");

    let mcp_json: Value =
        serde_json::from_str(&fs::read_to_string(target.join("mcp_config.json")).unwrap()).unwrap();
    assert_eq!(
        mcp_json["mcpServers"]["codemode"]["tools"]["codemode"]["eager"],
        true
    );

    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(target.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(hooks_json["codemode-strict-guard"]["enabled"], false);
    assert!(target.join("agents").join("codemode.md").is_file());
    assert!(
        target
            .join("skills")
            .join("codemode")
            .join("SKILL.md")
            .is_file()
    );
    assert!(target.join("rules").join("AGENTS.md").is_file());

    // Re-install with --strict-hook
    let strict_out = Command::new(codemode_bin())
        .args(["install", "--strict-hook", "--target-dir"])
        .arg(&target)
        .output()
        .unwrap();
    assert!(strict_out.status.success());
    let hooks_json: Value =
        serde_json::from_str(&fs::read_to_string(target.join("hooks.json")).unwrap()).unwrap();
    assert_eq!(hooks_json["codemode-strict-guard"]["enabled"], true);

    // Pipe PreToolUse protojson into `codemode hook pre-tool-use`
    let run_hook = |tool_name: &str| -> Value {
        let mut child = Command::new(codemode_bin())
            .args(["hook", "pre-tool-use"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = json!({
            "hookEventName": "PreToolUse",
            "toolCall": { "id": "t1", "name": tool_name, "args": {} }
        });
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(serde_json::to_string(&payload).unwrap().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        serde_json::from_slice(&output.stdout).unwrap()
    };

    let deny_read = run_hook("read_file");
    assert_eq!(deny_read["decision"], "deny");
    assert!(deny_read["reason"].as_str().unwrap().contains("codemode"));

    let deny_cmd = run_hook("run_command");
    assert_eq!(deny_cmd["decision"], "deny");

    assert_eq!(run_hook("mcp_codemode_codemode")["decision"], "allow");
    assert_eq!(run_hook("ask_question")["decision"], "allow");

    // Uninstall cleanly
    let uninstall_out = Command::new(codemode_bin())
        .args(["uninstall", "--target-dir"])
        .arg(&target)
        .output()
        .unwrap();
    assert!(uninstall_out.status.success());
    assert!(!target.exists());
}

#[test]
fn e2e_restrict_root_blocks_escape_in_exec_and_mcp() {
    let outer = TempDir::new().unwrap();
    let ws = outer.path().join("workspace");
    fs::create_dir_all(&ws).unwrap();
    fs::write(outer.path().join("outside.txt"), "secret").unwrap();

    // CLI exec with --restrict-root
    let out = Command::new(codemode_bin())
        .args(["exec", "--restrict-root", "--root"])
        .arg(&ws)
        .arg("--cwd")
        .arg(&ws)
        .args([
            "--code",
            "return await tools.read({ path: '../outside.txt' });",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("escapes restricted workspace root"),
        "expected root escape error, got: {stderr}"
    );

    // MCP server with --restrict-root rejects `cwd` override escaping root
    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--restrict-root", "--root"])
        .arg(&ws)
        .arg("--cwd")
        .arg(&ws)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "cwd": "..",
                    "code": "return 1;"
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["result"]["isError"], true);
    assert!(
        resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("escapes restricted workspace root")
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());
}
