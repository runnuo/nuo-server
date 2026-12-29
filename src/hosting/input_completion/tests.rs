use super::*;

fn catalog() -> CommandCatalog {
    crate::composition::startup::command_catalog(&[(
        "/project-check".into(),
        "Check project".into(),
    )])
}

#[tokio::test]
async fn slash_matching_and_intent_are_backend_owned() {
    let engine = InputCompletionEngine::new(catalog(), PathBuf::from("."));
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(7, "/mod".into(), 4).await
    else {
        panic!("unexpected response")
    };
    assert!(items.iter().any(|item| item.label == "/models"));

    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(8, "/switch".into(), 7).await
    else {
        panic!("unexpected response")
    };
    assert_eq!(
        items.first().map(|item| item.label.as_str()),
        Some("/models")
    );
}

#[tokio::test]
async fn slash_subcommand_options_expand_and_filter() {
    let engine = InputCompletionEngine::new(catalog(), PathBuf::from("."));

    // Retired command has no completion surface.
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(10, "/extensions ".into(), 12).await
    else {
        panic!("unexpected response")
    };
    assert!(items.is_empty());

    // A live command with a closed subcommand grammar expands each verb with its own
    // introduction, not the parent summary. `/trust` used to be the exemplar here; it is a
    // palette surface now, so `/permissions` carries the same shape.
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(12, "/permissions ".into(), 13).await
    else {
        panic!("unexpected response")
    };
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(
        labels.contains(&"/permissions clear"),
        "the verb grammar must expand, got {labels:?}"
    );
    for item in &items {
        assert_ne!(
            item.description, "(via '') ",
            "subcommand rows must carry their own summary"
        );
    }
}

/// `[INV-CMD-14]`/the retired trust grammar offers nothing.
#[tokio::test]
async fn retired_trust_grammar_has_no_completion_surface() {
    let engine = InputCompletionEngine::new(catalog(), PathBuf::from("."));
    for input in ["/trust ", "/trust mcp", "/untrust "] {
        let AgentResponse::ComposerCompletions { items, .. } =
            engine.complete(20, input.into(), input.len()).await
        else {
            panic!("unexpected response")
        };
        assert!(
            !items
                .iter()
                .any(|i| i.label.starts_with("/trust") || i.label.starts_with("/untrust")),
            "{input} offered {items:?}"
        );
    }
}

#[tokio::test]
async fn slash_aliases_are_first_class_candidates() {
    let engine = InputCompletionEngine::new(catalog(), PathBuf::from("."));

    // Typing `/unconfin` surfaces the alias `/unconfined` under its own label (the user's
    // spelling is preserved in the menu), but accepting it commits the canonical
    // `/confinement`: `insert_text` is the target and `alias_of` marks the row so frontends
    // render it distinctly.
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(20, "/unconfin".into(), 9).await
    else {
        panic!("unexpected response")
    };
    let alias_row = items
        .iter()
        .find(|i| i.label == "/unconfined")
        .expect("alias /unconfined surfaces for prefix /unconfin");
    assert_eq!(alias_row.kind, InputCompletionKind::SlashAlias);
    assert_eq!(alias_row.insert_text, "/confinement");
    assert_eq!(alias_row.alias_of.as_deref(), Some("/confinement"));
    assert_eq!(
        alias_row.description,
        "Toggle workspace filesystem confinement (confine file tools to workspace)",
        "description is the target's plain summary — no inline (alias …) prose"
    );
    // The flyout doc is the target's spec.
    assert_eq!(
        alias_row.command.as_ref().map(|spec| spec.name.as_str()),
        Some("/confinement")
    );

    // Exact alias input behaves identically: the row stays the alias label, the committed
    // edit is the canonical target.
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(21, "/jail".into(), 5).await
    else {
        panic!("unexpected response")
    };
    let row = items
        .iter()
        .find(|i| i.label == "/jail")
        .expect("alias row persists at exact match");
    assert_eq!(row.kind, InputCompletionKind::SlashAlias);
    assert_eq!(row.insert_text, "/confinement");
    assert_eq!(row.alias_of.as_deref(), Some("/confinement"));
}

