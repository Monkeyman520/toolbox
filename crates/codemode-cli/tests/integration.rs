use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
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
    let mcp_text = call["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mcp_text.contains("Script completed"), "got: {mcp_text}");
    assert!(mcp_text.contains("Output:\ntrue"), "got: {mcp_text}");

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
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Script failed") && stdout.contains("timed out"),
        "expected structured timeout report on stdout, got stdout={stdout} stderr={}",
        String::from_utf8_lossy(&out.stderr)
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
    let alive_text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(alive_text.contains("Script completed"), "got: {alive_text}");
    assert!(alive_text.contains("Output:\nalive"), "got: {alive_text}");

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
    assert_eq!(content.len(), 3);
    assert_eq!(content[0]["type"], "text");
    let text = content[0]["text"].as_str().unwrap();
    assert!(text.contains("matched 2 times"), "got: {text}");
    assert!(text.contains("tokens truncated…"), "got: {text}");
    assert!(text.contains("[Full output:"), "got: {text}");
    assert!(
        text.len() < 2000,
        "expected bounded output, len={}",
        text.len()
    );
    assert_eq!(content[1]["type"], "text");
    let save_note = content[1]["text"].as_str().unwrap();
    assert!(
        save_note.starts_with("[Image saved to ") && save_note.contains("(image/png,"),
        "expected saved image note before image block, got: {save_note}"
    );
    assert_eq!(content[2]["type"], "image");
    assert_eq!(content[2]["mimeType"], "image/png");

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
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Script failed") && stdout.contains("escapes restricted workspace root"),
        "expected root escape error on stdout, got stdout={stdout} stderr={}",
        String::from_utf8_lossy(&out.stderr)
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

#[test]
fn e2e_p0_1_failure_preserves_partial_output_calls_and_exit_code() {
    let dir = TempDir::new().unwrap();
    let script = concat!(
        "// @options: {\"timeout_ms\": 5000}\n", // line 1
        "interface Meta { tag: string; }\n",     // line 2
        "const m: Meta = { tag: 'step 1' };\n",  // line 3
        "await tools.write({ path: 'written.txt', content: 'persisted' });\n", // line 4
        "text(m.tag);\n",                        // line 5
        "throw new Error('boom');\n",            // line 6
    );

    // 1. CLI plain-text exec: prints complete failure report on stdout and exits non-zero.
    let out = Command::new(codemode_bin())
        .args(["exec", "--cwd"])
        .arg(dir.path())
        .args(["--code", script])
        .output()
        .unwrap();
    assert!(!out.status.success(), "failing script must exit non-zero");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.starts_with("Script failed\nWall time "),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("Output:\nstep 1"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("Script error:\nError: boom"),
        "stdout:\n{stdout}"
    );
    assert!(
        stdout.contains("codemode.js:6"),
        "expected 1:1 line 6 in stack:\n{stdout}"
    );
    assert!(
        stdout.contains("Tool calls made before the failure (they are not undone):"),
        "stdout:\n{stdout}"
    );
    assert!(stdout.contains("write (ok)"), "stdout:\n{stdout}");
    assert_eq!(
        fs::read_to_string(dir.path().join("written.txt")).unwrap(),
        "persisted"
    );

    // 2. CLI --json exec: prints structured ExecutionResult JSON on stdout and exits non-zero.
    let json_out = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args(["--code", script])
        .output()
        .unwrap();
    assert!(!json_out.status.success());
    let parsed: Value = serde_json::from_slice(&json_out.stdout).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["error"]["kind"], "script");
    assert_eq!(parsed["error"]["name"], "Error");
    assert_eq!(parsed["error"]["message"], "boom");
    assert_eq!(parsed["blocks"][0]["text"], "step 1");
    assert_eq!(parsed["calls"][0]["name"], "write");
    assert_eq!(parsed["calls"][0]["status"], "ok");

    // 3. MCP tools/call: returns isError: true with partial output, stack, and write (ok).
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

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": script } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["result"]["isError"], true);
    let mcp_text = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mcp_text.contains("step 1"), "mcp:\n{mcp_text}");
    assert!(mcp_text.contains("Error: boom"), "mcp:\n{mcp_text}");
    assert!(mcp_text.contains("write (ok)"), "mcp:\n{mcp_text}");

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn e2e_p0_2_head_tail_spill_zero_budget_vm_cap_and_bash_1mib_spill() {
    let dir = TempDir::new().unwrap();

    // (a) 100 KB text with max_output_tokens: 200 -> head + tail + readable spill file
    let out_ht = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "// @options: {\"max_output_tokens\": 200}\ntext('HEAD_MARK_' + 'X'.repeat(100_000) + '_TAIL_MARK');",
        ])
        .output()
        .unwrap();
    assert!(out_ht.status.success());
    let parsed_ht: Value = serde_json::from_slice(&out_ht.stdout).unwrap();
    assert_eq!(parsed_ht["truncated"], true);
    let spill_path = parsed_ht["full_output_path"]
        .as_str()
        .expect("expected full_output_path");
    let full_disk = fs::read_to_string(spill_path).unwrap();
    assert!(full_disk.starts_with("HEAD_MARK_"));
    assert!(full_disk.ends_with("_TAIL_MARK"));
    assert!(full_disk.len() > 100_000);
    let _ = fs::remove_file(spill_path);

    // Also verify plain-text formatted output includes both head, tail, middle notice, and path.
    let out_ht_plain = Command::new(codemode_bin())
        .args(["exec", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "// @options: {\"max_output_tokens\": 200}\ntext('HEAD_MARK_' + 'X'.repeat(100_000) + '_TAIL_MARK');",
        ])
        .output()
        .unwrap();
    assert!(out_ht_plain.status.success());
    let plain = String::from_utf8(out_ht_plain.stdout).unwrap();
    assert!(plain.contains("HEAD_MARK_"), "plain:\n{plain}");
    assert!(plain.contains("_TAIL_MARK"), "plain:\n{plain}");
    assert!(plain.contains("tokens truncated…"), "plain:\n{plain}");
    assert!(plain.contains("[Full output:"), "plain:\n{plain}");
    assert!(
        plain.contains("(read with offset/limit)]"),
        "plain:\n{plain}"
    );

    // (b) max_output_tokens: 0 -> omits body and spills full output to disk
    let out_zero = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "// @options: {\"max_output_tokens\": 0}\ntext('ZERO_BUDGET_FULL_BODY');",
        ])
        .output()
        .unwrap();
    assert!(out_zero.status.success());
    let parsed_zero: Value = serde_json::from_slice(&out_zero.stdout).unwrap();
    assert_eq!(parsed_zero["truncated"], true);
    let zero_path = parsed_zero["full_output_path"].as_str().unwrap();
    assert_eq!(
        fs::read_to_string(zero_path).unwrap(),
        "ZERO_BUDGET_FULL_BODY"
    );
    let _ = fs::remove_file(zero_path);

    // (c) VM 16 MiB hard cap is uncatchable RangeError
    let out_cap = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "const c = 'Z'.repeat(4 * 1024 * 1024); try { for (let i = 0; i < 6; i++) text(c); } catch { text('swallowed'); }",
        ])
        .output()
        .unwrap();
    assert!(!out_cap.status.success());
    let parsed_cap: Value = serde_json::from_slice(&out_cap.stdout).unwrap();
    assert_eq!(parsed_cap["ok"], false);
    assert_eq!(parsed_cap["error"]["kind"], "script");
    assert_eq!(parsed_cap["error"]["name"], "RangeError");

    // (d) tools.bash > 1 MiB -> Head+Tail + readable full_output_path
    let big_payload = format!(
        "BASH_HEAD_START\n{}\nBASH_TAIL_END\n",
        "Q".repeat(1_200_000)
    );
    fs::write(dir.path().join("big.txt"), &big_payload).unwrap();
    #[cfg(windows)]
    let dump_cmd = "type big.txt";
    #[cfg(not(windows))]
    let dump_cmd = "cat big.txt";

    let out_bash = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            &format!(
                "const r = await tools.bash({{ command: \"{dump_cmd}\" }}); return {{ truncated: r.truncated, hasHead: r.output.includes('BASH_HEAD_START'), hasTail: r.output.includes('BASH_TAIL_END'), path: r.full_output_path }};"
            ),
        ])
        .output()
        .unwrap();
    assert!(
        out_bash.status.success(),
        "bash spill test failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out_bash.stdout),
        String::from_utf8_lossy(&out_bash.stderr)
    );
    let parsed_bash: Value = serde_json::from_slice(&out_bash.stdout).unwrap();
    let ret: Value =
        serde_json::from_str(parsed_bash["blocks"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(ret["truncated"], true);
    assert_eq!(ret["hasHead"], true);
    assert_eq!(ret["hasTail"], true);
    let bash_spill_path = ret["path"]
        .as_str()
        .expect("expected bash full_output_path");
    let bash_full = fs::read_to_string(bash_spill_path).unwrap();
    assert!(bash_full.contains("BASH_HEAD_START"));
    assert!(bash_full.contains("BASH_TAIL_END"));
    assert!(bash_full.len() > 1_200_000);
    let _ = fs::remove_file(bash_spill_path);
}

#[test]
fn e2e_p0_3_console_debug_multi_text_and_uncatchable_exit() {
    let dir = TempDir::new().unwrap();

    // (a) console.debug + console.log + text("ok") + return 42
    let out = Command::new(codemode_bin())
        .args(["exec", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "console.debug('d'); console.log('dbg'); text('ok'); return 42;",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("==> text 1/2 <==\nok"), "stdout:\n{stdout}");
    assert!(stdout.contains("==> text 2/2 <==\n42"), "stdout:\n{stdout}");
    assert!(
        stdout.contains("<console_output>\nDEBUG: d\ndbg\n</console_output>"),
        "stdout:\n{stdout}"
    );

    // (b) nested uncatchable exit()
    let exit_script = r#"
function deep() {
  text("early-ok");
  exit();
  text("unreachable-1");
}
try {
  deep();
} catch (e) {
  text("caught-bad");
}
text("unreachable-2");
"#;
    let out_exit = Command::new(codemode_bin())
        .args(["exec", "--cwd"])
        .arg(dir.path())
        .args(["--code", exit_script])
        .output()
        .unwrap();
    assert!(out_exit.status.success());
    let exit_stdout = String::from_utf8(out_exit.stdout).unwrap();
    assert!(
        exit_stdout.contains("Script completed"),
        "stdout:\n{exit_stdout}"
    );
    assert!(exit_stdout.contains("early-ok"), "stdout:\n{exit_stdout}");
    assert!(
        !exit_stdout.contains("caught-bad"),
        "stdout:\n{exit_stdout}"
    );
    assert!(
        !exit_stdout.contains("unreachable"),
        "stdout:\n{exit_stdout}"
    );
}

#[test]
fn e2e_p0_4_stalled_promise_deadlock_detected_fast() {
    let dir = TempDir::new().unwrap();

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

    let started = Instant::now();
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
                    "code": "// @options: {\"timeout_ms\": 10000}\ntext('before');\nawait new Promise(() => {});"
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let elapsed = started.elapsed();

    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["result"]["isError"], true);
    assert!(
        elapsed < Duration::from_secs(1),
        "stalled promise waited too long: {elapsed:?}"
    );
    let txt = resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(txt.contains("before"), "txt:\n{txt}");
    assert!(
        txt.contains("The script is waiting on a promise that can never settle: no tool call is pending, and timers do not exist here."),
        "txt:\n{txt}"
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn e2e_p0_5_prototype_lockdown_error_subclass_and_tools_proxy() {
    let dir = TempDir::new().unwrap();

    // (a) Prototype tampering throws TypeError
    let out_tamper = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args(["--code", "Array.prototype.toJSON = () => 'hacked';"])
        .output()
        .unwrap();
    assert!(!out_tamper.status.success());
    let parsed_tamper: Value = serde_json::from_slice(&out_tamper.stdout).unwrap();
    assert_eq!(parsed_tamper["error"]["name"], "TypeError");

    // (b) Custom Error subclass assigning this.name succeeds
    let out_sub = Command::new(codemode_bin())
        .args(["exec", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "class MyErr extends Error { constructor(m: string) { super(m); this.name = 'MyErr'; } } return new MyErr('ok').name;",
        ])
        .output()
        .unwrap();
    assert!(out_sub.status.success());
    assert!(
        String::from_utf8(out_sub.stdout)
            .unwrap()
            .contains("Output:\nMyErr")
    );

    // (c) tools.readFile typo suggestion + `in` / `Promise.resolve(tools)` passthrough
    let out_typo = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args(["--code", "await (tools as any).readFile({ path: 'x' });"])
        .output()
        .unwrap();
    assert!(!out_typo.status.success());
    let parsed_typo: Value = serde_json::from_slice(&out_typo.stdout).unwrap();
    assert_eq!(parsed_typo["error"]["name"], "TypeError");
    assert!(
        parsed_typo["error"]["message"]
            .as_str()
            .unwrap()
            .contains("Did you mean tools.read?"),
        "got: {parsed_typo}"
    );

    let out_pass = Command::new(codemode_bin())
        .args(["exec", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "const t = await Promise.resolve(tools); return ('read' in tools) && !('readFile' in tools) && t === tools;",
        ])
        .output()
        .unwrap();
    assert!(out_pass.status.success());
    assert!(
        String::from_utf8(out_pass.stdout)
            .unwrap()
            .contains("Output:\ntrue")
    );
}

#[test]
fn e2e_p0_6_strict_options_microtask_timeout_and_live_mcp_cancel() {
    let dir = TempDir::new().unwrap();

    // (a) Misplaced line-3 // @options: and unknown field rejected pre-compile
    for bad_code in [
        "const a = 1;\nconst b = 2;\n// @options: {\"timeout_ms\": 100}\nreturn a + b;",
        "// @options: {\"foo\": 1}\nreturn 1;",
        "// @options: {\"timeout_ms\": 0}\nreturn 1;",
        "// @options: {\"max_output_tokens\": -1}\nreturn 1;",
        "// @options: {\"timeout_ms\": 100}\n   \n",
    ] {
        let out = Command::new(codemode_bin())
            .args(["exec", "--json", "--cwd"])
            .arg(dir.path())
            .args(["--code", bad_code])
            .output()
            .unwrap();
        assert!(!out.status.success(), "expected failure for `{bad_code}`");
        let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(parsed["ok"], false);
        assert_eq!(parsed["error"]["kind"], "script");
    }

    // (b) while (true) { await Promise.resolve(); } interrupts within timeout_ms
    let started_micro = Instant::now();
    let out_micro = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .args([
            "--code",
            "// @options: {\"timeout_ms\": 150}\nwhile (true) { await Promise.resolve(); }",
        ])
        .output()
        .unwrap();
    assert!(!out_micro.status.success());
    assert!(
        started_micro.elapsed() < Duration::from_secs(10),
        "subprocess timed out too slowly: {:?}",
        started_micro.elapsed()
    );
    let parsed_micro: Value = serde_json::from_slice(&out_micro.stdout).unwrap();
    assert_eq!(parsed_micro["error"]["kind"], "timeout");
    assert!(
        parsed_micro["wall_time_ms"].as_u64().unwrap_or(u64::MAX) < 1_500,
        "microtask loop should interrupt promptly within timeout_ms, got wall_time_ms={}",
        parsed_micro["wall_time_ms"]
    );

    // (c) Live MCP Stdio subprocess: notifications/cancelled aborts sleeping bash + suppresses response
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

    #[cfg(windows)]
    let slow_cmd = "ping -n 10 127.0.0.1 >nul";
    #[cfg(not(windows))]
    let slow_cmd = "sleep 8";

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "slow-1",
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": format!("// @options: {{\"timeout_ms\": 15000}}\nawait tools.bash({{ command: \"{slow_cmd}\", timeout_ms: 15000 }}); return 'done';")
                }
            }
        })
    )
    .unwrap();
    // Ping must answer immediately while slow-1 is in flight
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": "ping-1", "method": "ping" })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ping_resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(ping_resp["id"], "ping-1");

    // Cancel slow-1 and an unknown requestId, then invoke a follow-up healthy request
    let cancel_started = Instant::now();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "slow-1", "reason": "e2e cancel" }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "nonexistent-id" }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "after-1",
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": { "code": "return 'healthy';" }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let after_resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(
        after_resp["id"], "after-1",
        "cancelled request slow-1 must not emit a response"
    );
    assert_eq!(after_resp["result"]["isError"], false);
    assert!(
        after_resp["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("healthy")
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());
    assert!(
        cancel_started.elapsed() < Duration::from_secs(4),
        "MCP server shutdown waited for cancelled bash child: {:?}",
        cancel_started.elapsed()
    );
}

