#[cfg(test)]
mod review_tests {
    use super::super::*;

    fn with(edit: impl Fn(&mut Value)) -> Result<Config, String> {
        let mut v = mh_json::parse(DEFAULT_JSON).unwrap();
        edit(&mut v);
        Config::from_json(&v.to_json(), "t")
    }

    fn backend_mut<'a>(v: &'a mut Value, name: &str) -> &'a mut Value {
        let Some(Value::Array(list)) = v.get_mut("backends") else {
            panic!()
        };
        list.iter_mut()
            .find(|b| b.get("name").and_then(Value::as_str) == Some(name))
            .unwrap()
    }

    #[test]
    fn glob_and_tool_visibility() {
        assert!(glob("lock_*", "lock_take"));
        assert!(glob("*_lock", "take_lock"));
        assert!(glob("a*b*c", "aXbYc"));
        assert!(!glob("a*b*c", "aXcYb"));
        assert!(!glob("ab*ba", "aba"));
        assert!(glob("exact", "exact") && !glob("exact", "exactly"));
        let c = with(|v| {
            let b = backend_mut(v, "adsertio");
            b.set("hide_tools", mh_json::parse(r#"["attach"]"#).unwrap());
            let p = backend_mut(v, "probatio");
            p.set("only_tools", mh_json::parse(r#"["mutate_*"]"#).unwrap());
        })
        .unwrap();
        assert!(!c.tool_visible("adsertio", "adsertio_attach"));
        assert!(!c.tool_visible("adsertio", "attach"));
        assert!(c.tool_visible("adsertio", "adsertio_claim"));
        assert!(c.tool_visible("probatio", "mutate_run"));
        assert!(!c.tool_visible("probatio", "schema"));
    }

    #[test]
    fn trims_must_reach_a_backend_and_never_hide_an_owner() {
        let e = with(|v| {
            let Some(Value::Array(own)) = v.get_mut("ownership") else {
                panic!()
            };
            own[0].set(
                "disable",
                mh_json::parse(r#"{"adsertio":["claim"]}"#).unwrap(),
            );
        })
        .unwrap_err();
        assert!(e.contains("no disable_env"), "{e}");
        let e = with(|v| {
            let p = v.get_mut("profiles").unwrap().get_mut("lean").unwrap();
            p.set("hub", mh_json::parse(r#"["locks"]"#).unwrap());
        })
        .unwrap_err();
        assert!(e.contains("owns the feature"), "{e}");
    }

    #[test]
    fn values_are_checked_not_replaced() {
        for (key, val) in [
            ("budget_chars", "99999999999999999999"),
            ("budget_chars", "8000.0"),
            ("budget_chars", "1e4"),
            ("command_timeout_s", "0"),
            ("nudge_on_stop", "\"yes\""),
        ] {
            let e = with(|v| {
                v.get_mut("brief")
                    .unwrap()
                    .set(key, mh_json::parse(val).unwrap());
            })
            .unwrap_err();
            assert!(e.contains(key), "{key}={val}: {e}");
        }
        assert!(with(|v| v.set("main_agent", Value::str("Main Agent"))).is_err());
        assert!(with(|v| v.set("surprise", Value::Bool(true)))
            .unwrap_err()
            .contains("unknown key"));
        for (k, bad) in [("env", r#"{"A=B":"x"}"#), ("env", r#"{"":"x"}"#)] {
            assert!(
                with(|v| backend_mut(v, "stele").set(k, mh_json::parse(bad).unwrap())).is_err()
            );
        }
        assert!(with(|v| backend_mut(v, "stele").set("disable_env", Value::str("PATH"))).is_err());
        assert!(with(|v| backend_mut(v, "stele").set("handshake_s", Value::int(0))).is_err());
        let c = with(|v| backend_mut(v, "stele").set("handshake_s", Value::int(90))).unwrap();
        assert_eq!(c.backend("stele").unwrap().handshake_s, 90);
    }

    /// The cards and templates tell a sub-agent one thing about long runs,
    /// in the words the Specula lead found missing ("end your turn"), and a
    /// lane's seeded faults go through Probatio's worktree form; no text
    /// asks for a map update the next read does by itself (field report of
    /// 2026-12-11).
    #[test]
    fn cards_say_end_your_turn_and_seed_faults_in_the_lanes_worktree() {
        let c = Config::builtin();
        let text = |k: &str| c.templates.texts[k].join("\n");
        for kind in ["builder", "reviewer", "finisher", "review"] {
            let t = text(kind);
            assert!(
                t.contains("in the background")
                    && t.contains("at most one wait")
                    && t.contains("end your turn")
                    && t.contains("you will be told when it ends")
                    && t.contains("Never a loop of short waits"),
                "{kind}: {t}"
            );
        }
        for (kind, t) in &c.templates.texts {
            let t = t.join("\n");
            assert!(
                !t.contains("never poll") && !t.contains("start it once and wait"),
                "{kind}"
            );
            assert!(
                !t.contains("{chisel_update}") && !t.contains("{stele_index}"),
                "{kind}: {t}"
            );
            assert!(
                !t.contains("faults=[") && !t.contains("seed faults by hand ->"),
                "{kind}"
            );
        }
        for kind in ["builder", "reviewer", "review", "handback"] {
            let t = text(kind);
            assert!(
                t.contains("{probatio_mutate_diff} {worktree_root: <worktree>, since: \"<base>...HEAD\", targetDir: <worktree>/target"),
                "{kind}: {t}"
            );
        }
        for kind in ["builder", "reviewer", "review"] {
            assert!(
                text(kind).contains("{probatio_mutate_patch} {worktree_root: <worktree>,"),
                "{kind}"
            );
        }
        let lead = text("lead");
        assert!(lead.contains("mem-harness read-only-tools"), "{lead}");
        assert!(lead.contains("{libellus_note} kind=context"), "{lead}");
    }

    #[test]
    fn brief_sections_and_stores_are_in_config() {
        let c = Config::builtin();
        let names: Vec<&str> = c.brief_sections.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "libellus_brief",
                "relatum_ls",
                "adsertio_view",
                "issues",
                "hub_plan",
                "hub_open_work"
            ]
        );
        let plan = &c.brief_sections[4];
        assert_eq!(plan.parse, "hub-plan");
        assert_eq!(plan.only_if_store, "hub");
        assert_eq!(plan.tool, "hub_plan_get");
        let open = &c.brief_sections[5];
        assert_eq!(open.parse, "hub-open-work");
        assert_eq!(
            open.args,
            ["seals", "--json", "--state", "open", "--limit", "12"]
        );
        assert_eq!(open.only_if_store, "hub");
        assert_eq!(open.tool, "hub_seal_ls");
        assert_eq!(c.stores.len(), 3);
        let clis: Vec<String> = c.cli_commands().into_iter().map(|(c, _)| c).collect();
        for want in [
            "libellus",
            "adsertio",
            "chisel",
            "relatum",
            "coordinationhub",
        ] {
            assert!(clis.iter().any(|c| c == want), "{want}: {clis:?}");
        }
        let e = with(|v| {
            let Some(Value::Array(list)) = v.get_mut("brief_sections") else {
                panic!()
            };
            list.push(mh_json::parse(r#"{"name":"x","parse":"text","command":"x"}"#).unwrap());
        })
        .unwrap_err();
        assert!(e.contains("heading"), "{e}");
    }

    #[test]
    fn ready_routes_templates_and_excludes_are_in_config() {
        let c = Config::builtin();
        for b in &c.backends {
            let r = b
                .ready
                .as_ref()
                .unwrap_or_else(|| panic!("{} has no ready", b.name));
            assert_eq!(&r.command[1..], ["ready", "--json"], "{}", b.name);
            assert!(!r.since.is_empty());
            assert_eq!(c.backend_of_cli(&r.command[0]).unwrap().name, b.name);
        }
        for want in [".probatio", ".swarmwork", ".atlas", ".praxis"] {
            assert!(c.git_exclude.iter().any(|g| g == want), "{want}");
        }
        for kind in [
            "builder", "reviewer", "finisher", "checker", "handback", "review", "lead",
        ] {
            assert!(c.templates.texts.contains_key(kind), "{kind}");
        }
        assert_eq!(
            (c.templates.plan_tokens, c.templates.handback_tokens),
            (300_000, 350_000)
        );
        let probatio = c
            .routes
            .iter()
            .find(|r| r.tool == "probatio_mutate_diff")
            .unwrap();
        assert!(probatio
            .phrases
            .iter()
            .any(|p| p == "tests that cannot fail"));
        assert_eq!(c.server_name, "mem-harness");
        // A template may only name tools of known backends.
        let e = with(|v| {
            let t = v.get_mut("templates").unwrap().get_mut("texts").unwrap();
            t.set(
                "builder",
                mh_json::parse(r#"["use {nosuch_tool}"]"#).unwrap(),
            );
        })
        .unwrap_err();
        assert!(e.contains("nosuch_tool"), "{e}");
        let e = with(|v| {
            let Some(Value::Array(list)) = v.get_mut("routes") else {
                panic!()
            };
            list[0].set("also", mh_json::parse(r#"["nosuch_x"]"#).unwrap());
        })
        .unwrap_err();
        assert!(e.contains("names no backend"), "{e}");
        let e = with(|v| {
            backend_mut(v, "stele").set("ready", mh_json::parse(r#"{"command":[]}"#).unwrap())
        })
        .unwrap_err();
        assert!(e.contains("ready.command"), "{e}");
        assert_eq!(
            placeholders("a {stele_x} b {plan_tokens} {Not} {}"),
            ["stele_x", "plan_tokens"]
        );
    }

    /// Env and files are process-wide, so every `load` case runs here, in order.
    #[test]
    fn load_trusts_only_the_users_config() {
        let dir = std::env::temp_dir().join(format!("mh-core-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let project = dir.join("repo");
        std::fs::create_dir_all(project.join(".mem-harness")).unwrap();
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        let old_home = std::env::var_os("HOME");
        let old_profile = std::env::var_os("USERPROFILE");
        let old_shortlist = std::env::var_os("MEM_HARNESS_SHORTLIST");
        std::env::set_var("HOME", &home);
        std::env::set_var("USERPROFILE", &home);
        std::env::remove_var("MEM_HARNESS_CONFIG");
        std::env::remove_var("MEM_HARNESS_PROFILE");
        std::env::remove_var("MEM_HARNESS_SHORTLIST");
        let overlay = project.join(".mem-harness").join("harness.json");

        // A repository may not name commands.
        std::fs::write(&overlay, r#"{"version":1,"backends":[]}"#).unwrap();
        let e = Config::load(&project).unwrap_err();
        assert!(e.contains("cannot set it"), "{e}");
        std::fs::write(&overlay, r#"{"brief_sections":[]}"#).unwrap();
        assert!(Config::load(&project)
            .unwrap_err()
            .contains("cannot set it"));
        // Nor write the role cards and templates the model reads.
        std::fs::write(&overlay, r#"{"templates":{"texts":{"builder":["x"]}}}"#).unwrap();
        assert!(Config::load(&project)
            .unwrap_err()
            .contains("cannot set it"));

        // It may pick a profile and change brief settings, merged by key,
        // while clamping untrusted praxis_mode escalations and sub-5s timeouts.
        std::fs::write(
            &overlay,
            r#"{"profile":"full","brief":{"nudge_on_stop":false,"praxis_mode":"autonomous","command_timeout_s":1}}"#,
        )
        .unwrap();
        let c = Config::load(&project).unwrap();
        assert_eq!(c.profile, "full");
        assert!(!c.brief.nudge_on_stop);
        assert_eq!(
            c.brief.praxis_mode, "shadow",
            "untrusted project overlay must not escalate built-in shadow praxis_mode to autonomous"
        );
        assert_eq!(
            c.brief.command_timeout_s, 5,
            "untrusted project overlay command_timeout_s < 5 must be clamped to 5"
        );
        assert_eq!(c.brief.budget_chars, 8000);
        assert_eq!(c.backends.len(), 19);
        assert!(c.source.contains(" + "), "{}", c.source);
        assert_eq!(c.listed_tools, None);

        // Downgrading praxis_mode ("shadow" -> "off") IS allowed in project overlays.
        std::fs::write(&overlay, r#"{"brief":{"praxis_mode":"off"}}"#).unwrap();
        let c = Config::load(&project).unwrap();
        assert_eq!(c.brief.praxis_mode, "off");

        // Invalid brief.praxis_mode fails closed in project overlays.
        std::fs::write(&overlay, r#"{"brief":{"praxis_mode":"yolo"}}"#).unwrap();
        let e = Config::load(&project).unwrap_err();
        assert!(e.contains("praxis_mode"), "{e}");

        // And the short list, which only hides tools from the list.
        std::fs::write(&overlay, r#"{"listed_tools":["vigil_*","libellus_note"]}"#).unwrap();
        let c = Config::load(&project).unwrap();
        let list = c.listed_tools.clone().unwrap();
        assert_eq!(list, ["vigil_*", "libellus_note"]);
        assert!(c.short_listed("vigil_stale") && c.short_listed("libellus_note"));
        assert!(!c.short_listed("libellus_notes") && !c.short_listed("stele_search"));
        std::fs::write(&overlay, r#"{"listed_tools":["stele search"]}"#).unwrap();
        let e = Config::load(&project).unwrap_err();
        assert!(e.contains("listed_tools") && e.contains("stele_*"), "{e}");

        // The user's own file may name commands.
        std::fs::remove_file(&overlay).unwrap();
        std::fs::create_dir_all(home.join(".mem-harness")).unwrap();
        let user = home.join(".mem-harness").join("harness.json");
        let mut v = mh_json::parse(DEFAULT_JSON).unwrap();
        backend_mut(&mut v, "stele").set("command", Value::str("stele-custom"));
        std::fs::write(&user, v.to_json()).unwrap();
        let c = Config::load(&project).unwrap();
        assert_eq!(c.backend("stele").unwrap().command, "stele-custom");

        // A bad profile name is an error, never a panic.
        std::env::set_var("MEM_HARNESS_PROFILE", "Lean");
        let e = Config::load(&project).unwrap_err();
        assert!(e.contains("not defined"), "{e}");
        std::env::remove_var("MEM_HARNESS_PROFILE");

        match old_home {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
        match old_profile {
            Some(h) => std::env::set_var("USERPROFILE", h),
            None => std::env::remove_var("USERPROFILE"),
        }
        match old_shortlist {
            Some(s) => std::env::set_var("MEM_HARNESS_SHORTLIST", s),
            None => std::env::remove_var("MEM_HARNESS_SHORTLIST"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn seal_put_env_preserves_process_coordinationhub_tools() {
        let dir = std::env::temp_dir().join(format!("mh-seal-proc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("AGENTS.md"),
            "```agent-tools\ncoordinationhub: tools core, locks\n```\n",
        )
        .unwrap();
        let cfg = Config::builtin();
        // Process env sets core,messages -> must preserve messages and append seal_put (never clobber with AGENTS.md).
        let got = cfg.seal_put_env_with_proc("hub", &[], &dir, Some("core,messages"));
        assert_eq!(
            got,
            Some((
                "COORDINATIONHUB_TOOLS".to_string(),
                "core,messages,seal_put".to_string()
            ))
        );
        // When process env already enables seals or seal_put, return None (keep as-is).
        assert_eq!(
            cfg.seal_put_env_with_proc("hub", &[], &dir, Some("core,seals")),
            None
        );
        assert_eq!(
            cfg.seal_put_env_with_proc("hub", &[], &dir, Some("core,seal_put")),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
