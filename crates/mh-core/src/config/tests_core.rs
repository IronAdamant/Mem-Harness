#[cfg(test)]
mod tests {
    use super::super::*;

    #[test]
    fn builtin_is_valid_and_has_nineteen_backends() {
        let c = Config::builtin();
        assert_eq!(c.backends.len(), 19);
        assert_eq!(c.ownership.len(), 18);
        assert_eq!(c.brief.praxis_mode, "shadow");
        assert_eq!(c.idle_reap_s, 600);
        for (name, feature) in [
            ("certum", "formal-verification"),
            ("limes", "tcb-axiom-ledger"),
            ("bilanx", "differential-fuzz-oracle"),
            ("fabrica", "toolchain-provisioning"),
            ("legatus", "cross-model-dispatch"),
        ] {
            assert!(c.backend(name).is_some(), "missing backend {name}");
            assert!(
                c.ownership
                    .iter()
                    .any(|o| o.feature == feature && o.owner == name),
                "missing ownership {feature} -> {name}"
            );
        }
        // Sigillum: stateless, no store, no switch, no owned feature; its
        // tools keep one prefix (sigillum_verify, not sigillum_sigillum_verify).
        let s = c.backend("sigillum").unwrap();
        assert!(s.storage.is_none());
        assert_eq!(s.disable_env, "");
        assert_eq!(
            c.exposed_name("sigillum", "sigillum_verify"),
            "sigillum_verify"
        );
        assert_eq!(
            s.ready.as_ref().unwrap().command,
            ["sigillum", "ready", "--json"]
        );
        assert!(!c.ownership.iter().any(|o| o.owner == "sigillum"));
        assert!(c.routes.iter().any(|r| r.tool == "sigillum_verify"));
        // Vigil: its state folder is its own, outside any repository and
        // shared across projects, so no storage setting; tools keep one
        // prefix (vigil_stale); it owns no feature (the quiet-agent
        // heartbeat watches agents, Vigil watches processes).
        let v = c.backend("vigil").unwrap();
        assert!(v.storage.is_none());
        assert_eq!(v.disable_env, "");
        assert_eq!(c.exposed_name("vigil", "vigil_stale"), "vigil_stale");
        assert_eq!(
            v.ready.as_ref().unwrap().command,
            ["vigil", "ready", "--json"]
        );
        assert!(!c.ownership.iter().any(|o| o.owner == "vigil"));
        assert!(c.routes.iter().any(|r| r.tool == "vigil_stale"));
        // Mnema (#12): global cross-project store (~/.mnema), owns cross-project-semantic-memory.
        let m = c.backend("mnema").unwrap();
        assert!(m.storage.is_none());
        assert_eq!(m.disable_env, "");
        assert_eq!(c.exposed_name("mnema", "mnema_recall"), "mnema_recall");
        assert_eq!(
            m.ready.as_ref().unwrap().command,
            ["mnema", "ready", "--json"]
        );
        assert!(c
            .ownership
            .iter()
            .any(|o| o.feature == "cross-project-semantic-memory" && o.owner == "mnema"));
        assert!(c.routes.iter().any(|r| r.tool == "mnema_recall"));
        // Atlas (#13): externalized cache store (ATLAS_DIR), owns macro-architecture-graph.
        let a = c.backend("atlas").unwrap();
        let a_st = a.storage.as_ref().unwrap();
        assert_eq!(a_st.kind, crate::storage::Kind::Cache);
        assert_eq!(a_st.env, "ATLAS_DIR");
        assert!(a
            .env
            .iter()
            .any(|(k, v)| k == "ATLAS_MEM_HARNESS_MODE" && v == "1"));
        assert_eq!(
            c.exposed_name("atlas", "atlas_query_subgraph"),
            "atlas_query_subgraph"
        );
        assert_eq!(
            a.ready.as_ref().unwrap().command,
            ["atlas", "ready", "--json"]
        );
        assert!(c
            .ownership
            .iter()
            .any(|o| o.feature == "macro-architecture-graph" && o.owner == "atlas"));
        assert!(c.routes.iter().any(|r| r.tool == "atlas_query_subgraph"));
        // Praxis (#14): externalized data store (PRAXIS_DIR), owns rsi-lesson-lifecycle.
        let p = c.backend("praxis").unwrap();
        let p_st = p.storage.as_ref().unwrap();
        assert_eq!(p_st.kind, crate::storage::Kind::Data);
        assert_eq!(p_st.env, "PRAXIS_DIR");
        assert_eq!(p.disable_env, "PRAXIS_DISABLE");
        assert_eq!(c.exposed_name("praxis", "praxis_select"), "praxis_select");
        assert_eq!(
            p.ready.as_ref().unwrap().command,
            ["praxis", "ready", "--json"]
        );
        assert!(c
            .ownership
            .iter()
            .any(|o| o.feature == "rsi-lesson-lifecycle" && o.owner == "praxis"));
        assert!(c.routes.iter().any(|r| r.tool == "praxis_select"));
    }

