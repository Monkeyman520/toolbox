---
name: codemode
description: Execute batched local file reads, surgical edits, shell commands, and aggregated upstream MCP server tools with runtime tool discovery inside an isolated QuickJS TypeScript/JavaScript sandbox using Pi-style CodeMode to minimize turns and context bloat.
---

# Pi-Style CodeMode (`/codemode`)

Use the `codemode` MCP tool whenever a task benefits from scripted control flow, parallel I/O, or in-sandbox filtering:
- Reading and cross-referencing multiple files concurrently (`Promise.all`)
- Searching, parsing JSON/TOML/logs, and returning only matching excerpts
- Applying coordinated edits across several files and immediately running build/test verification in one turn
- Discovering and batch-orchestrating upstream MCP server tools (`--mcp-config` / `CODEMODE_MCP_CONFIG`, `--no-builtin-tools`, `--allow-tools`) via `tools.<ns>__<tool>` and in-sandbox `ALL_TOOLS` / `searchTools` / `describeTool` / `describeNamespace` with zero host schema bloat

## Sandbox Contract

Scripts execute in a fresh, isolated QuickJS context with TypeScript type stripping. There are **no** Node/Bun/OS APIs (`require`, `process`, `fetch`, raw `fs`). Only these globals are available:

```ts
// Optional first-line pragma:
// @options: {"timeout_ms": 30000, "max_output_tokens": 10000}

declare const tools: {
  read(args: { path: string; offset?: number; limit?: number }): Promise<
    | { kind: "text"; path: string; content: string; total_lines: number; start_line: number; end_line: number; truncated: boolean }
    | { kind: "image"; path: string; mime_type: string; data_base64: string; byte_length: number }
  >;
  write(args: { path: string; content: string }): Promise<{ path: string; bytes_written: number }>;
  edit(args: { path: string; oldText: string; newText: string }): Promise<{ path: string; replaced: boolean; bytes_written: number }>;
  bash(args: { command: string; cwd?: string; timeout_ms?: number }): Promise<{ output: string; exit_code: number; truncated: boolean; wall_time_seconds: number; full_output_path?: string; full_output_error?: string }>;
};

type ImageInput =
  | string
  | { image_url: string }
  | { type: "image"; data: string; mimeType?: string }
  | { kind?: "image"; data_base64: string; mime_type?: string };

declare function text(value: unknown): void;
declare function image(input: ImageInput, mimeType?: string): void;
declare function store(key: string, value: unknown): void;
declare function load(key: string): unknown;
declare function exit(): never;
declare const console: {
  debug(...args: unknown[]): void;
  log(...args: unknown[]): void;
  info(...args: unknown[]): void;
  warn(...args: unknown[]): void;
  error(...args: unknown[]): void;
};

declare const ALL_TOOLS: ReadonlyArray<{ name: string; description: string }>;
declare function searchTools(
  query: string,
  options?: { limit?: number; namespace?: string },
): Promise<Array<{ name: string; description: string }>>;
declare function describeTool(name: string): Promise<string | undefined>;
declare function describeNamespace(name: string): Promise<
  | {
      name: string;
      description?: string;
      instructions?: string;
      tools: string[];
    }
  | undefined
>;
```

## Pattern Example

```ts
// @options: {"timeout_ms": 20000, "max_output_tokens": 2000}
const listing = await tools.bash({ command: "git ls-files '*.rs'" });
const files = listing.output.split(/\r?\n/).filter(Boolean);

const hits: string[] = [];
await Promise.all(
  files.map(async (path) => {
    const res = await tools.read({ path });
    if (res.kind === "text" && res.content.includes("TODO")) {
      hits.push(path);
    }
  }),
);

return { checked: files.length, todo_files: hits };
```

## Upstream MCP Discovery & Orchestration Example

```ts
// Discover deferred upstream tools in-sandbox (zero LLM schema tax):
const hits = await searchTools("outline", { limit: 5 });
const doc = await describeTool("hashline__outline");
const [outline, rawFile] = await Promise.all([
  tools.hashline__outline({ path: "src/lib.rs" }),
  tools.read({ path: "src/lib.rs", limit: 40 }),
]);
return { topHit: hits[0]?.name, hasDoc: Boolean(doc), outline, lines: rawFile.kind === "text" ? rawFile.total_lines : 0 };
```
