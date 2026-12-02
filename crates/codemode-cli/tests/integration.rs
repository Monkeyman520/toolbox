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
    assert_eq!(content.len(), 2);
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
    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["mimeType"], "image/png");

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
    assert!(started_micro.elapsed() < Duration::from_secs(3));
    let parsed_micro: Value = serde_json::from_slice(&out_micro.stdout).unwrap();
    assert_eq!(parsed_micro["error"]["kind"], "timeout");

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
