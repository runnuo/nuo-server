//! Mixed packages are staged atomically, then activated by their pinned revision.
#![allow(clippy::unwrap_used)]
use nuo_host::paths::{Dirs, TestDirsGuard};
use nuo_persistence::db::PersistenceHandle;
use nuo_plugin_host::lifecycle::{decide, doctor, inspect, manage, pack, root, tools};
use nuo_protocol::{ControlRequest, PluginActionReport, PluginAdmission, PluginKind};
use serde_json::Value;
use std::fs;

const MEMBER: &str = "id='demo'\nname='Demo'\nversion='1.0.0'\ndescription='A member'\n";
const ROOT: &str = "schema_version=2\nid='kit'\nname='Kit'\nversion='1.0.0'\ndescription='Demo kit'\n[provides]\nagents=['demo']\nproviders=['demo']\ntools=['demo']\nworkflows=['demo']\n";

fn sandbox(base: &std::path::Path) -> (TestDirsGuard, Dirs, PersistenceHandle) {
    let dirs = Dirs {
        config_dir: base.join("config"),
        data_dir: base.join("data"),
        state_dir: base.join("state"),
        cache_dir: base.join("cache"),
        runtime_dir: None,
    };
    let guard = TestDirsGuard::install(dirs.clone());
    let db = PersistenceHandle::open(&dirs, None).unwrap();
    (guard, dirs, db)
}

#[test]
fn delegated_upgrade_refuses_write_permission_and_preserves_admission() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let (_guard, _, db) = sandbox(base);
    let tool = base.join("demo");
    let agent = base.join("auditor");
    fs::create_dir_all(tool.join("bin")).unwrap();
    fs::write(tool.join("bin/demo"), "offline fixture").unwrap();
    let spec = format!(
        "schema_version=1\n{MEMBER}runtime='stdio'\ncommand=['bin/demo']\n\
         [provides]\ntools=['lookup']\n[permissions]\nconfined=true\n"
    );
    fs::write(tool.join("tool.toml"), &spec).unwrap();
    fs::create_dir(&agent).unwrap();
    fs::write(
        agent.join("agent.toml"),
        r#"schema_version=5
id="auditor"
name="Auditor"
version="1.0.0"
description="Review catalog entries"
instructions="Look up entries"
[dependencies]
tools=["demo"]
[capabilities]
tools=["lookup"]
[bindings.tools.lookup]
package="demo"
version="^1"
[delegation]
tools=["lookup"]
"#,
    )
    .unwrap();
    let install = |path: &std::path::Path, force| {
        manage(
            &db,
            ControlRequest::InstallPlugin {
                source: path.to_str().unwrap().into(),
                force,
            },
            || {},
        )
    };
    install(&tool, false).unwrap();
    install(&agent, false).unwrap();
    let kind = PluginKind::Tool;
    let installed = root(kind).join("demo");
    decide(&db, kind, "demo", true).unwrap();
    let current = || inspect(&installed, kind, "demo").unwrap();
    let original = current();
    assert_eq!(original.admission(&db).unwrap(), PluginAdmission::Trusted);
    assert!(doctor::run().ok);

    // Keep the export and SemVer range compatible. Only the permission changes.
    let writable = format!("{spec}fs_write=true\n");
    fs::write(tool.join("tool.toml"), &writable).unwrap();
    let rejection = install(&tool, true).unwrap_err();
    for detail in ["incompatible upgrade", "auditor", "lookup", "fs_write"] {
        assert!(rejection.contains(detail), "{rejection}");
    }
    let retained = current();
    assert_eq!(retained.digest, original.digest);
    assert_eq!(retained.admission(&db).unwrap(), PluginAdmission::Trusted);
    assert!(doctor::run().ok);

    // An out-of-band replacement must also be visible to the offline auditor.
    fs::write(installed.join("tool.toml"), writable).unwrap();
    let report = doctor::run();
    assert!(!report.ok);
    assert!(
        report.issues.iter().any(|issue| {
            issue.code == "broken_tool_binding"
                && issue.subject == "agent/auditor"
                && issue.message.contains("lookup")
                && issue.message.contains("fs_write")
        }),
        "{report:?}"
    );
    assert_eq!(
        current().admission(&db).unwrap(),
        PluginAdmission::DigestChanged
    );
}

