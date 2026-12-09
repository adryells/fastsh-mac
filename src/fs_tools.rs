use crate::runner::{truncate_utf8, DEFAULT_MAX_OUTPUT_BYTES};
use anyhow::{bail, Context, Result};
use ignore::WalkBuilder;
use regex::Regex;
use std::fs;
use std::path::Path;

/// Extract structural symbol outlines (`fn`, `struct`, `class`, `def`, `function`, etc.)
/// across a file or directory using gitignore-aware walking.
pub fn outline(path: &str, pattern: Option<&str>, max_bytes: Option<usize>) -> Result<String> {
    let root = Path::new(path);
    if !root.exists() {
        bail!("path does not exist: {path}");
    }

    let default_pat = r"^\s*(pub(\([^)]+\))?\s+)?(async\s+)?(fn|struct|enum|trait|impl|type|const|class|def|function|interface|export\s+(default\s+)?(function|class|const|interface|type))\b";
    let regex_str = pattern.unwrap_or(default_pat);
    let re = Regex::new(regex_str)?;

    let mut hits = Vec::new();
    let budget = max_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);

    let walker = WalkBuilder::new(root)
        .threads(
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4),
        )
        .build();

    for entry in walker.flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let file_path = entry.path();
        let Ok(content) = fs::read_to_string(file_path) else {
            continue;
        };
        let display = file_path.display().to_string();
        for (idx, line) in content.lines().enumerate() {
            if re.is_match(line) {
                hits.push(format!("{display}:{}: {}", idx + 1, line.trim_end()));
            }
        }
    }

    if hits.is_empty() {
        Ok("No matching symbols found.".to_string())
    } else {
        Ok(truncate_utf8(&hits.join("\n"), budget))
    }
}

/// Read an exact 1-based inclusive line range from a file without spawning a shell.
pub fn slice_file(
    path: &str,
    start_line: usize,
    end_line: usize,
    max_bytes: Option<usize>,
) -> Result<String> {
    if start_line == 0 || end_line < start_line {
        bail!("invalid line range: {start_line}-{end_line}");
    }
    let content = fs::read_to_string(path).with_context(|| format!("failed to read {path}"))?;
    let budget = max_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);

    let selected: Vec<String> = content
        .lines()
        .enumerate()
        .skip(start_line - 1)
        .take(end_line - start_line + 1)
        .map(|(i, l)| format!("L{}: {}", i + 1, l))
        .collect();

    if selected.is_empty() {
        Ok(format!(
            "No lines in range {start_line}-{end_line} for {path}."
        ))
    } else {
        Ok(truncate_utf8(&selected.join("\n"), budget))
    }
}

/// Fast gitignore-aware regex search (`rg`-style) with optional `counts_only` summary.
pub fn search_files(
    path: &str,
    pattern: &str,
    counts_only: bool,
    max_bytes: Option<usize>,
) -> Result<String> {
    let root = Path::new(path);
    if !root.exists() {
        bail!("path does not exist: {path}");
    }
    let re = Regex::new(pattern)?;
    let budget = max_bytes.unwrap_or(DEFAULT_MAX_OUTPUT_BYTES);
    let mut results = Vec::new();

    for entry in WalkBuilder::new(root).build().flatten() {
        if !entry.file_type().is_some_and(|ft| ft.is_file()) {
            continue;
        }
        let file_path = entry.path();
        let Ok(content) = fs::read_to_string(file_path) else {
            continue;
        };
        let display = file_path.display().to_string();
        let mut count = 0usize;
        for (idx, line) in content.lines().enumerate() {
            if re.is_match(line) {
                count += 1;
                if !counts_only {
                    results.push(format!("{display}:{}: {}", idx + 1, line.trim_end()));
                }
            }
        }
        if counts_only && count > 0 {
            results.push(format!("{display}: {count}"));
        }
    }

    if results.is_empty() {
        Ok("No matches found.".to_string())
    } else {
        Ok(truncate_utf8(&results.join("\n"), budget))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slice_and_outline_self() {
        let out = outline("src/fs_tools.rs", None, Some(4096)).unwrap();
        assert!(out.contains("pub fn outline"));
        let sl = slice_file("src/fs_tools.rs", 1, 10, Some(4096)).unwrap();
        assert!(sl.contains("L1:"));
    }
}
