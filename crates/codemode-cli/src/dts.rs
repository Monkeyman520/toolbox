pub const CODEMODE_DTS: &str = r#"// Optional first-line pragma:
// @options: {"timeout_ms": 30000, "max_output_tokens": 10000}

type ReadResult =
  | {
      kind: "text";
      path: string;
      content: string;
      total_lines: number;
      start_line: number;
      end_line: number;
      truncated: boolean;
    }
  | {
      kind: "image";
      path: string;
      mime_type: string;
      data_base64: string;
      byte_length: number;
    };

interface WriteResult {
  path: string;
  bytes_written: number;
}

interface EditResult {
  path: string;
  replaced: boolean;
  bytes_written: number;
}

interface BashResult {
  output: string;
  exit_code: number;
  truncated: boolean;
  wall_time_seconds: number;
  full_output_path?: string;
  full_output_error?: string;
}

declare const tools: {
  read(args: { path: string; offset?: number; limit?: number }): Promise<ReadResult>;
  write(args: { path: string; content: string }): Promise<WriteResult>;
  edit(args: { path: string; oldText: string; newText: string }): Promise<EditResult>;
  bash(args: { command: string; cwd?: string; timeout_ms?: number }): Promise<BashResult>;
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
"#;
