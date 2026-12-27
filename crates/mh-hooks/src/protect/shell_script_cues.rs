//! Python `from os|shutil|subprocess import` / `getattr` / `__import__` and
//! Node/JS `fs/promises` / destructured `require('fs')` / `cpSync` write &
//! directory-mutation cue detectors extracted from [`super::shell_script`]
//! for modularity (`MR2-L-1`).

/// Detect Python `from os|shutil|subprocess import ...`, `getattr(os, ...)`,
/// and `__import__('os')` mutating patterns (`MR2-L-1`). Returns `(is_write, is_dir_mut)`.
pub(super) fn python_dynamic_or_from_import(low: &str) -> (bool, bool) {
    let mut is_write = false;
    let mut is_dir_mut = false;
    let mut os_aliases: Vec<String> = Vec::new();
    let mut shutil_aliases: Vec<String> = Vec::new();
    let mut subprocess_aliases: Vec<String> = Vec::new();
    for stmt in low.split([';', '\n', '\r']) {
        let s = stmt.trim();
        if let Some(rest) = s.strip_prefix("import ") {
            for item in rest.split(',') {
                let parts: Vec<&str> = item.split_whitespace().collect();
                if parts.len() >= 3 && parts[1] == "as" {
                    let mod_name = parts[0];
                    let alias = parts[2];
                    if matches!(mod_name, "os" | "posix" | "nt") {
                        os_aliases.push(alias.to_string());
                    } else if mod_name == "shutil" {
                        shutil_aliases.push(alias.to_string());
                    } else if mod_name == "subprocess" {
                        subprocess_aliases.push(alias.to_string());
                    }
                }
            }
            continue;
        }
        if let Some(rest) = s.strip_prefix("from ") {
            if let Some((mod_raw, imp_raw)) = rest.split_once(" import ") {
                let m = mod_raw.trim();
                let items: Vec<&str> = imp_raw
                    .trim()
                    .trim_matches(|c| c == '(' || c == ')')
                    .split(',')
                    .map(|p| p.split_whitespace().next().unwrap_or(""))
                    .filter(|p| !p.is_empty())
                    .collect();
                if matches!(m, "os" | "posix" | "nt") {
                    for it in &items {
                        if matches!(
                            *it,
                            "remove"
                                | "unlink"
                                | "replace"
                                | "rename"
                                | "rmdir"
                                | "removedirs"
                                | "*"
                        ) {
                            is_write = true;
                            is_dir_mut = true;
                        } else if matches!(*it, "truncate" | "open" | "system" | "popen") {
                            is_write = true;
                        }
                    }
                } else if m == "shutil" {
                    for it in &items {
                        if matches!(*it, "move" | "rmtree" | "*") {
                            is_write = true;
                            is_dir_mut = true;
                        } else if matches!(*it, "copy" | "copy2" | "copyfile" | "copytree") {
                            is_write = true;
                        }
                    }
                } else if m == "subprocess" {
                    is_write = true;
                    is_dir_mut = true;
                }
            }
        }
    }
    for alias in &os_aliases {
        for m in [
            ".remove",
            ".unlink",
            ".replace",
            ".rename",
            ".rmdir",
            ".removedirs",
            ".system",
            ".popen",
            ".exec",
            ".spawn",
        ] {
            if low.contains(&format!("{alias}{m}")) {
                is_write = true;
                is_dir_mut = true;
            }
        }
        for m in [
            ".open",
            ".truncate",
            ".chmod",
            ".chown",
            ".link",
            ".symlink",
        ] {
            if low.contains(&format!("{alias}{m}")) {
                is_write = true;
            }
        }
    }
    for alias in &shutil_aliases {
        for m in [".move", ".rmtree"] {
            if low.contains(&format!("{alias}{m}")) {
                is_write = true;
                is_dir_mut = true;
            }
        }
        for m in [".copy", ".copy2", ".copyfile", ".copytree"] {
            if low.contains(&format!("{alias}{m}")) {
                is_write = true;
            }
        }
    }
    for alias in &subprocess_aliases {
        if low.contains(&format!("{alias}.")) {
            is_write = true;
            is_dir_mut = true;
        }
    }
    if low.contains("getattr(")
        && (low.contains("os")
            || low.contains("shutil")
            || low.contains("subprocess")
            || low.contains("path")
            || low.contains("__import__"))
    {
        is_write = true;
        is_dir_mut = true;
    }
    if (low.contains("__import__(") || low.contains("import_module("))
        && (low.contains("os")
            || low.contains("shutil")
            || low.contains("subprocess")
            || low.contains("posix")
            || low.contains("nt")
            || low.contains("pathlib")
            || low.contains("io")
            || low.contains(".remove")
            || low.contains(".unlink")
            || low.contains(".replace")
            || low.contains(".rename")
            || low.contains(".rmdir")
            || low.contains(".move")
            || low.contains(".rmtree")
            || low.contains(".write"))
    {
        is_write = true;
        is_dir_mut = true;
    }
    (is_write, is_dir_mut)
}

