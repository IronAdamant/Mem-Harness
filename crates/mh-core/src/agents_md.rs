//! The project's own tool switches: the `agent-tools` block of its
//! `AGENTS.md` (or `GEMINI.md` when there is no `AGENTS.md`), read the way
//! the tools themselves read it (the first fenced block whose info string
//! is `agent-tools`; a fence inside a longer fence is an example and is
//! skipped).
//!
//! The harness reads only what it must: a backend's `tools` allow-list,
//! when one leaves out a tool the harness itself calls (the hub's
//! `seal_put`, which the seal feed needs).

use std::path::Path;

/// The project's instructions file: `AGENTS.md`, else `GEMINI.md`.
pub fn read(root: &Path) -> Option<String> {
    std::fs::read_to_string(root.join("AGENTS.md"))
        .or_else(|_| std::fs::read_to_string(root.join("GEMINI.md")))
        .ok()
}

/// The names on `<tool>: tools a, b` lines of the block (lower-cased, in
/// order), or `None` when the block has no such line.
pub fn allow_list(markdown: &str, tool: &str) -> Option<Vec<String>> {
    let lines = block(markdown)?;
    let mut names = Vec::new();
    let mut saw = false;
    for raw in lines {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((t, rest)) = line.split_once(':') else {
            continue;
        };
        if t.trim() != tool {
            continue;
        }
        let rest = rest.trim();
        let (key, list) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        if !key.eq_ignore_ascii_case("tools") {
            continue;
        }
        let got: Vec<String> = list
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(|n| n.trim().to_lowercase())
            .filter(|n| !n.is_empty())
            .collect();
        if !got.is_empty() {
            saw = true;
            names.extend(got);
        }
    }
    saw.then_some(names)
}

/// The lines of the first fenced block whose info string is `agent-tools`.
fn block(markdown: &str) -> Option<Vec<&str>> {
    let mut lines = markdown.lines();
    while let Some(line) = lines.next() {
        let Some((ch, len, info)) = fence_open(line) else {
            continue;
        };
        let mut body = Vec::new();
        for inner in lines.by_ref() {
            if fence_close(inner, ch, len) {
                break;
            }
            body.push(inner);
        }
        if info == "agent-tools" {
            return Some(body);
        }
    }
    None
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn fence_open(line: &str) -> Option<(char, usize, &str)> {
    if indent(line) > 3 {
        return None;
    }
    let rest = &line[indent(line)..];
    let ch = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = rest.chars().take_while(|c| *c == ch).count();
    if len < 3 {
        return None;
    }
    let info = rest[len..].trim();
    if ch == '`' && info.contains('`') {
        return None;
    }
    Some((ch, len, info.split_whitespace().next().unwrap_or("")))
}

fn fence_close(line: &str, ch: char, len: usize) -> bool {
    if indent(line) > 3 {
        return false;
    }
    let rest = line[indent(line)..].trim_end();
    rest.chars().count() >= len && rest.chars().all(|c| c == ch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tools_line_of_the_first_block_only() {
        let md = "# x\n\n````markdown\n```agent-tools\ncoordinationhub: tools core\n```\n````\n\n```agent-tools\n# comment\ncoordinationhub: tools core, locks tasks # trailing\ncoordinationhub: disable spawn\nrelatum: tools core\n```\n\n```agent-tools\ncoordinationhub: tools seals\n```\n";
        assert_eq!(
            allow_list(md, "coordinationhub").unwrap(),
            ["core", "locks", "tasks"]
        );
        assert_eq!(allow_list(md, "relatum").unwrap(), ["core"]);
        assert_eq!(allow_list(md, "chisel"), None);
        assert_eq!(allow_list("no block", "coordinationhub"), None);
        // Only a disable line: no allow-list.
        assert_eq!(
            allow_list(
                "```agent-tools\ncoordinationhub: disable spawn\n```\n",
                "coordinationhub"
            ),
            None
        );
    }
}
