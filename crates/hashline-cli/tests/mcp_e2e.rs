use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: i64,
}

impl McpClient {
    fn spawn(cwd: &Path, state_dir: &Path) -> Self {
        let bin = env!("CARGO_BIN_EXE_hashline");
        let mut child = Command::new(bin)
            .args([
                "--cwd",
                cwd.to_str().unwrap(),
                "--root",
                cwd.to_str().unwrap(),
                "--restrict-root",
                "--state-dir",
                state_dir.to_str().unwrap(),
                "mcp",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn hashline mcp");

        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 1,
        };
        let init = client.request(
            "initialize",
            json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "e2e", "version": "1" } }),
        );
        assert_eq!(init["result"]["serverInfo"]["name"], "hashline");
        client
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let msg = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        writeln!(self.stdin, "{}", msg).unwrap();
        self.stdin.flush().unwrap();

        let mut line = String::new();
        let n = self.stdout.read_line(&mut line).unwrap();
        assert!(n > 0, "MCP server closed stdout unexpectedly");
        let val: Value = serde_json::from_str(line.trim())
            .expect("stdout must contain strictly valid JSON-RPC frames");
        assert_eq!(val["id"], id);
        val
    }

    fn call_tool(&mut self, name: &str, arguments: Value) -> Value {
        self.request(
            "tools/call",
            json!({ "name": name, "arguments": arguments }),
        )
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn scenario_1_read_chained_edits_stale_recovery_and_restart_undo() {
    let ws = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let file = ws.path().join("app.ts");
    fs::write(
        &file,
        "const a = createContext(Context);\r\nconst dup = 1;\r\nconst dup = 1;\r\n",
    )
    .unwrap();

    let mut mcp = McpClient::spawn(ws.path(), state.path());
    let list = mcp.request("tools/list", json!({}));
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 11);

    let r = mcp.call_tool("read", json!({ "path": "app.ts" }));
    assert_eq!(r["result"]["isError"], false);
    let lines = r["result"]["structuredContent"]["lines"]
        .as_array()
        .unwrap();
    let a0 = lines[0]["anchor"].as_str().unwrap().to_string();
    let a1 = lines[1]["anchor"].as_str().unwrap().to_string();
    let a2 = lines[2]["anchor"].as_str().unwrap().to_string();
    assert_ne!(a1, a2);

    // Embedded identifier rejected
    let emb = mcp.call_tool(
        "replace_match",
        json!({
            "replace_from": a0,
            "replace_to": a0,
            "match": "Context",
            "replacement": "Ctx"
        }),
    );
    assert_eq!(emb["result"]["isError"], true);
    assert_eq!(
        emb["result"]["structuredContent"]["error"]["code"],
        "E_MATCH_NOT_ISOLATED"
    );

    // Isolated token succeeds
    let rm = mcp.call_tool(
        "replace_match",
        json!({
            "replace_from": a0,
            "replace_to": a0,
            "match": "createContext",
            "replacement": "buildContext"
        }),
    );
    assert_eq!(rm["result"]["isError"], false);

    // Untouched anchor a2 still valid for insert
    let ins = mcp.call_tool(
        "insert",
        json!({ "anchor": a2, "direction": "after", "text": "const done = true;" }),
    );
    assert_eq!(ins["result"]["isError"], false);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "const a = buildContext(Context);\r\nconst dup = 1;\r\nconst dup = 1;\r\nconst done = true;\r\n"
    );

    // Restart MCP server process and undo last change -> exact CRLF bytes restored!
    drop(mcp);
    let mut mcp2 = McpClient::spawn(ws.path(), state.path());
    let undo = mcp2.call_tool("undo_last_change", json!({ "path": "app.ts" }));
    assert_eq!(undo["result"]["isError"], false);
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "const a = buildContext(Context);\r\nconst dup = 1;\r\nconst dup = 1;\r\n"
    );
}

