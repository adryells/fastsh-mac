# fastsh-mac

**Fast macOS-native MCP server for AI coding agents** — inspired by [`QwinkleTee/fastsh`](https://github.com/QwinkleTee/fastsh), built from scratch in `#![forbid(unsafe_code)]` Rust for macOS.

## Why `fastsh-mac`?

On macOS, `zsh` doesn't suffer from Windows PowerShell's 150 ms+ startup penalty, but AI coding agents (Antigravity, Codex, Claude Code, Cursor, etc.) still lose time and tokens on:
1. **Sequential shell round-trips** → `run_batch` executes independent commands in parallel in a single MCP call.
2. **Bloated web & log payloads** → `fetch` converts HTML to Markdown, caches for 1 hour, and returns a `< 8.8 KB` `smart_digest` structural map (`L...`) before you slice/query the exact section needed.
3. **Reading entire files** → `outline`, `slice`, and `search` run in-process (zero child spawns, gitignore-aware) within an `8,800 B` default output budget.
4. **Orphan pipe hangs** → `run` / `run_batch` enforce timeouts and a 150 ms pipe-close grace window.

## Build & Verify

```bash
cargo test --locked
cargo clippy --all-targets -- -D warnings
cargo build --release
./target/release/fastsh-mac doctor
```

## MCP Tools

- `run` — Execute a shell command with timeout, 150 ms orphan-pipe grace, `compact` deduplication, and `8,800 B` budget.
- `run_batch` — Execute multiple commands in parallel (bounded by `std::thread::available_parallelism()`).
- `fetch` — SSRF-safe web distiller (`smart_digest`, `query`, `section`, `lines`, `fresh`, 1-hour RAM cache).
- `outline` — Zero-spawn symbol overview across files/directories.
- `slice` — Zero-spawn 1-based line-range reader.
- `search` — Zero-spawn gitignore-aware regex search (`counts_only` supported).
