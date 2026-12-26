//! Quote-aware shell command lexer, POSIX escape-aware command stemmer,
//! and case-insensitive wrapper-prefix skipper (MH2-2).

/// Strip PowerShell interior backtick escapes (``ga`te``) and cmd `^` escapes
/// (`ga^te`) so obfuscated commands cannot bypass shell guard token checks.
pub fn strip_shell_escapes(cmd: &str) -> String {
    cmd.chars().filter(|&c| c != '`' && c != '^').collect()
}

#[derive(Clone, Debug)]
pub(super) struct Tok {
    pub text: String,
    pub after_redir: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Segment {
    pub tokens: Vec<Tok>,
    pub has_file_redir: bool,
    pub piped_from_prev: bool,
    /// Segment opened with the PowerShell call operator `&` (e.g. `& ('Rem'+'ove-Item')`
    /// or `; & $x run`, `C2-RT-6` / `C2-RT-8`).
    pub ps_call_op: bool,
}

fn is_fd_dup(chars: &[char], idx: usize) -> Option<usize> {
    if chars.get(idx) != Some(&'>') || chars.get(idx + 1) != Some(&'&') {
        return None;
    }
    match chars.get(idx + 2) {
        Some(c) if c.is_ascii_digit() || *c == '-' => Some(idx + 3),
        _ => None,
    }
}

fn flush_tok(seg: &mut Segment, cur: &mut String, has_tok: &mut bool, after_redir: &mut bool) {
    if *has_tok {
        seg.tokens.push(Tok {
            text: std::mem::take(cur),
            after_redir: *after_redir,
        });
        *has_tok = false;
        *after_redir = false;
    }
}

fn push_seg(segs: &mut Vec<Segment>, seg: &mut Segment, next_piped: bool) {
    if !seg.tokens.is_empty() || seg.has_file_redir {
        segs.push(std::mem::take(seg));
    }
    seg.piped_from_prev = next_piped;
}

/// Split a shell command into compound segments with quote-aware tokens,
/// preserving quoted args whole, stripping interior quote concatenation
/// (`ga''te` -> `gate`), splitting `{` / `}` command blocks (while keeping
/// `{}` placeholders and `${VAR}` expansions intact), distinguishing `2>&1`
/// fd-dups from file redirections, and tracking single-pipe `|` continuity.
pub(super) fn parse_segments(cmd: &str) -> Vec<Segment> {
    let mut segs: Vec<Segment> = Vec::new();
    let mut seg = Segment::default();
    let mut cur = String::new();
    let mut has_tok = false;
    let mut after_redir = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut in_brace_var = false;
    let mut in_hash_depth = 0usize;
    let mut block_pipe_stack: Vec<bool> = Vec::new();
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];
        if in_single {
            if c == '\'' {
                in_single = false;
            } else {
                cur.push(c);
            }
            i += 1;
            continue;
        }
        if in_double {
            if c == '"' {
                in_double = false;
            } else if (c == '\\' && chars.get(i + 1) == Some(&'"'))
                || (c == '`' && i + 1 < chars.len())
            {
                i += 1;
                cur.push(chars[i]);
            } else {
                cur.push(c);
            }
            i += 1;
            continue;
        }
        match c {
            '\'' => {
                in_single = true;
                has_tok = true;
                i += 1;
            }
            '"' => {
                in_double = true;
                has_tok = true;
                i += 1;
            }
            '`' | '^' if i + 1 < chars.len() => {
                i += 1;
                cur.push(chars[i]);
                has_tok = true;
                i += 1;
            }
            '{' => {
                if cur.ends_with('$') || (cur.len() > 1 && cur.ends_with('@')) {
                    in_brace_var = true;
                    cur.push(c);
                    has_tok = true;
                    i += 1;
                } else if cur == "@" {
                    // PowerShell hashtable literal `@{ Key = Val; ... }` (`MR2-L-1`):
                    // keep entries inside the same assignment segment for splat tracking.
                    cur.push(c);
                    has_tok = true;
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    in_hash_depth += 1;
                    i += 1;
                } else if chars.get(i + 1) == Some(&'}') {
                    cur.push_str("{}");
                    has_tok = true;
                    i += 2;
                } else {
                    let keep_pipe = seg.piped_from_prev;
                    block_pipe_stack.push(keep_pipe);
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    push_seg(&mut segs, &mut seg, keep_pipe);
                    i += 1;
                }
            }
            '}' => {
                if in_brace_var {
                    in_brace_var = false;
                    cur.push(c);
                    has_tok = true;
                    i += 1;
                } else if in_hash_depth > 0 {
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    cur.push(c);
                    has_tok = true;
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    in_hash_depth -= 1;
                    i += 1;
                } else {
                    let keep_pipe = block_pipe_stack.pop().unwrap_or(false);
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    push_seg(&mut segs, &mut seg, keep_pipe);
                    i += 1;
                }
            }
            ';' | '\n' | '\r' => {
                flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                if in_hash_depth == 0 {
                    let keep_pipe = block_pipe_stack.last().copied().unwrap_or(false);
                    push_seg(&mut segs, &mut seg, keep_pipe);
                }
                i += 1;
            }
            '|' => {
                let is_or = chars.get(i + 1) == Some(&'|');
                flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                push_seg(&mut segs, &mut seg, !is_or);
                i += if is_or { 2 } else { 1 };
            }
            '&' => {
                if chars.get(i + 1) == Some(&'>') {
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    seg.has_file_redir = true;
                    after_redir = true;
                    i += if chars.get(i + 2) == Some(&'>') { 3 } else { 2 };
                } else if chars.get(i + 1) != Some(&'&')
                    && seg.tokens.is_empty()
                    && !has_tok
                    && !seg.has_file_redir
                {
                    seg.ps_call_op = true;
                    i += 1;
                } else {
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    push_seg(&mut segs, &mut seg, false);
                    i += if chars.get(i + 1) == Some(&'&') { 2 } else { 1 };
                }
            }
            '>' => {
                let fd_only = has_tok && matches!(cur.as_str(), "0" | "1" | "2" | "*");
                if let Some(next_i) = is_fd_dup(&chars, i) {
                    if fd_only {
                        cur.clear();
                        has_tok = false;
                    } else {
                        flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    }
                    i = next_i;
                } else {
                    if fd_only {
                        cur.clear();
                        has_tok = false;
                    } else {
                        flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                    }
                    seg.has_file_redir = true;
                    after_redir = true;
                    i += if chars.get(i + 1) == Some(&'>') { 2 } else { 1 };
                }
            }
            '(' | ')' => {
                flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                i += 1;
            }
            ']' => {
                // Separate PowerShell type casts (`[IO.FileInfo]"path"`, `[IO.FileInfo]$f`)
                // from their operand while keeping `[IO.FileInfo]::new` intact (`C2-RT-6`).
                cur.push(c);
                has_tok = true;
                if matches!(chars.get(i + 1), Some('"' | '\'' | '$' | '(')) {
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                }
                i += 1;
            }
            ',' => {
                // Preserve `,` inside cmd.exe `%var:~m,n%` / `!var:~m,n!` slices (`C2-RT-6`).
                let in_cmd_var = cur.bytes().filter(|&b| b == b'%').count() % 2 == 1
                    || cur.bytes().filter(|&b| b == b'!').count() % 2 == 1;
                if in_cmd_var {
                    cur.push(c);
                    has_tok = true;
                } else {
                    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                }
                i += 1;
            }
            w if w.is_whitespace() => {
                flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
                i += 1;
            }
            _ => {
                cur.push(c);
                has_tok = true;
                i += 1;
            }
        }
    }
    flush_tok(&mut seg, &mut cur, &mut has_tok, &mut after_redir);
    if !seg.tokens.is_empty() || seg.has_file_redir {
        segs.push(seg);
    }
    segs
}