fn is_pid_alive_os(pid: u32) -> bool {
    #[cfg(unix)]
    {
        // `kill -0 <pid>` works without adding libc to integration tests.
        Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        let output = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .output();
        match output {
            Ok(out) => String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\"")),
            Err(_) => false,
        }
    }
}

#[test]
fn e2e_p1_1_store_load_mcp_session_atomic_rollback_and_cli_store_file() {
    let dir = TempDir::new().unwrap();

    // 1. MCP in-memory session: store -> load copy isolation -> throw rollback -> exit commit -> undefined delete.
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

    let mut send_call = |id: u64, code: &str| -> Value {
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": "codemode", "arguments": { "code": code } }
            })
        )
        .unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(line.trim()).unwrap()
    };

    let r1 = send_call(1, r#"store("cursor", { page: 2 }); return "saved";"#);
    assert_eq!(r1["result"]["isError"], false);

    let r2 = send_call(
        2,
        r#"const c = load("cursor") as any; c.page = 99; return load("cursor");"#,
    );
    assert_eq!(r2["result"]["isError"], false);
    let r2_text = r2["result"]["content"][0]["text"].as_str().unwrap();
    assert!(r2_text.contains("\"page\": 2"), "r2:\n{r2_text}");
    assert!(!r2_text.contains("99"), "r2:\n{r2_text}");

    let r3 = send_call(3, r#"store("bad", 1); throw new Error("boom");"#);
    assert_eq!(r3["result"]["isError"], true);

    let r4 = send_call(
        4,
        r#"const out = { cursor: load("cursor"), badMissing: load("bad") === undefined }; store("from_exit", 7); text(JSON.stringify(out)); exit();"#,
    );
    assert_eq!(r4["result"]["isError"], false);
    let r4_text = r4["result"]["content"][0]["text"].as_str().unwrap();
    assert!(r4_text.contains("\"page\":2"), "r4:\n{r4_text}");
    assert!(r4_text.contains("\"badMissing\":true"), "r4:\n{r4_text}");

    let r5 = send_call(
        5,
        r#"const fe = load("from_exit"); store("cursor", undefined); return { fe, deleted: load("cursor") === undefined };"#,
    );
    assert_eq!(r5["result"]["isError"], false);
    let r5_text = r5["result"]["content"][0]["text"].as_str().unwrap();
    assert!(r5_text.contains("\"fe\": 7"), "r5:\n{r5_text}");
    assert!(r5_text.contains("\"deleted\": true"), "r5:\n{r5_text}");

    drop(stdin);
    assert!(child.wait().unwrap().success());

    // 2. CLI `codemode exec --store-file` & `CODEMODE_STORE_FILE` persistence across processes + MCP restart.
    let store_file = dir.path().join("state").join("kv.json");

    let e1 = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .arg("--store-file")
        .arg(&store_file)
        .args(["--code", r#"store("cursor", { page: 2 }); return "ok";"#])
        .output()
        .unwrap();
    assert!(e1.status.success());
    assert!(store_file.exists());

    // Failed exec must not pollute store file.
    let e2 = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .env("CODEMODE_STORE_FILE", &store_file)
        .args(["--code", r#"store("bad", 123); throw new Error("nope");"#])
        .output()
        .unwrap();
    assert!(!e2.status.success());

    // Subsequent MCP server started with --store-file reads cursor and does not see bad.
    let mut mcp2 = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .arg("--store-file")
        .arg(&store_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin2 = mcp2.stdin.take().unwrap();
    let mut reader2 = BufReader::new(mcp2.stdout.take().unwrap());
    writeln!(
        stdin2,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": r#"return { cursor: load("cursor"), badMissing: load("bad") === undefined };"#
                }
            }
        })
    )
    .unwrap();
    stdin2.flush().unwrap();
    let mut line2 = String::new();
    reader2.read_line(&mut line2).unwrap();
    let resp2: Value = serde_json::from_str(line2.trim()).unwrap();
    assert_eq!(resp2["result"]["isError"], false);
    let txt2 = resp2["result"]["content"][0]["text"].as_str().unwrap();
    assert!(txt2.contains("\"page\": 2"), "txt2:\n{txt2}");
    assert!(txt2.contains("\"badMissing\": true"), "txt2:\n{txt2}");

    drop(stdin2);
    assert!(mcp2.wait().unwrap().success());
}

#[test]
fn e2e_p1_1_store_caps_and_concurrent_mcp_delta_merge() {
    let dir = TempDir::new().unwrap();
    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .args(["--max-concurrent", "2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    // Submit 2 concurrent calls writing disjoint keys.
    #[cfg(windows)]
    let short_wait = "ping -n 2 127.0.0.1 >nul";
    #[cfg(not(windows))]
    let short_wait = "sleep 0.15";

    for (id, key, val) in [(1, "k_a", "alpha"), (2, "k_b", "beta")] {
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": {
                    "name": "codemode",
                    "arguments": {
                        "code": format!(r#"await tools.bash({{ command: "{short_wait}" }}); store("{key}", "{val}"); return "{val}";"#)
                    }
                }
            })
        )
        .unwrap();
    }
    stdin.flush().unwrap();

    for _ in 0..2 {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let resp: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(resp["result"]["isError"], false, "resp: {resp}");
    }

    // Verify both concurrent writes merged and RangeError cap works.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": r#"
let capOk = false;
try { store("tooBig", "x".repeat(262144)); } catch (e) { capOk = e instanceof RangeError; }
return { a: load("k_a"), b: load("k_b"), capOk };
"#
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp3: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp3["result"]["isError"], false);
    let txt3 = resp3["result"]["content"][0]["text"].as_str().unwrap();
    assert!(txt3.contains("\"a\": \"alpha\""), "txt3:\n{txt3}");
    assert!(txt3.contains("\"b\": \"beta\""), "txt3:\n{txt3}");
    assert!(txt3.contains("\"capOk\": true"), "txt3:\n{txt3}");

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn e2e_p1_2_image_multi_format_magic_bytes_dedup_spill_and_type_errors() {
    let dir = TempDir::new().unwrap();
    let png_bytes: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDRcodemode_e2e_png_image";
    let jpeg_bytes: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    fs::write(dir.path().join("sample.png"), png_bytes).unwrap();

    let png_b64 = BASE64_STANDARD.encode(png_bytes);
    let jpeg_b64 = BASE64_STANDARD.encode(jpeg_bytes);
    let fake_b64 = BASE64_STANDARD.encode(b"fake png payload");

    let script = format!(
        r#"
// Emit PNG via data: URI (spoofed as image/jpeg), MCP image block (JPEG spoofed as image/gif), and local path.
image("data:image/jpeg;base64,{png_b64}");
image({{ type: "image", data: "{jpeg_b64}", mimeType: "image/gif" }});
image("sample.png");

let httpsErr = false;
try {{ image("https://example.com/pic.png"); }} catch (e) {{ httpsErr = e instanceof TypeError; }}

let fakeErr = false;
try {{ image("data:image/png;base64,{fake_b64}"); }} catch (e) {{ fakeErr = e instanceof TypeError; }}

return {{ httpsErr, fakeErr }};
"#
    );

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

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": script } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp["result"]["isError"], false, "resp: {resp}");

    let content = resp["result"]["content"].as_array().unwrap();
    // [0] report text, [1] saved note 1, [2] image 1 (PNG), [3] saved note 2, [4] image 2 (JPEG), [5] saved note 3, [6] image 3 (PNG)
    assert_eq!(content.len(), 7, "content: {content:#?}");

    let report = content[0]["text"].as_str().unwrap();
    assert!(report.contains("\"httpsErr\": true"), "report:\n{report}");
    assert!(report.contains("\"fakeErr\": true"), "report:\n{report}");

    let note1 = content[1]["text"].as_str().unwrap();
    let note2 = content[3]["text"].as_str().unwrap();
    let note3 = content[5]["text"].as_str().unwrap();

    assert!(
        note1.starts_with("[Image saved to ") && note1.contains("(image/png,"),
        "note1: {note1}"
    );
    assert!(
        note2.starts_with("[Image saved to ") && note2.contains("(image/jpeg,"),
        "note2: {note2}"
    );
    assert_eq!(
        note1, note3,
        "identical PNG bytes should dedup to the same saved temp file"
    );

    assert_eq!(content[2]["type"], "image");
    assert_eq!(content[2]["mimeType"], "image/png");
    assert_eq!(content[4]["type"], "image");
    assert_eq!(content[4]["mimeType"], "image/jpeg");
    assert_eq!(content[6]["type"], "image");
    assert_eq!(content[6]["mimeType"], "image/png");

    // Extract saved temp path from note1 and verify file exists with exact PNG bytes.
    let path1 = note1
        .strip_prefix("[Image saved to ")
        .unwrap()
        .split(" (")
        .next()
        .unwrap();
    assert_eq!(fs::read(path1).unwrap(), png_bytes);

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn e2e_p1_3_mcp_cancel_reaps_bash_process_promptly_and_cleans_unawaited() {
    let dir = TempDir::new().unwrap();
    let cancel_pid_file = dir.path().join("cancel.pid");
    let bg_pid_file = dir.path().join("bg.pid");

    #[cfg(windows)]
    let cancel_cmd = "powershell -NoProfile -Command Set-Content -Path cancel.pid -Value $PID -NoNewline; Start-Sleep -Seconds 30";
    #[cfg(not(windows))]
    let cancel_cmd = "echo $$ > cancel.pid && exec sleep 30";

    #[cfg(windows)]
    let bg_cmd = "powershell -NoProfile -Command Set-Content -Path bg.pid -Value $PID -NoNewline; Start-Sleep -Seconds 30";
    #[cfg(not(windows))]
    let bg_cmd = "echo $$ > bg.pid && exec sleep 30";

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

    // 1. Launch slow bash call, wait until OS child writes its PID file, then send notifications/cancelled.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "cancel-me",
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": format!(r#"await tools.bash({{ command: "{cancel_cmd}", timeout_ms: 30000 }});"#)
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    let wait_start = Instant::now();
    let mut cancel_pid: Option<u32> = None;
    while wait_start.elapsed() < Duration::from_secs(8) {
        if let Ok(raw) = fs::read_to_string(&cancel_pid_file)
            && let Ok(pid) = raw.trim().parse::<u32>()
        {
            cancel_pid = Some(pid);
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let cancel_pid = cancel_pid.expect("cancel.pid should have been written by spawned bash child");

    let cancelled_at = Instant::now();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "cancel-me", "reason": "p1 e2e cancel" }
        })
    )
    .unwrap();

    // Send a second call that launches an unawaited bash child and returns immediately once bg.pid appears.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "unawaited-1",
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": format!(
                        r#"
const _bg = tools.bash({{ command: "{bg_cmd}", timeout_ms: 30000 }});
for (let i = 0; i < 60; i++) {{
  try {{
    const r = await tools.read({{ path: "bg.pid" }});
    if (r.kind === "text" && r.content.trim().length > 0) return r.content.trim();
  }} catch {{}}
  await tools.bash({{ command: "echo wait" }});
}}
throw new Error("bg.pid never appeared");
"#
                    )
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    // Wait up to 1s for the cancelled child PID to die in OS process table.
    while cancelled_at.elapsed() < Duration::from_secs(1) && is_pid_alive_os(cancel_pid) {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !is_pid_alive_os(cancel_pid),
        "cancelled bash child PID {cancel_pid} survived > 1s after notifications/cancelled"
    );

    // First response on stdout MUST be "unawaited-1" ("cancel-me" suppressed per MCP 2025-03-26).
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(
        resp["id"], "unawaited-1",
        "cancelled request must be suppressed"
    );
    assert_eq!(resp["result"]["isError"], false, "resp: {resp}");

    let bg_pid: u32 = fs::read_to_string(&bg_pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(
        !is_pid_alive_os(bg_pid),
        "unawaited bash child PID {bg_pid} must be reaped before MCP response is emitted"
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn e2e_p1_3_mcp_fifo_concurrency_admission_queued_cancel_timeout_and_tools_list() {
    let dir = TempDir::new().unwrap();

    // Invalid concurrency flags/env must fail startup cleanly.
    let bad_cli = Command::new(codemode_bin())
        .args(["mcp", "--max-concurrent", "0"])
        .output()
        .unwrap();
    assert!(!bad_cli.status.success());

    let bad_env = Command::new(codemode_bin())
        .args(["mcp"])
        .env("CODEMODE_MAX_CONCURRENT", "0")
        .output()
        .unwrap();
    assert!(!bad_env.status.success());

    // Start MCP server via CODEMODE_MAX_CONCURRENT=1 to verify env var + strict FIFO + queued cancel/timeout + tools/list.
    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .env("CODEMODE_MAX_CONCURRENT", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());

    // Verify tools/list documents store(), load(), and ImageInput.
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": "list-1", "method": "tools/list" })
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let list_resp: Value = serde_json::from_str(line.trim()).unwrap();
    let desc = list_resp["result"]["tools"][0]["description"]
        .as_str()
        .unwrap();
    assert!(desc.contains("declare function store("), "desc:\n{desc}");
    assert!(desc.contains("declare function load("), "desc:\n{desc}");
    assert!(desc.contains("type ImageInput ="), "desc:\n{desc}");

    #[cfg(windows)]
    let hold_cmd = "ping -n 2 127.0.0.1 >nul";
    #[cfg(not(windows))]
    let hold_cmd = "sleep 0.6";

    // Submit 5 requests back-to-back while max_concurrent=1:
    // - r1: holds the single slot ~600-1000ms and records "r1"
    // - r2_cancel: queued, then cancelled via notifications/cancelled (must NOT run or emit response)
    // - r3_timeout: queued with timeout_ms=100 (must time out in queue without running QuickJS)
    // - r4: queued, must run after r1 and record "r4"
    // - r5: queued, must run after r4 and record "r5" (proving strict FIFO)
    let append_script = |label: &str, hold: bool| -> String {
        let wait_part = if hold {
            format!(r#"await tools.bash({{ command: "{hold_cmd}" }});"#)
        } else {
            String::new()
        };
        format!(
            r#"
const prev = (load("order") as string[]) ?? [];
prev.push("{label}");
store("order", prev);
{wait_part}
return "{label}";
"#
        )
    };

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "r1",
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": append_script("r1", true) } }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "r2_cancel",
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": append_script("r2_cancel", false) } }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "r3_timeout",
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": append_script("r3_timeout", false),
                    "timeout_ms": 100
                }
            }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "r4",
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": append_script("r4", false) } }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "r5",
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": append_script("r5", false) } }
        })
    )
    .unwrap();
    // Immediately cancel r2_cancel while it is queued behind r1.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": "r2_cancel", "reason": "cancel while queued" }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    // Expect exactly 4 responses: r3_timeout (timeout), r1, r4, r5 (r2_cancel suppressed).
    let mut responses: Vec<Value> = Vec::new();
    for _ in 0..4 {
        line.clear();
        reader.read_line(&mut line).unwrap();
        responses.push(serde_json::from_str(line.trim()).unwrap());
    }

    assert!(
        responses.iter().all(|r| r["id"] != "r2_cancel"),
        "cancelled queued request must not emit response: {responses:#?}"
    );

    let r3 = responses
        .iter()
        .find(|r| r["id"] == "r3_timeout")
        .expect("expected r3_timeout response");
    assert_eq!(r3["result"]["isError"], true);
    let r3_txt = r3["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        r3_txt.contains("timeout:") && r3_txt.contains("concurrency slot"),
        "expected queue timeout report, got:\n{r3_txt}"
    );

    // Check recorded execution order in store(): must be strictly ["r1", "r4", "r5"].
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": "check-order",
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": r#"return load("order");"# } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let order_resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(order_resp["result"]["isError"], false);
    let order_txt = order_resp["result"]["content"][0]["text"].as_str().unwrap();
    let expected_json = "[\n  \"r1\",\n  \"r4\",\n  \"r5\"\n]";
    assert!(
        order_txt.contains(expected_json),
        "expected strict FIFO order [r1, r4, r5], got:\n{order_txt}"
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

// ============================================================================
// CodeMode P2 End-to-End Integration Tests (Spec 0009, T0005)
// ============================================================================

fn hashline_bin() -> std::path::PathBuf {
    let codemode_path = std::path::PathBuf::from(codemode_bin());
    let exe_name = if cfg!(windows) {
        "hashline.exe"
    } else {
        "hashline"
    };
    let candidate = codemode_path
        .parent()
        .expect("codemode binary should have parent dir")
        .join(exe_name);
    if candidate.exists() {
        return candidate;
    }

    // Build workspace sibling `hashline-cli` if `cargo test -p codemode-cli` was run standalone.
    let workspace_root = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let status = Command::new("cargo")
        .args(["build", "-p", "hashline-cli"])
        .current_dir(&workspace_root)
        .status()
        .expect("failed to build hashline-cli for E2E test");
    assert!(status.success(), "cargo build -p hashline-cli failed");
    assert!(
        candidate.exists(),
        "expected hashline binary at {}",
        candidate.display()
    );
    candidate
}

/// Self-invoked Stdio mock MCP server helper (zero external Node/Python dependency).
/// Spawned by P2 E2E tests via `std::env::current_exe()` with `--exact p2_mock_stdio_mcp_server --ignored --nocapture`.
#[test]
#[ignore]
fn p2_mock_stdio_mcp_server() {
    let profile = std::env::var("P2_MOCK_MCP_PROFILE").unwrap_or_else(|_| "large25".to_string());
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    let mut line = String::new();

    let tools_list = match profile.as_str() {
        "small5" => (1..=5)
            .map(|i| {
                json!({
                    "name": format!("mini_{i:02}"),
                    "description": format!("Compact helper tool #{i}"),
                    "inputSchema": {
                        "type": "object",
                        "properties": { "val": { "type": "string" } },
                        "required": ["val"]
                    }
                })
            })
            .collect::<Vec<_>>(),
        _ => {
            let mut list = Vec::new();
            for i in 1..=24 {
                let padding = "Detailed diagnostic metadata description ".repeat(i % 4 + 1);
                list.push(json!({
                    "name": format!("tool_{i:02}"),
                    "description": format!("Upstream diagnostic tool #{i}. {padding}"),
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "input": { "type": "string", "description": format!("Input payload for tool {i}") },
                            "verbose": { "type": "boolean" }
                        },
                        "required": ["input"]
                    }
                }));
            }
            // Tool #25 has a large schema so it is guaranteed deferred under a tight inline budget.
            let mut big_props = serde_json::Map::new();
            for k in 0..18 {
                big_props.insert(
                    format!("field_{k:02}"),
                    json!({
                        "type": "string",
                        "description": format!("Detailed needle_report configuration parameter #{k}")
                    }),
                );
            }
            list.push(json!({
                "name": "needle_report_25",
                "description": "Generate specialized needle_report analytics summary across records",
                "inputSchema": {
                    "type": "object",
                    "properties": Value::Object(big_props),
                    "required": ["field_00"]
                }
            }));
            list
        }
    };

    loop {
        line.clear();
        let Ok(n) = stdin.read_line(&mut line) else {
            break;
        };
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(req) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let Some(id) = req.get("id").cloned() else {
            continue;
        };
        let method = req["method"].as_str().unwrap_or("");
        let resp = match method {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": format!("mock-{profile}"), "version": "1.0.0" },
                    "instructions": format!("Instructions for mock profile {profile}.")
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools_list }
            }),
            "tools/call" => {
                let name = req["params"]["name"].as_str().unwrap_or("");
                let args = req["params"]["arguments"].clone();
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{
                            "type": "text",
                            "text": format!("called:{profile}:{name}:{}", args)
                        }],
                        "isError": false
                    }
                })
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("unknown method {method}") }
            }),
        };
        let _ = writeln!(stdout, "{resp}");
        let _ = stdout.flush();
    }
}

