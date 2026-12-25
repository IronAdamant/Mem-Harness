//! Lines shown whole or not at all (field report of 2026-12-09, second
//! entry, item 4: "A cut line tells less than no line").
//!
//! A text the harness shows an agent is shown whole when it fits; else it
//! is cut after the last sentence or clause end that fits, and says which
//! call gives the rest; else it is left out, naming that call. It never
//! ends inside a word.

/// Runs of whitespace (newlines included) made one space, ends trimmed.
pub fn flat(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How a text fits a room of `max` characters.
#[derive(Clone, Debug, PartialEq)]
pub enum Fit {
    /// The whole text (flattened).
    Whole(String),
    /// Its sentences or clauses up to the last end that fits; a clause
    /// ended by `;` loses the `;`.
    Cut(String),
    /// No sentence or clause end fits.
    Out,
}

/// [`flat`] `s`, and how it fits `max` characters. A sentence end is
/// `.`, `!` or `?`, a clause end `;`, each followed by a space.
pub fn fit(s: &str, max: usize) -> Fit {
    let t = flat(s);
    if t.chars().count() <= max {
        return Fit::Whole(t);
    }
    let mut best: Option<usize> = None;
    let mut count = 0;
    let mut chars = t.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        count += 1;
        if count > max {
            break;
        }
        let at_end = matches!(chars.peek(), Some((_, ' ')));
        if at_end && matches!(c, '.' | '!' | '?' | ';') {
            best = Some(if c == ';' { i } else { i + c.len_utf8() });
        }
    }
    match best {
        Some(end) if !t[..end].trim().is_empty() => Fit::Cut(t[..end].trim_end().to_string()),
        _ => Fit::Out,
    }
}

/// A text for one line of the brief: whole when it fits `max`
/// characters, else cut at a sentence or clause end with
/// `(cut; <rest> gives the rest)`, else `(too long to show; <rest> gives it)`.
pub fn shown(s: &str, max: usize, rest: &str) -> String {
    match fit(s, max) {
        Fit::Whole(t) => t,
        Fit::Cut(t) => format!("{t} (cut; {rest} gives the rest)"),
        Fit::Out => format!("(too long to show; {rest} gives it)"),
    }
}

/// At most `max` characters of `s` (flattened) ending at a sentence or
/// clause end, else at the last word end, with `…`; a text with no space
/// before `max` is cut at `max - 1` characters. For a short field whose
/// whole text is kept elsewhere (a note's summary beside its body).
pub fn summary(s: &str, max: usize) -> String {
    match fit(s, max) {
        Fit::Whole(t) | Fit::Cut(t) => t,
        Fit::Out => {
            let t = flat(s);
            let room: String = t.chars().take(max.saturating_sub(1)).collect();
            let word_end = if t[room.len()..].starts_with(' ') {
                room.len()
            } else {
                room.rfind(' ').filter(|i| *i > 0).unwrap_or(room.len())
            };
            format!("{}…", room[..word_end].trim_end())
        }
    }
}