/// `[INV-CMD-14]`: the retired spellings must not surface as completion rows.
///
/// An alias row is an *advertisement*: it says "accepting this commits that command". A
/// retired name offered in the popup is worse than an absent one, because the popup is the
/// only place a user learns the vocabulary by accident.
#[tokio::test]
async fn retired_spellings_are_not_offered_by_completion() {
    let engine = InputCompletionEngine::new(catalog(), PathBuf::from("."));
    for (input, cursor) in [("/resum", 6), ("/new", 4), ("/exit", 5), ("/session", 8)] {
        let AgentResponse::ComposerCompletions { items, .. } =
            engine.complete(30, input.into(), cursor).await
        else {
            panic!("unexpected response")
        };
        for retired in [
            "/resume",
            "/session",
            "/sessions",
            "/new",
            "/thread",
            "/exit",
        ] {
            assert!(
                !items.iter().any(|i| i.label == retired),
                "{retired} is retired but completion offers it for `{input}`"
            );
        }
    }
}

#[tokio::test]
async fn slash_subcommands_have_own_introductions_and_stop_at_depth_two() {
    let engine = InputCompletionEngine::new(catalog(), PathBuf::from("."));

    // After a declared parent + space, verbs complete with their own copy.
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(30, "/permissions ".into(), 13).await
    else {
        panic!("unexpected response")
    };
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["/permissions clear"]);
    for item in &items {
        assert_ne!(
            item.description, "Show or clear always-allowed tool rules",
            "verb rows must not parrot the parent summary"
        );
    }
    let clear = items
        .iter()
        .find(|i| i.label == "/permissions clear")
        .unwrap();
    assert!(clear.description.to_lowercase().contains("clear"));
    // Insert restores the typed parent exactly and appends the verb.
    assert_eq!(clear.insert_text, "/permissions clear");

    // Prefix filter on the verb token.
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(31, "/permissions c".into(), 11).await
    else {
        panic!("unexpected response")
    };
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["/permissions"]);

    // Subcommand matching and filtering for declared subcommands
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(32, "/auto-approve o".into(), 15).await
    else {
        panic!("unexpected response")
    };
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, vec!["/auto-approve on", "/auto-approve off"]);
}

#[test]
fn expand_usage_options_handles_bracketed_and_raw_pipes() {
    assert_eq!(
        expand_usage_options("/trust [all|mcp|skills|status|revoke]"),
        vec![
            "/trust all",
            "/trust mcp",
            "/trust skills",
            "/trust status",
            "/trust revoke"
        ]
    );
    assert_eq!(
        expand_usage_options("/trace [on|off]"),
        vec!["/trace on", "/trace off"]
    );
    assert_eq!(
        expand_usage_options("/trace on|off"),
        vec!["/trace on", "/trace off"]
    );
    assert_eq!(
        expand_usage_options("/repeat cancel <id>"),
        vec!["/repeat cancel"]
    );
    assert_eq!(
        expand_usage_options("/repeat <cron> <prompt>"),
        Vec::<String>::new()
    );
    assert_eq!(expand_usage_options("/init [path]"), Vec::<String>::new());
    assert_eq!(expand_usage_options("/models"), Vec::<String>::new());
}

#[tokio::test]
async fn project_paths_are_resolved_by_the_server() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/main.rs"), "fn main() {}").unwrap();
    let engine = InputCompletionEngine::new(catalog(), temp.path().to_path_buf());
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(1, "look @file:main".into(), 15).await
    else {
        panic!("unexpected response")
    };
    assert!(
        items
            .iter()
            .any(|item| item.label == "@file:src/main.rs"
                && item.insert_text == "@file:src/main.rs ")
    );
}

#[test]
fn project_scan_honors_gitignore_in_process() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join(".gitignore"), "target/\n").unwrap();
    std::fs::create_dir_all(temp.path().join("target/debug")).unwrap();
    std::fs::write(temp.path().join("target/debug/artifact"), "junk").unwrap();
    std::fs::create_dir(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/main.rs"), "fn main() {}").unwrap();
    let paths = scan_project_files(temp.path());
    assert!(paths.iter().any(|path| path == "src/main.rs"));
    assert!(paths.iter().any(|path| path == "src/"));
    assert!(paths.iter().all(|path| !path.starts_with("target/")));
}