#[test]
fn e2e_p2_1_real_hashline_mcp_and_builtin_orchestration_collision_safety() {
    let dir = TempDir::new().unwrap();
    let sample_rs = dir.path().join("sample.rs");
    fs::write(
        &sample_rs,
        "pub struct Widget {\n    pub count: usize,\n}\n\npub fn compute_answer(x: i32) -> i32 {\n    x * 2\n}\n",
    )
    .unwrap();

    let hashline_exe = hashline_bin();
    let cfg_path = dir.path().join("mcp-servers.json");
    let cfg_json = json!({
        "mcpServers": {
            "hashline": {
                "command": hashline_exe.to_string_lossy(),
                "args": ["mcp", "--cwd", dir.path().to_string_lossy()],
                "timeoutMs": 5000,
                "description": "Real hashline MCP server"
            }
        }
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&cfg_json).unwrap()).unwrap();

    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .arg("--mcp-config")
        .arg(&cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();

    // 1. tools/list must still expose ONLY the single `codemode` tool (zero extra host schema bloat).
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })
    )
    .unwrap();
    stdin.flush().unwrap();
    reader.read_line(&mut line).unwrap();
    let list_resp: Value = serde_json::from_str(line.trim()).unwrap();
    let tools = list_resp["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "codemode");
    let desc = tools[0]["description"].as_str().unwrap();
    assert!(
        desc.contains("hashline__"),
        "expected hashline signatures in description:\n{desc}"
    );
    assert!(
        desc.contains("searchTools"),
        "expected discovery helpers in description"
    );

    // 2. Single TS script discovers `outline`, calls `tools.hashline__outline`, `tools.hashline__read`,
    //    and built-in `tools.read` (proving `hashline`'s `read` did not clobber built-in `tools.read`).
    let script = format!(
        r#"
const hits = await searchTools("outline");
const doc = await describeTool("hashline__outline");
const [outlineRes, localRead, hashlineRead] = await Promise.all([
  tools.hashline__outline({{ path: {sample_path} }}),
  tools.read({{ path: "sample.rs" }}),
  tools.hashline__read({{ path: {sample_path} }}),
]);
const outlineText = outlineRes.content?.[0]?.text ?? "";
const hashlineReadText = hashlineRead.content?.[0]?.text ?? "";
return {{
  topHit: hits[0]?.name,
  hasOutlineDoc: typeof doc === "string" && doc.includes("hashline__outline"),
  outlineHasFn: outlineText.includes("compute_answer"),
  localReadKind: localRead.kind,
  localReadHasFn: localRead.kind === "text" && localRead.content.includes("compute_answer"),
  hashlineReadHasAnchorBar: hashlineReadText.includes("│"),
}};
"#,
        sample_path = serde_json::to_string(&sample_rs.to_string_lossy()).unwrap(),
    );

    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": { "code": script }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let call_resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(call_resp["result"]["isError"], false, "resp: {call_resp:#}");
    let out_text = call_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        out_text.contains("\"topHit\": \"hashline__outline\""),
        "got:\n{out_text}"
    );
    assert!(
        out_text.contains("\"hasOutlineDoc\": true"),
        "got:\n{out_text}"
    );
    assert!(
        out_text.contains("\"outlineHasFn\": true"),
        "got:\n{out_text}"
    );
    assert!(
        out_text.contains("\"localReadKind\": \"text\""),
        "got:\n{out_text}"
    );
    assert!(
        out_text.contains("\"localReadHasFn\": true"),
        "got:\n{out_text}"
    );
    assert!(
        out_text.contains("\"hashlineReadHasAnchorBar\": true"),
        "got:\n{out_text}"
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());

    // 3. Also verify `codemode exec` with `CODEMODE_MCP_CONFIG` env var fallback.
    let exec_out = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .env("CODEMODE_MCP_CONFIG", &cfg_path)
        .args([
            "--code",
            "const hits = await searchTools('outline'); return { top: hits[0]?.name, count: ALL_TOOLS.length };",
        ])
        .output()
        .unwrap();
    assert!(
        exec_out.status.success(),
        "exec stderr: {}",
        String::from_utf8_lossy(&exec_out.stderr)
    );
    let exec_json: Value = serde_json::from_slice(&exec_out.stdout).unwrap();
    let exec_text = exec_json["blocks"][0]["text"].as_str().unwrap();
    let exec_payload: Value = serde_json::from_str(exec_text).unwrap();
    assert_eq!(exec_payload["top"], "hashline__outline");
    assert!(exec_payload["count"].as_u64().unwrap() >= 15); // 4 built-in + 11 hashline
}