/// Characters as Claude Code counts them (JavaScript string length:
/// UTF-16 units, so a character outside the basic plane counts two).
pub fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Count unclosed `<stored-data>` fence lines remaining open after scanning `lines`.
fn unclosed_stored_data_depth(lines: &[&str]) -> usize {
    let mut depth = 0usize;
    for line in lines {
        match line.trim() {
            "<stored-data>" => depth += 1,
            "</stored-data>" => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    depth
}

/// Drop trailing blank lines and dangling empty `<stored-data>` openers from the
/// end of `lines[..keep]` so a truncation never leaves an empty or unclosed fence.
fn trim_trailing_blanks_and_empty_fences(lines: &[&str], mut keep: usize) -> usize {
    loop {
        let before = keep;
        while keep > 0 && lines[keep - 1].trim().is_empty() {
            keep -= 1;
        }
        while keep > 0 && lines[keep - 1].trim() == "<stored-data>" {
            keep -= 1;
        }
        if keep == before {
            return keep;
        }
    }
}

/// Like [`whole_lines`], but guarantees every `<stored-data>` prompt-injection
/// fence opened in the kept prefix is closed with `</stored-data>` BEFORE the
/// `more` footer (and drops any empty trailing `<stored-data>` opener), while
/// staying strictly within `max` UTF-16 units ([`js_len`]).
pub fn whole_lines_fenced(text: &str, max: usize, more: &dyn Fn(usize) -> String) -> String {
    if js_len(text) <= max {
        return text.to_string();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut keep = lines.len();
    loop {
        keep = keep.saturating_sub(1);
        keep = trim_trailing_blanks_and_empty_fences(&lines, keep);
        let open = unclosed_stored_data_depth(&lines[..keep]);
        let omitted = lines.len().saturating_sub(keep);
        let tail = more(omitted);
        let mut out = lines[..keep].join("\n");
        for _ in 0..open {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str("</stored-data>");
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&tail);
        if js_len(&out) <= max || keep == 0 {
            return out;
        }
    }
}

/// Truncate `input` to at most `max_bytes` UTF-8 bytes with a compact footer
/// while guaranteeing every `<stored-data>` fence opened before the cut is
/// closed with `</stored-data>` BEFORE the footer (never slicing off a closing
/// tag or leaving an empty `<stored-data>` tag).
pub fn shape_text_fenced(input: &str, max_bytes: usize, hint: &str) -> String {
    let original_bytes = input.len();
    if original_bytes <= max_bytes {
        return input.to_string();
    }
    let lines: Vec<&str> = input.split('\n').collect();
    let mut keep = lines.len();
    loop {
        keep = keep.saturating_sub(1);
        keep = trim_trailing_blanks_and_empty_fences(&lines, keep);
        let open = unclosed_stored_data_depth(&lines[..keep]);
        let mut prefix = lines[..keep].join("\n");
        let kept_bytes = prefix.len();
        for _ in 0..open {
            if !prefix.is_empty() {
                prefix.push('\n');
            }
            prefix.push_str("</stored-data>");
        }
        let omitted = original_bytes.saturating_sub(kept_bytes);
        let footer = format!("\n... [truncated {omitted} bytes; {hint}]");
        if keep == 0 {
            let trimmed_footer = footer.trim_start_matches('\n');
            if trimmed_footer.len() <= max_bytes {
                return trimmed_footer.to_string();
            }
            return crate::velum::compact::truncate_utf8(trimmed_footer, max_bytes).to_string();
        }
        if prefix.len() + footer.len() <= max_bytes {
            prefix.push_str(&footer);
            return prefix;
        }
    }
}

/// The lines of `text`, as many whole ones from the start as keep the
/// result within `max` characters ([`js_len`]), and when some were left
/// out a last line from `more` (given how many) saying where the rest is.
/// The cut never falls inside a line.
pub fn whole_lines(text: &str, max: usize, more: &dyn Fn(usize) -> String) -> String {
    if js_len(text) <= max {
        return text.to_string();
    }
    let lines: Vec<&str> = text.split('\n').collect();
    let mut keep = lines.len();
    loop {
        keep = keep.saturating_sub(1);
        // Blank lines at the cut add nothing.
        while keep > 0 && lines[keep - 1].trim().is_empty() {
            keep -= 1;
        }
        let tail = more(lines.len() - keep);
        let mut out = lines[..keep].join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&tail);
        if js_len(&out) <= max || keep == 0 {
            return out;
        }
    }
}

const PROMPT_SENTINEL_TAGS: &[&[u8]] = &[
    b"untrusted_source",
    b"system",
    b"instructions",
    b"tool_output",
];

fn is_prompt_sentinel_at(content: &str, lt_pos: usize) -> bool {
    use crate::velum::unicode::is_invisible;
    let mut chars = content[lt_pos + 1..].chars();
    let mut next_ch = loop {
        match chars.next() {
            Some('<') => return false,
            Some(c) if is_invisible(c) || c.is_ascii_whitespace() => continue,
            other => break other,
        }
    };
    if next_ch == Some('/') {
        next_ch = loop {
            match chars.next() {
                Some('<') => return false,
                Some(c) if is_invisible(c) || c.is_ascii_whitespace() => continue,
                other => break other,
            }
        };
    }
    let mut buf = [0u8; 24];
    let mut len = 0usize;
    let mut cur = next_ch;
    while let Some(c) = cur {
        if c == '<' {
            return false;
        }
        if is_invisible(c) {
            cur = chars.next();
            continue;
        }
        if c.is_ascii_alphanumeric() || c == '_' {
            if len >= buf.len() {
                return false;
            }
            buf[len] = (c as u8).to_ascii_lowercase();
            len += 1;
            cur = chars.next();
        } else {
            break;
        }
    }
    let tag = &buf[..len];
    if !PROMPT_SENTINEL_TAGS.contains(&tag) {
        return false;
    }
    match cur {
        None => true,
        Some(c) => c == '>' || c == '/' || c.is_ascii_whitespace() || tag == b"untrusted_source",
    }
}

/// Defang embedded `<system>`, `</system>`, `<instructions>`, `</instructions>`,
/// `<untrusted_source`, and `</untrusted_source` sentinels (case-insensitive,
/// resilient to invisible-char splitting) by inserting U+200B after `<`.
pub fn defang_prompt_sentinels(content: &str) -> String {
    if !content.contains('<') {
        return content.to_string();
    }
    let bytes = content.as_bytes();
    let mut out = String::with_capacity(bytes.len() + 16);
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'<' && is_prompt_sentinel_at(content, i) {
            out.push_str(&content[last..=i]);
            if !content[i + 1..].starts_with('\u{200B}') {
                out.push('\u{200B}');
            }
            last = i + 1;
        }
    }
    if last == 0 {
        return content.to_string();
    }
    out.push_str(&content[last..]);
    out
}

/// Neutralize inline `stored-data` tag breakouts and defang outer prompt
/// sentinels (`<system>`, `<instructions>`, `<untrusted_source>`) without adding
/// outer `<stored-data>` wrapper lines (for single-line error/relay text).
pub fn neutralize_untrusted_inline(content: &str) -> String {
    let defanged = defang_prompt_sentinels(content);
    let fenced = crate::velum::fence::fence_stored_data(&defanged);
    fenced
        .strip_prefix("<stored-data>\n")
        .and_then(|s| s.strip_suffix("\n</stored-data>"))
        .unwrap_or(&fenced)
        .to_string()
}

/// Wrap `content` in Velum `<stored-data>` fences after defanging outer prompt
/// sentinels (`<system>`, `<instructions>`, `<untrusted_source>`).
pub fn fence_stored_data_defanged(content: &str) -> String {
    let defanged = defang_prompt_sentinels(content);
    crate::velum::fence::fence_stored_data(&defanged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_when_it_fits() {
        assert_eq!(fit("a  b\nc", 5), Fit::Whole("a b c".into()));
        assert_eq!(shown("short", 10, "x_get"), "short");
    }

    #[test]
    fn cut_at_the_last_sentence_or_clause_that_fits() {
        let s = "First sentence here. Second one; third clause goes on and on";
        assert_eq!(fit(s, 25), Fit::Cut("First sentence here.".into()));
        assert_eq!(
            fit(s, 40),
            Fit::Cut("First sentence here. Second one".into())
        );
        assert_eq!(
            shown(s, 40, "relatum_get"),
            "First sentence here. Second one (cut; relatum_get gives the rest)"
        );
        // A dot inside a number or a path is no sentence end.
        assert_eq!(fit("version 1.5 and src/a.rs and more words", 20), Fit::Out);
        assert_eq!(
            shown("one long clause with no end at all", 10, "hub_plan_get"),
            "(too long to show; hub_plan_get gives it)"
        );
    }

    #[test]
    fn a_cut_never_ends_inside_a_word() {
        let long = "word ".repeat(60);
        for max in [10, 37, 100, 199] {
            let s = summary(&long, max);
            assert!(s.chars().count() <= max, "{max}: {s}");
            assert!(s.ends_with("word…"), "{max}: {s}");
        }
        assert_eq!(summary("Done. And then a long tail of text", 12), "Done.");
        let one_word = "é".repeat(300);
        assert_eq!(summary(&one_word, 200).chars().count(), 200);
    }

    #[test]
    fn whole_lines_drop_from_the_end() {
        let text = "aaaa\nbbbb\n\ncccc\ndddd";
        let more = |n: usize| format!("({n} more)");
        assert_eq!(whole_lines(text, 100, &more), text);
        let out = whole_lines(text, 18, &more);
        assert_eq!(out, "aaaa\nbbbb\n(3 more)");
        assert!(out.chars().count() <= 18);
        assert_eq!(whole_lines(text, 3, &more), "(5 more)");
        // Claude Code counts UTF-16 units: an emoji is two.
        assert_eq!(js_len("a\u{1F600}"), 3);
        assert_eq!(whole_lines("\u{1F600}\u{1F600}\nb", 4, &more), "(2 more)");
    }
}
