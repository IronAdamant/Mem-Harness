//! Script interpreter inline-code extraction, write/dir-mutation cue matching,
//! and embedded path extraction (split from `shell_lex.rs` for modularity).

use super::shell_lex::{expand_home_prefix, Tok};

fn is_python_stem(stem: &str) -> bool {
    matches!(stem, "python" | "python3" | "python2" | "py")
        || stem.starts_with("python3.")
        || stem.starts_with("python2.")
}

pub(super) fn is_script_interpreter(stem: &str) -> bool {
    is_python_stem(stem)
        || stem.starts_with("perl5.")
        || stem.starts_with("ruby")
        || stem.starts_with("php")
        || stem.starts_with("lua5.")
        || stem.starts_with("luajit")
        || stem.starts_with("tclsh8.")
        || stem.starts_with("tclsh9.")
        || stem.starts_with("wish8.")
        || stem.starts_with("wish9.")
        || matches!(
            stem,
            "node"
                | "deno"
                | "bun"
                | "ruby"
                | "perl"
                | "php"
                | "osascript"
                | "swift"
                | "awk"
                | "gawk"
                | "mawk"
                | "nawk"
                | "expect"
                | "tclsh"
                | "wish"
                | "lua"
        )
}

fn attached_inline_code<'a>(stem: &str, raw: &'a str) -> Option<&'a str> {
    if !raw.starts_with('-') || raw.starts_with("--") {
        let low = raw.to_ascii_lowercase();
        for pre in ["--eval=", "--print="] {
            if low.starts_with(pre) && raw.len() > pre.len() {
                return Some(&raw[pre.len()..]);
            }
        }
        return None;
    }
    for pre in ["-c=", "-e=", "-r="] {
        if raw.len() > pre.len() && raw[..pre.len()].eq_ignore_ascii_case(pre) {
            return Some(&raw[pre.len()..]);
        }
    }
    let body = &raw[1..];
    if body.len() < 2 {
        return None;
    }
    let bytes = body.as_bytes();
    let is_py = is_python_stem(stem);
    let is_js = matches!(stem, "node" | "deno" | "bun");
    if is_py {
        // `-c<code>` or bundled Python boolean flags ending in `c` (`-uc<code>`).
        let mut idx = 0;
        while idx < bytes.len()
            && matches!(
                bytes[idx],
                b'b' | b'B' | b'd' | b'E' | b'i' | b'I' | b'O' | b'P' | b'q' | b's' | b'S' | b'u'
            )
        {
            idx += 1;
        }
        if bytes.get(idx) == Some(&b'c') && idx + 1 < bytes.len() {
            return Some(&body[idx + 1..]);
        }
    } else if is_js
        || matches!(stem, "ruby" | "perl")
        || stem.starts_with("perl5.")
        || stem.starts_with("ruby")
    {
        // `-e<code>`, `-pe<code>`, `-ne<code>`, `-pie<code>` (`-p<code>` for node, `-E<code>` for perl).
        let mut idx = 0;
        while idx < bytes.len()
            && matches!(bytes[idx], b'p' | b'n' | b'i' | b'l' | b'w' | b'a' | b'0')
        {
            idx += 1;
        }
        let target = bytes.get(idx).copied();
        if (target == Some(b'e')
            || ((stem == "perl" || stem.starts_with("perl5.")) && target == Some(b'E')))
            && idx + 1 < bytes.len()
        {
            return Some(&body[idx + 1..]);
        }
        if is_js && bytes[0] == b'p' && bytes.len() > 1 {
            return Some(&body[1..]);
        }
    } else if bytes.len() > 1
        && ((stem == "php" && bytes[0] == b'r')
            || ((stem == "lua" || stem.starts_with("lua5.") || stem.starts_with("luajit"))
                && bytes[0] == b'e')
            || (stem == "expect" && bytes[0] == b'c'))
    {
        return Some(&body[1..]);
    }
    None
}

