use super::*;
use serde_json::json;

const WATCH: &str = r#"
[schedules.team.watch]
max_deferrals = 24

[[schedules.team.watch.sources]]
domain = "Cargo_2026"
url = "https://docs.example.org/cargo/release%20notes"

[[schedules.team.watch.sources]]
domain = "compiler"
url = "https://docs.example.org/compiler"
"#;

fn watch_team() -> Team {
    let file: DomainServerFile = toml::from_str(&format!("{}{WATCH}", patrol_source())).unwrap();
    file.schedules[0].team.clone().unwrap()
}

#[test]
fn watch_preserves_legacy_policy_bytes_and_round_trips_by_domain() {
    let legacy = concat!(
        r#"{"scouts":[{"domain":"a","role":"scout"},{"domain":"b","role":"scout"}],"#,
        r#""patrol":{"runs_per_cycle":3,"recheck_after_secs":1}}"#
    );
    let old: Team = serde_json::from_str(legacy).unwrap();
    old.validate_roster("reviewer", 3).unwrap();
    assert_eq!(old.watch, None);
    assert_eq!(serde_json::to_string(&old).unwrap(), legacy);
    assert!(!toml::to_string(&old).unwrap().contains("watch"));

    let mut team = watch_team();
    let watch = team.watch.as_ref().unwrap();
    assert_eq!(watch.max_deferrals, 24);
    assert_eq!(watch.sources[0].domain, "Cargo_2026");
    assert_eq!(watch.sources[1].domain, "compiler");
    assert_eq!(
        toml::from_str::<Team>(&toml::to_string(&team).unwrap()).unwrap(),
        team
    );
    let bytes = serde_json::to_vec(&team).unwrap();
    let restored: Team = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(restored, team);
    restored.validate_roster("reviewer", 3).unwrap();
    team.watch.as_mut().unwrap().max_deferrals = 1;
    team.validate_roster("reviewer", 3).unwrap();
    assert_ne!(serde_json::to_vec(&team).unwrap(), bytes);
}

#[test]
fn watch_requires_named_tables_and_explicit_limits_and_sources() {
    let team = json!(watch_team());
    let sources = &team["watch"]["sources"];
    for invalid in [
        json!(null),
        json!([1, sources]),
        json!({"sources": sources}),
        json!({"max_deferrals": 1}),
        json!({"max_deferrals": "1", "sources": sources}),
        json!({"max_deferrals": 1, "sources": sources, "extra": false}),
        json!({"max_deferrals": 1, "sources": [null]}),
        json!({"max_deferrals": 1, "sources": [["compiler","https://example.org"]]}),
        json!({"max_deferrals": 1, "sources": [{"domain":"compiler"}]}),
        json!({"max_deferrals": 1, "sources": [{"domain":"compiler","url":"https://example.org","extra":1}]}),
    ] {
        let mut doc = team.clone();
        doc["watch"] = invalid;
        assert!(
            serde_json::from_value::<Team>(doc.clone()).is_err(),
            "{doc}"
        );
    }
    let patrol = patrol_source();
    for (field, bad) in [
        ("max_deferrals = 24", "max_deferrals = 0"),
        ("max_deferrals = 24", "max_deferrals = 25"),
        ("max_deferrals = 24", "max_deferrals = 1.0"),
        ("Cargo_2026", "unknown"),
        ("Cargo_2026", "compiler"),
        ("https://docs.example.org/compiler", "http://example.org/"),
        (
            "https://docs.example.org/compiler",
            "https://example.org/doc?signature=fixture",
        ),
    ] {
        let source = format!("{patrol}{}", WATCH.replace(field, bad));
        assert!(
            Config::validate_domain_source("server.toml", &source).is_err(),
            "{source}"
        );
    }
}