#[test]
fn e2e_p2_2_25_tool_upstream_fair_inline_budget_prompt_cache_and_discovery() {
    let dir = TempDir::new().unwrap();
    let self_exe = std::env::current_exe().unwrap();

    let cfg_path = dir.path().join("mcp-25.json");
    let cfg_json = json!({
        "mcpServers": {
            "big25": {
                "command": self_exe.to_string_lossy(),
                "args": ["--exact", "p2_mock_stdio_mcp_server", "--ignored", "--nocapture"],
                "env": { "P2_MOCK_MCP_PROFILE": "large25" },
                "timeoutMs": 5000,
                "description": "25-tool mock server"
            },
            "tiny5": {
                "command": self_exe.to_string_lossy(),
                "args": ["--exact", "p2_mock_stdio_mcp_server", "--ignored", "--nocapture"],
                "env": { "P2_MOCK_MCP_PROFILE": "small5" },
                "timeoutMs": 5000,
                "description": "5-tool mock server"
            }
        }
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&cfg_json).unwrap()).unwrap();

    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .arg("--mcp-config")
        .arg(&cfg_path)
        .args(["--inline-budget", "850"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();

    // Call tools/list twice in a row and verify byte-identical Prompt-Cache stability.
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })
    )
    .unwrap();
    stdin.flush().unwrap();

    reader.read_line(&mut line).unwrap();
    let list1: Value = serde_json::from_str(line.trim()).unwrap();
    line.clear();
    reader.read_line(&mut line).unwrap();
    let list2: Value = serde_json::from_str(line.trim()).unwrap();

    let desc1 = list1["result"]["tools"][0]["description"].as_str().unwrap();
    let desc2 = list2["result"]["tools"][0]["description"].as_str().unwrap();
    assert_eq!(desc1, desc2, "repeated tools/list must be byte-identical");

    // Fair round-robin must include representative tools from BOTH `big25` and `tiny5`,
    // while deferring oversized `big25__needle_report_25`.
    assert!(
        desc1.contains("big25__"),
        "expected big25 representative in:\n{desc1}"
    );
    assert!(
        desc1.contains("tiny5__"),
        "expected tiny5 representative in:\n{desc1}"
    );
    assert!(
        !desc1.contains("big25__needle_report_25("),
        "oversized tool #25 should be deferred under budget 850"
    );
    assert!(
        desc1.contains("deferred") || desc1.contains("ALL_TOOLS"),
        "expected deferred discovery note in:\n{desc1}"
    );

    // Run a script that discovers the deferred tool and invokes it.
    let script = r#"
