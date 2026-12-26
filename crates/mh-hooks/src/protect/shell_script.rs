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
    } else if stem == "php" && bytes[0] == b'r' && bytes.len() > 1 {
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

pub(super) fn script_code_is_write(code_low: &str) -> bool {
    let norm_low = super::shell_deobf::normalize_script_code(code_low).to_ascii_lowercase();
    const WRITE_CUES: &[&str] = &[
        ".write(",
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
        "subprocess",
        "os.system",
        "os.popen",
        "os.exec",
        "os.spawn",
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
        "dir.rmdir",
        "dir.unlink",
        "dir.delete",
        "fileutils",
        "rename(",
        "rename ",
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
    for candidate in [code_low, norm_low.as_str()] {
        if WRITE_CUES.iter().any(|cue| candidate.contains(cue))
            || ((candidate.contains("print ")
                || candidate.contains("printf ")
                || candidate.contains("print(")
                || candidate.contains("printf("))
                && candidate.contains(" > "))
            || super::shell_deobf::has_open_write_mode(candidate)
            || python_dynamic_or_from_import(candidate).0
            || js_fs_mutating(candidate).0
        {
            return true;
        }
    }
    false
}

pub(super) fn script_code_is_dir_mut(code_low: &str) -> bool {
    let norm_low = super::shell_deobf::normalize_script_code(code_low).to_ascii_lowercase();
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
        "rename ",
        "rmtree",
        "remove_tree",
        "subprocess",
        "os.system",
        "os.popen",
        "child_process",
        "execsync",
        "execfilesync",
        "execfile(",
        "spawnsync",
        "do shell script",
        "system(",
        "removeitem",
        "moveitem",
        "copyitem",
        "nsfilemanager",
    ];
    for candidate in [code_low, norm_low.as_str()] {
        if DIR_CUES.iter().any(|cue| candidate.contains(cue))
            || python_dynamic_or_from_import(candidate).1
            || js_fs_mutating(candidate).1
        {
            return true;
        }
    }
    false
}

pub(super) fn extract_script_paths(code: &str) -> Vec<String> {
    let collapsed = super::shell_deobf::normalize_script_code(code);
    let mut out = Vec::new();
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
                if !t.is_empty() && !t.contains('\n') {
                    quoted_literals.push(t.to_string());
                    // Handle Perl `open(F, ">.sigillum/spec-lock.manifest")` redirection prefix inside quotes.
                    let stripped = t.trim_start_matches(['>', '<', '+', '|', ' ']);
                    if !stripped.is_empty() && stripped != t {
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
                out.push(expand_home_prefix(&format!("{a}/{b}")));
                out.push(expand_home_prefix(&format!("{}{}", win[0], win[1])));
            }
        }
        for win in quoted_literals.windows(3) {
            out.push(expand_home_prefix(&format!(
                "{}{}{}",
                win[0], win[1], win[2]
            )));
        }
        for part in src.split(|c: char| {
            matches!(c, '\'' | '"' | '(' | ')' | '[' | ']' | ',' | ';') || c.is_whitespace()
        }) {
            let p = part.trim();
            if p == "."
                || (p.len() >= 2
                    && (p.contains('/')
                        || p.contains('\\')
                        || p.contains('.')
                        || p.chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '*'))))
            {
                out.push(expand_home_prefix(p));
            }
        }
    }
    out
}
