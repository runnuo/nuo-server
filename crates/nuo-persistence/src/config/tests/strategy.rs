use super::*;
use serde_json::json;

fn patrol() -> String {
    let base = exploring_patrol("research", "").replace("runs_per_cycle = 3", "runs_per_cycle = 5");
    format!("{base}[schedules.team.agenda]\n")
}

const STRATEGY: &str = r#"
[schedules.team.strategy]
max_probes = 64

[[schedules.team.strategy.milestones]]
id = "language-1"
domain = "compiler"
objective = "Check compiler compatibility"

[[schedules.team.strategy.milestones]]
id = "build_2"
domain = "Cargo_2026"
objective = "Review build changes"
weight = 8
"#;

#[test]
fn omission_preserves_the_exact_agenda_policy_and_explicit_strategy_round_trips() {
    let legacy = concat!(
        r#"{"scouts":[{"domain":"a","role":"scout"},{"domain":"b","role":"scout"}],"#,
        r#""patrol":{"runs_per_cycle":5,"recheck_after_secs":1,"#,
        r#""planning":{"min_interval_secs":60,"max_interval_secs":600}},"#,
        r#""exploration":{"idle_cycles":2,"publish_verified":false},"#,
        r#""agenda":{"auto_start":false,"max_probes":2,"lifetime_cycles":6}}"#
    );
    let old: Team = serde_json::from_str(legacy).unwrap();
    old.validate_roster("reviewer", 5).unwrap();
    assert!(old.strategy.is_none());
    assert_eq!(serde_json::to_string(&old).unwrap(), legacy);

    let source = format!("{}{STRATEGY}", patrol());
    let file: DomainServerFile = toml::from_str(&source).unwrap();
    let team = file.schedules[0].team.as_ref().unwrap();
    let strategy = team.strategy.as_ref().unwrap();
    assert_eq!(strategy.max_probes, 64);
    assert_eq!(strategy.milestones[0].weight, 1);
    assert_eq!(strategy.milestones[1].weight, 8);
    let saved = toml::to_string(&file).unwrap();
    assert_eq!(
        toml::from_str::<DomainServerFile>(&saved)
            .unwrap()
            .schedules,
        file.schedules
    );
    let json = serde_json::to_string(team).unwrap();
    let mut recovered = serde_json::from_str::<Team>(&json).unwrap();
    assert_eq!(&recovered, team);
    recovered.validate_roster("reviewer", 64).unwrap();
    assert!(recovered.validate_roster("reviewer", 63).is_err());
    recovered.agenda = None;
    assert!(recovered.validate_roster("reviewer", 64).is_err());
}

#[test]
fn strategy_requires_an_agenda_and_valid_initial_domains_and_bounds() {
    let plan = format!("{}{STRATEGY}", patrol());
    for (field, invalid) in [
        ("[schedules.team.agenda]", ""),
        ("max_runs = 65", "max_runs = 63"),
        ("max_probes = 64", "max_probes = 65"),
        ("max_probes = 64", "max_probes = 0"),
        ("max_probes = 64", "max_probes = 1.0"),
        ("max_probes = 64", ""),
        ("language-1", ""),
        ("language-1", "a/b"),
        ("language-1", "build_2"),
        ("weight = 8", "weight = 9"),
        ("weight = 8", "weight = 0"),
        ("weight = 8", "weight = '1'"),
        ("weight = 8", "priority = 1"),
    ] {
        let source = plan.replace(field, invalid);
        assert!(
            Config::validate_domain_source("server.toml", &source).is_err(),
            "{field} -> {invalid}"
        );
    }
    let with_candidate = format!(
        "{}\n[[schedules.team.governance.candidates]]\ndomain = 'docs'\nrole = 'scout'\n",
        patrol()
    );
    Config::validate_domain_source("server.toml", &format!("{with_candidate}{STRATEGY}")).unwrap();
    for domain in ["cargo_2026", "docs"] {
        let strategy = STRATEGY.replace("Cargo_2026", domain);
        let source = format!("{with_candidate}{strategy}");
        assert!(
            Config::validate_domain_source("server.toml", &source).is_err(),
            "{domain}"
        );
    }
}

#[test]
fn milestones_can_share_a_domain_but_require_bounded_distinct_topic_ids() {
    let mut source = format!("{}[schedules.team.strategy]\nmax_probes = 1\n", patrol());
    for n in 1..=9 {
        source.push_str(&format!(
            "[[schedules.team.strategy.milestones]]\nid = '{}{n}'\ndomain = 'compiler'\nobjective = '{}'\n",
            "a".repeat(47), "语".repeat(128)
        ));
        assert_eq!(
            Config::validate_domain_source("server.toml", &source).is_ok(),
            n <= 8
        );
    }
    let plan = format!("{}{STRATEGY}", patrol());
    let long_id = plan.replace("language-1", &"a".repeat(49));
    assert!(Config::validate_domain_source("server.toml", &long_id).is_err());
}