const hits = await searchTools("needle_report", { limit: 5, namespace: "big25" });
const nsInfo = await describeNamespace("big25");
const deferredDoc = await describeTool("big25__needle_report_25");
const res = await (tools as any).big25__needle_report_25({ field_00: "ok-val" });
return {
  totalTools: ALL_TOOLS.length,
  topHit: hits[0]?.name,
  nsToolCount: nsInfo?.tools.length,
  nsInstructions: nsInfo?.instructions,
  hasDeferredDoc: typeof deferredDoc === "string" && deferredDoc.includes("field_00"),
  callText: res.content?.[0]?.text,
};
"#;
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": script } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let call_resp: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(call_resp["result"]["isError"], false, "resp: {call_resp:#}");
    let out_text = call_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(out_text.contains("\"totalTools\": 34"), "got:\n{out_text}");
    assert!(
        out_text.contains("\"topHit\": \"big25__needle_report_25\""),
        "got:\n{out_text}"
    );
    assert!(out_text.contains("\"nsToolCount\": 25"), "got:\n{out_text}");
    assert!(
        out_text.contains("Instructions for mock profile large25."),
        "got:\n{out_text}"
    );
    assert!(
        out_text.contains("\"hasDeferredDoc\": true"),
        "got:\n{out_text}"
    );
    assert!(
        out_text.contains("called:large25:needle_report_25:"),
        "got:\n{out_text}"
    );

    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn e2e_p2_3_streamable_http_json_sse_session_id_env_header_and_delete() {
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let saw_auth = Arc::new(AtomicBool::new(false));
    let saw_session_on_call = Arc::new(AtomicBool::new(false));
    let saw_delete = Arc::new(AtomicBool::new(false));
    let stop_flag = Arc::new(AtomicBool::new(false));

    let srv_auth = Arc::clone(&saw_auth);
    let srv_sess = Arc::clone(&saw_session_on_call);
    let srv_del = Arc::clone(&saw_delete);
    let srv_stop = Arc::clone(&stop_flag);
    listener.set_nonblocking(true).unwrap();

    let server_thread = std::thread::spawn(move || {
        while !srv_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let mut buf = vec![0u8; 65536];
                    let Ok(n) = stream.read(&mut buf) else {
                        continue;
                    };
                    if n == 0 {
                        continue;
                    }
                    let req_text = String::from_utf8_lossy(&buf[..n]);
                    let lower = req_text.to_ascii_lowercase();
                    if lower.contains("authorization: bearer secret-p2-token") {
                        srv_auth.store(true, Ordering::SeqCst);
                    }
                    if req_text.starts_with("DELETE ") {
                        if lower.contains("mcp-session-id: p2-sess-42") {
                            srv_del.store(true, Ordering::SeqCst);
                        }
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue;
                    }

                    let body = req_text.split("\r\n\r\n").nth(1).unwrap_or("").trim();
                    let Ok(rpc) = serde_json::from_str::<Value>(body) else {
                        continue;
                    };
                    let method = rpc["method"].as_str().unwrap_or("");
                    let id = rpc.get("id").cloned();

                    if method == "notifications/initialized" {
                        let _ = stream.write_all(
                            b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue;
                    }
                    if method == "tools/call" && lower.contains("mcp-session-id: p2-sess-42") {
                        srv_sess.store(true, Ordering::SeqCst);
                    }

                    match method {
                        "initialize" => {
                            let payload = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "protocolVersion": "2025-03-26",
                                    "capabilities": { "tools": {} },
                                    "serverInfo": { "name": "http-e2e", "version": "1.0" },
                                    "instructions": "HTTP E2E server"
                                }
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: p2-sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                payload.len(),
                                payload
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                        "tools/list" => {
                            let payload = json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "tools": [
                                        {
                                            "name": "structured_calc",
                                            "description": "Returns structured output via JSON",
                                            "inputSchema": {
                                                "type": "object",
                                                "properties": { "n": { "type": "integer" } },
                                                "required": ["n"]
                                            },
                                            "outputSchema": {
                                                "type": "object",
                                                "properties": { "squared": { "type": "integer" } },
                                                "required": ["squared"]
                                            }
                                        },
                                        {
                                            "name": "sse_echo",
                                            "description": "Responds over text/event-stream SSE",
                                            "inputSchema": {
                                                "type": "object",
                                                "properties": { "msg": { "type": "string" } },
                                                "required": ["msg"]
                                            }
                                        },
                                        {
                                            "name": "soft_fail",
                                            "description": "Returns isError: true",
                                            "inputSchema": { "type": "object" }
                                        }
                                    ]
                                }
                            })
                            .to_string();
                            let resp = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: p2-sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                payload.len(),
                                payload
                            );
                            let _ = stream.write_all(resp.as_bytes());
                        }
                        "tools/call" => {
                            let name = rpc["params"]["name"].as_str().unwrap_or("");
                            let args = &rpc["params"]["arguments"];
                            if name == "sse_echo" {
                                let msg = args["msg"].as_str().unwrap_or("");
                                let rpc_res = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {
                                        "content": [{ "type": "text", "text": format!("sse:{msg}") }],
                                        "isError": false
                                    }
                                })
                                .to_string();
                                let sse_body = format!(
                                    "event: message\ndata: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{{}}}}\n\nevent: message\ndata: {rpc_res}\n\n"
                                );
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nMcp-Session-Id: p2-sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    sse_body.len(),
                                    sse_body
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            } else {
                                let result = match name {
                                    "structured_calc" => {
                                        let n = args["n"].as_i64().unwrap_or(0);
                                        json!({
                                            "content": [{ "type": "text", "text": format!("{}", n * n) }],
                                            "isError": false,
                                            "structuredContent": { "squared": n * n }
                                        })
                                    }
                                    "soft_fail" => json!({
                                        "content": [{ "type": "text", "text": "soft application error" }],
                                        "isError": true
                                    }),
                                    _ => json!({ "content": [], "isError": true }),
                                };
                                let payload = json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": result
                                })
                                .to_string();
                                let resp = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: p2-sess-42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                                    payload.len(),
                                    payload
                                );
                                let _ = stream.write_all(resp.as_bytes());
                            }
                        }
                        _ => {}
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let dir = TempDir::new().unwrap();
    let cfg_path = dir.path().join("http-mcp.json");
    let cfg_json = json!({
        "mcpServers": {
            "remote": {
                "url": format!("http://{addr}/mcp"),
                "headers": {
                    "Authorization": "Bearer ${TEST_P2_MCP_TOKEN}"
                },
                "timeoutMs": 4000
            }
        }
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&cfg_json).unwrap()).unwrap();

    let out = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .arg("--mcp-config")
        .arg(&cfg_path)
        .env("TEST_P2_MCP_TOKEN", "secret-p2-token")
        .args([
            "--code",
            r#"
const calc = await (tools as any).remote__structured_calc({ n: 7 });
const sse = await (tools as any).remote__sse_echo({ msg: "stream-ok" });
const fail = await (tools as any).remote__soft_fail({});
return {
  squared: calc.squared,
  sseText: sse.content[0].text,
  failIsError: fail.isError,
  failText: fail.content[0].text,
};
"#,
        ])
        .output()
        .unwrap();

    stop_flag.store(true, Ordering::SeqCst);
    let _ = server_thread.join();

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    let payload: Value =
        serde_json::from_str(parsed["blocks"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["squared"], 49);
    assert_eq!(payload["sseText"], "sse:stream-ok");
    assert_eq!(payload["failIsError"], true);
    assert_eq!(payload["failText"], "soft application error");
    assert!(
        saw_auth.load(Ordering::SeqCst),
        "expected expanded Authorization header"
    );
    assert!(
        saw_session_on_call.load(Ordering::SeqCst),
        "expected Mcp-Session-Id propagation on tools/call"
    );
    assert!(
        saw_delete.load(Ordering::SeqCst),
        "expected HTTP DELETE with Mcp-Session-Id on clean shutdown"
    );
}

