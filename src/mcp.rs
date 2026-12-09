use crate::fetch::{fetch_url, FetchOptions};
use crate::fs_tools::{outline, search_files, slice_file};
use crate::runner::{run_batch, run_command, RunOptions, DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_TIMEOUT_MS};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[allow(dead_code)]
    jsonrpc: Option<String>,
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

/// Run the MCP stdio JSON-RPC 2.0 server loop.
pub async fn serve_stdio() -> Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                let resp = JsonRpcResponse {
                    jsonrpc: "2.0",
                    id: Value::Null,
                    result: None,
                    error: Some(JsonRpcError {
                        code: -32700,
                        message: format!("Parse error: {err}"),
                    }),
                };
                write_response(&mut stdout, &resp).await?;
                continue;
            }
        };

        // Notifications have no `id` and must not receive a response.
        let Some(id) = req.id.clone() else {
            continue;
        };

        let resp = match handle_request(&req).await {
            Ok(result) => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: Some(result),
                error: None,
            },
            Err((code, message)) => JsonRpcResponse {
                jsonrpc: "2.0",
                id,
                result: None,
                error: Some(JsonRpcError { code, message }),
            },
        };

        write_response(&mut stdout, &resp).await?;
    }

    Ok(())
}

async fn write_response(stdout: &mut tokio::io::Stdout, resp: &JsonRpcResponse) -> Result<()> {
    let mut line = serde_json::to_string(resp)?;
    line.push('\n');
    stdout.write_all(line.as_bytes()).await?;
    stdout.flush().await?;
    Ok(())
}

async fn handle_request(req: &JsonRpcRequest) -> std::result::Result<Value, (i64, String)> {
    match req.method.as_str() {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "fastsh-mac",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions() })),
        "tools/call" => handle_tool_call(&req.params).await,
        other => Err((-32601, format!("Method not found: {other}"))),
    }
}

async fn handle_tool_call(params: &Value) -> std::result::Result<Value, (i64, String)> {
    let name = params
        .get("name")
        .and_then(|v| v.as_str())
        .ok_or_else(|| (-32602, "Missing tool name".to_string()))?;
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    let outcome = match name {
        "run" => call_run(&args).await,
        "run_batch" => call_run_batch(&args).await,
        "fetch" => call_fetch(&args).await,
        "outline" => call_outline(&args),
        "slice" => call_slice(&args),
        "search" => call_search(&args),
        unknown => Err(anyhow::anyhow!("Unknown tool: {unknown}")),
    };

    match outcome {
        Ok(text) => Ok(json!({
            "content": [{ "type": "text", "text": text }],
            "isError": false
        })),
        Err(err) => Ok(json!({
            "content": [{ "type": "text", "text": format!("Error: {err:#}") }],
            "isError": true
        })),
    }
}

async fn call_run(args: &Value) -> Result<String> {
    let cmd = args
        .get("cmd")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'cmd' is required"))?;
    let opts = parse_run_options(args);
    let res = run_command(cmd, &opts).await?;
    Ok(serde_json::to_string_pretty(&res)?)
}

async fn call_run_batch(args: &Value) -> Result<String> {
    let cmds: Vec<String> = args
        .get("cmds")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow::anyhow!("'cmds' array is required"))?
        .iter()
        .filter_map(|v| v.as_str().map(String::from))
        .collect();
    let opts = parse_run_options(args);
    let res = run_batch(&cmds, &opts).await?;
    Ok(serde_json::to_string_pretty(&res)?)
}

async fn call_fetch(args: &Value) -> Result<String> {
    let url = args
        .get("url")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'url' is required"))?;
    let opts: FetchOptions = serde_json::from_value(args.clone()).unwrap_or_default();
    let res = fetch_url(url, &opts).await?;
    Ok(serde_json::to_string_pretty(&res)?)
}

fn call_outline(args: &Value) -> Result<String> {
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let pattern = args.get("pattern").and_then(|v| v.as_str());
    let max_bytes = args
        .get("max_output_bytes")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    outline(path, pattern, max_bytes)
}