#[test]
fn scenario_2_atomic_batch_cross_file_copy_move_and_write_echo_guard() {
    let ws = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let fa = ws.path().join("a.rs");
    let fb = ws.path().join("b.rs");
    fs::write(&fa, "fn one() {}\nfn two() {}\nfn three() {}\n").unwrap();
    fs::write(&fb, "fn dest() {}\n").unwrap();

    let mut mcp = McpClient::spawn(ws.path(), state.path());
    let ra = mcp.call_tool("read", json!({ "path": "a.rs" }));
    let la = ra["result"]["structuredContent"]["lines"]
        .as_array()
        .unwrap();
    let aa0 = la[0]["anchor"].as_str().unwrap().to_string();
    let aa1 = la[1]["anchor"].as_str().unwrap().to_string();
    let aa2 = la[2]["anchor"].as_str().unwrap().to_string();

    let rb = mcp.call_tool("read", json!({ "path": "b.rs" }));
    let ab0 = rb["result"]["structuredContent"]["lines"][0]["anchor"]
        .as_str()
        .unwrap()
        .to_string();

    // Disjoint batch + before/after composition
    let ok_batch = mcp.call_tool(
        "batch",
        json!({
            "operations": [
                { "op": "replace", "remove_from": aa0, "remove_to": aa0, "text": "fn first() {}" },
                { "op": "insert", "anchor": aa1, "direction": "before", "text": "// before two" },
                { "op": "insert", "anchor": aa1, "direction": "after", "text": "// after two" }
            ]
        }),
    );
    assert_eq!(ok_batch["result"]["isError"], false);
    assert_eq!(
        fs::read_to_string(&fa).unwrap(),
        "fn first() {}\n// before two\nfn two() {}\n// after two\nfn three() {}\n"
    );

    // Overlapping batch rejected unwritten
    let overlap = mcp.call_tool(
        "batch",
        json!({
            "operations": [
                { "op": "replace", "remove_from": aa1, "remove_to": aa2, "text": "x" },
                { "op": "replace", "remove_from": aa2, "remove_to": aa2, "text": "y" }
            ]
        }),
    );
    assert_eq!(overlap["result"]["isError"], true);
    assert_eq!(
        overlap["result"]["structuredContent"]["error"]["code"],
        "E_BATCH_OVERLAP"
    );

    // Write hash-echo refused
    let echo = mcp.call_tool(
        "write",
        json!({ "path": "b.rs", "content": format!("{ab0}│copied anchor\n") }),
    );
    assert_eq!(echo["result"]["isError"], true);
    assert_eq!(
        echo["result"]["structuredContent"]["error"]["code"],
        "E_WRITE_HASH_ECHO"
    );
    assert_eq!(fs::read_to_string(&fb).unwrap(), "fn dest() {}\n");

    // Cross-file move transfers `fn three() {}` from a.rs to b.rs
    let mv = mcp.call_tool(
        "move",
        json!({
            "source_from": aa2,
            "source_to": aa2,
            "anchor": ab0,
            "direction": "after"
        }),
    );
    assert_eq!(mv["result"]["isError"], false);
    assert!(!fs::read_to_string(&fa).unwrap().contains("fn three()"));
    assert_eq!(
        fs::read_to_string(&fb).unwrap(),
        "fn dest() {}\nfn three() {}\n"
    );
}