#[test]
fn e2e_p2_4_nonblocking_offline_isolation_and_lazy_hot_reconnect() {
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    // Reserve an unused port, then drop it so the server is offline when codemode boots.
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let delayed_addr = probe.local_addr().unwrap();
    drop(probe);

    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("local.txt"), "builtin-still-works").unwrap();

    let cfg_path = dir.path().join("offline-mcp.json");
    let cfg_json = json!({
        "mcpServers": {
            "broken_stdio": {
                "command": "nonexistent_codemode_p2_binary_xyz_12345",
                "timeoutMs": 1000
            },
            "delayed_http": {
                "url": format!("http://{delayed_addr}/mcp"),
                "timeoutMs": 1000
            }
        }
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&cfg_json).unwrap()).unwrap();

    let mut child = Command::new(codemode_bin())
        .args(["mcp", "--cwd"])
        .arg(dir.path())
        .arg("--mcp-config")
        .arg(&cfg_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();

    // 1. Even with both upstreams offline, local tools.read works and offline call is catchable.
    let call1 = r#"
const r = await tools.read({ path: "local.txt" });
let caught = "";
try {
  await (tools as any).delayed_http__hello({ who: "offline" });
} catch (e) {
  caught = `${(e as Error).name}: ${(e as Error).message}`;
}
const ns = await describeNamespace("delayed_http");
return {
  local: r.kind === "text" ? r.content : "",
  caught,
  nsOfflineNote: ns?.instructions ?? "",
};
"#;
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": { "name": "codemode", "arguments": { "code": call1 } }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    reader.read_line(&mut line).unwrap();
    let resp1: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp1["result"]["isError"], false, "resp1: {resp1:#}");
    let txt1 = resp1["result"]["content"][0]["text"].as_str().unwrap();
    assert!(txt1.contains("builtin-still-works"), "got:\n{txt1}");
    assert!(txt1.contains("\"caught\": \"Error:"), "got:\n{txt1}");
    assert!(txt1.contains("[offline]"), "got:\n{txt1}");

    // 2. Now bring `delayed_http` online on the exact reserved port!
    let listener = TcpListener::bind(delayed_addr).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let srv_stop = Arc::clone(&stop_flag);
    let srv_thread = std::thread::spawn(move || {
        while !srv_stop.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    let mut buf = vec![0u8; 65536];
                    let Ok(n) = stream.read(&mut buf) else {
                        continue;
                    };
                    if n == 0 {
                        continue;
                    }
                    let req_text = String::from_utf8_lossy(&buf[..n]);
                    if req_text.starts_with("DELETE ") {
                        let _ = stream.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue;
                    }
                    let body = req_text.split("\r\n\r\n").nth(1).unwrap_or("").trim();
                    let Ok(rpc) = serde_json::from_str::<Value>(body) else {
                        continue;
                    };
                    let method = rpc["method"].as_str().unwrap_or("");
                    let id = rpc.get("id").cloned();
                    if method == "notifications/initialized" {
                        let _ = stream.write_all(
                            b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                        continue;
                    }
                    let resp_json = match method {
                        "initialize" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2025-03-26",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "delayed", "version": "1.0" }
                            }
                        }),
                        "tools/list" => json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "hello",
                                    "description": "Greets caller",
                                    "inputSchema": {
                                        "type": "object",
                                        "properties": { "who": { "type": "string" } }
                                    }
                                }]
                            }
                        }),
                        "tools/call" => {
                            let who = rpc["params"]["arguments"]["who"]
                                .as_str()
                                .unwrap_or("world");
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": format!("hello:{who}") }],
                                    "isError": false
                                }
                            })
                        }
                        _ => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                    }
                    .to_string();
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: late-1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_json.len(),
                        resp_json
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // 3. Subsequent call lazily reconnects and succeeds!
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "codemode",
                "arguments": {
                    "code": "const res = await (tools as any).delayed_http__hello({ who: 'hot-reconnect' }); return res.content[0].text;"
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let resp2: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(resp2["result"]["isError"], false, "resp2: {resp2:#}");
    let txt2 = resp2["result"]["content"][0]["text"].as_str().unwrap();
    assert!(txt2.contains("hello:hot-reconnect"), "got:\n{txt2}");

    drop(stdin);
    assert!(child.wait().unwrap().success());
    stop_flag.store(true, Ordering::SeqCst);
    let _ = srv_thread.join();
}