#[test]
fn mixed_distribution() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let (_guard, dirs, db) = sandbox(base);
    let src = base.join("sources/nuo-ext-kit");
    for (group, file, schema, body) in [
        (
            "agents",
            "agent",
            5,
            "instructions='Check sources'\n[dependencies]\ntools=['demo']\n[capabilities]\ntools=['search']\n[bindings.tools]\nsearch={package='demo',version='^1'}\n[permissions]\nconfined=true",
        ),
        (
            "tools",
            "tool",
            1,
            "runtime='stdio'\ncommand=['bin/demo']\n[provides]\ntools=['search']\n[permissions]\nnetwork=true",
        ),
        (
            "providers",
            "provider",
            1,
            "root_url='https://example.org'\ndefault_protocol='openai-chat-completions'\ndialect='standard'\nmodels=['example-model']",
        ),
        (
            "workflows",
            "plugin",
            1,
            "[orchestration]\nstrategy='pipeline'\nabi=2\nstate_version=1\nagents=['demo','explore']\n[[actions]]\nid='show'\ntitle='Show'\noperation='status'",
        ),
    ] {
        let dir = src.join(group).join("demo");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{file}.toml")),
            format!("schema_version={schema}\n{MEMBER}{body}"),
        )
        .unwrap();
    }
    fs::create_dir(src.join("tools/demo/bin")).unwrap();
    fs::write(src.join("tools/demo/bin/demo"), "fixture").unwrap();
    let spec = src.join("plugin.toml");
    fs::write(&spec, format!("requires_host='>=999'\n{ROOT}")).unwrap();
    assert!(pack(&src, None).unwrap_err().contains("requires host"));
    fs::write(&spec, ROOT).unwrap();
    let out = base.join("packed");
    assert!(
        pack(&src, Some(&out))
            .unwrap_err()
            .contains("external dependencies")
    );
    assert!(!out.join("kit").exists());
    fs::write(&spec, format!("{ROOT}[dependencies]\nagents=['explore']\n")).unwrap();
    let catalog: Value =
        serde_json::from_str(&tools(&base.join("sources"), Some("search")).unwrap()).unwrap();
    assert_eq!(catalog["kit/tools/demo"]["tools"][0], "search");
    let report: Value = serde_json::from_str(&pack(&src, Some(&out)).unwrap()).unwrap();
    assert_eq!(report["permissions"]["tools/demo"]["network"], true);
    let run = |req| {
        manage(&db, req, || {}).map(|r| {
            serde_json::from_str::<PluginActionReport>(&r)
                .unwrap()
                .inventory
        })
    };
    let install = || {
        run(ControlRequest::InstallPlugin {
            source: out.join("kit").to_str().unwrap().into(),
            force: false,
        })
    };
    let inventory = install().unwrap();
    assert!(inventory.entries.is_empty() && inventory.bundles.is_empty());
    assert_eq!(install().unwrap(), inventory);
    let digest = inventory.extensions[0].digest.clone();
    assert_eq!(digest, report["digest"]);
    let activate = |group: &str, id: &str| {
        run(ControlRequest::ActivateExtensionMember {
            digest: digest.clone(),
            group: group.into(),
            id: id.into(),
        })
    };
    assert!(activate("tools", "../demo").is_err());
    let staged = dirs.config_dir.join("extensions").join(&digest);
    let bin = staged.join("tools/demo/bin/demo");
    fs::write(&bin, "changed").unwrap();
    assert!(activate("agents", "demo").is_err());
    fs::write(bin, "fixture").unwrap();
    assert!(
        activate("workflows", "demo")
            .unwrap_err()
            .contains("required")
    );
    assert!(activate("agents", "demo").unwrap_err().contains("required"));
    for group in ["tools", "agents", "providers", "workflows"] {
        activate(group, "demo").unwrap();
    }
    assert!(activate("tools", "demo").is_err());
    let remove = || {
        run(ControlRequest::RemovePluginRevision {
            digest: digest.clone(),
        })
    };
    fs::write(staged.join("foreign"), "user data").unwrap();
    assert!(remove().is_err());
    fs::remove_file(staged.join("foreign")).unwrap();
    let after = remove().unwrap();
    assert!(after.extensions.is_empty());
    assert_eq!(after.entries.len(), 3);
    assert_eq!(after.bundles.len(), 1);
    assert!(
        after
            .entries
            .iter()
            .any(|e| e.admission == PluginAdmission::Pending)
    );
    assert!(activate("workflows", "demo").is_err());
    let lookup = |kind| after.entries.iter().find(|e| e.kind == kind).unwrap();
    let tool = &lookup(PluginKind::Tool).id;
    let agent = lookup(PluginKind::Agent);
    assert_eq!(agent.origin.as_ref().unwrap().revision, digest);
    assert_eq!(
        agent.contract.bindings[&format!("agents/{}", agent.id)].tools["search"].package,
        *tool
    );
    let workflow = &after.bundles[0];
    assert_eq!(workflow.manifest.agent_bindings["demo"], agent.id);
    for kind in [PluginKind::Tool, PluginKind::Agent] {
        assert!(
            run(ControlRequest::UninstallPlugin {
                kind,
                id: lookup(kind).id.clone(),
                force: false
            })
            .unwrap_err()
            .contains("plugin_in_use")
        );
    }
    // Both a release of the same kit and an unrelated kit reuse all short names.
    for (ext, version) in [("kit", "1.1.0"), ("two", "1.0.0")] {
        let root = ROOT
            .replace("'kit'", &format!("'{ext}'"))
            .replace("1.0.0", version);
        fs::write(&spec, format!("{root}[dependencies]\nagents=['explore']\n")).unwrap();
        let staged = run(ControlRequest::InstallPlugin {
            source: src.to_str().unwrap().into(),
            force: false,
        })
        .unwrap();
        let new = staged
            .extensions
            .iter()
            .find(|r| r.metadata.id == ext)
            .unwrap();
        for group in ["tools", "agents", "workflows"] {
            let current = run(ControlRequest::ActivateExtensionMember {
                digest: new.digest.clone(),
                group: group.into(),
                id: "demo".into(),
            })
            .unwrap();
            assert!(current.bundles.contains(workflow));
            if group == "workflows" {
                let linked = current
                    .bundles
                    .iter()
                    .find(|r| r.manifest.origin.as_ref().unwrap().revision == new.digest)
                    .unwrap();
                assert_ne!(linked.manifest.agent_bindings["demo"], agent.id);
            }
        }
    }
}