#[test]
fn scenario_3_grep_and_outline_directly_editable_without_read() {
    let ws = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    fs::create_dir(ws.path().join(".git")).unwrap();
    fs::write(ws.path().join(".gitignore"), "secret.rs\n").unwrap();
    fs::write(ws.path().join("secret.rs"), "pub fn secret_symbol() {}\n").unwrap();
    fs::write(
        ws.path().join("mod.rs"),
        "pub struct Engine {\n    pub count: usize,\n}\n\npub fn target_symbol() -> usize {\n    42\n}\n",
    )
    .unwrap();
    fs::write(ws.path().join("blob.bin"), b"target_symbol\0\x01\x02").unwrap();

    let mut mcp = McpClient::spawn(ws.path(), state.path());

    // Grep finds target_symbol in mod.rs, skips .gitignore and binary
    let g = mcp.call_tool("grep", json!({ "pattern": "target_symbol", "context": 1 }));
    assert_eq!(g["result"]["isError"], false);
    assert_eq!(g["result"]["structuredContent"]["files"], 1);
    let g_lines = g["result"]["structuredContent"]["results"][0]["lines"]
        .as_array()
        .unwrap();
    let fn_anchor = g_lines
        .iter()
        .find(|r| r["text"].as_str().unwrap().contains("target_symbol"))
        .unwrap()["anchor"]
        .as_str()
        .unwrap()
        .to_string();

    // Edit directly using grep's anchor without calling read
    let rep = mcp.call_tool(
        "replace",
        json!({
            "remove_from": fn_anchor,
            "remove_to": fn_anchor,
            "text": "pub fn renamed_symbol() -> usize {"
        }),
    );
    assert_eq!(rep["result"]["isError"], false);
    assert!(
        fs::read_to_string(ws.path().join("mod.rs"))
            .unwrap()
            .contains("renamed_symbol")
    );

    // Outline directory and edit struct declaration directly without calling read
    let o = mcp.call_tool("outline", json!({ "path": ".", "depth": 2 }));
    assert_eq!(o["result"]["isError"], false);
    let struct_anchor = o["result"]["structuredContent"]["files"][0]["lines"][0]["anchor"]
        .as_str()
        .unwrap()
        .to_string();
    let rep2 = mcp.call_tool(
        "replace",
        json!({
            "remove_from": struct_anchor,
            "remove_to": struct_anchor,
            "text": "pub struct CoreEngine {"
        }),
    );
    assert_eq!(rep2["result"]["isError"], false);
    assert!(
        fs::read_to_string(ws.path().join("mod.rs"))
            .unwrap()
            .starts_with("pub struct CoreEngine {")
    );
}