#[tokio::test]
async fn skill_completions_trigger_inline_anywhere() {
    let temp = tempfile::tempdir().unwrap();
    let registry = nuo_skills::SkillRegistry::empty();
    let skill: nuo_skills::Skill = serde_json::from_value(serde_json::json!({
        "name": "skill-creator",
        "description": "Create and optimize nuo skills",
        "scope": "User",
        "source": "/skills/skill-creator/SKILL.md",
        "root": ".",
        "content": "",
        "version": null,
        "policy": { "allow_implicit_invocation": true }
    }))
    .unwrap();
    let mut explicit = skill.clone();
    explicit.name = "tool-only".into();
    explicit.policy.allow_implicit_invocation = false;
    let mut invalid = skill.clone();
    invalid.name = "two words".into();
    registry.replace(vec![skill, explicit, invalid]);

    let engine = InputCompletionEngine::new(catalog(), temp.path().to_path_buf())
        .with_skills(registry.clone());

    // 1. Direct namespace trigger `@skill:`
    let input = "hello @skill:";
    let AgentResponse::ComposerCompletions { items, .. } = engine
        .complete(100, input.into(), input.chars().count())
        .await
    else {
        panic!("unexpected response")
    };
    assert!(
        items
            .iter()
            .any(|i| i.label == "@skill:skill-creator" && i.insert_text == "@skill:skill-creator ")
    );

    assert_eq!(items.len(), 1);
    registry
        .set_session_enabled("skill-creator", false)
        .unwrap();
    assert!(
        engine
            .complete_skills(input, "skill:", 6, input.len())
            .is_empty()
    );
    registry.set_session_enabled("skill-creator", true).unwrap();

    // 2. Multiline cursor anywhere in content
    let input = "First line\nSecond line with @skill:creat and more text";
    let cursor_char_pos = "First line\nSecond line with @skill:creat".chars().count();
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(101, input.into(), cursor_char_pos).await
    else {
        panic!("unexpected response")
    };
    let match_item = items
        .iter()
        .find(|i| i.label == "@skill:skill-creator")
        .expect("should find skill-creator");
    assert_eq!(match_item.insert_text, "@skill:skill-creator");

    // 3. Namespace suggestion on `@skill`
    let input = "check @skill";
    let AgentResponse::ComposerCompletions { items, .. } = engine
        .complete(102, input.into(), input.chars().count())
        .await
    else {
        panic!("unexpected response")
    };
    assert!(
        items
            .iter()
            .any(|i| i.label == "@skill:" && i.insert_text == "@skill:")
    );

    // 4. Two-stage completion: bare `@` strictly offers namespaces, no file spam
    let input = "@";
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(103, input.into(), 1).await
    else {
        panic!("unexpected response")
    };
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert!(labels.contains(&"@file:"));
    assert!(labels.contains(&"@skill:"));
    assert!(!labels.iter().any(|l| l.contains("Cargo.toml")));

    // 5. Prefix `@sk` narrows down to @skill: namespace item
    let input = "@sk";
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(104, input.into(), 3).await
    else {
        panic!("unexpected response")
    };
    assert_eq!(items[0].label, "@skill:");
    assert_eq!(items[0].kind, InputCompletionKind::PathDir);

    // 6.: a bare `@` query that is not a namespace prefix yields
    //    NOTHING. Stage-2 content (skills, files) must never leak through a
    //    bare `@query` — it is reachable only after `@skill:` / `@file:` has
    //    been committed. This is the reversal of
    //    "fuzzy-at-mention" pass-through.
    for bare in ["@creat", "@skill-creator", "@main", "@Cargo"] {
        let AgentResponse::ComposerCompletions { items, .. } = engine
            .complete(105, bare.into(), bare.chars().count())
            .await
        else {
            panic!("unexpected response")
        };
        assert!(
            items.is_empty(),
            "bare {bare} must not leak Stage-2 content, got {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }
}

/// The two-stage `@file:` grammar over a real project tree. The server owns the
/// scan and the stage split; the client only renders the items it receives.
#[tokio::test]
async fn file_mentions_follow_the_two_stage_namespace_grammar() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(temp.path().join("src/util")).unwrap();
    std::fs::create_dir_all(temp.path().join(".git")).unwrap();
    std::fs::write(temp.path().join("Cargo.toml"), "").unwrap();
    std::fs::write(temp.path().join("README.md"), "").unwrap();
    std::fs::write(temp.path().join("src/main.rs"), "").unwrap();
    std::fs::write(temp.path().join("src/util/mod.rs"), "").unwrap();
    std::fs::write(temp.path().join(".git/HEAD"), "").unwrap();
    std::fs::write(temp.path().join(".env"), "").unwrap();
    let engine = InputCompletionEngine::new(catalog(), temp.path().to_path_buf());

    async fn labels_for(engine: &InputCompletionEngine, id: u64, input: &str) -> Vec<String> {
        let AgentResponse::ComposerCompletions { items, .. } = engine
            .complete(id, input.to_string(), input.chars().count())
            .await
        else {
            panic!("unexpected response")
        };
        items.into_iter().map(|item| item.label).collect()
    }

    // Stage 1: bare `@` names only the namespaces, never project content.
    let labels = labels_for(&engine, 1, "@").await;
    assert!(labels.iter().any(|label| label == "@file:"), "{labels:?}");
    assert!(
        !labels
            .iter()
            .any(|label| label.starts_with("@file:Cargo.toml")),
        "bare @ must not leak project files: {labels:?}"
    );

    // Stage 2: the top level lists directories and files but does not descend.
    let AgentResponse::ComposerCompletions { items, .. } =
        engine.complete(2, "@file:".into(), 6).await
    else {
        panic!("unexpected response")
    };
    let labels: Vec<&str> = items.iter().map(|item| item.label.as_str()).collect();
    assert!(labels.contains(&"@file:src/"), "{labels:?}");
    assert!(labels.contains(&"@file:Cargo.toml"), "{labels:?}");
    assert!(labels.contains(&"@file:README.md"), "{labels:?}");
    assert!(
        labels.contains(&"@file:.env"),
        "hidden files stay visible: {labels:?}"
    );
    assert!(
        !labels.iter().any(|label| label.contains("main.rs")),
        "no nested paths leak into the top level: {labels:?}"
    );
    assert!(
        items
            .iter()
            .all(|item| item.replace_start == 0 && item.replace_end == 6),
        "the whole @file: token is replaced"
    );

    // Descend: only paths under the typed directory.
    let labels = labels_for(&engine, 3, "@file:src/").await;
    assert!(
        labels.iter().any(|label| label == "@file:src/main.rs"),
        "{labels:?}"
    );
    assert!(
        labels.iter().any(|label| label == "@file:src/util/"),
        "{labels:?}"
    );
    assert!(
        !labels.iter().any(|label| label.contains("Cargo.toml")),
        "{labels:?}"
    );

    // Substring match reaches a file in a nested directory.
    let labels = labels_for(&engine, 4, "@file:main").await;
    assert!(
        labels.iter().any(|label| label == "@file:src/main.rs"),
        "{labels:?}"
    );

    // `.git` never appears, even though hidden files do.
    let labels = labels_for(&engine, 5, "@file:").await;
    assert!(
        !labels.iter().any(|label| label.contains(".git")),
        "{labels:?}"
    );
}

/// Explicit path mentions (`@../`, `@/abs/`, `@./`) are resolved against the
/// project root and returned as absolute paths so the client can splice them
/// verbatim.
#[tokio::test]
async fn explicit_path_mentions_expand_to_absolute_paths() {
    let temp = tempfile::tempdir().unwrap();
    std::fs::write(temp.path().join("sibling.md"), "x").unwrap();
    let project = temp.path().join("proj");
    std::fs::create_dir_all(&project).unwrap();
    let engine = InputCompletionEngine::new(catalog(), project);

    let input = "@../sib";
    let AgentResponse::ComposerCompletions { items, .. } = engine
        .complete(9, input.to_string(), input.chars().count())
        .await
    else {
        panic!("unexpected response")
    };
    let item = items
        .iter()
        .find(|item| item.label.ends_with("sibling.md"))
        .expect("sibling.md reachable via @../");
    assert!(
        Path::new(&item.label).is_absolute(),
        "explicit completion must be absolute: {}",
        item.label
    );
    assert_eq!(item.kind, InputCompletionKind::PathExplicit);
}
