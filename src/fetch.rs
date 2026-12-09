use crate::runner::{truncate_utf8, DEFAULT_MAX_OUTPUT_BYTES};
use anyhow::{bail, Context, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use url::Url;

/// Cache TTL for fetched pages (1 hour).
const CACHE_TTL: Duration = Duration::from_secs(3600);

/// In-memory URL -> cached markdown document store.
static FETCH_CACHE: LazyLock<RwLock<HashMap<String, CachedPage>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

#[derive(Debug, Clone)]
struct CachedPage {
    markdown: String,
    fetched_at: Instant,
}

/// Options for fetching and distilling a web page.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FetchOptions {
    /// Bypass the 1-hour cache and fetch fresh content.
    #[serde(default)]
    pub fresh: bool,
    /// Optional keyword query to filter matching lines/sections.
    pub query: Option<String>,
    /// Optional heading substring to extract a specific section.
    pub section: Option<String>,
    /// Optional 1-based line range `"A-B"` from the distilled markdown.
    pub lines: Option<String>,
    /// Maximum output bytes (defaults to 8,800 bytes).
    pub max_output_bytes: Option<usize>,
    /// Return full distilled markdown instead of the structural `L...` digest map.
    #[serde(default)]
    pub raw: bool,
}

/// Result returned by `fetch_url`.
#[derive(Debug, Clone, Serialize)]
pub struct FetchResult {
    /// The fetched URL.
    pub url: String,
    /// Whether the response was served from the 1-hour in-memory cache.
    pub cached: bool,
    /// Total line count of the distilled markdown.
    pub total_lines: usize,
    /// Total byte size of the distilled markdown.
    pub total_bytes: usize,
    /// Returned content (either `smart_digest` map, filtered slice, or raw markdown).
    pub content: String,
}

/// Fetch a URL with SSRF protection, convert HTML to Markdown, cache for 1 hour,
/// and return either a compact `< 8.8 KB` structural map (`smart_digest`) or a targeted slice.
pub async fn fetch_url(raw_url: &str, opts: &FetchOptions) -> Result<FetchResult> {
    let parsed = Url::parse(raw_url).with_context(|| format!("invalid URL: {raw_url}"))?;
    validate_ssrf(&parsed)?;

    let (markdown, cached) = get_or_fetch(&parsed, opts.fresh).await?;
    let total_lines = markdown.lines().count();
    let total_bytes = markdown.len();
    let budget = opts.max_output_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);

    let content = if let Some(ref range) = opts.lines {
        extract_line_range(&markdown, range, budget)?
    } else if let Some(ref sec) = opts.section {
        extract_section(&markdown, sec, budget)
    } else if let Some(ref q) = opts.query {
        extract_query(&markdown, q, budget)
    } else if opts.raw || markdown.len() <= budget {
        truncate_utf8(&markdown, budget)
    } else {
        build_smart_digest(&markdown, budget)
    };

    Ok(FetchResult {
        url: parsed.to_string(),
        cached,
        total_lines,
        total_bytes,
        content,
    })
}

async fn get_or_fetch(url: &Url, fresh: bool) -> Result<(String, bool)> {
    let key = url.to_string();
    if !fresh {
        let guard = FETCH_CACHE.read();
        if let Some(entry) = guard.get(&key) {
            if entry.fetched_at.elapsed() < CACHE_TTL {
                return Ok((entry.markdown.clone(), true));
            }
        }
    }

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("fastsh-mac/0.1")
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()?;

    let resp = client.get(url.clone()).send().await?;
    let final_url = resp.url().clone();
    validate_ssrf(&final_url)?;

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_lowercase();

    let body = resp.text().await?;
    let markdown = if content_type.contains("html") || body.trim_start().starts_with('<') {
        htmd::convert(&body).unwrap_or(body)
    } else {
        body
    };

    let mut guard = FETCH_CACHE.write();
    guard.insert(
        key,
        CachedPage {
            markdown: markdown.clone(),
            fetched_at: Instant::now(),
        },
    );

    Ok((markdown, false))
}

/// Block cloud metadata IPs, private RFC1918/ULA ranges, and non-HTTP(S) schemes.
/// Loopback (`127.0.0.1` / `::1`) is permitted for inspecting local dev servers.
fn validate_ssrf(url: &Url) -> Result<()> {
    match url.scheme() {
        "http" | "https" => {}
        other => bail!("unsupported URL scheme: {other}"),
    }

    let host = url.host_str().context("URL missing host")?;
    let lower = host.to_lowercase();
    if lower.ends_with(".internal") || lower.ends_with(".local") {
        bail!("blocked internal host: {host}");
    }

    let port = url.port_or_known_default().unwrap_or(80);
    let addrs = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("DNS resolution failed for {host}"))?;

    for addr in addrs {
        if is_blocked_ip(addr.ip()) {
            bail!("blocked private/metadata IP for {host}: {}", addr.ip());
        }
    }
    Ok(())
}

fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_loopback() {
                return false;
            }
            v4.is_private()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_documentation()
                || v4.is_unspecified()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64)
        }
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return false;
            }
            v6.is_unspecified()
                || v6.is_multicast()
                || ((v6.segments()[0] & 0xfe00) == 0xfc00)
                || ((v6.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// Build a compact structural `L<line>: <heading/preview>` map within `budget`.
pub fn build_smart_digest(markdown: &str, budget: usize) -> String {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut out = Vec::new();
    out.push(format!(
        "# Smart Digest ({} lines, {} bytes) — use `lines: \"A-B\"`, `section`, or `query` to read details",
        lines.len(),
        markdown.len()
    ));

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_heading = trimmed.starts_with('#');
        let is_key_item =
            idx == 0 || is_heading || (trimmed.len() > 20 && (trimmed.starts_with("- ") || trimmed.starts_with("* ")));
        if is_key_item {
            let preview: String = trimmed.chars().take(120).collect();
            out.push(format!("L{}: {}", idx + 1, preview));
        }
    }

    if out.len() <= 2 {
        for (idx, line) in lines.iter().enumerate().step_by((lines.len() / 30).max(1)) {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                let preview: String = trimmed.chars().take(120).collect();
                out.push(format!("L{}: {}", idx + 1, preview));
            }
        }
    }

    truncate_utf8(&out.join("\n"), budget)
}

fn extract_line_range(markdown: &str, range: &str, budget: usize) -> Result<String> {
    let (a, b) = range
        .split_once('-')
        .context("lines must be in 'start-end' format (e.g. '10-60')")?;
    let start: usize = a.trim().parse().context("invalid start line")?;
    let end: usize = b.trim().parse().context("invalid end line")?;
    if start == 0 || end < start {
        bail!("invalid line range: {range}");
    }

    let selected: Vec<String> = markdown
        .lines()
        .enumerate()
        .skip(start - 1)
        .take(end - start + 1)
        .map(|(i, l)| format!("L{}: {}", i + 1, l))
        .collect();
    Ok(truncate_utf8(&selected.join("\n"), budget))
}

fn extract_section(markdown: &str, section: &str, budget: usize) -> String {
    let needle = section.to_lowercase();
    let mut collecting = false;
    let mut heading_level = 0usize;
    let mut out = Vec::new();

    for (idx, line) in markdown.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            let level = trimmed.chars().take_while(|&c| c == '#').count();
            if collecting && level <= heading_level {
                break;
            }
            if !collecting && trimmed.to_lowercase().contains(&needle) {
                collecting = true;
                heading_level = level;
            }
        }
        if collecting {
            out.push(format!("L{}: {}", idx + 1, line));
        }
    }

    if out.is_empty() {
        format!("No section matching '{section}' found.")
    } else {
        truncate_utf8(&out.join("\n"), budget)
    }
}

fn extract_query(markdown: &str, query: &str, budget: usize) -> String {
    let needle = query.to_lowercase();
    let lines: Vec<&str> = markdown.lines().collect();
    let mut out = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        if line.to_lowercase().contains(&needle) {
            out.push(format!("L{}: {}", idx + 1, line));
        }
    }

    if out.is_empty() {
        format!("No lines matching '{query}' found.")
    } else {
        truncate_utf8(&out.join("\n"), budget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_smart_digest_and_section() {
        let md = "# Intro\nHello\n## Architecture\nDetails here\nLine 2\n## Other\nEnd";
        let digest = build_smart_digest(md, 4096);
        assert!(digest.contains("L1: # Intro"));
        assert!(digest.contains("L3: ## Architecture"));

        let sec = extract_section(md, "architecture", 4096);
        assert!(sec.contains("Details here"));
        assert!(!sec.contains("End"));
    }

    #[test]
    fn test_ssrf_blocks_metadata_allows_loopback() {
        assert!(validate_ssrf(&Url::parse("http://169.254.169.254/latest").unwrap()).is_err());
        assert!(validate_ssrf(&Url::parse("http://127.0.0.1:3000/").unwrap()).is_ok());
    }
}