#[test]
fn scenario_4_p0_batch_coalescing_alias_recovery_fidelity_and_read_eof() {
    let ws = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let batch_file = ws.path().join("batch.rs");
    let fid_file = ws.path().join("fid.rs");
    let one_line = ws.path().join("one.txt");
    fs::write(&batch_file, "use std::io;\nfn a() {}\nfn b() {}\n").unwrap();
    fs::write(
        &fid_file,
        "const a = \"hello\u{3000}world\";\nconst b = x \u{2212} y;\nconst c = 1;  \n",
    )
    .unwrap();
    fs::write(&one_line, "single\n").unwrap();

    let mut mcp = McpClient::spawn(ws.path(), state.path());

    // 1. P0-1: Multiple same-anchor, same-direction inserts + copy in one batch + single undo.
    let rb = mcp.call_tool("read", json!({ "path": "batch.rs" }));
    let bl = rb["result"]["structuredContent"]["lines"]
        .as_array()
        .unwrap();
    let b0 = bl[0]["anchor"].as_str().unwrap().to_string();
    let b1 = bl[1]["anchor"].as_str().unwrap().to_string();

    let coalesced = mcp.call_tool(
        "batch",
        json!({
            "operations": [
                { "op": "insert", "anchor": b0, "direction": "after", "text": "use std::fs;" },
                { "op": "insert", "anchor": b0, "direction": "after", "text": "use std::path::Path;" },
                { "op": "copy", "source_from": b1, "source_to": b1, "anchor": b0, "direction": "after" }
            ]
        }),
    );
    assert_eq!(coalesced["result"]["isError"], false);
    assert_eq!(
        fs::read_to_string(&batch_file).unwrap(),
        "use std::io;\nuse std::fs;\nuse std::path::Path;\nfn a() {}\nfn a() {}\nfn b() {}\n"
    );
    let undone = mcp.call_tool("undo_last_change", json!({ "path": "batch.rs" }));
    assert_eq!(undone["result"]["isError"], false);
    assert_eq!(
        fs::read_to_string(&batch_file).unwrap(),
        "use std::io;\nfn a() {}\nfn b() {}\n"
    );

    // 2. P0-2: Aliased batch replace + replace_match with [W_BAD_SHAPE], and misdirected replace error.
    let rb2 = mcp.call_tool("read", json!({ "path": "batch.rs" }));
    let bl2 = rb2["result"]["structuredContent"]["lines"]
        .as_array()
        .unwrap();
    let b0 = bl2[0]["anchor"].as_str().unwrap().to_string();
    let b1 = bl2[1]["anchor"].as_str().unwrap().to_string();
    let b2 = bl2[2]["anchor"].as_str().unwrap().to_string();

    let aliased_batch = mcp.call_tool(
        "batch",
        json!({
            "operations": [
                { "op": "replace", "replace_from": b0, "replace_to": b0, "text": "use std::fmt;" },
                { "op": "replace_match", "remove_from": b1, "remove_to": b1, "match": "a", "replacement": "alpha" }
            ]
        }),
    );
    assert_eq!(aliased_batch["result"]["isError"], false);
    assert!(
        aliased_batch["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[W_BAD_SHAPE]")
    );
    assert_eq!(
        fs::read_to_string(&batch_file).unwrap(),
        "use std::fmt;\nfn alpha() {}\nfn b() {}\n"
    );

    let misdirected_batch = mcp.call_tool(
        "batch",
        json!({
            "operations": [
                { "op": "replace", "remove_from": b2, "remove_to": b2, "old_string": "b", "new_string": "beta" }
            ]
        }),
    );
    assert_eq!(misdirected_batch["result"]["isError"], true);
    assert_eq!(
        misdirected_batch["result"]["structuredContent"]["error"]["code"],
        "E_BAD_SHAPE"
    );
    assert!(
        misdirected_batch["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("replace_match")
    );

    // 3. P0-3: Fidelity checks — shifted block & intentional fix emit no noise; collateral swap warns.
    let rf = mcp.call_tool("read", json!({ "path": "fid.rs" }));
    let fl = rf["result"]["structuredContent"]["lines"]
        .as_array()
        .unwrap();
    let f0 = fl[0]["anchor"].as_str().unwrap().to_string();
    let f2 = fl[2]["anchor"].as_str().unwrap().to_string();

    let shifted = mcp.call_tool(
        "replace",
        json!({
            "remove_from": f0,
            "remove_to": f2,
            "text": "// header\nlet s = \"ok\\n\";\nconst a = \"hello\u{3000}world\";\nconst b = x - y;\nconst c = 1;"
        }),
    );
    assert_eq!(shifted["result"]["isError"], false);
    let sh_hints = shifted["result"]["structuredContent"]["hints"]
        .as_array()
        .unwrap();
    assert!(
        sh_hints.is_empty(),
        "expected zero false hints on shifted lines + intentional fixes + quoted \\n, got {sh_hints:?}"
    );

    // Now make a collateral Unicode swap alongside another edit on the fullwidth-space line.
    let rf2 = mcp.call_tool("read", json!({ "path": "fid.rs" }));
    let fl2 = rf2["result"]["structuredContent"]["lines"]
        .as_array()
        .unwrap();
    let fa_anchor = fl2[2]["anchor"].as_str().unwrap().to_string();
    let collateral = mcp.call_tool(
        "replace",
        json!({
            "remove_from": fa_anchor,
            "remove_to": fa_anchor,
            "text": "const a_renamed = \"hello world\";"
        }),
    );
    assert_eq!(collateral["result"]["isError"], false);
    let col_hints = collateral["result"]["structuredContent"]["hints"]
        .as_array()
        .unwrap();
    assert!(
        col_hints
            .iter()
            .any(|h| h.as_str().unwrap().starts_with("[H_UNICODE_SWAPPED]")),
        "expected [H_UNICODE_SWAPPED], got {col_hints:?}"
    );

    // 4. P0-4: Out-of-range read offset returns friendly non-error notice; offset=0 stays E_BAD_SHAPE.
    let eof_multi = mcp.call_tool("read", json!({ "path": "batch.rs", "offset": 99 }));
    assert_eq!(eof_multi["result"]["isError"], false);
    assert_eq!(eof_multi["result"]["structuredContent"]["ok"], true);
    assert_eq!(eof_multi["result"]["structuredContent"]["totalLines"], 3);
    assert_eq!(
        eof_multi["result"]["structuredContent"]["lines"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    let eof_text = eof_multi["result"]["content"][0]["text"].as_str().unwrap();
    assert!(eof_text.contains("offset=1") && eof_text.contains("offset=3"));

    let eof_one = mcp.call_tool("read", json!({ "path": "one.txt", "offset": 2 }));
    assert_eq!(eof_one["result"]["isError"], false);
    let eof_one_text = eof_one["result"]["content"][0]["text"].as_str().unwrap();
    assert!(eof_one_text.contains("offset=1"));
    assert!(!eof_one_text.contains("for the last line"));

    let zero_off = mcp.call_tool("read", json!({ "path": "batch.rs", "offset": 0 }));
    assert_eq!(zero_off["result"]["isError"], true);
    assert_eq!(
        zero_off["result"]["structuredContent"]["error"]["code"],
        "E_BAD_SHAPE"
    );
}

#[test]
fn scenario_5_p1_grep_timeout_mcp_cancellation_and_ping_responsiveness() {
    let ws = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    let log_file = state.path().join("mcp-cancel.log");

    // Populate enough files so a broad `grep` is definitely in-flight when cancelled.
    let body = "alpha beta gamma delta epsilon zeta eta theta\n".repeat(400);
    for i in 0..80 {
        fs::write(ws.path().join(format!("file_{i:03}.txt")), &body).unwrap();
    }

    let bin = env!("CARGO_BIN_EXE_hashline");
    let mut child = Command::new(bin)
        .args([
            "--cwd",
            ws.path().to_str().unwrap(),
            "--root",
            ws.path().to_str().unwrap(),
            "--restrict-root",
            "--state-dir",
            state.path().to_str().unwrap(),
            "mcp",
            "--log-file",
            log_file.to_str().unwrap(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hashline mcp");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());

    let read_frame = |out: &mut BufReader<ChildStdout>| -> Value {
        let mut line = String::new();
        let n = out.read_line(&mut line).unwrap();
        assert!(n > 0, "MCP server closed stdout unexpectedly");
        serde_json::from_str(line.trim()).expect("strict JSON-RPC line")
    };

    // 1. Initialize & check `grep` schema exposes `timeoutMs`.
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "p1-e2e", "version": "1" } }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })
    )
    .unwrap();
    stdin.flush().unwrap();

    let init_resp = read_frame(&mut stdout);
    assert_eq!(init_resp["id"], 1);
    let list_resp = read_frame(&mut stdout);
    assert_eq!(list_resp["id"], 2);
    let grep_tool = list_resp["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "grep")
        .unwrap();
    assert_eq!(
        grep_tool["inputSchema"]["properties"]["timeoutMs"]["minimum"],
        500
    );

    // 2. Send heavy `grep` (id 42), immediately cancel it via MCP `notifications/cancelled`,
    //    also send an unknown cancellation (id 99999), then `ping` (id 43) and a clean `grep` (id 44).
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {
                "name": "grep",
                "arguments": {
                    "pattern": "alpha.*theta",
                    "limit": 2000,
                    "timeoutMs": 30000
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
            "method": "notifications/cancelled",
            "params": { "requestId": 42, "reason": "user cancelled e2e" }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": 99999, "reason": "unknown id" }
        })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({ "jsonrpc": "2.0", "id": 43, "method": "ping" })
    )
    .unwrap();
    writeln!(
        stdin,
        "{}",
        json!({
            "jsonrpc": "2.0",
            "id": 44,
            "method": "tools/call",
            "params": {
                "name": "grep",
                "arguments": {
                    "pattern": "alpha",
                    "path": "file_000.txt",
                    "limit": 5,
                    "timeoutMs": 500
                }
            }
        })
    )
    .unwrap();
    stdin.flush().unwrap();
    drop(stdin); // Close stdin so server drains cleanly and exits.

    let mut responses = Vec::new();
    let mut buf = String::new();
    while stdout.read_line(&mut buf).unwrap() > 0 {
        let trimmed = buf.trim();
        if !trimmed.is_empty() {
            responses.push(serde_json::from_str::<Value>(trimmed).unwrap());
        }
        buf.clear();
    }

    let status = child.wait().unwrap();
    assert!(status.success(), "MCP server should exit cleanly on EOF");

    // Cancelled request id=42 MUST NOT emit any stdout JSON-RPC frame per MCP 2025-03-26.
    assert!(
        responses.iter().all(|r| r["id"] != 42),
        "cancelled request 42 must not produce a stdout response: {responses:?}"
    );
    // Ping id=43 and follow-up grep id=44 MUST succeed.
    let ping_resp = responses
        .iter()
        .find(|r| r["id"] == 43)
        .expect("ping reply");
    assert_eq!(ping_resp["result"], json!({}));

    let grep_ok = responses
        .iter()
        .find(|r| r["id"] == 44)
        .expect("follow-up grep reply");
    assert_eq!(grep_ok["result"]["isError"], false);
    assert_eq!(grep_ok["result"]["structuredContent"]["matches"], 5);

    // Diagnostic log MUST record both cancellation signal and response suppression.
    let log_text = fs::read_to_string(&log_file).unwrap();
    assert!(
        log_text.contains("notifications/cancelled"),
        "expected cancellation log entry, got:\n{log_text}"
    );
    assert!(
        log_text.contains("suppressing stdout response per MCP 2025-03-26"),
        "expected response suppression log entry, got:\n{log_text}"
    );
}

#[test]
fn scenario_6_unanchored_structured_outline_jump_and_config_precedence() {
    let ws = TempDir::new().unwrap();
    let state = TempDir::new().unwrap();
    fs::create_dir_all(ws.path().join(".github/workflows")).unwrap();
    fs::write(
        ws.path().join("Cargo.toml"),
        "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde = \"1\"\ntokio = \"1\"\n\n[[bin]]\nname = \"demo\"\npath = \"src/main.rs\"\n",
    )
    .unwrap();
    fs::write(
        ws.path().join("package.json"),
        "{\n  \"name\": \"demo\",\n  \"scripts\": {\n    \"build\": \"tsc\",\n    \"test\": \"vitest\"\n  }\n}\n",
    )
    .unwrap();
    fs::write(
        ws.path().join(".github/workflows/ci.yml"),
        "name: CI\njobs:\n  test:\n    runs-on: ubuntu-latest\n    steps:\n      - name: Run\n        run: cargo test\n",
    )
    .unwrap();
    fs::write(ws.path().join("Cargo.lock"), "version = 3\n").unwrap();
    fs::write(ws.path().join("package-lock.json"), "{}\n").unwrap();

    // 1. Default config (defaultAnchors=true) overridden by per-call anchors=false.
    {
        let mut client = McpClient::spawn(ws.path(), state.path());
        let dir_outline = client.call_tool(
            "outline",
            json!({ "path": ".", "depth": 2, "anchors": false }),
        );
        assert_eq!(dir_outline["result"]["isError"], false);
        assert_eq!(dir_outline["result"]["structuredContent"]["anchors"], false);
        let text = dir_outline["result"]["content"][0]["text"]
            .as_str()
            .unwrap();
        assert!(
            !text.contains('│'),
            "expected unanchored outline, got:\n{text}"
        );

        let files = dir_outline["result"]["structuredContent"]["files"]
            .as_array()
            .unwrap();
        let paths: Vec<&str> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
        assert!(paths.contains(&"Cargo.toml"));
        assert!(paths.contains(&"package.json"));
        assert!(paths.contains(&".github/workflows/ci.yml"));
        assert!(!paths.contains(&"Cargo.lock"));
        assert!(!paths.contains(&"package-lock.json"));

        // Extract line number of `[dependencies]` from Cargo.toml outline and jump straight to `read`.
        let cargo_entry = files
            .iter()
            .find(|f| f["path"] == "Cargo.toml")
            .expect("Cargo.toml outline entry");
        assert_eq!(cargo_entry["language"], "TOML");
        let deps_row = cargo_entry["lines"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["text"] == "[dependencies]")
            .expect("[dependencies] outline row");
        assert_eq!(deps_row["anchor"], "");
        let deps_line = deps_row["line"].as_u64().unwrap();
        assert_eq!(deps_line, 5);
        assert_eq!(deps_row["rendered"], "5: [dependencies]");

        let jumped = client.call_tool(
            "read",
            json!({
                "path": "Cargo.toml",
                "offset": deps_line,
                "limit": 3,
                "anchors": false
            }),
        );
        assert_eq!(jumped["result"]["isError"], false);
        assert_eq!(jumped["result"]["structuredContent"]["anchors"], false);
        assert_eq!(jumped["result"]["structuredContent"]["nextOffset"], "8");
        let read_text = jumped["result"]["content"][0]["text"].as_str().unwrap();
        assert!(!read_text.contains('│'));
        assert!(read_text.starts_with("[dependencies]\nserde = \"1\"\ntokio = \"1\""));
        assert!(read_text.contains("Use offset=8 to continue."));
    }

    // 2. Persist defaultAnchors=false via CLI config, then verify fresh MCP server defaults to unanchored
    //    and allows per-call anchors=true to produce live editable anchors for `replace`.
    let bin = env!("CARGO_BIN_EXE_hashline");
    let cfg_status = Command::new(bin)
        .args([
            "--state-dir",
            state.path().to_str().unwrap(),
            "config",
            "--set",
            "defaultAnchors=false",
        ])
        .status()
        .unwrap();
    assert!(cfg_status.success());

    let mut client2 = McpClient::spawn(ws.path(), state.path());
    let default_read = client2.call_tool("read", json!({ "path": "Cargo.toml", "limit": 2 }));
    assert_eq!(default_read["result"]["isError"], false);
    assert_eq!(
        default_read["result"]["structuredContent"]["anchors"],
        false
    );
    assert!(
        !default_read["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains('│')
    );

    let anchored_outline = client2.call_tool(
        "outline",
        json!({ "path": "Cargo.toml", "depth": 2, "anchors": true }),
    );
    assert_eq!(anchored_outline["result"]["isError"], false);
    assert_eq!(
        anchored_outline["result"]["structuredContent"]["anchors"],
        true
    );
    let version_anchor = anchored_outline["result"]["structuredContent"]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["text"].as_str().unwrap().starts_with("version ="))
        .expect("version row")["anchor"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(version_anchor.len(), 5);

    let edit = client2.call_tool(
        "replace",
        json!({
            "remove_from": version_anchor,
            "remove_to": version_anchor,
            "text": "version = \"0.2.0\""
        }),
    );
    assert_eq!(edit["result"]["isError"], false);
    assert!(
        fs::read_to_string(ws.path().join("Cargo.toml"))
            .unwrap()
            .contains("version = \"0.2.0\"")
    );
}
