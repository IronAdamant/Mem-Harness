/// Whether `seg` is a bare Windows drive root segment (`C:`, case-insensitive).
fn is_drive_root_segment(seg: &str) -> bool {
    let b = seg.as_bytes();
    b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// Strip Windows Win32 verbatim/device path prefixes (`\\?\`, `\\.\`, `\\?\UNC\`)
/// after `\` -> `/` normalization so prefix comparisons and glob matching treat
/// them identically to plain drive or UNC paths.
fn strip_windows_device_prefix(raw: &str) -> std::borrow::Cow<'_, str> {
    let b = raw.as_bytes();
    if b.len() >= 8
        && (raw.starts_with("//?/") || raw.starts_with("//./"))
        && b[4..7].eq_ignore_ascii_case(b"unc")
        && b[7] == b'/'
    {
        return std::borrow::Cow::Owned(format!("//{}", &raw[8..]));
    }
    if let Some(rest) = raw
        .strip_prefix("//?/")
        .or_else(|| raw.strip_prefix("//./"))
    {
        let rb = rest.as_bytes();
        if rb.len() >= 2 && rb[0].is_ascii_alphabetic() && rb[1] == b':' {
            return std::borrow::Cow::Borrowed(rest);
        }
    }
    std::borrow::Cow::Borrowed(raw)
}

/// Normalize one Windows NTFS path segment from first principles:
/// 1. Strip any NTFS Alternate Data Stream suffix (`:...`, e.g. `::$DATA` or `:ads`),
///    preserving a leading drive-letter prefix (`C:` or `C:rel`) when
///    `allow_drive_prefix` is true.
/// 2. Trim trailing ASCII spaces, preserve bare `.` and `..` traversal segments,
///    and strip trailing `.` and ASCII spaces from all other segments so NTFS
///    aliases (`policy.toml.`, `policy.toml. `, `gate.`) collapse to their real
///    target name.
pub fn normalize_ntfs_segment(seg: &str, allow_drive_prefix: bool) -> &str {
    let b = seg.as_bytes();
    let has_drive = allow_drive_prefix
        && b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b.get(2) != Some(&b':');
    if has_drive {
        if b.len() == 2 {
            return seg;
        }
        let rest = &seg[2..];
        let no_ads_len = 2 + rest.find(':').unwrap_or(rest.len());
        let stripped = &seg[..no_ads_len];
        let trimmed_space = stripped.trim_end_matches(' ');
        if trimmed_space.len() == 2
            || trimmed_space.ends_with(":.")
            || trimmed_space.ends_with(":..")
        {
            return trimmed_space;
        }
        return trimmed_space.trim_end_matches(['.', ' ']);
    }
    let no_ads = match seg.find(':') {
        Some(idx) => &seg[..idx],
        None => seg,
    };
    let trimmed_space = no_ads.trim_end_matches(' ');
    if trimmed_space == "." || trimmed_space == ".." {
        return trimmed_space;
    }
    trimmed_space.trim_end_matches(['.', ' '])
}

