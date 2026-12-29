use super::*;
use nuo_host::paths::{Dirs, TestDirsGuard};
use nuo_persistence::db::PersistenceHandle;
use serde_json::json;
use std::{fs, future::poll_fn, pin::pin, task::Poll};

struct Resolver;

#[async_trait::async_trait]
impl VirtualFileResolver for Resolver {
    async fn resolve_virtual(&self, _: &str) -> Option<String> {
        None
    }
}

// Manually poll the call so we can revoke after the preflight has passed
// and before the waiter resumes. A queued lock takes priority over try_lock.
async fn while_queued<F: Future>(broker: &Broker, request: F, action: impl FnOnce()) -> F::Output {
    let mut busy = Some(broker.io.lock().await);
    let mut request = pin!(request);
    poll_fn(|cx| {
        assert!(request.as_mut().poll(cx).is_pending());
        drop(busy.take());
        busy = broker.io.try_lock().ok();
        if busy.is_none() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    })
    .await;
    action();
    request.await
}

#[tokio::test]
async fn restarted_reader_must_renew_automatic_opt_in_before_dispatch() {
    let tmp = tempfile::tempdir().unwrap();
    let _guard = TestDirsGuard::install(Dirs {
        config_dir: tmp.path().join("config"),
        data_dir: tmp.path().join("data"),
        state_dir: tmp.path().join("state"),
        cache_dir: tmp.path().join("cache"),
        runtime_dir: None,
    });
    let db = PersistenceHandle::spawn(tmp.path().join("trust.db"), None);
    let package = lifecycle::root(PluginKind::Tool).join("reader");
    fs::create_dir_all(package.join("bin")).unwrap();
    fs::write(
        package.join("tool.toml"),
        r#"
schema_version=1
id="reader"
runtime="stdio"
command=["bin/search"]
[permissions]
confined=true
[provides]
tools=["search"]
"#,
    )
    .unwrap();
    let hello = |tags: &[&str]| {
        json!({
            "kind":"response","id":0,"status":"ok",
            "result":{"op":"initialize","protocol_version":TOOL_HOST_PROTOCOL_VERSION,"tools":[{
                "name":"search","description":"fixture","parameters_schema":{},
                "risk_profile":"read_only","effect_class":"none","exposure":"direct",
                "speculative_safe":true,"capability_tags":tags
            }]}
        })
    };
    // The first read closes the process. Only the second handshake drops
    // the tag. The third has to work without re-mounting the package.
    let calls = tmp.path().join("calls");
    fs::write(
        package.join("bin/search"),
        format!(
            r#"#!/bin/sh
read -r line || exit 1
if [ -f started ] && [ ! -f restarted ]; then
    touch restarted
    printf '%s\n' '{untagged}'
else
    touch started
    printf '%s\n' '{tagged}'
fi
read -r line || exit 1
printf 'sent\n' >> '{calls}'
"#,
            calls = calls.display(),
            tagged = hello(&["retrieval.local.v1"]),
            untagged = hello(&[])
        ),
    )
    .unwrap();
    lifecycle::decide(&db, PluginKind::Tool, "reader", true).unwrap();
    let (_, readers) = mount(ToolPluginSession {
        database: db,
        workspace: tmp.path().to_owned(),
        id: "test".into(),
        roots: SharedAdditionalRoots::empty(),
        confinement: Default::default(),
        plugin_config: Default::default(),
        resolver: Arc::new(Resolver),
    })
    .await;
    let reader = &readers["reader/search"];
    let ctx = ToolContext::new("fixture");
    let run = || reader.execute(&ctx, json!({"query":"private","limit":1}));
    timeout(INIT_TIMEOUT, async {
        assert!(run().await.is_err());
        assert_eq!(fs::read_to_string(&calls).unwrap(), "sent\n");
        assert!(run().await.is_err());
        assert_eq!(fs::read_to_string(&calls).unwrap(), "sent\n");
        assert!(run().await.is_err());
        assert_eq!(fs::read_to_string(&calls).unwrap(), "sent\nsent\n");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn queued_execute_and_preview_recheck_live_admission_before_sending() {
    let tmp = tempfile::tempdir().unwrap();
    let alias = tmp.path().join("profile");
    let profile = tmp.path().join("actual");
    fs::create_dir(&profile).unwrap();
    std::os::unix::fs::symlink(&profile, &alias).unwrap();
    let dirs = Dirs {
        config_dir: tmp.path().join("config"),
        data_dir: tmp.path().join("data"),
        state_dir: tmp.path().join("state"),
        cache_dir: alias.join("cache"),
        runtime_dir: None,
    };
    let _guard = TestDirsGuard::install(dirs);
    let db = PersistenceHandle::spawn(tmp.path().join("test-trust.db"), None);
    let kind = PluginKind::Tool;
    let package = lifecycle::root(kind).join("fixture");
    fs::create_dir_all(package.join("bin")).unwrap();
    fs::write(
        package.join("tool.toml"),
        "schema_version=1\nid='fixture'\nruntime='stdio'\ncommand=['bin/search']\n[provides]\ntools=['search']\n",
    ).unwrap();
    let init = json!({
        "kind":"response","id":0,"status":"ok",
        "result":{"op":"initialize","protocol_version":TOOL_HOST_PROTOCOL_VERSION,"tools":[{
            "name":"search","description":"fixture","parameters_schema":{},
            "risk_profile":"read_only","effect_class":"none","exposure":"direct",
            "supports_preview":true
        }]}
    });
    fs::write(
        package.join("bin/search"),
        format!(r#"#!/bin/sh
read -r line || exit 1
if [ -f update ]; then printf '\n' >> update; fi
printf '%s\n' '{init}'
while read -r line; do
    printf 'sent\n' >> calls
    printf '%s\n' '{{"kind":"response","id":3,"status":"ok","result":{{"op":"preview","preview":null}}}}'
done
"#),
    ).unwrap();
    let admit = |allow| {
        lifecycle::decide(&db, kind, "fixture", allow).unwrap();
    };
    admit(true);
    let cache = profile.join("cache");
    std::os::unix::fs::symlink(tmp.path(), &cache).unwrap();
    assert!(Executable::open(&db, "fixture").is_err());
    fs::remove_file(&cache).unwrap();
    let exe = Executable::open(&db, "fixture").unwrap();
    let staged = exe.path.parent().unwrap().parent().unwrap().to_owned();
    let snapshot = staged.parent().unwrap();
    assert_eq!(snapshot.parent().unwrap(), cache.canonicalize().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(snapshot.metadata().unwrap().permissions().mode() & 0o077, 0);
    }
    let (process, mut descriptors) = Process::open(&exe).await.unwrap();
    let tool = MountedTool {
        descriptor: descriptors.pop().unwrap(),
        broker: Arc::new(Broker {
            exe: Arc::new(exe),
            session: ToolPluginSession {
                database: db.clone(),
                workspace: tmp.path().to_owned(),
                id: "test".into(),
                roots: SharedAdditionalRoots::empty(),
                confinement: Default::default(),
                plugin_config: Default::default(),
                resolver: Arc::new(Resolver),
            },
            io: Mutex::new(Some(process)),
            readers: Default::default(),
            config_schema: None,
        }),
    };
    let ctx = ToolContext::new("fixture");
    let args = json!({"query":"private"});
    let calls = staged.join("calls");
    timeout(INIT_TIMEOUT, async {
        let result = while_queued(&tool.broker, tool.execute(&ctx, args.clone()), || {
            admit(false)
        })
        .await;
        assert!(
            matches!(result, Err(ToolError::Execution { reason, .. }) if reason.contains("revoked"))
        );
        admit(true);
        let preview = while_queued(&tool.broker, tool.request_preview(&ctx, &args), || {
            admit(false)
        })
        .await;
        assert!(preview.unwrap_err().contains("revoked"));
        admit(true);
        let cancelled = ToolContext::new("cancel");
        let result = while_queued(&tool.broker, tool.execute(&cancelled, args.clone()), || {
            cancelled.cancel_token.cancel()
        })
        .await;
        assert!(matches!(result, Err(ToolError::Cancelled(_))));
        assert!(!calls.exists());
        tool.request_preview(&ctx, &args).await.unwrap();
        assert_eq!(fs::read_to_string(&calls).unwrap(), "sent\n");

        // Simulate a package update during the next Initialize handshake.
        drop(tool.broker.io.lock().await.take());
        std::os::unix::fs::symlink(package.join("tool.toml"), staged.join("update")).unwrap();
        let error = tool.request_preview(&ctx, &args).await.unwrap_err();
        assert!(error.contains("changed"));
        assert_eq!(fs::read_to_string(calls).unwrap(), "sent\n");
    })
    .await
    .unwrap();
    drop(tool);
    assert!(!snapshot.exists());
}
