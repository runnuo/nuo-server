//! Retired roles can be explicitly replaced or removed, never admitted.
#![allow(clippy::unwrap_used)]
use std::fs;

use nuo_host::paths::{Dirs, TestDirsGuard};
use nuo_persistence::db::PersistenceHandle;
use nuo_plugin_host::lifecycle::{decide, inspect, manage, root};
use nuo_plugin_host::roles::{ROLE_PLUGIN_TRUST_SCOPE, role_plugin_trust_domain};
use nuo_protocol::{ControlRequest, PluginAdmission, PluginKind};
use nuo_trust::TrustEffect;

const OLD: &str = "schema_version = 4\nid = 'review'\n[entry.tui]\nwordmark_file = 'logo.txt'\n";
const NEW: &str = "schema_version = 5\nid = 'review'\nname = 'Review'\nversion = '1.0.0'\ndescription = 'Evaluate a change'\nkeywords = ['audit']\n[permissions]\nconfined = false\n";

#[test]
fn replacing_a_retired_role_requires_force_and_a_fresh_admission() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let dirs = Dirs {
        config_dir: base.join("config"),
        data_dir: base.join("data"),
        state_dir: base.join("state"),
        cache_dir: base.join("cache"),
        runtime_dir: None,
    };
    let _guard = TestDirsGuard::install(dirs.clone());
    let db = PersistenceHandle::open(&dirs, None).unwrap();
    let kind = PluginKind::Agent;
    let installed = root(kind).join("review");
    let source = base.join("source/review");
    fs::create_dir_all(&installed).unwrap();
    fs::create_dir_all(&source).unwrap();
    let manifest = installed.join("role.toml");
    fs::write(&manifest, OLD).unwrap();
    fs::write(installed.join("logo.txt"), "old art").unwrap();
    db.upsert_workspace_trust_grant_blocking(
        ROLE_PLUGIN_TRUST_SCOPE.into(),
        role_plugin_trust_domain("review"),
        TrustEffect::Granted,
        "old-digest".into(),
        0,
    )
    .unwrap();

    let install = |force| {
        manage(
            &db,
            ControlRequest::InstallPlugin {
                source: source.to_str().unwrap().into(),
                force,
            },
            || {},
        )
    };
    assert!(inspect(&installed, kind, "review").is_err());
    assert!(decide(&db, kind, "review", true).is_err());
    fs::write(source.join("role.toml"), OLD).unwrap();
    assert!(install(true).is_err());
    fs::write(source.join("role.toml"), NEW).unwrap();
    assert!(install(false).is_err());
    assert_eq!(fs::read_to_string(&manifest).unwrap(), OLD);

    // An unrelated directory or a newer schema must never be removed.
    for invalid in [OLD.replace("review", "other"), OLD.replace("= 4", "= 99")] {
        fs::write(&manifest, &invalid).unwrap();
        assert!(install(true).is_err());
        assert_eq!(fs::read_to_string(&manifest).unwrap(), invalid);
    }
    fs::write(&manifest, OLD).unwrap();
    let receipt = install(true).unwrap();
    let report: nuo_protocol::PluginActionReport = serde_json::from_str(&receipt).unwrap();
    let entry = &report.inventory.entries[0];
    assert_eq!(entry.description.as_deref(), Some("Evaluate a change"));
    assert_eq!(entry.metadata.keywords, ["audit"]);
    assert_eq!(entry.schema_version, Some(5));
    assert!(!installed.join("logo.txt").exists());
    let role = inspect(&installed, kind, "review").unwrap();
    assert_eq!(role.admission(&db).unwrap(), PluginAdmission::DigestChanged);
    decide(&db, kind, "review", true).unwrap();
    assert_eq!(role.admission(&db).unwrap(), PluginAdmission::Trusted);

    fs::write(&manifest, OLD).unwrap();
    let uninstall = |force| {
        manage(
            &db,
            ControlRequest::UninstallPlugin {
                kind,
                id: "review".into(),
                force,
            },
            || {},
        )
    };
    assert!(uninstall(false).is_err());
    uninstall(true).unwrap();
    assert!(!installed.exists());
    install(false).unwrap();
    assert_eq!(role.admission(&db).unwrap(), PluginAdmission::Pending);
}

#[test]
fn agent_and_legacy_manifests_are_exclusive_and_digest_bound() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("review");
    fs::create_dir(&source).unwrap();
    let load = || inspect(&source, PluginKind::Agent, "review");
    fs::write(source.join("agent.toml"), NEW).unwrap();
    let current = load().unwrap();
    fs::write(source.join("role.toml"), NEW).unwrap();
    assert!(load().is_err());
    fs::remove_file(source.join("agent.toml")).unwrap();
    assert_ne!(current.digest, load().unwrap().digest);
}