#[test]
fn e2e_p2_5_pure_mcp_mode_allowlist_pruning_and_proxy_guidance() {
    let dir = TempDir::new().unwrap();
    let self_exe = std::env::current_exe().unwrap();

    let cfg_path = dir.path().join("pure-mcp.json");
    let cfg_json = json!({
        "mcpServers": {
            "big25": {
                "command": self_exe.to_string_lossy(),
                "args": ["--exact", "p2_mock_stdio_mcp_server", "--ignored", "--nocapture"],
                "env": { "P2_MOCK_MCP_PROFILE": "large25" },
                "timeoutMs": 5000
            },
            "tiny5": {
                "command": self_exe.to_string_lossy(),
                "args": ["--exact", "p2_mock_stdio_mcp_server", "--ignored", "--nocapture"],
                "env": { "P2_MOCK_MCP_PROFILE": "small5" },
                "timeoutMs": 5000
            }
        }
    });
    fs::write(&cfg_path, serde_json::to_string_pretty(&cfg_json).unwrap()).unwrap();

    let out = Command::new(codemode_bin())
        .args(["exec", "--json", "--cwd"])
        .arg(dir.path())
        .arg("--mcp-config")
        .arg(&cfg_path)
        .args([
            "--no-builtin-tools",
            "--allow-tools",
            "big25__needle_report_25,tiny5__*",
            "--code",
            r#"
const builtinNs = await describeNamespace("builtin");
let readErr = "";
try {
  await (tools as any).read({ path: "x" });
} catch (e) {
  readErr = `${(e as Error).name}: ${(e as Error).message}`;
}
let missingErr = "";
try {
  await (tools as any).nonexistent_xyz({});
} catch (e) {
  missingErr = `${(e as Error).name}: ${(e as Error).message}`;
}
const allowedRes = await (tools as any).tiny5__mini_01({ val: "ok" });
return {
  builtinIsUndef: builtinNs === undefined,
  allNames: ALL_TOOLS.map((t) => t.name),
  readErr,
  missingErr,
  allowedText: allowedRes.content[0].text,
};
"#,
        ])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap();
    let payload: Value =
        serde_json::from_str(parsed["blocks"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(payload["builtinIsUndef"], true);
    let names: Vec<String> = payload["allNames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        names,
        vec![
            "big25__needle_report_25",
            "tiny5__mini_01",
            "tiny5__mini_02",
            "tiny5__mini_03",
            "tiny5__mini_04",
            "tiny5__mini_05",
        ]
    );
    let read_err = payload["readErr"].as_str().unwrap();
    assert!(
        read_err.contains("TypeError")
            && read_err.contains("ALL_TOOLS")
            && read_err.contains("searchTools"),
        "got: {read_err}"
    );
    let missing_err = payload["missingErr"].as_str().unwrap();
    assert!(
        missing_err.contains("TypeError")
            && missing_err.contains("ALL_TOOLS")
            && missing_err.contains("searchTools"),
        "got: {missing_err}"
    );
    assert!(
        payload["allowedText"]
            .as_str()
            .unwrap()
            .contains("called:small5:mini_01:")
    );
}
