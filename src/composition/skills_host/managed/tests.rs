use super::*;
use crate::composition::skills_host::{discovery, load_local, spawn_reactive_watcher};
use crate::security::workspace::WorkspaceSecurityStore;
use nuo_persistence::config::SkillsConfig;
use nuo_protocol::WorkspaceTrustState;
use std::fs;
use std::{sync::Arc, time::Duration};

const EXAMPLE: &str = "---\nname: study\ndescription: Test study\nmetadata:\n  version: '1.2.3'\n---\nInitial instructions\n";

struct Fixture {
    _home: tempfile::TempDir,
    dirs: Dirs,
    source: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let base = home.path().canonicalize().unwrap();
        let dirs = Dirs {
            data_dir: base.join("data"),
            state_dir: base.join("state"),
            config_dir: base.join("config"),
            cache_dir: base.join("cache"),
            runtime_dir: None,
        };
        let source = base.join("staged");
        let project = base.join("project");
        fs::create_dir_all(source.join("scripts")).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(source.join("SKILL.md"), EXAMPLE).unwrap();
        fs::write(source.join("scripts/check.sh"), "exit 1").unwrap();
        Self {
            _home: home,
            dirs,
            source,
            project,
        }
    }

    fn preview(&self, target: Target) -> Result<Plan, String> {
        let payload = run(
            &self.dirs,
            Request::Preview {
                source: self.source.display().to_string(),
                target,
            },
        )?;
        serde_json::from_str(&payload).map_err(error)
    }

    fn list(&self, target: Target) -> Vec<Plan> {
        serde_json::from_str(&run(&self.dirs, Request::List { target }).unwrap()).unwrap()
    }

    fn install(&self, plan: &Plan) -> Result<Plan, String> {
        let payload = run(
            &self.dirs,
            Request::Install {
                source: self.source.display().to_string(),
                target: plan.target.clone(),
                expected_plan: plan.expected_plan.clone(),
            },
        )?;
        serde_json::from_str(&payload).map_err(error)
    }

    fn remove(&self, plan: &Plan) -> Result<(), String> {
        run(
            &self.dirs,
            Request::Uninstall {
                name: plan.name.clone(),
                target: plan.target.clone(),
                expected_digest: plan.digest.clone(),
            },
        )
        .map(|_| ())
    }
}