fn is_standalone_inline_flag(stem: &str, raw: &str) -> bool {
    let low = raw.to_ascii_lowercase();
    if matches!(low.as_str(), "-c" | "-e" | "--eval" | "-r") {
        return true;
    }
    if matches!(stem, "node" | "deno" | "bun") && matches!(low.as_str(), "-p" | "--print" | "-pe") {
        return true;
    }
    if (matches!(stem, "perl" | "ruby") || stem.starts_with("perl5.") || stem.starts_with("ruby"))
        && raw.starts_with('-')
        && !raw.starts_with("--")
        && raw.len() >= 2
        && (raw.ends_with('e')
            || ((stem == "perl" || stem.starts_with("perl5.")) && raw.ends_with('E')))
        && raw[1..raw.len() - 1]
            .bytes()
            .all(|b| matches!(b, b'p' | b'n' | b'i' | b'l' | b'w' | b'a' | b'0'))
    {
        return true;
    }
    is_python_stem(stem)
        && raw.starts_with('-')
        && !raw.starts_with("--")
        && raw.ends_with('c')
        && raw[1..raw.len() - 1].bytes().all(|b| {
            matches!(
                b,
                b'b' | b'B' | b'd' | b'E' | b'i' | b'I' | b'O' | b'P' | b'q' | b's' | b'S' | b'u'
            )
        })
}

pub(super) fn script_inline_code_for(stem: &str, args: &[Tok]) -> Option<String> {
    if matches!(stem, "awk" | "gawk" | "mawk" | "nawk") {
        let mut i = 0;
        while i < args.len() {
            if args[i].after_redir || args[i].after_stdin_redir {
                i += 1;
                continue;
            }
            let raw = args[i].text.trim();
            if matches!(raw, "-F" | "-v" | "-f") {
                i += 2;
                continue;
            }
            if raw.starts_with('-') {
                i += 1;
                continue;
            }
            return (!raw.is_empty()).then(|| raw.to_string());
        }
        return None;
    }
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let raw = args[i].text.as_str();
        if is_python_stem(stem)
            && (raw == "-m"
                || (raw.starts_with('-')
                    && !raw.starts_with("--")
                    && raw[1..].find('m').is_some_and(|pos| {
                        raw[1..1 + pos].bytes().all(|b| {
                            matches!(
                                b,
                                b'b' | b'B'
                                    | b'd'
                                    | b'E'
                                    | b'i'
                                    | b'I'
                                    | b'O'
                                    | b'P'
                                    | b'q'
                                    | b's'
                                    | b'S'
                                    | b'u'
                            )
                        })
                    })))
        {
            // Everything after Python's `-m <module>` belongs to the module, not `-c`.
            break;
        }
        if let Some(attached) = attached_inline_code(stem, raw) {
            parts.push(attached.to_string());
            i += 1;
            continue;
        }
        if is_standalone_inline_flag(stem, raw) {
            if let Some(next) = args.get(i + 1) {
                parts.push(next.text.clone());
            }
            i += 2;
            continue;
        }
        i += 1;
    }
    let joined = parts.join(" ");
    (!joined.trim().is_empty()).then_some(joined)
}

use super::shell_script_cues::{js_fs_mutating, python_dynamic_or_from_import};

/// Maximum distinct path candidates returned from a single script before
/// failing closed in protected/subagent mode.
pub(super) const MAX_SCRIPT_PATH_CANDS: usize = 512;

/// Detect awk `print ... > f` / `print "x">f` / `printf("x")>f` redirections
/// even with zero whitespace around `>`, without matching `>=`, `->`, or `=>`.
fn has_awk_print_redir(code_low: &str) -> bool {
    for stmt in code_low.split([';', '\n', '\r', '}']) {
        let pos = stmt
            .find("print ")
            .or_else(|| stmt.find("printf "))
            .or_else(|| stmt.find("print("))
            .or_else(|| stmt.find("printf("))
            .or_else(|| stmt.find("print\""))
            .or_else(|| stmt.find("print'"))
            .or_else(|| stmt.find("printf\""))
            .or_else(|| stmt.find("printf'"));
        let Some(p) = pos else { continue };
        let tail = &stmt[p + 5..];
        let bytes = tail.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            if b == b'>' {
                let prev = i.checked_sub(1).map(|k| bytes[k]);
                let next = bytes.get(i + 1).copied();
                if next != Some(b'=') && !matches!(prev, Some(b'-' | b'=' | b'<')) {
                    return true;
                }
            }
        }
    }
    false
}