#[test]
fn strategy_and_milestones_require_named_fields_and_reject_nulls_and_extras() {
    let base = format!("{}[schedules.team]\nstrategy = ", patrol());
    let milestone = "{ id='build', domain='compiler', objective='Check builds' }";
    let value = format!("{{max_probes=1, milestones=[{milestone}]}}");
    let validate =
        |value: &str| Config::validate_domain_source("server.toml", &format!("{base}{value}"));
    validate(&value).unwrap();
    for invalid in [
        format!("[1, [{milestone}]]"),
        format!("{{max_probes=1, milestones=[{milestone}], extra=1}}"),
        "{max_probes=1}".into(),
        "{max_probes=1, milestones=[]}".into(),
        "{max_probes=1, milestones=[['build','compiler','Check builds',1]]}".into(),
        "{max_probes=1, milestones=[{id='build',domain='compiler'}]}".into(),
    ] {
        assert!(validate(&invalid).is_err(), "{invalid}");
    }
    let file: DomainServerFile = toml::from_str(&format!("{base}{value}")).unwrap();
    let team = json!(&file.schedules[0].team);
    for field in [
        "/strategy",
        "/strategy/max_probes",
        "/strategy/milestones",
        "/strategy/milestones/0",
        "/strategy/milestones/0/weight",
    ] {
        let mut changed = team.clone();
        *changed.pointer_mut(field).unwrap() = json!(null);
        assert!(serde_json::from_value::<Team>(changed).is_err(), "{field}");
    }
}

#[test]
fn objectives_must_be_trimmed_and_free_of_controls_and_bidi_formatting() {
    let plan = format!("{}{STRATEGY}", patrol());
    for invalid in [
        "",
        " ",
        " leading",
        "trailing\u{3000}",
        "a\\tb",
        "a\\nb",
        "a\\u0000b",
        "a\u{061c}b",
        "a\u{200e}b",
        "a\u{200f}b",
        "a\u{202a}b",
        "a\u{202e}b",
        "a\u{2066}b",
        "a\u{2069}b",
        &format!("{}a", "语".repeat(128)),
    ] {
        let source = plan.replace("Check compiler compatibility", invalid);
        assert!(
            Config::validate_domain_source("server.toml", &source).is_err(),
            "{invalid:?}"
        );
    }
}

#[test]
fn evolution_is_opt_in_preserves_existing_strategy_bytes_and_round_trips() {
    let legacy = concat!(
        r#"{"max_probes":4,"milestones":[{"id":"cargo","domain":"tools","#,
        r#""objective":"Confirm the migration step","weight":2}]}"#
    );
    let old: Strategy = serde_json::from_str(legacy).unwrap();
    assert!(old.evolution.is_none());
    assert_eq!(serde_json::to_string(&old).unwrap(), legacy);
    assert!(!toml::to_string(&old).unwrap().contains("evolution"));

    for (field, max_changes) in [("", 8), ("max_changes = 1", 1), ("max_changes = 16", 16)] {
        let source = format!(
            "{}{STRATEGY}[schedules.team.strategy.evolution]\n{field}",
            patrol()
        );
        let file: DomainServerFile = toml::from_str(&source).unwrap();
        let team = file.schedules[0].team.as_ref().unwrap();
        let strategy = team.strategy.as_ref().unwrap();
        assert_eq!(strategy.evolution, Some(Evolution { max_changes }));
        let json = serde_json::to_string(team).unwrap();
        assert_eq!(serde_json::from_str::<Team>(&json).unwrap(), *team);
        let saved = toml::to_string(&file).unwrap();
        assert_eq!(
            toml::from_str::<DomainServerFile>(&saved)
                .unwrap()
                .schedules,
            file.schedules
        );
    }
}

#[test]
fn evolution_requires_a_named_table_and_validates_the_recovered_change_limit() {
    let plan = format!("{}{STRATEGY}", patrol());
    let validate = |value: &str| {
        let source = plan.replace(
            "max_probes = 64",
            &format!("max_probes = 64\nevolution = {value}"),
        );
        Config::validate_domain_source("server.toml", &source)
    };
    validate("{}").unwrap();
    for invalid in [
        "false",
        "[]",
        "[8]",
        "{unknown = true}",
        "{max_changes = '8'}",
        "{max_changes = 1.0}",
        "{max_changes = 0}",
        "{max_changes = 17}",
    ] {
        assert!(validate(invalid).is_err(), "{invalid}");
    }

    let file: DomainServerFile = toml::from_str(&plan).unwrap();
    let mut team = file.schedules[0].team.clone().unwrap();
    for invalid in [json!(null), json!([8]), json!({"max_changes": null})] {
        let mut stored = json!(&team);
        stored["strategy"]["evolution"] = invalid;
        assert!(serde_json::from_value::<Team>(stored).is_err());
    }
    for max_changes in [0, 17] {
        team.strategy.as_mut().unwrap().evolution = Some(Evolution { max_changes });
        assert!(team.validate_roster("reviewer", 64).is_err());
    }
    let strategy = team.strategy.as_mut().unwrap();
    strategy.evolution = Some(Evolution::default());
    strategy.milestones.clear();
    assert!(team.validate_roster("reviewer", 64).is_err());
}

#[test]
fn proposed_milestones_validate_independently_of_the_initial_roster() {
    let milestone = Milestone {
        id: "migration-2".into(),
        domain: "future_domain".into(),
        objective: "Find the migration steps".into(),
        weight: 8,
    };
    milestone.validate().unwrap();
    for (field, value) in [
        ("id", json!("bad/id")),
        ("domain", json!("")),
        ("domain", json!("bad.domain")),
        ("domain", json!("a".repeat(49))),
        ("objective", json!(" incomplete")),
        ("objective", json!("a\u{2067}b")),
        ("objective", json!("a\tb")),
        ("objective", json!("语".repeat(129))),
        ("weight", json!(0)),
        ("weight", json!(9)),
    ] {
        let mut changed = json!(&milestone);
        changed[field] = value;
        let invalid = serde_json::from_value::<Milestone>(changed).unwrap();
        assert!(invalid.validate().is_err(), "{invalid:?}");
    }
}
