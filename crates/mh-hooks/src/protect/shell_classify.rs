//! Write and directory-mutation classifiers for parsed shell command segments
//! extracted from [`super::shell`] for modularity (`MH2-2`).

use super::shell_bulk::{
    find_delete_targets, git_is_write_subcommand, is_archive_or_patch_write,
    is_inplace_editor_write,
};
use super::shell_expand::command_index;
use super::shell_guards as guards;
use super::shell_lex::{cmd_stem, Segment, Tok};
use super::shell_script::{
    is_script_interpreter, script_code_is_dir_mut, script_code_is_write, script_inline_code_for,
};

fn has_dotnet_open_write_mode(args: &[Tok]) -> bool {
    args.iter().any(|t| {
        let low = t.text.trim().to_ascii_lowercase();
        let leaf = low.rsplit("::").next().unwrap_or(&low);
        if matches!(
            leaf,
            "truncate" | "create" | "createnew" | "openorcreate" | "append" | "write" | "readwrite"
        ) {
            return true;
        }
        // Numeric .NET System.IO.FileMode (`1..=6`) and typed casts (`[IO.FileMode]2`, `MR2-L-1`).
        let num_part = low.rsplit(']').next().unwrap_or(&low).trim();
        matches!(num_part, "1" | "2" | "3" | "4" | "5" | "6")
    })
}

fn token_is_dotnet_mutating_method(low: &str) -> bool {
    low.ends_with(".delete")
        || low.ends_with(".moveto")
        || low.ends_with(".replace")
        || low.ends_with(".openwrite")
        || low.ends_with(".createtext")
        || low.ends_with(".appendtext")
        || low.ends_with(".create")
        || low.ends_with(".setlength")
        || low.contains(".delete(")
        || low.contains(".moveto(")
        || low.contains(".openwrite(")
        || low.contains(".createtext(")
        || low.contains(".appendtext(")
        || low.contains(".create(")
        || low.contains(".setlength(")
        || low.contains(".replace(")
}

fn token_is_dotnet_open_method(low: &str) -> bool {
    low == ".open" || low.ends_with(".open") || low.contains(".open(")
}

pub(super) fn strip_dotnet_method_suffix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    for suffix in [
        ".delete",
        ".moveto",
        ".replace",
        ".openwrite",
        ".createtext",
        ".appendtext",
        ".create",
        ".setlength",
        ".open",
    ] {
        if low.ends_with(suffix) && trimmed.len() > suffix.len() {
            return Some(&trimmed[..trimmed.len() - suffix.len()]);
        }
    }
    None
}

pub(super) fn has_dotnet_mutating_method(args: &[Tok]) -> bool {
    let mut saw_open = false;
    for tok in args {
        let low = tok.text.trim().to_ascii_lowercase();
        if token_is_dotnet_mutating_method(&low) {
            return true;
        }
        if token_is_dotnet_open_method(&low) {
            saw_open = true;
        }
    }
    saw_open && has_dotnet_open_write_mode(args)
}

/// Extract a file-path receiver from a PowerShell `.NET` instance write call
/// (`$f.Delete()`, `$f.OpenWrite()`, `([IO.FileInfo]"path").Delete()`, `C2-RT-6`).
pub(super) fn dotnet_receiver_candidate(raw_cmd: &str, args: &[Tok]) -> Option<String> {
    let trimmed = raw_cmd.trim();
    let stripped_cast = if trimmed.starts_with('[') && !trimmed.contains("::") {
        trimmed
            .find(']')
            .map_or(trimmed, |p| trimmed[p + 1..].trim())
    } else {
        trimmed
    };
    if let Some(base) = strip_dotnet_method_suffix(stripped_cast) {
        let b = base.trim().trim_matches(|c| c == '\'' || c == '"');
        if !b.is_empty() {
            return Some(b.to_string());
        }
    }
    if has_dotnet_mutating_method(args)
        && !stripped_cast.is_empty()
        && !stripped_cast.contains("::")
        && !matches!(
            cmd_stem(stripped_cast).as_str(),
            "get-item" | "gi" | "get-childitem" | "gci" | "new-object" | "resolve-path" | "rvpa"
        )
    {
        return Some(stripped_cast.to_string());
    }
    None
}

fn is_dotnet_write_call(raw_low: &str, stem: &str, args: &[Tok]) -> bool {
    if [
        "::writealltext",
        "::writeallbytes",
        "::writealllines",
        "::appendalltext",
        "::appendalllines",
        "::openwrite",
        "::createtext",
        "::appendtext",
        "::delete",
        "::replace",
        "::move",
        "::copy",
        "::create",
        "streamwriter",
        "filestream",
    ]
    .iter()
    .any(|m| raw_low.contains(m))
    {
        return true;
    }
    // `[IO.File]::Open(path, 'Truncate'|2|[IO.FileMode]2)` and `$f.Open('Write')` (`C2-RT-6`, `MR2-L-1`).
    if ((raw_low.contains("::open") && !raw_low.contains("::openread"))
        || token_is_dotnet_open_method(raw_low))
        && has_dotnet_open_write_mode(args)
    {
        return true;
    }
    // `$f.Delete()`, `$f.OpenWrite()`, `[IO.FileInfo]::new(...).Delete()`,
    // `(Get-Item ...).Delete()`, `([IO.FileInfo]"...").Delete()` (`C2-RT-6`).
    if token_is_dotnet_mutating_method(raw_low) || has_dotnet_mutating_method(args) {
        return true;
    }
    stem == "new-object"
        && args.iter().any(|t| {
            let low = t.text.to_ascii_lowercase();
            low.contains("streamwriter")
                || low.contains("filestream")
                || low.contains("binarywriter")
        })
}