/// Normalize a relative or `/`-separated path for matching: convert `\` to `/`,
/// strip leading `./`, collapse redundant `/` and interior `.` / `..` segments,
/// and when `windows_ntfs` is true, also strip Win32 device prefixes (`\\?\`,
/// `\\.\`), NTFS Alternate Data Stream suffixes (`:...`), and trailing `.` /
/// ASCII spaces from each path segment.
pub fn normalize_match_path_for(path: &str, windows_ntfs: bool) -> String {
    let raw = path.replace('\\', "/");
    let stripped = if windows_ntfs {
        strip_windows_device_prefix(&raw)
    } else {
        std::borrow::Cow::Borrowed(raw.as_str())
    };
    let unc = windows_ntfs && stripped.starts_with("//");
    let abs = !unc && stripped.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for (idx, seg) in stripped.split('/').enumerate() {
        let seg = if windows_ntfs {
            normalize_ntfs_segment(seg, idx == 0 && !abs && !unc)
        } else {
            seg
        };
        match seg {
            "" | "." => {}
            ".." => {
                let at_drive_root =
                    windows_ntfs && parts.len() == 1 && is_drive_root_segment(parts[0]);
                if at_drive_root {
                    // Drive root is the floor on Windows (`C:/..` stays `C:`).
                } else if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !abs && !unc {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if unc {
        format!("//{}", parts.join("/"))
    } else if abs {
        format!("/{}", parts.join("/"))
    } else {
        parts.join("/")
    }
}

/// Normalize a path for matching using the current platform's semantics
/// (Windows NTFS ADS + trailing-dot/space stripping on Windows; POSIX elsewhere).
pub fn normalize_match_path(path: &str) -> String {
    normalize_match_path_for(path, cfg!(windows))
}

/// Core path glob matcher with explicit case-folding and Windows NTFS semantics.
/// `*` matches any run of characters including `/`; a pattern ending in `/*`
/// also matches the folder's own path.
pub fn path_matches_for(pattern: &str, path: &str, ignore_case: bool, windows_ntfs: bool) -> bool {
    fn glob(p: &[u8], s: &[u8]) -> bool {
        let (mut pi, mut si, mut star, mut mark) = (0, 0, None, 0);
        while si < s.len() {
            if pi < p.len() && p[pi] == b'*' {
                star = Some(pi);
                mark = si;
                pi += 1;
            } else if pi < p.len() && p[pi] == s[si] {
                pi += 1;
                si += 1;
            } else if let Some(st) = star {
                pi = st + 1;
                mark += 1;
                si = mark;
            } else {
                return false;
            }
        }
        p[pi..].iter().all(|c| *c == b'*')
    }
    let pat_norm = normalize_match_path_for(pattern, windows_ntfs);
    let path_norm = normalize_match_path_for(path, windows_ntfs);
    let (pat_s, path_s) = if ignore_case {
        (pat_norm.to_lowercase(), path_norm.to_lowercase())
    } else {
        (pat_norm, path_norm)
    };
    glob(pat_s.as_bytes(), path_s.as_bytes())
        || pat_s
            .strip_suffix("/*")
            .is_some_and(|dir| glob(dir.as_bytes(), path_s.as_bytes()))
}

/// Core path glob matcher with explicit Windows/NTFS vs POSIX semantics.
/// `*` matches any run of characters including `/`; a pattern ending in `/*`
/// also matches the folder's own path. When `ignore_case` is true, Windows NTFS
/// normalization (case-insensitivity, ADS suffix stripping, and trailing `.` /
/// ASCII space stripping per segment) is applied.
pub fn path_matches_with_case(pattern: &str, path: &str, ignore_case: bool) -> bool {
    path_matches_for(pattern, path, ignore_case, ignore_case)
}

/// Whether `path` (relative, `/`-separated) matches `pattern`: `*` matches
/// any run of characters including `/`; every other character is literal;
/// a pattern ending in `/*` also matches the folder's own path. On Windows
/// (NTFS), matching is case-insensitive and strips Alternate Data Stream
/// suffixes (`:...`) and trailing `.` / ASCII spaces per segment; on macOS
/// (APFS default), matching is case-insensitive while keeping POSIX literal
/// dots and colons; elsewhere matching is exact POSIX. Patterns are paths,
/// never prose.
pub fn path_matches(pattern: &str, path: &str) -> bool {
    path_matches_for(
        pattern,
        path,
        cfg!(any(windows, target_os = "macos")),
        cfg!(windows),
    )
}

/// A path pattern as `nudge_paths` and `protected` take them: relative,
/// `/`-separated, letters, digits and `._-/*@+` only, no `..` part, at most
/// 160 bytes. Anything else could carry prose into text the model reads.
pub fn valid_path_pattern(p: &str) -> bool {
    !p.is_empty()
        && p.len() <= 160
        && !p.starts_with('/')
        && p.bytes().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-' | b'/' | b'*' | b'@' | b'+')
        })
        && !p.split('/').any(|s| s == ".." || s.is_empty())
}
