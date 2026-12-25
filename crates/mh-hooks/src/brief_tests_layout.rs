use super::*;

fn sec(w: usize, tool: &str, n: usize) -> Section {
    let mut lines = vec![format!("## {tool}")];
    lines.extend((0..n).map(|i| format!("- {tool} line {i} with some padding text")));
    Section::new(w, tool, lines)
}

fn all(n: [usize; 4]) -> Vec<Section> {
    vec![
        sec(50, "libellus_brief", n[0]),
        sec(20, "relatum_ls", n[1]).with_facts(n[1] > 0),
        sec(20, "adsertio_view", n[2]).with_facts(n[2] > 0),
        sec(10, "issues", n[3]),
    ]
}

#[test]
fn fits_untouched() {
    let s = all([3, 3, 3, 3]);
    let out = assemble("main", &s, 10_000);
    assert!(out.starts_with("# Mem-Harness brief for main\n\n"));
    assert!(out.ends_with(FOOTER));
    assert!(!out.contains("trimmed"));
    assert!(out.contains("- issues line 2"));
}

#[test]
fn budget_respected_and_priorities() {
    let s = all([100, 100, 100, 100]);
    for budget in [400, 800, 1500, 3000] {
        let out = assemble("main", &s, budget);
        assert!(
            out.chars().count() <= budget,
            "{} > {budget}",
            out.chars().count()
        );
    }
    let out = assemble("main", &s, 3000);
    let count = |t: &str| out.matches(&format!("- {t} line")).count();
    assert!(
        count("libellus_brief") > count("relatum_ls"),
        "libellus gets most"
    );
    assert!(count("relatum_ls") >= count("issues"));
    assert!(count("issues") > 0);
    for t in ["libellus_brief", "relatum_ls", "adsertio_view", "issues"] {
        assert!(
            out.contains(&format!("- (trimmed; call {t} for the rest)")),
            "{t}"
        );
    }
    // Libellus is about half of the space.
    let share = count("libellus_brief") as f64 * 40.0 / 3000.0;
    assert!(share > 0.35 && share < 0.55, "{share}");
}

#[test]
fn unused_share_flows_to_others() {
    let mut s = all([100, 0, 0, 0]);
    s.truncate(1);
    let out = assemble("main", &s, 3000);
    assert!(out.chars().count() <= 3000);
    assert!(
        out.chars().count() > 2500,
        "libellus should take the whole budget"
    );
    assert!(!out.contains("## relatum_ls"));
}

#[test]
fn small_sections_stay_whole_when_big_ones_trim() {
    let s = all([200, 2, 2, 2]);
    let out = assemble("main", &s, 2000);
    assert!(out.contains("- issues line 1"));
    assert!(out.contains("- relatum_ls line 1"));
    assert!(!out.contains("call issues"));
    assert!(out.contains("call libellus_brief"));
}

/// Libellus 1.9's brief (state line as its 1.9.0 build writes it, then
/// project lines and old questions): at any budget the brief shows the
/// state line whole under its heading or shows neither, and once the
/// floors fit it shows the state line first.
#[test]
fn the_state_line_is_never_cut_from_its_heading() {
    let state = "- none current: the last state note, state-two, was retired by a later note (2h old). Read it with libellus_get --id state-two; write a fresh state with libellus_note --kind context.";
    let mut lines: Vec<String> = [
        "# Libellus brief for main",
        "",
        "## Current state",
        state,
        "",
        "## Board",
        "- project order-1211: the order of 2026-12-11, 4 open (2h)",
        "- project order-1204: the order of 2026-12-04, 11 open (7d, possibly stale: no change for 3d or more, not shown as work)",
        "",
        "## Open questions (2 fresh, 40 over 3d)",
    ]
    .iter()
    .map(|l| l.to_string())
    .collect();
    lines.extend((0..60).map(|i| {
        format!("- q{i}: an open question with enough words to take room (5d) [lane l{i}]")
    }));
    assert_eq!(libellus_head(&lines), 4);
    let lib = Section::new(50, "libellus_brief", lines).with_head(4);
    let mut secs = vec![lib];
    secs.extend(all([0, 100, 100, 100]).into_iter().skip(1));
    let mut shown = 0;
    for budget in (300..4000).step_by(7) {
        let out = assemble("main", &secs, budget);
        assert!(out.chars().count() <= budget.max(200), "{budget}");
        if out.contains("## Current state") {
            assert!(
                out.contains(&format!("## Current state\n{state}\n")),
                "budget {budget}: the heading without its state line:\n{out}"
            );
            shown += 1;
        }
    }
    assert!(shown > 400, "{shown}");
    // Floors fit: the state line is there.
    assert!(assemble("main", &secs, 1500).contains(state));
    // No Current state section: the head is the first line.
    assert_eq!(libellus_head(&["- libellus: failed".to_string()]), 1);
}