/// Skip pure regex metacharacter strings like `.*`, `.*?`, `.+`, `.+?`, `^.*$`
/// so benign regexes inside Python/JS scripts never match dotfiles like `.sigillum`.
fn is_pure_regex_wildcard(s: &str) -> bool {
    !s.is_empty()
        && s != "*"
        && !s.contains(['/', '\\'])
        && s.chars().any(|c| matches!(c, '*' | '?' | '+' | '^' | '$'))
        && s.chars()
            .all(|c| matches!(c, '.' | '*' | '?' | '+' | '^' | '$'))
}

/// Returns `true` when `haystack` contains `needle` starting on a left
/// identifier boundary (at index 0 or immediately after a byte that is NOT
/// `[a-zA-Z0-9_]`), preventing false positives like `pre_test_exec ` matching
/// `"exec "` while still matching `exec rm`, `;exec rm`, and `[exec rm]`.
pub(super) fn contains_word_prefix(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0usize;
    while let Some(rel) = haystack[start..].find(needle) {
        let pos = start + rel;
        let left_ok =
            pos == 0 || !(bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_');
        if left_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

fn is_awk_stem(stem: &str) -> bool {
    matches!(stem, "awk" | "gawk" | "mawk" | "nawk")
}

pub(super) fn script_code_is_write(code_low: &str) -> bool {
    script_code_is_write_for("", code_low)
}

pub(super) fn script_code_is_write_for(stem: &str, code_low: &str) -> bool {
    let norm_low = super::shell_deobf::normalize_script_code(code_low).to_ascii_lowercase();
    let is_awk = is_awk_stem(stem);
    const WRITE_CUES: &[&str] = &[
        ".write(",
        ":write(",
        "write_text",
        "write_bytes",
        "writefile",
        "appendfile",
        "copyfile",
        "cpsync",
        "file_put_contents",
        "truncate",
        "unlink",
        "do shell script",
        "system(",
        "removeitem",
        "moveitem",
        "copyitem",
        "createfile",
        "writetofile",
        "write(to",
        "nsfilemanager",
        "open for access",
        "with write permission",
        "sysopen",
        "> \"",
        "> '",
        ">\"",
        ">'",
        "\">",
        "'>",
        "\"+>",
        "'+>",
        "\"+<",
        "'+<",
        ">>",
        "os.open(",
        "os.open ",
        "o_wronly",
        "o_rdwr",
        "o_creat",
        "o_trunc",
        "o_append",
        "file::wronly",
        "file::rdwr",
        "file::creat",
        "file::trunc",
        "io::wronly",
        "io::rdwr",
        "%x(",
        "%x{",
        "%x[",
        "%x<",
        "%x/",
        "%x!",
        "%x|",
        "qx/",
        "qx(",
        "qx{",
        "qx[",
        "qx<",
        "qx!",
        "qx|",
        "popen(",
        "pcntl_exec(",
        "subprocess",
        "os.system",
        "os.execute",
        "os.popen",
        "io.popen",
        "os.exec",
        "os.spawn",
        "file delete",
        "file rename",
        "file copy",
        "child_process",
        "execsync",
        "execfilesync",
        "execfile(",
        "spawnsync",
        "open3",
        "proc_open",
        "shell_exec",
        "passthru",
        "os.remove",
        "os.rename",
        "os.replace",
        "os.rmdir",
        "shutil.move",
        "shutil.rmtree",
        "shutil.copy",
        "rmsync",
        "renamesync",
        "unlinksync",
        "rmdirsync",
        "fs.rm(",
        "fs.cp(",
        "fs.rename(",
        "fs.unlink(",
        "fs.write",
        "file.write",
        "file.delete",
        "file.unlink",
        "file.rename",
        "io.write",
        "io.output",
        "io.open",
        "dir.rmdir",
        "dir.unlink",
        "dir.delete",
        "fileutils",
        "rename(",
        "rmdir",
        "rmtree",
        "remove_tree",
        "'>'",
        "\">\"",
        "'>>'",
        "\">>\"",
        "'w'",
        "\"w\"",
        "'wb'",
        "\"wb\"",
        "'a'",
        "\"a\"",
        "'ab'",
        "\"ab\"",
        "'x'",
        "\"x\"",
        "'r+'",
        "\"r+\"",
        "'w+'",
        "\"w+\"",
    ];
    // Bare word cues require a left identifier boundary; awk has no `exec`/`spawn`/`rename`
    // statement (those are Tcl/Expect/Perl barewords).
    const WORD_BOUNDARY_CUES: &[&str] = &["spawn ", "exec ", "rename "];
    for candidate in [code_low, norm_low.as_str()] {
        if WRITE_CUES.iter().any(|cue| candidate.contains(cue))
            || (!is_awk
                && WORD_BOUNDARY_CUES
                    .iter()
                    .any(|cue| contains_word_prefix(candidate, cue)))
            || has_awk_print_redir(candidate)
            || super::shell_deobf::has_open_write_mode(candidate)
            || (!is_awk && has_tcl_open_write_mode(candidate))
            || python_dynamic_or_from_import(candidate).0
            || js_fs_mutating(candidate).0
        {
            return true;
        }
    }
    false
}

fn has_tcl_open_write_mode(code_low: &str) -> bool {
    for stmt in code_low.split([';', '\n', '\r', '[', ']']) {
        let toks: Vec<&str> = stmt.split_whitespace().collect();
        if toks.first().copied() == Some("open") && toks.len() >= 3 {
            let mode = toks[2].trim_matches(|c| matches!(c, '"' | '\'' | '{' | '}'));
            if matches!(mode, "w" | "w+" | "a" | "a+" | "r+" | "wb" | "ab")
                || toks[2..].iter().any(|t| {
                    let m = t.trim_matches(|c| matches!(c, '"' | '\'' | '{' | '}'));
                    matches!(m, "wronly" | "rdwr" | "creat" | "trunc" | "append")
                })
            {
                return true;
            }
        }
    }
    false
}

pub(super) fn script_code_is_dir_mut(code_low: &str) -> bool {
    script_code_is_dir_mut_for("", code_low)
}

pub(super) fn script_code_is_dir_mut_for(stem: &str, code_low: &str) -> bool {
    let norm_low = super::shell_deobf::normalize_script_code(code_low).to_ascii_lowercase();
    let is_awk = is_awk_stem(stem);
    const DIR_CUES: &[&str] = &[
        "os.rename",
        "os.replace",
        "os.rmdir",
        "os.unlink",
        "os.remove",
        ".unlink(",
        "path.unlink",
        "shutil.move",
        "shutil.rmtree",
        "renamesync",
        "rmsync",
        "rmdirsync",
        "unlinksync",
        "cpsync",
        "fs.rm(",
        "fs.cp(",
        "fs.rename(",
        "fs.unlink(",
        "file.rename",
        "file.unlink",
        "file.delete",
        "dir.rmdir",
        "dir.unlink",
        "dir.delete",
        "fileutils.mv",
        "fileutils.rm",
        "rename(",
        "rmtree",
        "remove_tree",
        "subprocess",
        "os.system",
        "os.execute",
        "os.popen",
        "io.popen",
        "file delete",
        "file rename",
        "file copy",
        "child_process",
        "execsync",
        "execfilesync",
        "execfile(",
        "spawnsync",
        "do shell script",
        "system(",
        "%x(",
        "%x{",
        "%x[",
        "%x<",
        "%x/",
        "%x!",
        "%x|",
        "qx/",
        "qx(",
        "qx{",
        "qx[",
        "qx<",
        "qx!",
        "qx|",
        "popen(",
        "pcntl_exec(",
        "removeitem",
        "moveitem",
        "copyitem",
        "nsfilemanager",
    ];
    const WORD_BOUNDARY_DIR_CUES: &[&str] = &["spawn ", "exec ", "rename "];
    for candidate in [code_low, norm_low.as_str()] {
        if DIR_CUES.iter().any(|cue| candidate.contains(cue))
            || (!is_awk
                && WORD_BOUNDARY_DIR_CUES
                    .iter()
                    .any(|cue| contains_word_prefix(candidate, cue)))
            || python_dynamic_or_from_import(candidate).1
            || js_fs_mutating(candidate).1
        {
            return true;
        }
    }
    false
}

/// Extract deduplicated path-like candidates from inline/local script `code`,
/// skipping pure regex wildcards (`.*`, `.*?`) and capping unique candidates at
/// [`MAX_SCRIPT_PATH_CANDS`] (`(candidates, overflowed)`).
pub(super) fn extract_script_paths_bounded(code: &str) -> (Vec<String>, bool) {
    let collapsed = super::shell_deobf::normalize_script_code(code);
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut overflowed = false;
    let mut push_cand = |raw: String| {
        if is_pure_regex_wildcard(raw.trim()) {
            return;
        }
        if seen.insert(raw.clone()) {
            if out.len() >= MAX_SCRIPT_PATH_CANDS {
                overflowed = true;
            } else {
                out.push(raw);
            }
        }
    };
    for src in [code, collapsed.as_str()] {
        let mut quoted_literals: Vec<String> = Vec::new();
        // Collect quoted string literals in order so split path constructors like
        // `Path('.sigillum', 'spec-lock.manifest')`, `'.sig' + 'illum/...'`, or
        // `''.join(['.sig', 'illum'])` produce both direct and `/`-joined paths.
        let chars: Vec<char> = src.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            let q = chars[i];
            if q == '\'' || q == '"' {
                i += 1;
                let mut lit = String::new();
                while i < chars.len() && chars[i] != q {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        i += 1;
                    }
                    lit.push(chars[i]);
                    i += 1;
                }
                if i < chars.len() {
                    i += 1;
                }
                let t = lit.trim();
                if !t.is_empty() && !t.contains('\n') && !is_pure_regex_wildcard(t) {
                    quoted_literals.push(t.to_string());
                    // Handle Perl `open(F, ">.sigillum/spec-lock.manifest")` redirection prefix inside quotes.
                    let stripped = t.trim_start_matches(['>', '<', '+', '|', ' ']);
                    if !stripped.is_empty() && stripped != t && !is_pure_regex_wildcard(stripped) {
                        quoted_literals.push(stripped.to_string());
                    }
                }
                continue;
            }
            i += 1;
        }
        for win in quoted_literals.windows(2) {
            let a = win[0].trim_end_matches(['/', '\\']);
            let b = win[1].trim_start_matches(['/', '\\']);
            if !a.is_empty() && !b.is_empty() {
                push_cand(expand_home_prefix(&format!("{a}/{b}")));
                push_cand(expand_home_prefix(&format!("{}{}", win[0], win[1])));
            }
        }
        for win in quoted_literals.windows(3) {
            push_cand(expand_home_prefix(&format!(
                "{}{}{}",
                win[0], win[1], win[2]
            )));
        }
        for part in src.split(|c: char| {
            matches!(
                c,
                '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';'
            ) || c.is_whitespace()
        }) {
            let p = part.trim();
            if is_pure_regex_wildcard(p) {
                continue;
            }
            if p == "."
                || (p.len() >= 2
                    && (p.contains('/')
                        || p.contains('\\')
                        || p.contains('.')
                        || p.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '*'))))
            {
                push_cand(expand_home_prefix(p));
            }
        }
    }
    (out, overflowed)
}