    /// A field report: the short list gave five places to nearly empty
    /// stores and left out the tools the brief's own fixes named. The
    /// curated list now adds what the project used (twice or more, most
    /// first) and every tool a fix line names.
    #[test]
    fn the_curated_list_adds_tools_by_use_and_by_fix_line() {
        let c = Config::builtin();
        let h = std::env::temp_dir().join(format!("mh-core-curated-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&h);
        assert!(curated_extras(&c, &h).is_empty());
        let session = |id: &str, tools: &[(&str, u64)]| crate::usage::Session {
            id: id.into(),
            started_at: String::new(),
            updated_at: String::new(),
            ended: true,
            backends: vec![crate::usage::BackendUse {
                name: "x".into(),
                calls: 0,
                errors: 0,
                tools: tools.iter().map(|(t, n)| (t.to_string(), *n)).collect(),
            }],
        };
        let dir = crate::usage::dir(&h);
        crate::usage::save(
            &dir,
            &session(
                "100-1",
                &[
                    ("libellus_plan", 5),
                    ("relatum_get", 170),
                    ("chisel_coupling", 1),
                ],
            ),
        )
        .unwrap();
        crate::usage::save(
            &dir,
            &session("200-1", &[("mnema_recall", 3), ("nosuch", 9)]),
        )
        .unwrap();
        std::fs::write(
            h.join("ready.json"),
            r#"{"at":1,"backends":[{"backend":"atlas","fix":"call atlas_build (any atlas read tool also starts the build)"},{"backend":"wikifier","fix":"wikifier_update_maps {\"add_uncovered\":true}"},{"backend":"stele","fix":null}]}"#,
        )
        .unwrap();
        assert_eq!(
            curated_extras(&c, &h),
            [
                "libellus_plan",
                "mnema_recall",
                "atlas_build",
                "wikifier_update_maps"
            ]
        );
        let _ = std::fs::remove_dir_all(&h);
    }

    /// A field report: "fed 0, sealed 0, failed 43 ... the hub has no
    /// seal_put" with a hub that has it. The project's AGENTS.md gave the
    /// hub an allow-list without the seals group. The hub now starts with
    /// that list plus seal_put; nothing else changes.
    #[test]
    fn the_hub_gets_seal_put_when_the_projects_allow_list_leaves_it_out() {
        let dir = std::env::temp_dir().join(format!("mh-core-sealenv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let c = Config::builtin();
        let hub = c.backend("hub").unwrap().clone();
        let tools_var = |root: &Path| {
            c.launch(&hub, root)
                .1
                .into_iter()
                .find(|(k, _)| k == SEAL_HUB_TOOLS_ENV)
                .map(|(_, v)| v)
        };
        // No AGENTS.md: the hub decides alone.
        assert_eq!(tools_var(&dir), None);
        std::fs::write(
            dir.join("AGENTS.md"),
            "# P\n\n```agent-tools\ncoordinationhub: tools core, locks, tasks, messages, agents\n```\n",
        )
        .unwrap();
        assert_eq!(
            tools_var(&dir).as_deref(),
            Some("core,locks,tasks,messages,agents,seal_put")
        );
        // A list with the group, or no allow-list at all: nothing added.
        std::fs::write(
            dir.join("AGENTS.md"),
            "```agent-tools\ncoordinationhub: tools core, seals\n```\n",
        )
        .unwrap();
        assert_eq!(tools_var(&dir), None);
        std::fs::write(
            dir.join("AGENTS.md"),
            "```agent-tools\ncoordinationhub: disable spawn\n```\n",
        )
        .unwrap();
        assert_eq!(tools_var(&dir), None);
        // Other backends never get it.
        let rel = c.backend("relatum").unwrap().clone();
        assert!(c
            .launch(&rel, &dir)
            .1
            .iter()
            .all(|(k, _)| k != SEAL_HUB_TOOLS_ENV));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_env_is_computed_from_the_table() {
        let c = Config::builtin();
        let env = c.backend_env("stele");
        let v = env
            .iter()
            .find(|(k, _)| k == "STELE_DISABLE")
            .map(|(_, v)| v.as_str());
        // Backend trims, then the active profile's, then ownership's.
        assert_eq!(v, Some("embeddings,locks,messages,notes,kv"));
        assert!(env
            .iter()
            .any(|(k, v)| k == "STELE_MCP_MODE" && v == "lite"));
        let hub = c.disabled_in("hub");
        assert_eq!(hub.first().map(String::as_str), Some("diagnostics"));
        assert_eq!(&hub[hub.len() - 2..], ["tasks", "spawn"]);
        // Adsertio has no disable variable and nothing to hide.
        assert!(c.backend_env("adsertio").is_empty());
        // An owner is never disabled for its own feature.
        assert!(!c
            .disabled_in("relatum")
            .iter()
            .any(|s| s.contains("constraint")));
    }

    #[test]
    fn exposed_names_strip_the_backend_prefix() {
        let c = Config::builtin();
        assert_eq!(c.exposed_name("relatum", "relatum_get"), "relatum_get");
        assert_eq!(c.exposed_name("hub", "acquire_lock"), "hub_acquire_lock");
        assert_eq!(c.exposed_name("chisel", "job_status"), "chisel_job_status");
    }

    #[test]
    fn rejects_two_owners_and_self_disable() {
        let two = DEFAULT_JSON.replacen("\"feature\": \"messages\"", "\"feature\": \"locks\"", 1);
        assert!(Config::from_json(&two, "t")
            .unwrap_err()
            .contains("two owners"));
        let selfdis = DEFAULT_JSON.replacen(
            "\"disable\": { \"stele\": [\"messages\"] }",
            "\"disable\": { \"hub\": [\"messages\"] }",
            1,
        );
        let e = Config::from_json(&selfdis, "t").unwrap_err();
        assert!(e.contains("owns the feature"), "{e}");
    }
}

#[cfg(test)]
mod profile_tests {
    use super::super::*;

    #[test]
    fn lean_is_default_and_full_turns_trims_off() {
        let lean = Config::builtin();
        assert_eq!(lean.profile, "lean");
        assert!(lean
            .disabled_in("stele")
            .contains(&"embeddings".to_string()));
        assert!(lean
            .disabled_in("chisel")
            .contains(&"start_job".to_string()));
        assert!(!lean
            .disabled_in("chisel")
            .contains(&"job_status".to_string()));
        let full_json = DEFAULT_JSON.replacen("\"profile\": \"lean\"", "\"profile\": \"full\"", 1);
        let full = Config::from_json(&full_json, "t").unwrap();
        assert!(!full
            .disabled_in("stele")
            .contains(&"embeddings".to_string()));
        // Ownership trims stay on in every profile.
        assert!(full.disabled_in("stele").contains(&"locks".to_string()));
    }

    #[test]
    fn unknown_profile_is_an_error() {
        let bad = DEFAULT_JSON.replacen("\"profile\": \"lean\"", "\"profile\": \"tiny\"", 1);
        assert!(Config::from_json(&bad, "t")
            .unwrap_err()
            .contains("not defined"));
    }
}
