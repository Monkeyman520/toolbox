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
