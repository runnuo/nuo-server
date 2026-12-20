use nuo_plugin_host::provider_plugins::{
    ProviderPluginRegistry, evaluate_provider_plugin_admission, load_plugin_package,
};
use nuo_trust::Admission;
use std::{
    fs,
    path::{Path, PathBuf},
};

fn sources() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/providers");
    let mut dirs = Vec::new();
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.join("provider.toml").is_file() {
            dirs.push(path);
        }
    }
    dirs.sort();
    assert!(!dirs.is_empty());
    dirs
}

#[test]
fn reload_replaces_the_snapshot_without_merging_other_directories() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let src = sources()
        .into_iter()
        .find(|p| p.ends_with("openai"))
        .unwrap();
    let dest = first.path().join("openai");
    fs::create_dir(&dest).unwrap();
    fs::copy(src.join("provider.toml"), dest.join("provider.toml")).unwrap();
    let previous = ProviderPluginRegistry::reload_from_dir(first.path());
    assert_eq!(previous.plugins.len(), 1);
    assert_eq!(
        previous.plugins["openai"].package_dir,
        dest.canonicalize().unwrap()
    );
    assert!(
        ProviderPluginRegistry::reload_from_dir(second.path())
            .plugins
            .is_empty()
    );
    assert!(ProviderPluginRegistry::load_one("openai").is_none());
    assert!(previous.plugins.contains_key("openai"));
}

#[test]
fn missing_modules_are_rejected_and_declarative_packages_load() {
    let root = tempfile::tempdir().unwrap();
    let mut loaded = 0;
    let mut missing = 0;
    for src in sources() {
        let id = src.file_name().unwrap().to_str().unwrap();
        let dest = root.path().join(id);
        fs::create_dir(&dest).unwrap();
        fs::copy(src.join("provider.toml"), dest.join("provider.toml")).unwrap();
        if src.join("wasm/Cargo.toml").is_file() {
            let error = load_plugin_package(&dest, id).unwrap_err();
            assert!(error.contains("wasm module"), "{id}: {error}");
            missing += 1;
        } else {
            let plugin = load_plugin_package(&dest, id).unwrap();
            assert_eq!(plugin.manifest.id, id);
            assert!(plugin.wasm_bytes.is_none());
            loaded += 1;
        }
    }
    assert!(loaded > 0 && missing > 0);
    assert_eq!(
        ProviderPluginRegistry::load_from_dir(root.path())
            .plugins
            .len(),
        loaded
    );
}

#[test]
#[ignore = "build with bash tests/fixtures/providers/build-wasm.sh"]
fn wasm_packages_require_admission_and_run_offline_in_the_sandbox() {
    let root = tempfile::tempdir().unwrap();
    let modules = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/fixture-wasm");
    let mut count = 0;
    for src in sources() {
        if !src.join("wasm/Cargo.toml").is_file() {
            continue;
        }
        let id = src.file_name().unwrap().to_str().unwrap();
        let dest = root.path().join(id);
        fs::create_dir(&dest).unwrap();
        fs::copy(src.join("provider.toml"), dest.join("provider.toml")).unwrap();
        let path = dest.join("plugin.wasm");
        fs::copy(modules.join(format!("{id}.wasm")), &path).unwrap_or_else(|e| panic!("{id}: {e}"));
        let plugin = load_plugin_package(&dest, id).unwrap();
        assert!(plugin.wasm_bytes.as_ref().unwrap().starts_with(b"\0asm"));
        assert!(!plugin.manifest.wasm.as_ref().unwrap().hooks.is_empty());
        assert_eq!(
            evaluate_provider_plugin_admission(&plugin, &[], 0),
            Admission::Pending,
            "{id}"
        );
        count += 1;
    }
    let registry = ProviderPluginRegistry::load_from_dir(root.path());
    assert_eq!(registry.plugins.len(), count);
    let qoder = &registry.plugins["qoder"];
    let result = nuo_plugin_host::provider::test_offline_hook(
        qoder,
        "transform_event",
        &serde_json::json!({"data":"[DONE]"}),
    )
    .unwrap();
    assert_eq!(result["kind"], "terminal");
}