#[test]
fn watch_requires_a_fixed_patrol_without_importing_other_schedules() {
    for plan in [
        TEAM_SCHEDULE.to_owned(),
        format!("{}[schedules.team.governance]\n", planned_patrol_source()),
    ] {
        assert!(Config::validate_domain_source("server.toml", &format!("{plan}{WATCH}")).is_err());
    }
    let base = exploring_patrol("publisher", "publish_verified = true")
        .replace("runs_per_cycle = 3", "runs_per_cycle = 5");
    let plan = format!(
        "{base}{WATCH}
[schedules.team.agenda]
[schedules.team.strategy]
max_probes = 3
milestones = [{{ id = 'first', domain = 'compiler', objective = 'Review language changes' }}]
[schedules.team.strategy.evolution]
"
    );
    let file: DomainServerFile = toml::from_str(&plan).unwrap();
    let mut team = file.schedules[0].team.clone().unwrap();
    team.validate_roster("reviewer", 5).unwrap();
    team.exploration.as_mut().unwrap().share_from = Some("other".into());
    assert!(team.validate_roster("reviewer", 5).is_err());

    let subscriber = exploring_patrol("subscriber", "share_from = 'publisher'");
    let pair = format!("{plan}{subscriber}");
    Config::validate_domain_source("server.toml", &pair).unwrap();
    assert!(Config::validate_domain_source("server.toml", &format!("{pair}{WATCH}")).is_err());
}

#[test]
fn restored_watch_rechecks_limits_exact_coverage_and_equivalent_urls() {
    let team = watch_team();
    for invalid in [0, 25] {
        let mut changed = team.clone();
        changed.watch.as_mut().unwrap().max_deferrals = invalid;
        assert!(changed.validate_roster("reviewer", 65).is_err());
    }
    let mut changed = team.clone();
    let source = changed.watch.as_mut().unwrap().sources.pop().unwrap();
    assert!(changed.validate_roster("reviewer", 65).is_err());
    changed
        .watch
        .as_mut()
        .unwrap()
        .sources
        .extend([source.clone(), source]);
    assert!(changed.validate_roster("reviewer", 65).is_err());
    for invalid in ["other", "compiler"] {
        let mut changed = team.clone();
        changed.watch.as_mut().unwrap().sources[0].domain = invalid.into();
        assert!(changed.validate_roster("reviewer", 65).is_err());
    }
    for duplicate in [
        "https://docs.example.org/compiler",
        "https://DOCS.example.org:443/compiler",
        "https://docs.example.org./compiler",
        "https://docs.example.org/x/../compiler",
    ] {
        let mut changed = team.clone();
        changed.watch.as_mut().unwrap().sources[0].url = duplicate.into();
        assert!(
            changed.validate_roster("reviewer", 65).is_err(),
            "{duplicate}"
        );
    }
}

#[test]
fn watch_accepts_only_well_formed_public_https_sources_without_resolving_names() {
    let mut team = watch_team();
    let mut check = |url: &str| {
        team.watch.as_mut().unwrap().sources[0].url = url.to_owned();
        team.validate_roster("reviewer", 65)
    };
    let base = "https://example.org/";
    let long = format!("{base}{}", "a".repeat(2048 - base.len()));
    for valid in [
        long.as_str(),
        "https://8.8.8.8",
        "https://[2606:4700:4700::1111]:8443/data",
        "https://example.org:443/release/%23v1",
    ] {
        check(valid).unwrap();
    }
    for bad in [
        "",
        &format!("{long}b"),
        "http://example.org",
        "https:/example.org",
        "https:///example.org",
        "https://",
        "https://example.org:",
        "https://example.org:65536",
        "https://example.org:0",
        "https://example.org?",
        "https://example.org/document?",
        "https://example.org/document?token=fixture",
        "https://example.org#",
        "https://example.org/a#section",
        "https://example.org/<html>",
        "https://@example.org/",
        "https://user:password@example.org/",
        "https://example.org\\path",
        "https://example.org/space here",
        "https://example.org/\t",
        "https://example.org/%",
        "https://example.org/%ZZ",
        "https://example.org/%0d",
        "https://example.org/%5C",
        "https://example..org",
        "https://-example.org",
        "https://local",
        "https://LOCALHOST.",
        "https://db.localhost",
        "https://db.local",
        "https://db.internal",
        "https://printer.home.arpa",
        "https://0.0.0.1",
        "https://127.0.0.1",
        "https://127.1",
        "https://0x7f000001",
        "https://10.1.0.2",
        "https://169.254.169.254",
        "https://[::1]",
        "https://[fd00::1]",
        "https://[::ffff:127.0.0.1]",
    ] {
        assert!(check(bad).is_err(), "{bad}");
    }
}