fn strip_exec_ext(s: &str) -> &str {
    s.strip_suffix(".exe")
        .or_else(|| s.strip_suffix(".cmd"))
        .or_else(|| s.strip_suffix(".bat"))
        .unwrap_or(s)
}

fn is_known_cmd_stem(s: &str) -> bool {
    matches!(
        s,
        "mem-harness"
            | "sigillum"
            | "adsertio"
            | "legatus"
            | "legatus-mcp"
            | "cargo"
            | "git"
            | "agy"
            | "claude"
            | "nemotron-run"
            | "nemotron-run.ps1"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "sh"
            | "bash"
            | "zsh"
            | "dash"
            | "ksh"
            | "iex"
            | "invoke-expression"
            | "invoke-command"
            | "icm"
            | "get-command"
            | "gcm"
            | "set-variable"
            | "sv"
            | "new-variable"
            | "nv"
            | "set-alias"
            | "sal"
            | "new-alias"
            | "nal"
            | "start-process"
            | "saps"
            | "start"
            | "call"
            | "env"
            | "sudo"
            | "timeout"
            | "nohup"
            | "nice"
            | "exec"
            | "command"
            | "builtin"
            | "setsid"
            | "stdbuf"
            | "xargs"
            | "find"
            | "forfiles"
            | "rm"
            | "rmdir"
            | "rd"
            | "del"
            | "erase"
            | "ri"
            | "remove-item"
            | "mv"
            | "move"
            | "mi"
            | "move-item"
            | "cp"
            | "copy"
            | "cpi"
            | "copy-item"
            | "ren"
            | "rename"
            | "rni"
            | "rename-item"
            | "tee"
            | "tee-object"
            | "clc"
            | "clear-content"
            | "sc"
            | "set-content"
            | "ac"
            | "add-content"
            | "out-file"
            | "ni"
            | "new-item"
            | "si"
            | "set-item"
            | "new-object"
            | "chmod"
            | "chown"
            | "icacls"
            | "takeown"
            | "attrib"
            | "robocopy"
            | "xcopy"
            | "rsync"
            | "ln"
            | "mklink"
            | "fsutil"
            | "truncate"
            | "dd"
            | "install"
            | "touch"
            | "sed"
            | "awk"
            | "gawk"
            | "mawk"
            | "nawk"
            | "perl"
            | "ruby"
            | "python"
            | "python3"
            | "py"
            | "node"
            | "deno"
            | "bun"
            | "php"
            | "tar"
            | "unzip"
            | "expand-archive"
            | "7z"
            | "7za"
            | "7zz"
            | "7zr"
            | "patch"
            | "cd"
            | "chdir"
            | "set-location"
            | "sl"
            | "pushd"
            | "push-location"
            | "popd"
            | "pop-location"
    )
}

