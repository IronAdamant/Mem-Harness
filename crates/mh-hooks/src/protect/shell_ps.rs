//! PowerShell `-EncodedCommand`, `-Command`, implicit positional commands,
//! `iex`/`Invoke-Expression`, `Start-Process`, and POSIX shell `-c` command
//! extractors + fail-closed UTF-16LE Base64 decoder (MR1-24 / MH2-2).

use super::shell_lex::Tok;

/// Result of inspecting a PowerShell `-EncodedCommand`/`-enc`/`-ec`/`-e` flag.
pub(super) enum PsEncoded {
    /// No encoded-command flag present in this segment.
    None,
    /// Cleanly decoded UTF-16LE command text and whether it looks obfuscated.
    Decoded { text: String, obfuscated: bool },
    /// Encoded-command flag was present, but payload was missing or undecodable.
    Undecodable,
}

fn is_ps_encoded_flag_name(low: &str) -> bool {
    low == "e"
        || low == "ec"
        || (low.len() >= 2 && low.starts_with("en") && "encodedcommand".starts_with(low))
}

fn match_ps_encoded_flag(raw: &str) -> Option<Option<&str>> {
    let stripped = raw.strip_prefix('-').or_else(|| raw.strip_prefix('/'))?;
    if stripped.is_empty() {
        return None;
    }
    if let Some((flag, val)) = stripped.split_once([':', '=']) {
        let low = flag.to_ascii_lowercase();
        if is_ps_encoded_flag_name(&low) {
            return Some(Some(val));
        }
    }
    let low = stripped.to_ascii_lowercase();
    if is_ps_encoded_flag_name(&low) {
        return Some(None);
    }
    // Attached form without delimiter (`powershell -enc"SQB..."` -> `-encSQB...`).
    if "encodedarguments".starts_with(&low) || "executionpolicy".starts_with(&low) {
        return None;
    }
    for prefix in ["encodedcommand", "enc", "ec"] {
        if low.starts_with(prefix) && stripped.len() > prefix.len() {
            return Some(Some(&stripped[prefix.len()..]));
        }
    }
    None
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let cleaned: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(cleaned.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    let mut saw_pad = false;
    for &b in &cleaned {
        if b == b'=' {
            saw_pad = true;
            continue;
        }
        if saw_pad {
            return None;
        }
        let v = val(b)?;
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    if bits > 0 && (buf & ((1u32 << bits) - 1)) != 0 {
        return None;
    }
    (!out.is_empty()).then_some(out)
}

fn ps_text_is_obfuscated(decoded: &str) -> bool {
    let low = decoded.to_ascii_lowercase();
    const OBF_CUES: &[&str] = &[
        "iex",
        "invoke-expression",
        "invoke-command",
        "frombase64string",
        "-encodedcommand",
        "-enc",
        "[char]",
        "-join",
        "set-alias",
        "`",
        "$(",
    ];
    if OBF_CUES.iter().any(|c| low.contains(c)) {
        return true;
    }
    // Dynamic variable path/command indirection (`$p = ...; Set-Content $p ...`).
    low.contains('$')
        && (low.contains('+') || low.contains('&') || low.contains(" -f ") || low.contains('='))
}

/// Inspect a `powershell`/`pwsh` argument slice for `-EncodedCommand`/`-enc`/`-ec`/`-e`.
pub(super) fn extract_ps_encoded(rest: &[Tok]) -> PsEncoded {
    for (idx, tok) in rest.iter().enumerate() {
        let Some(inline) = match_ps_encoded_flag(&tok.text) else {
            continue;
        };
        let payload = match inline {
            Some(s) => s.trim(),
            None => rest.get(idx + 1).map(|t| t.text.trim()).unwrap_or(""),
        };
        let Some(bytes) = decode_base64(payload) else {
            return PsEncoded::Undecodable;
        };
        if bytes.len() < 2 || bytes.len() % 2 != 0 {
            return PsEncoded::Undecodable;
        }
        let mut units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        if units.first() == Some(&0xFEFF) {
            units.remove(0);
        }
        let Ok(text) = String::from_utf16(&units) else {
            return PsEncoded::Undecodable;
        };
        let trimmed = text.trim();
        if trimmed.is_empty()
            || trimmed
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
        {
            return PsEncoded::Undecodable;
        }
        // Reject UTF-8 Base64 mis-decoded as high-plane UTF-16LE gibberish.
        let bytes_all_ascii = bytes
            .iter()
            .all(|&b| (0x20..=0x7E).contains(&b) || matches!(b, b'\t' | b'\r' | b'\n'));
        if bytes_all_ascii && !trimmed.is_ascii() {
            return PsEncoded::Undecodable;
        }
        let obfuscated = ps_text_is_obfuscated(trimmed);
        return PsEncoded::Decoded {
            text: trimmed.to_string(),
            obfuscated,
        };
    }
    PsEncoded::None
}

fn is_ps_value_flag(low: &str) -> bool {
    const VALUE_FLAGS: &[&str] = &[
        "executionpolicy",
        "ep",
        "windowstyle",
        "w",
        "inputformat",
        "if",
        "outputformat",
        "of",
        "workingdirectory",
        "wd",
        "version",
        "v",
        "configurationname",
        "config",
        "custompipename",
        "settingsfile",
        "psconsolefile",
    ];
    VALUE_FLAGS.contains(&low)
}

fn is_ps_file_flag(low: &str) -> bool {
    low == "f" || (low.len() >= 2 && "file".starts_with(low))
}

fn extract_ps_positional_command(rest: &[Tok]) -> Option<String> {
    let mut i = 0;
    while i < rest.len() {
        let raw = rest[i].text.trim();
        if raw.is_empty() {
            i += 1;
            continue;
        }
        if let Some(stripped) = raw.strip_prefix('-').or_else(|| raw.strip_prefix('/')) {
            if stripped == "-" {
                i += 1;
                break;
            }
            if let Some((flag, _)) = stripped.split_once([':', '=']) {
                if is_ps_file_flag(&flag.to_ascii_lowercase()) {
                    return None;
                }
                i += 1;
                continue;
            }
            let low = stripped.to_ascii_lowercase();
            if is_ps_file_flag(&low) {
                return None;
            }
            if is_ps_value_flag(&low) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        break;
    }
    if i >= rest.len() {
        return None;
    }
    let joined: Vec<&str> = rest[i..].iter().map(|t| t.text.as_str()).collect();
    (!joined.is_empty()).then(|| joined.join(" "))
}

/// Extract an inline command from `powershell`/`pwsh` `-Command`/`-c` (including
/// prefix abbreviations `-co`..`-command`, `/c`, `:`, `=`, attached `-c"..."`,
/// AND implicit positional commands like `powershell -NoProfile "Remove-Item ..."`),
/// or from `sh`/`bash`/`zsh`/`dash`/`ksh` `-c` / `-lc` / attached `-c"..."`.
pub(super) fn extract_shell_inline_command(stem: &str, rest: &[Tok]) -> Option<String> {
    let is_ps = matches!(stem, "powershell" | "pwsh");
    for (idx, tok) in rest.iter().enumerate() {
        let raw = tok.text.as_str();
        if is_ps {
            let Some(stripped) = raw.strip_prefix('-').or_else(|| raw.strip_prefix('/')) else {
                continue;
            };
            if let Some((flag, val)) = stripped.split_once([':', '=']) {
                let low = flag.to_ascii_lowercase();
                if !low.is_empty() && "command".starts_with(&low) {
                    let mut parts = Vec::new();
                    if !val.trim().is_empty() {
                        parts.push(val);
                    }
                    parts.extend(rest[idx + 1..].iter().map(|t| t.text.as_str()));
                    if !parts.is_empty() {
                        return Some(parts.join(" "));
                    }
                }
            }
            let low = stripped.to_ascii_lowercase();
            if !low.is_empty() && "command".starts_with(&low) {
                let joined: Vec<&str> = rest[idx + 1..].iter().map(|t| t.text.as_str()).collect();
                if !joined.is_empty() {
                    return Some(joined.join(" "));
                }
                continue;
            }
            if low.starts_with('c')
                && stripped.len() > 1
                && !"configurationname".starts_with(&low)
                && !"custompipename".starts_with(&low)
            {
                let mut parts = vec![&stripped[1..]];
                parts.extend(rest[idx + 1..].iter().map(|t| t.text.as_str()));
                return Some(parts.join(" "));
            }
        } else {
            if raw == "-c"
                || (raw.starts_with('-')
                    && !raw.starts_with("--")
                    && raw.ends_with('c')
                    && raw[1..raw.len() - 1]
                        .bytes()
                        .all(|b| {
                            matches!(
                                b,
                                b'e' | b'l'
                                    | b'x'
                                    | b'u'
                                    | b'o'
                                    | b'i'
                                    | b'f'
                                    | b'm'
                                    | b'v'
                                    | b's'
                                    | b'p'
                                    | b'h'
                                    | b'r'
                                    | b'a'
                                    | b'n'
                                    | b'C'
                            )
                        }))
            {
                let joined: Vec<&str> = rest[idx + 1..].iter().map(|t| t.text.as_str()).collect();
                if !joined.is_empty() {
                    return Some(joined.join(" "));
                }
                continue;
            }
            if let Some(attached) = raw.strip_prefix("-c").filter(|s| !s.is_empty()) {
                let mut parts = vec![attached];
                parts.extend(rest[idx + 1..].iter().map(|t| t.text.as_str()));
                return Some(parts.join(" "));
            }
        }
    }
    if is_ps {
        return extract_ps_positional_command(rest);
    }
    None
}

/// Extract the command evaluated by PowerShell `iex` / `Invoke-Expression`.
pub(super) fn extract_iex_command(rest: &[Tok]) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for tok in rest {
        let t = tok.text.trim();
        if t.is_empty() {
            continue;
        }
        let low = t.to_ascii_lowercase();
        if low == "-command" || low == "-c" {
            continue;
        }
        if let Some((_, val)) = t.split_once(':') {
            if low.starts_with("-command:") || low.starts_with("-c:") {
                if !val.trim().is_empty() {
                    parts.push(val.trim());
                }
                continue;
            }
        }
        parts.push(t);
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Extract `<FilePath> <ArgumentList...>` from `Start-Process` / `saps`.
pub(super) fn extract_start_process_command(rest: &[Tok]) -> Option<String> {
    let mut file_path: Option<&str> = None;
    let mut arg_list: Vec<&str> = Vec::new();
    let mut in_args = false;
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].text.trim();
        let low = t.to_ascii_lowercase();
        if matches!(low.as_str(), "-filepath" | "-fp") {
            in_args = false;
            if let Some(next) = rest.get(i + 1) {
                file_path = Some(next.text.trim());
                i += 2;
                continue;
            }
        } else if let Some((_, val)) = t.split_once(':') {
            if low.starts_with("-filepath:") {
                file_path = Some(val.trim());
                in_args = false;
                i += 1;
                continue;
            }
            if low.starts_with("-argumentlist:") || low.starts_with("-args:") {
                if !val.trim().is_empty() {
                    arg_list.push(val.trim());
                }
                in_args = true;
                i += 1;
                continue;
            }
        } else if matches!(low.as_str(), "-argumentlist" | "-args" | "-al") {
            in_args = true;
            i += 1;
            continue;
        } else if matches!(
            low.as_str(),
            "-workingdirectory"
                | "-verb"
                | "-windowstyle"
                | "-credential"
                | "-redirectstandardoutput"
                | "-redirectstandarderror"
                | "-redirectstandardinput"
        ) {
            in_args = false;
            i += 2;
            continue;
        } else if low.starts_with('-') && !in_args {
            i += 1;
            continue;
        }
        if in_args {
            if !t.is_empty() {
                arg_list.push(t);
            }
        } else if file_path.is_none() && !t.is_empty() {
            file_path = Some(t);
        } else if !t.is_empty() {
            arg_list.push(t);
        }
        i += 1;
    }
    let fp = file_path?;
    if arg_list.is_empty() {
        Some(fp.to_string())
    } else {
        Some(format!("{fp} {}", arg_list.join(" ")))
    }
}