pub(super) fn segment_is_write(seg: &Segment) -> bool {
    if seg.has_file_redir {
        return true;
    }
    let Some(ci) = command_index(seg) else {
        return false;
    };
    let raw_low = seg.tokens[ci].text.to_ascii_lowercase();
    let stem = cmd_stem(&seg.tokens[ci].text);
    let args = &seg.tokens[ci + 1..];
    if is_dotnet_write_call(&raw_low, &stem, args) {
        return true;
    }
    const WRITE_CMDS: &[&str] = &[
        "tee",
        "tee-object",
        "cp",
        "copy",
        "cpi",
        "copy-item",
        "mv",
        "move",
        "mi",
        "move-item",
        "ren",
        "rename",
        "rni",
        "rename-item",
        "rm",
        "rmdir",
        "rd",
        "del",
        "erase",
        "ri",
        "remove-item",
        "clc",
        "clear-content",
        "sc",
        "set-content",
        "ac",
        "add-content",
        "out-file",
        "ni",
        "new-item",
        "si",
        "set-item",
        "chmod",
        "chown",
        "icacls",
        "takeown",
        "attrib",
        "robocopy",
        "xcopy",
        "rsync",
        "ln",
        "mklink",
        "fsutil",
        "truncate",
        "dd",
        "install",
        "touch",
        "unlink",
        "ditto",
        "cpio",
        "pax",
        "bsdtar",
        "ed",
        "ex",
        "sponge",
        "shred",
        "sqlite3",
        "plutil",
        "chflags",
        "xattr",
        "grm",
        "gmv",
        "gcp",
        "gsed",
        "gtar",
        "gdd",
        "gln",
        "ginstall",
        "gtouch",
        "gtruncate",
    ];
    let is_http_file_write = (stem == "curl"
        && args.iter().any(|t| {
            let s = t.text.trim();
            matches!(s, "-o" | "--output" | "-O" | "--remote-name")
                || s.starts_with("-o")
                || s.starts_with("--output=")
        }))
        || (stem == "wget"
            && args.iter().any(|t| {
                let s = t.text.trim();
                matches!(s, "-O" | "--output-document")
                    || s.starts_with("-O")
                    || s.starts_with("--output-document=")
            }));
    let is_sort_output = stem == "sort"
        && args.iter().any(|t| {
            let s = t.text.trim();
            matches!(s, "-o" | "--output") || s.starts_with("-o") || s.starts_with("--output=")
        });
    if WRITE_CMDS.contains(&stem.as_str())
        || is_http_file_write
        || is_sort_output
        || is_inplace_editor_write(&stem, args)
        || is_archive_or_patch_write(&stem, args)
        || (stem == "find" && find_delete_targets(args).is_some())
    {
        return true;
    }
    if is_script_interpreter(&stem) {
        if let Some(code) = script_inline_code_for(&stem, args) {
            if script_code_is_write(&code.to_ascii_lowercase()) {
                return true;
            }
        }
    }
    if stem == "git" {
        return guards::git_subcommand_and_tail(args)
            .is_some_and(|(sub, tail)| git_is_write_subcommand(&sub, tail));
    }
    false
}

pub(super) fn segment_is_dir_mutation(raw_cmd: &str, stem: &str, args: &[Tok]) -> bool {
    let raw_low = raw_cmd.to_ascii_lowercase();
    if raw_low.contains("::move")
        || raw_low.contains("::delete")
        || raw_low.ends_with(".delete")
        || raw_low.ends_with(".moveto")
        || args.iter().any(|t| {
            let low = t.text.trim().to_ascii_lowercase();
            low.ends_with(".delete") || low.ends_with(".moveto")
        })
    {
        return true;
    }
    if is_script_interpreter(stem)
        && script_inline_code_for(stem, args)
            .is_some_and(|c| script_code_is_dir_mut(&c.to_ascii_lowercase()))
    {
        return true;
    }
    if is_archive_or_patch_write(stem, args)
        || (stem == "find" && find_delete_targets(args).is_some())
    {
        return true;
    }
    if matches!(stem, "cp" | "gcp")
        && args.iter().take_while(|t| t.text != "--").any(|t| {
            let s = t.text.as_str();
            matches!(s, "--recursive" | "--archive")
                || (s.starts_with('-')
                    && !s.starts_with("--")
                    && (s[1..].contains('r') || s[1..].contains('R') || s[1..].contains('a')))
        })
    {
        return true;
    }
    if matches!(
        stem,
        "mv" | "move"
            | "mi"
            | "move-item"
            | "ren"
            | "rename"
            | "rni"
            | "rename-item"
            | "rm"
            | "rmdir"
            | "rd"
            | "del"
            | "erase"
            | "ri"
            | "remove-item"
            | "unlink"
            | "ditto"
            | "shred"
            | "grm"
            | "gmv"
            | "robocopy"
            | "xcopy"
            | "rsync"
    ) {
        return true;
    }
    stem == "git"
        && guards::git_subcommand_and_tail(args).is_some_and(|(sub, _)| {
            matches!(
                sub.as_str(),
                "mv" | "rm"
                    | "clean"
                    | "reset"
                    | "checkout"
                    | "checkout-index"
                    | "read-tree"
                    | "restore"
                    | "stash"
                    | "am"
                    | "revert"
                    | "merge"
                    | "rebase"
                    | "cherry-pick"
            )
        })
}