#[test]
fn empty_sections_are_skipped() {
    let s = vec![
        Section::new(50, "libellus_brief", vec![]),
        Section::new(20, "x", vec!["  ".into()]),
        sec(10, "issues", 1),
    ];
    let out = assemble("a", &s, 1000);
    assert_eq!(out.matches("\n\n").count(), 1, "{out}");
    assert!(out.contains("## issues"));
}

#[test]
fn tiny_budget_drops_sections() {
    let out = assemble("main", &all([5, 5, 5, 5]), 10);
    assert!(!out.contains("##"));
    assert!(out.contains("hold none of this brief's sections"), "{out}");
    assert!(!out.contains(FOOTER), "no rule or verdict is shown");
}

/// Field report 2026-12-11 (F7): the footer about verdicts and rules
/// was printed with none above it, and a small budget left the brief's
/// heading with nothing under it.
#[test]
fn the_footer_needs_a_rule_or_verdict_and_the_heading_is_never_alone() {
    let plain = vec![sec(50, "libellus_brief", 3), sec(5, "harness_status", 2)];
    let out = assemble("main", &plain, 8000);
    assert!(!out.contains(FOOTER), "{out}");
    assert!(
        out.ends_with("- harness_status line 1 with some padding text"),
        "{out}"
    );
    let mut with = plain.clone();
    with.push(sec(20, "relatum_ls", 2).with_facts(true));
    assert!(assemble("main", &with, 8000).ends_with(FOOTER));
    // A rule section trimmed to its heading and marker shows no rule.
    let out = assemble("main", &with, 330);
    if !out.contains("- relatum_ls line") {
        assert!(!out.contains(FOOTER), "{out}");
    }
    // No section at all: nothing, not a heading.
    assert_eq!(assemble("main", &[], 600), "");
    assert_eq!(
        assemble("main", &[Section::new(5, "x", vec![" ".into()])], 600),
        ""
    );
    // Every budget: the heading always has a line under it.
    for budget in (0..1200).step_by(3) {
        let out = assemble("main", &all([30, 3, 3, 3]), budget);
        let mut lines = out.lines();
        assert_eq!(lines.next(), Some("# Mem-Harness brief for main"));
        assert!(
            lines.any(|l| !l.trim().is_empty()),
            "budget {budget}: heading alone:\n{out}"
        );
    }
}