/// Normalize a command token to its lowercase executable stem, recognizing
/// unquoted POSIX `\` escapes (`r\m` -> `rm`, `g\it` -> `git`, `mem-h\arness`
/// -> `mem-harness`, `sigill\um` -> `sigillum`, `adsert\io` -> `adsertio`,
/// `ag\y` -> `agy`) while preserving Windows paths (`C:\...\cmd.exe`, `bin\rm`).
pub(super) fn cmd_stem(raw: &str) -> String {
    let trimmed = raw.trim();
    let trimmed = if trimmed.starts_with('$') {
        trimmed
            .split_once('=')
            .map_or(trimmed, |(_, rhs)| rhs.trim())
    } else {
        trimmed
    };
    let low = trimmed.to_ascii_lowercase();
    let bytes = low.as_bytes();
    let is_win_prefixed = (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || low.starts_with("\\\\")
        || low.starts_with(".\\")
        || low.starts_with("..\\");
    if is_win_prefixed {
        let norm = low.replace('\\', "/");
        let base = norm.rsplit('/').next().unwrap_or(&norm);
        return strip_exec_ext(base).to_string();
    }
    if low.contains('/') {
        let base = low.rsplit('/').next().unwrap_or(&low);
        let unesc: String = base.chars().filter(|&c| c != '\\').collect();
        return strip_exec_ext(&unesc).to_string();
    }
    if low.contains('\\') {
        let last = low.rsplit('\\').next().unwrap_or(&low);
        let last_stem = strip_exec_ext(last);
        let has_win_ext = low.ends_with(".exe")
            || low.ends_with(".cmd")
            || low.ends_with(".bat")
            || low.ends_with(".ps1");
        if has_win_ext || is_known_cmd_stem(last_stem) {
            return last_stem.to_string();
        }
        // Unconditionally strip unquoted POSIX `\` escapes in command position
        // (`un\link`, `dit\to`, `e\d`, `os\ascript`, `swi\ft`, `fab\rica`, etc.).
        let unesc: String = low.chars().filter(|&c| c != '\\').collect();
        return strip_exec_ext(&unesc).to_string();
    }
    strip_exec_ext(&low).to_string()
}

/// Strip unquoted POSIX `\` escapes from a subcommand/flag token when it is not
/// a Windows path.
pub(super) fn unescape_subcmd_token(raw: &str) -> String {
    let low = raw.trim().to_ascii_lowercase();
    if low.contains('\\') && !low.contains(':') && !low.starts_with("\\\\") && !low.starts_with('.')
    {
        low.chars().filter(|&c| c != '\\').collect()
    } else {
        low
    }
}

pub(super) fn expand_home_prefix(raw: &str) -> String {
    let home = mh_sys::os_home_dir().or_else(mh_core::project::home);
    let Some(h) = home else {
        return raw.to_string();
    };
    let h_str = h.to_string_lossy();
    let low = raw.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "~" | "$home" | "${home}" | "$env:userprofile" | "%userprofile%"
    ) {
        return h_str.into_owned();
    }
    for prefix in [
        "~/",
        "~\\",
        "$home/",
        "$home\\",
        "${home}/",
        "${home}\\",
        "$env:userprofile/",
        "$env:userprofile\\",
        "%userprofile%\\",
        "%userprofile%/",
    ] {
        if low.starts_with(prefix) {
            return format!("{h_str}/{}", &raw[prefix.len()..]);
        }
    }
    if let Some(after_tilde) = raw.strip_prefix('~') {
        let (user, rest) = match after_tilde.find(['/', '\\']) {
            Some(pos) => (&after_tilde[..pos], Some(&after_tilde[pos + 1..])),
            None => (after_tilde, None),
        };
        if !user.is_empty()
            && user
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            let home_user = h.file_name().and_then(|n| n.to_str());
            if home_user.is_some_and(|u| u.eq_ignore_ascii_case(user)) {
                return match rest {
                    Some(r) => format!("{h_str}/{r}"),
                    None => h_str.into_owned(),
                };
            }
        }
    }
    raw.to_string()
}
