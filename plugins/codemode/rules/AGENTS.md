## Pi CodeMode (Hybrid Guidance)

When the `codemode` MCP tool is available, prefer it over repeated sequential file/shell tool calls whenever a task involves:
- Reading or filtering 3+ files, large logs, or structured configs where intermediate text does not belong in conversation context.
- Looping over search results to apply batch edits and running a verification command in one step.
- Parallelizing independent read/command operations with `Promise.all` or `Promise.allSettled`.

Keep single-step interactive operations simple with native tools unless you are running as the strict `codemode` agent or strict `PreToolUse` enforcement is enabled.