/// A store as a session sees it: setup lines, a Libellus brief (state,
/// board, questions), Relatum rules, Adsertio claims, Chisel issues.
fn full_store() -> Vec<Section> {
    let lines = |head: &str, n: usize, what: &str| -> Vec<String> {
        let mut v = vec![head.to_string()];
        v.extend((0..n).map(|i| format!("- {what} {i}: a line with enough words to take room")));
        v
    };
    let mut lib: Vec<String> = [
        "# Libellus brief for main",
        "",
        "## Current state",
        "- state/main-two: the state note, written 1h ago, says what is half done and what is next",
        "",
        "## Board",
    ]
    .iter()
    .map(|l| l.to_string())
    .collect();
    lib.extend((0..4).map(|i| format!("- project order-{i}: the order of the day, {i} open (2h)")));
    lib.push(String::new());
    lib.push("## Open questions (9 fresh)".to_string());
    lib.extend(
        (0..9).map(|i| format!("- q{i}: an open question with enough words (5d) [lane l{i}]")),
    );
    vec![
        Section::new(5, "harness_status", lines("## Setup", 4, "setup")),
        Section::new(50, "libellus_brief", lib).with_head(4),
        Section::new(20, "relatum_get", lines("## Rules (Relatum)", 8, "rule")).with_facts(true),
        Section::new(
            20,
            "adsertio_view",
            lines("## Claims unverified or refuted", 5, "claim"),
        )
        .with_facts(true),
        Section::new(
            10,
            "chisel_issues",
            lines("## Open test issues", 3, "issue"),
        ),
    ]
}

/// The shape rule, read off the text alone: no heading is followed by
/// the end or by another heading (only the brief's own `#` title may
/// stand over a `##` section), and a `(trimmed; call T ...)` pointer
/// has a heading of T's section above it, unless the line names its
/// section itself (`(trimmed: "Claims ..." not shown; ...)`).
fn shape_faults(out: &str, secs: &[Section]) -> Vec<String> {
    let lines: Vec<&str> = out.lines().collect();
    let mut faults = Vec::new();
    let mut above: Option<&str> = None;
    for (i, l) in lines.iter().enumerate() {
        if is_heading(l) {
            let next = lines[i + 1..].iter().find(|n| !n.trim().is_empty());
            match next {
                None => faults.push(format!("{l:?} ends the brief")),
                Some(n) if is_heading(n) && !(l.starts_with("# ") && n.starts_with("## ")) => {
                    faults.push(format!("{l:?} is followed by the heading {n:?}"))
                }
                _ => {}
            }
            above = Some(l);
        }
        if let Some(tool) = l
            .strip_prefix("- (trimmed; call ")
            .and_then(|r| r.strip_suffix(" for the rest)"))
        {
            let owns = |h: &str| {
                secs.iter()
                    .any(|s| s.tool == tool && s.lines.iter().any(|x| x == h))
            };
            if !above.is_some_and(owns) {
                faults.push(format!("{l:?} stands under {above:?}"));
            }
        }
    }
    faults
}

/// Re-run of the combined test (N1): at budgets of 500 and 600 the
/// brief's heading had nothing under it (Setup dropped, the Libellus
/// section's own `#` heading next), and a bare "(trimmed; ...)" sat
/// under the rules without the "## Claims" heading it belonged to.
#[test]
fn no_budget_leaves_a_heading_alone_or_a_pointer_under_the_wrong_one() {
    let secs = full_store();
    let mut cut = 0;
    for budget in (200..=2000).step_by(50).chain((150..2600).step_by(7)) {
        let out = assemble("main", &secs, budget);
        let faults = shape_faults(&out, &secs);
        assert!(faults.is_empty(), "budget {budget}: {faults:?}\n{out}");
        cut += out.contains("(trimmed") as usize;
    }
    assert!(cut > 100, "the sweep must cut: {cut}");
    // The two reported budgets, by name.
    for budget in [500, 600] {
        let out = assemble("main", &secs, budget);
        assert!(
            out.starts_with("# Mem-Harness brief for main\n\n## Setup\n"),
            "{budget}: {out}"
        );
    }
    let out = assemble("main", &secs, 500);
    assert!(
        !out.contains("\n- (trimmed; call adsertio_view")
            || out.contains("## Claims unverified or refuted\n- (trimmed; call adsertio_view"),
        "{out}"
    );
    // Budgets 0 to 200 keep the brief's shape too.
    for budget in 0..200 {
        let out = assemble("main", &secs, budget);
        let faults = shape_faults(&out, &secs);
        assert!(faults.is_empty(), "budget {budget}: {faults:?}\n{out}");
    }
}
