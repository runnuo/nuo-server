//! Package checks use publisher-supplied fields before runtime defaults.
#![allow(clippy::unwrap_used)]
use nuo_plugin_host::lifecycle::pack;
use serde_json::Value;
use std::fs;

#[test]
fn metadata_is_shared_and_icon_bytes_are_bound_to_admission() {
    let root = tempfile::tempdir().unwrap();
    for (file, schema, body) in [
        ("agent.toml", 5, "instructions='Check sources'"),
        (
            "tool.toml",
            1,
            "runtime='stdio'\ncommand=['bin/demo']\n[provides]\ntools=['demo']",
        ),
        (
            "provider.toml",
            1,
            "root_url='https://example.org'\ndefault_protocol='openai-chat-completions'\ndialect='standard'\nmodels=['example-model']",
        ),
        (
            "plugin.toml",
            1,
            "[orchestration]\nstrategy='pipeline'\nabi=2\nstate_version=1\nagents=['first','second']\n[[actions]]\nid='show'\ntitle='Show'\noperation='status'",
        ),
    ] {
        let src = root.path().join(file).join("demo");
        let out = root.path().join(file).join("packed");
        fs::create_dir_all(src.join("bin")).unwrap();
        fs::write(src.join("bin/demo"), "fixture").unwrap();
        let write = |header: &str| {
            let spec = format!(
                "schema_version={schema}\nid='demo'\nname='Demo'\nversion='1.0.0'\n{header}\n{body}\n"
            );
            fs::write(src.join(file), spec).unwrap()
        };
        write("");
        assert!(
            pack(&src, None).unwrap_err().contains("description"),
            "{file}"
        );
        write("description='Example'\nicon='icon.png'\nlicense='MIT'\nkeywords=['demo']");
        assert!(pack(&src, None).unwrap_err().contains("icon.png"), "{file}");
        let icon = src.join("icon.png");
        fs::write(&icon, b"invalid").unwrap();
        assert!(pack(&src, None).is_err());
        fs::write(&icon, b"\x89PNG\r\n\x1a\nopaque").unwrap();
        let check = |dir: &std::path::Path, dest| -> Value {
            let report = pack(dir, dest).unwrap();
            serde_json::from_str(&report).unwrap()
        };
        let original = check(&src, Some(&out));
        assert_eq!(original["metadata"]["keywords"][0], "demo");
        assert_eq!(original["metadata"]["description"], "Example");
        assert_eq!(original, check(&out.join("demo"), None));
        fs::write(&icon, b"\x89PNG\r\n\x1a\nchanged").unwrap();
        assert_ne!(original["digest"], check(&src, None)["digest"]);
        #[cfg(unix)]
        {
            fs::remove_file(&icon).unwrap();
            std::os::unix::fs::symlink(out.join("demo/icon.png"), &icon).unwrap();
            assert!(pack(&src, None).is_err());
        }
    }
}