#[test]
fn reviewed_apply_checks_the_source_and_the_installed_digest_and_admission() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path();
    let (_guard, _, db) = sandbox(base);
    let src = base.join("demo");
    let binary = src.join("bin/demo");
    fs::create_dir_all(src.join("bin")).unwrap();
    fs::write(&binary, "revision one").unwrap();
    fs::write(
        src.join("tool.toml"),
        format!(
            "schema_version=1\n{MEMBER}runtime='stdio'\ncommand=['bin/demo']\n\
             [provides]\ntools=['lookup']\n[permissions]\nconfined=true\n"
        ),
    )
    .unwrap();
    let kind = PluginKind::Tool;
    let installed = root(kind).join("demo");
    let current = || inspect(&installed, kind, "demo").unwrap();
    let reviewed = |source: bool, digest: &str, previous: Option<&str>, admission| {
        manage(
            &db,
            ControlRequest::ApplyReviewedPlugin {
                kind,
                id: "demo".into(),
                source: source.then(|| src.to_str().unwrap().to_owned()),
                digest: digest.to_owned(),
                previous_digest: previous.map(str::to_owned),
                previous_admission: admission,
            },
            || {},
        )
    };
    let first = inspect(&src, kind, "demo").unwrap().digest;
    fs::write(&binary, "revision two").unwrap();
    let second = inspect(&src, kind, "demo").unwrap().digest;
    assert!(reviewed(true, &first, None, None).is_err());
    assert!(!installed.exists());

    // Install the original outside the review flow. The pending tool must
    // remain intact and untrusted after every stale request.
    fs::write(&binary, "revision one").unwrap();
    manage(
        &db,
        ControlRequest::InstallPlugin {
            source: src.to_str().unwrap().to_owned(),
            force: false,
        },
        || {},
    )
    .unwrap();
    fs::write(&binary, "revision two").unwrap();
    let pending = Some(PluginAdmission::Pending);
    let trusted = Some(PluginAdmission::Trusted);
    assert!(reviewed(true, &second, None, None).is_err());
    assert!(reviewed(true, &second, Some(&second), pending).is_err());
    assert!(reviewed(true, &second, Some(&first), trusted).is_err());
    assert!(reviewed(true, &first, Some(&first), pending).is_err());
    assert!(reviewed(false, &second, Some(&first), pending).is_err());
    assert_eq!(current().digest, first);
    assert_eq!(current().admission(&db).unwrap(), PluginAdmission::Pending);

    reviewed(false, &first, Some(&first), pending).unwrap();
    assert_eq!(current().admission(&db).unwrap(), PluginAdmission::Trusted);
    assert!(reviewed(true, &second, Some(&first), pending).is_err());
    reviewed(true, &second, Some(&first), trusted).unwrap();
    assert_eq!(current().digest, second);
    assert_eq!(current().admission(&db).unwrap(), PluginAdmission::Trusted);

    decide(&db, kind, "demo", false).unwrap();
    let revoked = Some(PluginAdmission::Revoked);
    assert!(reviewed(false, &second, Some(&second), revoked).is_err());
    assert!(reviewed(true, &second, Some(&second), revoked).is_err());
    assert_eq!(current().admission(&db).unwrap(), PluginAdmission::Revoked);
}
