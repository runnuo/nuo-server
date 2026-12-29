//! Run in a subprocess so the global paths and trust database are isolated.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
use nuo_plugin_host::lifecycle::{decide, inspect, install, root};
use nuo_plugin_host::tool::{ToolPluginSession, mount};
use nuo_protocol::{PluginKind as Kind, SharedAdditionalRoots};
use nuo_tool_sdk::{ToolContext, VirtualFileResolver};
use serde_json::json;
use std::{fs, path::Path, process::Command, sync::Arc};

struct Resolver;
#[async_trait::async_trait]
impl VirtualFileResolver for Resolver {
    async fn resolve_virtual(&self, path: &str) -> Option<String> {
        (path == "@vfs/test").then(|| "resolved in host".into())
    }
}
fn stage(db: &nuo_persistence::db::PersistenceHandle, kind: Kind, dir: &Path, id: &str) {
    let pkg = inspect(&dir.join(id), kind, id).unwrap();
    fs::write(
        dir.join("distributions.toml"),
        format!("[[package]]\nid='{id}'\nsha256='{}'\n", pkg.digest),
    )
    .unwrap();
    install(db, kind, dir).unwrap();
}
#[test]
#[ignore = "requires NUO_TEST_FILESYSTEM_PACKAGE"]
fn native_stdio() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
    let package = std::path::PathBuf::from(
        std::env::var_os("NUO_TEST_FILESYSTEM_PACKAGE").expect("set NUO_TEST_FILESYSTEM_PACKAGE"),
    );
    let tool = home.join("dist/tools/filesystem");
    let role = home.join("dist/roles/developer");
    fs::create_dir_all(tool.join("bin")).unwrap();
    fs::create_dir_all(&role).unwrap();
    for f in ["role.toml", "prompt.md"] {
        fs::copy(src.join("roles/developer").join(f), role.join(f)).unwrap();
    }
    fs::copy(package.join("tool.toml"), tool.join("tool.toml")).unwrap();
    fs::copy(
        package.join("bin/nuo-tool-filesystem"),
        tool.join("bin/nuo-tool-filesystem"),
    )
    .unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HOME", home)
        .env("NUO_HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(home)
        .args(["--ignored", "--exact", "exercise_child", "--nocapture"])
        .status()
        .unwrap();
    assert!(result.success());
    assert!(home.join("verified").exists());
}
#[test]
#[ignore = "private subprocess"]
fn exercise_child() {
    let dir = std::env::current_dir().unwrap();
    assert_eq!(
        std::env::var_os("NUO_HOME").as_deref(),
        Some(dir.as_os_str())
    );
    assert!(root(Kind::Tool).starts_with(&dir));
    let db = nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap();
    stage(&db, Kind::Tool, &dir.join("dist/tools"), "filesystem");
    stage(&db, Kind::Agent, &dir.join("dist/roles"), "developer");
    let session = ToolPluginSession {
        database: db.clone(),
        workspace: dir.clone(),
        id: "test".into(),
        roots: SharedAdditionalRoots::empty(),
        confinement: Default::default(),
        plugin_config: Default::default(),
        resolver: Arc::new(Resolver),
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (mounted, readers) = rt.block_on(mount(session));
    assert!(
        readers.is_empty(),
        "filesystem tools cannot receive prompts"
    );
    let read = mounted
        .default_view()
        .into_iter()
        .find(|t| t.name() == "read")
        .unwrap();
    let ctx = ToolContext::new("test");
    let call = || rt.block_on(read.execute(&ctx, json!({"path":"@vfs/test"})));
    assert!(format!("{:?}", call().unwrap()).contains("resolved in host"));
    decide(&db, Kind::Tool, "filesystem", false).unwrap();
    assert!(call().is_err());
    decide(&db, Kind::Tool, "filesystem", true).unwrap();
    call().unwrap();
    fs::write(
        root(Kind::Tool).join("filesystem/bin/nuo-tool-filesystem"),
        "changed",
    )
    .unwrap();
    assert!(call().is_err());
    fs::write("verified", "ok").unwrap();
}

#[test]
#[ignore = "requires NUO_TEST_WEB_PACKAGE"]
fn web_recommendations() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let source = std::path::PathBuf::from(std::env::var_os("NUO_TEST_WEB_PACKAGE").unwrap());
    let stage = home.join("dist/tools/web");
    fs::create_dir_all(stage.join("bin")).unwrap();
    for file in ["tool.toml", "bin/nuo-tool-web"] {
        fs::copy(source.join(file), stage.join(file)).unwrap();
    }
    let result = Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HOME", home)
        .env("NUO_HOME", home)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(home)
        .args(["--ignored", "--exact", "web_child", "--nocapture"])
        .status()
        .unwrap();
    assert!(result.success() && home.join("verified").exists());
}

#[test]
#[ignore = "private subprocess"]
fn web_child() {
    let dir = std::env::current_dir().unwrap();
    assert_eq!(
        std::env::var_os("NUO_HOME").as_deref(),
        Some(dir.as_os_str())
    );
    assert!(root(Kind::Tool).starts_with(&dir));
    let db = nuo_persistence::db::PersistenceHandle::open(&nuo_host::paths::get(), None).unwrap();
    stage(&db, Kind::Tool, &dir.join("dist/tools"), "web");
    let session = ToolPluginSession {
        database: db,
        workspace: dir.clone(),
        id: "test".into(),
        roots: SharedAdditionalRoots::empty(),
        confinement: Default::default(),
        plugin_config: Default::default(),
        resolver: Arc::new(Resolver),
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (mounted, _) = rt.block_on(mount(session));
    let tools = mounted.default_view();
    let search = tools.iter().find(|t| t.name() == "search_web").unwrap();
    let ui = search.display().unwrap().ui.unwrap();
    assert_eq!(ui.contract, "web.search@1");
    assert_eq!(ui.extensions["cli"], "web-cli");
    assert_eq!(ui.extensions["desktop"], "web-desktop");
    let reader = tools.iter().find(|t| t.name() == "read_url").unwrap();
    assert!(reader.display().and_then(|p| p.ui).is_none());
    fs::write("verified", "ok").unwrap();
}
