//! Bulk/archive/patch, in-place editor, `find -delete`, and destructive `git`
//! mutation classifiers for shell command guards (MH2-2).

use super::shell_expand::find_search_roots;
use super::shell_guards::{git_checkout_is_force, git_reset_is_destructive};
use super::shell_lex::{expand_home_prefix, unescape_subcmd_token, Tok};

/// Detect in-place file modification flags on `sed`, `awk`/`gawk`, `perl`, and `ruby`.
pub(super) fn is_inplace_editor_write(stem: &str, args: &[Tok]) -> bool {
    if stem.starts_with("perl5.") || stem.starts_with("ruby") {
        return args.iter().take_while(|t| t.text != "--").any(|t| {
            let s = t.text.as_str();
            if s == "-i" || s.starts_with("-i") {
                return true;
            }
            if s.starts_with('-') && !s.starts_with("--") && s.len() >= 2 {
                if let Some(i_pos) = s[1..].find('i') {
                    return s[1..1 + i_pos]
                        .bytes()
                        .all(|b| matches!(b, b'p' | b'n' | b'l' | b'w' | b'a' | b'0' | b's'));
                }
            }
            false
        });
    }
    match stem {
        "sed" | "gsed" => args.iter().take_while(|t| t.text != "--").any(|t| {
            let low = t.text.to_ascii_lowercase();
            if low == "-i"
                || low.starts_with("-i")
                || low == "--in-place"
                || low.starts_with("--in-place=")
            {
                return true;
            }
            // Detect sed `w <file>` / `W <file>` write commands (e.g. `sed -n 'w .sigillum/...'`).
            sed_script_writes_file(&t.text)
        }),
        "perl" | "ruby" => args.iter().take_while(|t| t.text != "--").any(|t| {
            let s = t.text.as_str();
            if s == "-i" || s.starts_with("-i") {
                return true;
            }
            // Bundled short flags like `-pi`, `-ni`, `-pie`, `-pi.bak`.
            if s.starts_with('-') && !s.starts_with("--") && s.len() >= 2 {
                if let Some(i_pos) = s[1..].find('i') {
                    return s[1..1 + i_pos]
                        .bytes()
                        .all(|b| matches!(b, b'p' | b'n' | b'l' | b'w' | b'a' | b'0' | b's'));
                }
            }
            false
        }),
        "awk" | "gawk" | "mawk" | "nawk" => {
            for (idx, tok) in args.iter().enumerate() {
                let low = tok.text.to_ascii_lowercase();
                if low == "--" {
                    break;
                }
                if matches!(low.as_str(), "-i" | "--include")
                    && args
                        .get(idx + 1)
                        .is_some_and(|n| n.text.to_ascii_lowercase().starts_with("inplace"))
                {
                    return true;
                }
                if low == "-iinplace" || low == "-i=inplace" || low.starts_with("--include=inplace")
                {
                    return true;
                }
            }
            false
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TarMode {
    ReadOnly,
    Extract,
    ArchiveWrite { remove_files: bool },
}

fn tar_mode(args: &[Tok]) -> TarMode {
    if args.is_empty() {
        return TarMode::ReadOnly;
    }
    let mut saw_list = false;
    let mut saw_extract = false;
    let mut saw_to_stdout = false;
    let mut saw_write = false;
    let mut remove_files = false;
    let mut saw_help_or_ver = false;
    let mut i = 0usize;
    while i < args.len() {
        if args[i].after_redir || args[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let s = args[i].text.trim();
        if s == "--" {
            break;
        }
        let low = s.to_ascii_lowercase();
        if matches!(low.as_str(), "--help" | "--version" | "-?") {
            saw_help_or_ver = true;
            i += 1;
            continue;
        }
        if low == "--remove-files" {
            remove_files = true;
            saw_write = true;
            i += 1;
            continue;
        }
        if low == "--to-stdout" {
            saw_to_stdout = true;
            i += 1;
            continue;
        }
        if matches!(low.as_str(), "--extract" | "--get") {
            saw_extract = true;
            i += 1;
            continue;
        }
        if matches!(low.as_str(), "--list") {
            saw_list = true;
            i += 1;
            continue;
        }
        if matches!(
            low.as_str(),
            "--create" | "--append" | "--update" | "--delete" | "--concatenate" | "--catenate"
        ) {
            saw_write = true;
            i += 1;
            continue;
        }
        if s == "-C" || matches!(low.as_str(), "--file" | "--directory") {
            i += 2;
            continue;
        }
        if low.starts_with("--") {
            i += 1;
            continue;
        }
        if s.starts_with('-') && s.len() > 1 {
            // Inspect short-option letters up to `f` or `C` (whose remaining chars are its argument).
            let mut consumes_next = false;
            for (idx, ch) in s[1..].char_indices() {
                match ch {
                    'x' => saw_extract = true,
                    'O' => saw_to_stdout = true,
                    't' => saw_list = true,
                    'c' | 'r' | 'u' | 'A' => saw_write = true,
                    'f' | 'C' => {
                        if idx + ch.len_utf8() == s.len() - 1 {
                            consumes_next = true;
                        }
                        break;
                    }
                    _ => {}
                }
            }
            i += if consumes_next { 2 } else { 1 };
            continue;
        }
        // Traditional bundled tar mode without leading dash (`tar xf evil.tar`, `tar cf out.tar ...`).
        if i == 0
            && !s.starts_with('-')
            && s.len() <= 10
            && s.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            if s.contains('x') {
                saw_extract = true;
            }
            if s.contains('O') {
                saw_to_stdout = true;
            }
            if s.contains('t') {
                saw_list = true;
            }
            if s.contains(['c', 'r', 'u', 'A']) {
                saw_write = true;
            }
            // Skip any immediate argument consumed by bundled option letters (`f`, `C`, `b`).
            let arg_takers = s
                .chars()
                .filter(|c| matches!(c, 'f' | 'C' | 'b' | 'T' | 'X'))
                .count();
            i += 1 + arg_takers;
            continue;
        }
        i += 1;
    }
    if saw_extract {
        if saw_to_stdout {
            TarMode::ReadOnly
        } else {
            TarMode::Extract
        }
    } else if saw_write {
        TarMode::ArchiveWrite { remove_files }
    } else if saw_list || saw_help_or_ver {
        TarMode::ReadOnly
    } else {
        // Unknown non-list tar invocation fails closed as an archive write.
        TarMode::ArchiveWrite { remove_files }
    }
}

fn tar_archive_output_targets(args: &[Tok], remove_files: bool) -> Vec<String> {
    let mut out = Vec::new();
    let mut positional = Vec::new();
    let mut dir: Option<String> = None;
    let mut i = 0usize;
    let mut after_dd = false;
    while i < args.len() {
        if args[i].after_redir || args[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let s = args[i].text.trim();
        if s.is_empty() {
            i += 1;
            continue;
        }
        if !after_dd && s == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd {
            let low = s.to_ascii_lowercase();
            if low == "--file" {
                if let Some(next) = args.get(i + 1) {
                    let v = next.text.trim();
                    if !v.is_empty() {
                        out.push(expand_home_prefix(v));
                    }
                }
                i += 2;
                continue;
            }
            if let Some(v) = low
                .starts_with("--file=")
                .then(|| s["--file=".len()..].trim())
                .filter(|v| !v.is_empty())
            {
                out.push(expand_home_prefix(v));
                i += 1;
                continue;
            }
            if s == "-C" || low == "--directory" {
                if let Some(next) = args.get(i + 1) {
                    dir = Some(expand_home_prefix(next.text.trim()));
                }
                i += 2;
                continue;
            }
            if let Some(v) = low
                .starts_with("--directory=")
                .then(|| s["--directory=".len()..].trim())
                .filter(|v| !v.is_empty())
            {
                dir = Some(expand_home_prefix(v));
                i += 1;
                continue;
            }
            if s.starts_with("--") {
                i += 1;
                continue;
            }
            if s.starts_with('-') && s.len() > 1 {
                let flags = &s[1..];
                if let Some(f_pos) = flags.find('f') {
                    let after_f = &flags[f_pos + 1..];
                    if !after_f.is_empty() {
                        out.push(expand_home_prefix(after_f));
                        // If someone wrote `-cfv archive.tar` treating `v` as flag, inspect next too.
                        if after_f.len() <= 3 && after_f.bytes().all(|b| b.is_ascii_alphabetic()) {
                            if let Some(next) = args.get(i + 1) {
                                let v = next.text.trim();
                                if !v.is_empty() && !v.starts_with('-') {
                                    out.push(expand_home_prefix(v));
                                }
                            }
                        }
                        i += 1;
                    } else {
                        if let Some(next) = args.get(i + 1) {
                            let v = next.text.trim();
                            if !v.is_empty() {
                                out.push(expand_home_prefix(v));
                            }
                        }
                        i += 2;
                    }
                    continue;
                }
                if let Some(c_pos) = flags.find('C') {
                    let after_c = &flags[c_pos + 1..];
                    if !after_c.is_empty() {
                        dir = Some(expand_home_prefix(after_c));
                        i += 1;
                    } else {
                        if let Some(next) = args.get(i + 1) {
                            dir = Some(expand_home_prefix(next.text.trim()));
                        }
                        i += 2;
                    }
                    continue;
                }
                i += 1;
                continue;
            }
            // Traditional dashless mode bundle (`tar cf archive.tar ...`, `tar czvf archive.tar ...`).
            if i == 0 && s.len() <= 10 && s.bytes().all(|b| b.is_ascii_alphanumeric()) {
                let mut arg_idx = 1usize;
                for ch in s.chars() {
                    if ch == 'f' {
                        if let Some(tok) = args.get(arg_idx) {
                            let v = tok.text.trim();
                            if !v.is_empty() {
                                out.push(expand_home_prefix(v));
                            }
                        }
                        arg_idx += 1;
                    } else if ch == 'C' {
                        if let Some(tok) = args.get(arg_idx) {
                            dir = Some(expand_home_prefix(tok.text.trim()));
                        }
                        arg_idx += 1;
                    } else if matches!(ch, 'b' | 'T' | 'X') {
                        arg_idx += 1;
                    }
                }
                i = arg_idx;
                continue;
            }
        }
        positional.push(expand_home_prefix(s));
        i += 1;
    }
    if remove_files {
        if let Some(d) = dir {
            out.push(d);
        }
        out.extend(positional);
    }
    out
}

fn zip_is_readonly(args: &[Tok]) -> bool {
    if args.is_empty() {
        return true;
    }
    // Note: `-T` / `--test` is NOT read-only in Info-ZIP `zip` — it writes/updates
    // the archive first and then tests it (and accepts `-TT <cmd>`).
    args.iter().take_while(|t| t.text != "--").any(|t| {
        matches!(
            t.text.trim(),
            "-sf" | "--show-files" | "-h" | "-h2" | "--help" | "--version" | "-L"
        )
    })
}

fn zip_moves_inputs(args: &[Tok]) -> bool {
    args.iter().take_while(|t| t.text != "--").any(|t| {
        let s = t.text.trim();
        s == "-m"
            || s == "--move"
            || (s.starts_with('-') && !s.starts_with("--") && s[1..].contains('m'))
    })
}

fn zip_targets(args: &[Tok]) -> Vec<String> {
    let mut out = Vec::new();
    let mut positional = Vec::new();
    let mut after_dd = false;
    let mut i = 0usize;
    while i < args.len() {
        if args[i].after_redir || args[i].after_stdin_redir {
            i += 1;
            continue;
        }
        let s = args[i].text.trim();
        if s.is_empty() {
            i += 1;
            continue;
        }
        if !after_dd && s == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd {
            let low = s.to_ascii_lowercase();
            if matches!(low.as_str(), "-o" | "--out" | "--output-file") && s != "-o" {
                if let Some(next) = args.get(i + 1) {
                    let v = next.text.trim();
                    if !v.is_empty() {
                        out.push(expand_home_prefix(v));
                    }
                }
                i += 2;
                continue;
            }
            if let Some(v) = s
                .strip_prefix("-O")
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    low.starts_with("--out=")
                        .then(|| &s["--out=".len()..])
                        .filter(|v| !v.is_empty())
                })
                .or_else(|| {
                    low.starts_with("--output-file=")
                        .then(|| &s["--output-file=".len()..])
                        .filter(|v| !v.is_empty())
                })
            {
                out.push(expand_home_prefix(v.trim()));
                i += 1;
                continue;
            }
            if matches!(
                s,
                "-b" | "-t"
                    | "-tt"
                    | "-x"
                    | "-i"
                    | "-P"
                    | "-s"
                    | "-n"
                    | "-Z"
                    | "--temp-path"
                    | "--from-date"
                    | "--before-date"
                    | "--exclude"
                    | "--include"
                    | "--password"
                    | "--split-size"
                    | "--suffixes"
                    | "--compression-method"
            ) {
                i += 2;
                continue;
            }
            if s.starts_with('-') && s != "-" {
                i += 1;
                continue;
            }
        }
        positional.push(expand_home_prefix(s));
        i += 1;
    }
    if let Some(archive) = positional.first() {
        out.push(archive.clone());
    }
    if zip_moves_inputs(args) && positional.len() > 1 {
        out.extend(positional.into_iter().skip(1));
    }
    out
}

fn unzip_is_readonly(args: &[Tok]) -> bool {
    args.iter().take_while(|t| t.text != "--").any(|t| {
        matches!(
            t.text.as_str(),
            "-l" | "-Z" | "-t" | "-v" | "-p" | "-c" | "--list"
        )
    })
}

fn sevenzip_is_extract(args: &[Tok]) -> bool {
    args.first()
        .is_some_and(|t| matches!(t.text.to_ascii_lowercase().as_str(), "x" | "e"))
}

fn patch_is_dry_run(args: &[Tok]) -> bool {
    args.iter()
        .take_while(|t| t.text != "--")
        .any(|t| t.text == "--dry-run")
}

fn cpio_is_extract(args: &[Tok]) -> bool {
    args.iter().take_while(|t| t.text != "--").any(|t| {
        let s = t.text.as_str();
        s == "--extract"
            || s == "--pass-through"
            || (s.starts_with('-')
                && !s.starts_with("--")
                && (s[1..].contains('i') || s[1..].contains('p')))
    })
}

fn pax_is_write(args: &[Tok]) -> bool {
    args.iter().take_while(|t| t.text != "--").any(|t| {
        let s = t.text.as_str();
        s == "--read" || (s.starts_with('-') && !s.starts_with("--") && s[1..].contains('r'))
    })
}

fn sed_script_writes_file(script: &str) -> bool {
    !extract_sed_write_paths_from_script(script).is_empty()
}

fn extract_sed_write_paths_from_script(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    for stmt in script.split([';', '\n']) {
        let t = stmt.trim_start();
        if let Some(rest) = t
            .strip_prefix("w ")
            .or_else(|| t.strip_prefix("W "))
            .or_else(|| t.strip_prefix("w\t"))
            .or_else(|| t.strip_prefix("W\t"))
        {
            let target = rest.trim();
            if !target.is_empty() {
                out.push(expand_home_prefix(target));
            }
            continue;
        }
        // Address or flag-prefixed write command: `1w file`, `/pat/w file`, `s/a/b/w file`.
        let bytes = t.as_bytes();
        for idx in 0..bytes.len() {
            if matches!(bytes[idx], b'w' | b'W')
                && bytes.get(idx + 1).is_some_and(|&b| b == b' ' || b == b'\t')
                && idx > 0
                && matches!(
                    bytes[idx - 1],
                    b'0'..=b'9' | b'/' | b'$' | b'}' | b' ' | b'\t' | b'g'
                )
            {
                let target = t[idx + 2..].trim();
                if !target.is_empty() {
                    out.push(expand_home_prefix(target));
                }
                break;
            }
        }
    }
    out
}

/// Extract target paths written by `sed` `w <file>` / `W <file>` commands.
pub(super) fn sed_write_targets(args: &[Tok]) -> Vec<String> {
    let mut out = Vec::new();
    for tok in args {
        if tok.text == "--" {
            break;
        }
        out.extend(extract_sed_write_paths_from_script(&tok.text));
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ArMode {
    ReadOnly,
    Extract,
    ArchiveWrite,
}

fn ar_mode(args: &[Tok]) -> ArMode {
    let Some(first) = args
        .iter()
        .find(|t| !t.after_redir && !t.after_stdin_redir && !t.text.trim().is_empty())
    else {
        return ArMode::ReadOnly;
    };
    let flags = first.text.trim().trim_start_matches('-');
    if flags.contains('x') {
        ArMode::Extract
    } else if flags.contains(['r', 'q', 'd', 'm', 'a', 'b', 'c', 's']) {
        ArMode::ArchiveWrite
    } else if flags.contains(['t', 'p'])
        || matches!(first.text.trim(), "--help" | "--version" | "-V")
    {
        ArMode::ReadOnly
    } else {
        ArMode::ArchiveWrite
    }
}

fn ar_targets(args: &[Tok]) -> Vec<String> {
    if matches!(ar_mode(args), ArMode::Extract) {
        return vec![".".to_string()];
    }
    let mut out = Vec::new();
    let mut skipped_key = false;
    for tok in args {
        if tok.after_redir || tok.after_stdin_redir {
            continue;
        }
        let s = tok.text.trim();
        if s.is_empty() {
            continue;
        }
        if !skipped_key {
            skipped_key = true;
            continue;
        }
        if !s.starts_with('-') {
            out.push(expand_home_prefix(s));
        }
    }
    out
}

/// Detect archive extraction/creation/update or patch commands that write files on disk.
pub(super) fn is_archive_or_patch_write(stem: &str, args: &[Tok]) -> bool {
    match stem {
        "tar" | "bsdtar" | "gtar" => !matches!(tar_mode(args), TarMode::ReadOnly),
        "zip" => !zip_is_readonly(args),
        "ar" => !matches!(ar_mode(args), ArMode::ReadOnly),
        "cpio" => cpio_is_extract(args),
        "pax" => pax_is_write(args),
        "unzip" => !unzip_is_readonly(args),
        "expand-archive" => true,
        "7z" | "7za" | "7zz" | "7zr" => sevenzip_is_extract(args),
        "patch" | "gpatch" => !patch_is_dry_run(args),
        _ => false,
    }
}

/// Detect archive/patch writes that mutate directories or delete input trees
/// (extractors, `tar --remove-files`, `zip -m`, `patch`) as opposed to pure
/// archive creation (`tar -cf out.tar`, `zip out.zip`) which writes only its
/// archive output file.
pub(super) fn is_archive_or_patch_dir_mutation(stem: &str, args: &[Tok]) -> bool {
    match stem {
        "tar" | "bsdtar" | "gtar" => matches!(
            tar_mode(args),
            TarMode::Extract | TarMode::ArchiveWrite { remove_files: true }
        ),
        "zip" => !zip_is_readonly(args) && zip_moves_inputs(args),
        "ar" => matches!(ar_mode(args), ArMode::Extract),
        "cpio" => cpio_is_extract(args),
        "pax" => pax_is_write(args),
        "unzip" => !unzip_is_readonly(args),
        "expand-archive" => true,
        "7z" | "7za" | "7zz" | "7zr" => sevenzip_is_extract(args),
        "patch" | "gpatch" => !patch_is_dry_run(args),
        _ => false,
    }
}

/// Extract target directories/files for archive/patch commands.
pub(super) fn archive_or_patch_targets(stem: &str, args: &[Tok]) -> Vec<String> {
    let mut out = Vec::new();
    match stem {
        "tar" | "bsdtar" | "gtar" => match tar_mode(args) {
            TarMode::Extract => {
                let mut dir: Option<String> = None;
                let mut i = 0;
                while i < args.len() {
                    let t = args[i].text.trim();
                    if matches!(t, "-C" | "--directory") {
                        if let Some(next) = args.get(i + 1) {
                            dir = Some(expand_home_prefix(next.text.trim()));
                        }
                        i += 2;
                        continue;
                    }
                    if let Some(v) = t
                        .strip_prefix("--directory=")
                        .or_else(|| t.strip_prefix("-C").filter(|s| !s.is_empty()))
                    {
                        dir = Some(expand_home_prefix(v.trim()));
                    }
                    i += 1;
                }
                out.push(dir.unwrap_or_else(|| ".".to_string()));
            }
            TarMode::ArchiveWrite { remove_files } => {
                out.extend(tar_archive_output_targets(args, remove_files));
            }
            TarMode::ReadOnly => {}
        },
        "zip" => {
            out.extend(zip_targets(args));
        }
        "ar" => {
            out.extend(ar_targets(args));
        }
        "unzip" => {
            let mut dir: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                let t = args[i].text.trim();
                if t == "-d" {
                    if let Some(next) = args.get(i + 1) {
                        dir = Some(expand_home_prefix(next.text.trim()));
                    }
                    i += 2;
                    continue;
                }
                if let Some(v) = t.strip_prefix("-d").filter(|s| !s.is_empty()) {
                    dir = Some(expand_home_prefix(v.trim()));
                }
                i += 1;
            }
            out.push(dir.unwrap_or_else(|| ".".to_string()));
        }
        "expand-archive" => {
            let mut dst: Option<String> = None;
            let mut pos = Vec::new();
            let mut i = 0;
            while i < args.len() {
                let t = args[i].text.trim();
                let low = t.to_ascii_lowercase();
                if matches!(low.as_str(), "-destinationpath" | "-d") {
                    if let Some(next) = args.get(i + 1) {
                        dst = Some(expand_home_prefix(next.text.trim()));
                    }
                    i += 2;
                    continue;
                }
                if matches!(low.as_str(), "-path" | "-literalpath") {
                    i += 2;
                    continue;
                }
                if t.starts_with('-') {
                    if let Some((_, val)) = t.split_once(':') {
                        if low.starts_with("-destinationpath:") {
                            dst = Some(expand_home_prefix(val.trim()));
                        }
                    }
                    i += 1;
                    continue;
                }
                pos.push(expand_home_prefix(t));
                i += 1;
            }
            if let Some(d) = dst {
                out.push(d);
            } else if let Some(second) = pos.get(1) {
                out.push(second.clone());
            } else {
                out.push(".".to_string());
            }
        }
        "7z" | "7za" | "7zz" | "7zr" => {
            let mut dir: Option<String> = None;
            for tok in args {
                let t = tok.text.trim();
                if let Some(v) = t
                    .strip_prefix("-o")
                    .or_else(|| t.strip_prefix("-O"))
                    .filter(|s| !s.is_empty())
                {
                    dir = Some(expand_home_prefix(v.trim()));
                }
            }
            out.push(dir.unwrap_or_else(|| ".".to_string()));
        }
        "patch" | "gpatch" => {
            let mut dir: Option<String> = None;
            let mut i = 0;
            while i < args.len() {
                let t = args[i].text.trim();
                if matches!(t, "-d" | "--directory") {
                    if let Some(next) = args.get(i + 1) {
                        dir = Some(expand_home_prefix(next.text.trim()));
                    }
                    i += 2;
                    continue;
                }
                if matches!(t, "-i" | "--input" | "-p" | "--strip" | "-o" | "--output") {
                    i += 2;
                    continue;
                }
                if !t.starts_with('-') && !t.is_empty() {
                    out.push(expand_home_prefix(t));
                }
                i += 1;
            }
            out.push(dir.unwrap_or_else(|| ".".to_string()));
        }
        "cpio" | "pax" => {
            out.push(".".to_string());
        }
        _ => {}
    }
    out
}

/// Detect `find <roots...> -delete` and return its search root targets.
pub(super) fn find_delete_targets(args: &[Tok]) -> Option<Vec<String>> {
    if args.iter().any(|t| t.text.eq_ignore_ascii_case("-delete")) {
        Some(find_search_roots(args))
    } else {
        None
    }
}

/// Detect `git` subcommands that mutate tracked/working-tree state in bulk
/// (including plumbing mutators `checkout-index` and `read-tree --reset`/`-u`, `MR2-L-1`).
pub(super) fn git_is_write_subcommand(sub: &str, tail: &[Tok]) -> bool {
    match sub {
        "clean" => !super::shell_guards::git_clean_is_dry_run_only(tail),
        "reset" => git_reset_is_destructive(tail),
        "checkout" | "checkout-index" | "restore" | "mv" | "rm" | "am" | "revert" | "merge"
        | "rebase" | "cherry-pick" => true,
        "read-tree" => git_read_tree_mutates_worktree(tail),
        "apply" => !git_apply_is_readonly(tail),
        "stash" => !tail
            .first()
            .is_some_and(|t| matches!(t.text.to_ascii_lowercase().as_str(), "list" | "show")),
        "branch" => git_branch_is_destructive(tail),
        "switch" => git_switch_is_force(tail),
        "config" => super::shell_guards::git_config_is_write(tail),
        _ => false,
    }
}

fn git_read_tree_mutates_worktree(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text != "--").any(|t| {
        let s = t.text.trim();
        let low = s.to_ascii_lowercase();
        low == "--reset"
            || low == "-u"
            || (s.starts_with('-') && !s.starts_with("--") && s[1..].contains('u'))
    })
}

fn git_checkout_index_is_bulk(tail: &[Tok]) -> bool {
    let mut has_bulk_flag = false;
    let mut has_explicit_path = false;
    let mut after_dd = false;
    let mut i = 0;
    while i < tail.len() {
        let t = tail[i].text.trim();
        if !after_dd && t == "--" {
            after_dd = true;
            i += 1;
            continue;
        }
        if !after_dd && t.starts_with('-') {
            let low = t.to_ascii_lowercase();
            if low == "-a"
                || low == "--all"
                || low == "--stdin"
                || (!t.starts_with("--") && t[1..].contains('a'))
            {
                has_bulk_flag = true;
            }
            if matches!(low.as_str(), "--prefix" | "--stage") {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if !t.is_empty() {
            has_explicit_path = true;
        }
        i += 1;
    }
    has_bulk_flag || !has_explicit_path
}

fn git_apply_is_readonly(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text != "--").any(|t| {
        matches!(
            t.text.to_ascii_lowercase().as_str(),
            "--check" | "--stat" | "--numstat" | "--summary"
        )
    })
}

fn git_stash_is_mutating(tail: &[Tok]) -> bool {
    let sub = tail
        .iter()
        .map(|t| unescape_subcmd_token(&t.text))
        .find(|t| !t.is_empty() && !t.starts_with('-'));
    !matches!(sub.as_deref(), Some("list" | "show"))
}

fn git_branch_is_destructive(tail: &[Tok]) -> bool {
    let mut has_del = false;
    let mut has_force = false;
    for tok in tail.iter().take_while(|t| t.text != "--") {
        let s = tok.text.as_str();
        if s == "-D" {
            return true;
        }
        if s == "-d" || s == "--delete" {
            has_del = true;
        } else if s == "-f" || s == "--force" {
            has_force = true;
        } else if s.starts_with('-') && !s.starts_with("--") {
            if s[1..].contains('D') {
                return true;
            }
            if s[1..].contains('d') {
                has_del = true;
            }
            if s[1..].contains('f') {
                has_force = true;
            }
        }
    }
    has_del && has_force
}

fn git_switch_is_force(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text != "--").any(|t| {
        let low = t.text.to_ascii_lowercase();
        low == "-f" || low == "--force" || low == "--discard-changes"
    })
}

fn git_checkout_creates_branch_from_head_only(tail: &[Tok]) -> bool {
    let mut has_new_branch = false;
    let mut extra_pos = 0usize;
    let mut i = 0;
    while i < tail.len() {
        let t = tail[i].text.trim();
        if t == "--" {
            return false;
        }
        if matches!(t, "-b" | "-B" | "--orphan") {
            has_new_branch = true;
            i += 2;
            continue;
        }
        if matches!(t, "--conflict" | "--pathspec-from-file") {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        extra_pos += 1;
        i += 1;
    }
    has_new_branch && extra_pos == 0
}

fn git_has_pathspec_from_file(tail: &[Tok]) -> bool {
    tail.iter().take_while(|t| t.text.trim() != "--").any(|t| {
        let low = t.text.trim().to_ascii_lowercase();
        low == "--pathspec-from-file" || low.starts_with("--pathspec-from-file=")
    })
}

/// If a `git` subcommand mutates the whole working tree or deletes branches/stashes
/// in bulk, return a human-readable description for `check_bulk_protection`.
pub(super) fn git_bulk_command_label(sub: &str, tail: &[Tok]) -> Option<&'static str> {
    match sub {
        "reset" if git_reset_is_destructive(tail) => Some("git reset --hard"),
        "read-tree" if git_read_tree_mutates_worktree(tail) => Some("git read-tree --reset/-u"),
        "checkout-index" if git_checkout_index_is_bulk(tail) => Some("git checkout-index"),
        "apply" if !git_apply_is_readonly(tail) => Some("git apply"),
        "stash" if git_stash_is_mutating(tail) => Some("git stash"),
        "am" => Some("git am"),
        "revert" => Some("git revert"),
        "merge" => Some("git merge"),
        "rebase" => Some("git rebase"),
        "cherry-pick" => Some("git cherry-pick"),
        "branch" if git_branch_is_destructive(tail) => Some("git branch -D"),
        "switch" if git_switch_is_force(tail) => Some("git switch -f"),
        "restore" if git_has_pathspec_from_file(tail) => Some("git restore --pathspec-from-file"),
        "checkout" => {
            if git_has_pathspec_from_file(tail) {
                return Some("git checkout --pathspec-from-file");
            }
            if git_checkout_is_force(tail) {
                return Some("git checkout --force");
            }
            if let Some(dd) = tail.iter().position(|t| t.text.trim() == "--") {
                let after = tail[dd + 1..].iter().any(|t| !t.text.trim().is_empty());
                if !after {
                    return Some("git checkout --");
                }
                return None;
            }
            if git_checkout_creates_branch_from_head_only(tail) {
                return None;
            }
            Some("git checkout <branch>")
        }
        _ => None,
    }
}