/// Detect Node/JS `require('fs/promises').rm(...)`, destructured
/// `const { rm, unlink, ... } = require('fs')`, ESM `import { rm } from 'fs'`,
/// and `cpSync` / `fs['rm']` (`MR2-L-1`). Returns `(is_write, is_dir_mut)`.
pub(super) fn js_fs_mutating(low: &str) -> (bool, bool) {
    let refs_fs = low.contains("require('fs")
        || low.contains("require(\"fs")
        || low.contains("require('node:fs")
        || low.contains("require(\"node:fs")
        || low.contains("import('fs")
        || low.contains("import(\"fs")
        || low.contains("import('node:fs")
        || low.contains("import(\"node:fs")
        || low.contains("from 'fs")
        || low.contains("from \"fs")
        || low.contains("from 'node:fs")
        || low.contains("from \"node:fs")
        || low.contains("fs/promises")
        || low.contains("fs.promises");
    if !refs_fs {
        return (false, false);
    }
    let mut is_write = false;
    let mut is_dir_mut = false;
    const DIR_METHODS: &[&str] = &[
        ".rm(",
        ".rmsync(",
        ".unlink(",
        ".unlinksync(",
        ".rename(",
        ".renamesync(",
        ".rmdir(",
        ".rmdirsync(",
        ".cp(",
        ".cpsync(",
        "['rm']",
        "[\"rm\"]",
        "['rmsync']",
        "[\"rmsync\"]",
        "['unlink']",
        "[\"unlink\"]",
        "['unlinksync']",
        "[\"unlinksync\"]",
        "['rename']",
        "[\"rename\"]",
        "['renamesync']",
        "[\"renamesync\"]",
        "['cpsync']",
        "[\"cpsync\"]",
    ];
    const WRITE_METHODS: &[&str] = &[
        ".writefile(",
        ".writefilesync(",
        ".appendfile(",
        ".appendfilesync(",
        ".copyfile(",
        ".copyfilesync(",
        ".truncate(",
        ".truncatesync(",
        ".createwritestream(",
        ".chmod(",
        ".chmodsync(",
        ".link(",
        ".linksync(",
        ".symlink(",
        ".symlinksync(",
        "['writefile']",
        "[\"writefile\"]",
        "['writefilesync']",
        "[\"writefilesync\"]",
    ];
    if DIR_METHODS.iter().any(|m| low.contains(m)) {
        is_write = true;
        is_dir_mut = true;
    } else if WRITE_METHODS.iter().any(|m| low.contains(m)) {
        is_write = true;
    }
    let mut pos = 0usize;
    while let Some(rel) = low[pos..].find('{') {
        let start = pos + rel + 1;
        let Some(end_rel) = low[start..].find('}') else {
            break;
        };
        let inside = &low[start..start + end_rel];
        for item in inside.split(',') {
            let ident = item
                .split(':')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .next()
                .unwrap_or("");
            if matches!(
                ident,
                "rm" | "rmsync"
                    | "unlink"
                    | "unlinksync"
                    | "rename"
                    | "renamesync"
                    | "rmdir"
                    | "rmdirsync"
                    | "cp"
                    | "cpsync"
            ) {
                is_write = true;
                is_dir_mut = true;
            } else if matches!(
                ident,
                "writefile"
                    | "writefilesync"
                    | "appendfile"
                    | "appendfilesync"
                    | "copyfile"
                    | "copyfilesync"
                    | "truncate"
                    | "truncatesync"
                    | "createwritestream"
                    | "open"
                    | "opensync"
                    | "chmod"
                    | "chmodsync"
                    | "link"
                    | "linksync"
                    | "symlink"
                    | "symlinksync"
            ) {
                is_write = true;
            }
        }
        pos = start + end_rel + 1;
    }
    (is_write, is_dir_mut)
}