#[test]
fn review_binds_every_file_previous_digest_and_scope() {
    let f = Fixture::new();
    let mut plan = f.preview(Target::User).unwrap();
    assert_eq!(plan.instructions, EXAMPLE);
    assert_eq!(plan.files.len(), 2);
    assert_eq!(plan.previous_digest, None);
    assert!(!f.dirs.data_dir.exists() && !f.dirs.state_dir.exists());
    plan.target = Target::Role {
        role: "developer".into(),
    };
    assert!(f.install(&plan).is_err());
    plan.target = Target::User;
    fs::write(f.source.join("scripts/check.sh"), "new").unwrap();
    assert!(f.install(&plan).is_err());
    let plan = f.preview(Target::User).unwrap();
    assert_eq!(f.install(&plan).unwrap(), plan);
    let path = Path::new(&plan.path);
    assert_eq!(path, f.dirs.user_skills_dir().join("study"));
    assert_eq!(
        fs::read_to_string(path.join("scripts/check.sh")).unwrap(),
        "new"
    );
    assert_eq!(fs::read_dir(path).unwrap().count(), 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(path.join("scripts/check.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
    }
    assert!(f.install(&plan).is_err());
    let same = f.preview(Target::User).unwrap();
    assert_eq!(f.install(&same).unwrap(), same);
    let listed = f.list(Target::User);
    assert_eq!(listed.len(), 1);
    assert!(listed[0].instructions.is_empty() && !listed[0].modified);
    fs::write(
        f.source.join("SKILL.md"),
        EXAMPLE.replace("Initial", "Updated"),
    )
    .unwrap();
    let upgrade = f.preview(Target::User).unwrap();
    assert_eq!(upgrade.previous_digest.as_ref(), Some(&plan.digest));
    f.install(&upgrade).unwrap();
    assert!(f.remove(&plan).is_err());
    assert_eq!(
        fs::read_to_string(path.join("SKILL.md")).unwrap(),
        upgrade.instructions
    );
    f.remove(&upgrade).unwrap();
    assert!(!path.exists());
    assert!(f.list(Target::User).is_empty());
}

#[test]
fn local_changes_and_unmanaged_names_are_preserved() {
    let f = Fixture::new();
    let plan = f.preview(Target::User).unwrap();
    f.install(&plan).unwrap();
    let path = Path::new(&plan.path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = path.join("scripts/check.sh");
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(f.list(Target::User)[0].modified);
        assert!(f.remove(&plan).is_err());
        fs::set_permissions(script, fs::Permissions::from_mode(0o600)).unwrap();
    }
    fs::write(path.join("notes.md"), "authored locally").unwrap();
    assert!(f.list(Target::User)[0].modified);
    let modified = f.preview(Target::User).unwrap();
    assert!(modified.modified && f.install(&modified).is_err());
    assert!(f.remove(&plan).is_err());
    assert_eq!(
        fs::read_to_string(path.join("notes.md")).unwrap(),
        "authored locally"
    );
    fs::remove_file(path.join("notes.md")).unwrap();
    fs::write(path.join("SKILL.md"), "edited").unwrap();
    assert!(f.remove(&plan).is_err());
    fs::write(path.join("SKILL.md"), EXAMPLE).unwrap();
    f.remove(&plan).unwrap();
    fs::create_dir(path).unwrap();
    assert!(f.preview(Target::User).is_err());
    fs::remove_dir(path).unwrap();
    let other = path.with_file_name("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("SKILL.md"), EXAMPLE).unwrap();
    assert!(f.preview(Target::User).is_err());
}

#[test]
fn rejects_ambiguous_or_escaping_entries() {
    let f = Fixture::new();
    for bad in ["../other", "study/extra", "a.b", "."] {
        fs::write(f.source.join("SKILL.md"), EXAMPLE.replace("study", bad)).unwrap();
        assert!(f.preview(Target::User).is_err());
    }
    fs::write(f.source.join("SKILL.md"), EXAMPLE).unwrap();
    assert!(
        f.preview(Target::Role {
            role: "../bad".into()
        })
        .is_err()
    );
    assert!(
        f.preview(Target::Role {
            role: "missing-agent".into()
        })
        .is_err()
    );
    assert!(
        f.preview(Target::Project {
            project: ".".into()
        })
        .is_err()
    );
    fs::write(f.source.join("scripts/SKILL.md"), EXAMPLE).unwrap();
    assert!(f.preview(Target::User).is_err());
    fs::remove_file(f.source.join("scripts/SKILL.md")).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&f.project, f.source.join("alias")).unwrap();
        assert!(f.preview(Target::User).is_err());
        fs::remove_file(f.source.join("alias")).unwrap();
        std::os::unix::fs::symlink(&f.dirs.data_dir, f.project.join(".agents")).unwrap();
        assert!(
            f.preview(Target::SharedProject {
                project: f.project.display().to_string()
            })
            .is_err()
        );
    }
}

#[tokio::test]
async fn first_shared_project_install_refreshes_but_does_not_authorize() {
    let f = Fixture::new();
    let target = Target::SharedProject {
        project: f.project.display().to_string(),
    };
    let config = SkillsConfig {
        project_root: Some(f.project.clone()),
        ..Default::default()
    };
    let store = Arc::new(WorkspaceSecurityStore::load_from(
        f.project.join("trust.db"),
    ));
    let registry = load_local(&config, store.clone()).await;
    let hub = nuo_host::FsWatcher::new(Duration::from_millis(25)).unwrap();
    let cancel = tokio_util::sync::CancellationToken::new();
    let watcher = spawn_reactive_watcher(&registry, &config, &hub, cancel.clone());
    let plan = f.preview(target).unwrap();
    f.install(&plan).unwrap();
    assert_eq!(
        Path::new(&plan.path),
        f.project.join(".agents/skills/study")
    );
    assert_eq!(
        store.snapshot(&f.project).skills,
        WorkspaceTrustState::Quarantined
    );
    let mut observed = false;
    for _ in 0..50 {
        if registry
            .lock()
            .get("study")
            .is_some_and(|s| s.quarantined && !s.enabled)
            && hub.is_watching(f.project.join(".agents/skills"))
        {
            observed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(observed);
    let result =
        discovery::discover_all_with_trust_state(&config, WorkspaceTrustState::Trusted).await;
    let skill = result.skills.iter().find(|s| s.name == "study").unwrap();
    assert_eq!(skill.version.as_deref(), Some("1.2.3"));
    cancel.cancel();
    watcher.await.unwrap();
}