fn call_slice(args: &Value) -> Result<String> {
    let path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'path' is required"))?;
    let start = args
        .get("start_line")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| anyhow::anyhow!("'start_line' is required"))? as usize;
    let end = args
        .get("end_line")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| anyhow::anyhow!("'end_line' is required"))? as usize;
    let max_bytes = args
        .get("max_output_bytes")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    slice_file(path, start, end, max_bytes)
}

fn call_search(args: &Value) -> Result<String> {
    let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let pattern = args
        .get("pattern")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow::anyhow!("'pattern' is required"))?;
    let counts_only = args
        .get("counts_only")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let max_bytes = args
        .get("max_output_bytes")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);
    search_files(path, pattern, counts_only, max_bytes)
}

fn parse_run_options(args: &Value) -> RunOptions {
    RunOptions {
        cwd: args.get("cwd").and_then(|v| v.as_str()).map(String::from),
        timeout_ms: args
            .get("timeout_ms")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_TIMEOUT_MS),
        max_output_bytes: args
            .get("max_output_bytes")
            .and_then(|v| v.as_u64())
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_MAX_OUTPUT_BYTES),
        compact: args
            .get("compact")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "run",
            "description": "Execute a single command on macOS with timeout, orphan-pipe protection, compact output, and 8.8 KB default budget.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cmd": { "type": "string", "description": "Shell command to run" },
                    "cwd": { "type": "string", "description": "Optional working directory" },
                    "timeout_ms": { "type": "integer", "description": "Timeout in ms (default 30000)" },
                    "max_output_bytes": { "type": "integer", "description": "Max output bytes (default 8800)" },
                    "compact": { "type": "boolean", "description": "Deduplicate repeated lines and collapse blank lines" }
                },
                "required": ["cmd"]
            }
        },
        {
            "name": "run_batch",
            "description": "Execute multiple independent commands in parallel in a single tool call, bounded by CPU cores and output budget.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "cmds": { "type": "array", "items": { "type": "string" }, "description": "List of commands to run in parallel" },
                    "cwd": { "type": "string", "description": "Shared working directory" },
                    "timeout_ms": { "type": "integer", "description": "Per-command timeout in ms" },
                    "max_output_bytes": { "type": "integer", "description": "Total output budget in bytes" },
                    "compact": { "type": "boolean", "description": "Deduplicate noisy output" }
                },
                "required": ["cmds"]
            }
        },
        {
            "name": "fetch",
            "description": "Fetch and distill a web page to Markdown with 1-hour cache and a < 8.8 KB smart_digest structural map.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": { "type": "string", "description": "HTTP/HTTPS URL to fetch" },
                    "fresh": { "type": "boolean", "description": "Bypass 1-hour cache" },
                    "query": { "type": "string", "description": "Filter lines matching query" },
                    "section": { "type": "string", "description": "Extract markdown section by heading substring" },
                    "lines": { "type": "string", "description": "Extract 1-based line range 'A-B'" },
                    "max_output_bytes": { "type": "integer", "description": "Max output bytes (default 8800)" },
                    "raw": { "type": "boolean", "description": "Return full distilled markdown instead of smart_digest map" }
                },
                "required": ["url"]
            }
        },
        {
            "name": "outline",
            "description": "Zero-spawn symbol outline (fn, struct, class, def, function, etc.) across a file or directory.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File or directory path (default '.')" },
                    "pattern": { "type": "string", "description": "Optional custom regex" },
                    "max_output_bytes": { "type": "integer", "description": "Max output bytes (default 8800)" }
                }
            }
        },
        {
            "name": "slice",
            "description": "Zero-spawn 1-based inclusive line-range reader for targeted file inspection.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path" },
                    "start_line": { "type": "integer", "description": "1-based start line" },
                    "end_line": { "type": "integer", "description": "1-based end line" },
                    "max_output_bytes": { "type": "integer", "description": "Max output bytes (default 8800)" }
                },
                "required": ["path", "start_line", "end_line"]
            }
        },
        {
            "name": "search",
            "description": "Zero-spawn gitignore-aware regex search with optional per-file match counts.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "Directory or file path (default '.')" },
                    "pattern": { "type": "string", "description": "Regex pattern" },
                    "counts_only": { "type": "boolean", "description": "Return only match counts per file" },
                    "max_output_bytes": { "type": "integer", "description": "Max output bytes (default 8800)" }
                },
                "required": ["pattern"]
            }
        }
    ])
}
