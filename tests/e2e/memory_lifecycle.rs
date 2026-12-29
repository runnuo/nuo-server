use super::knowledge::Fixture;
use crate::support::{self, Result};
use serde_json::json;

#[test]
fn recall_export_erasure_and_retention_survive_restart() -> Result<()> {
    let _serial = support::serial();
    let f = Fixture::new(
        r#"
[memory]
scope = "role"
write = "turn"
profile = true
[retrieval]
auto = true
producers = ["memory"]
max_latency_ms = 5000
"#,
    )?;
    let server = f.start()?;
    let (session, _) = f.turn("analyst", "I prefer cobalt ZIRCON716")?;
    let status = || {
        f.request(
            "memory",
            json!({"action":"status","session":session,"role":"analyst"}),
        )
    };
    assert_eq!(status()?["entries"], 1);
    assert!(
        f.request(
            "memory",
            json!({"action":"status","session":session,"role":"observer"})
        )
        .is_err()
    );
    let (next, messages) = f.turn("analyst", "Which cobalt color do I prefer?")?;
    assert_ne!(next, session);
    assert!(messages.contains("ZIRCON716") && messages.contains("past dialogue"));
    assert!(
        !f.turn("observer", "Which cobalt color do I prefer?")?
            .1
            .contains("ZIRCON716")
    );
    let export = |after| {
        f.request(
            "memory",
            json!({"action":"export","session":session,"role":"analyst","limit":1,"after":after}),
        )
    };
    let first = export(json!(null))?;
    assert_eq!(first["profile"][0]["value"], "cobalt ZIRCON716");
    assert!(first["next"].is_string());
    let second = export(first["next"].clone())?;
    assert_ne!(first["exchanges"][0]["id"], second["exchanges"][0]["id"]);
    assert!(second["next"].is_null());
    assert_eq!(second["profile"], json!([]));
    let clear = |confirm| {
        f.request(
            "memory",
            json!({"action":"clear","session":session,"role":"analyst","confirm":confirm}),
        )
    };
    assert!(clear(false).is_err());
    super::stop(server);
    let server = f.start()?;
    assert_eq!(status()?["entries"], 2);
    assert_eq!(export(json!(null))?, first);
    let deletion = f.request("memory",json!({"action":"delete","session":session,"role":"analyst","id":first["profile"][0]["source_id"],"confirm":true}))?;
    assert_eq!(deletion["profile_count"], 0);
    assert_eq!(deletion["entries"], 1);
    assert!(
        !f.turn("analyst", "Which cobalt color do I prefer?")?
            .1
            .contains("ZIRCON716")
    );
    assert_eq!(clear(true)?["entries"], 0);
    super::stop(server);
    let _server = f.start()?;
    assert_eq!(status()?["entries"], 0);
    let retain = |seconds| {
        f.request("memory",json!({"action":"retain","session":session,"role":"analyst","seconds":seconds,"confirm":true}))
    };
    retain(1)?;
    f.turn("analyst", "I prefer amber TOPAZ123")?;
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let expired = retain(900)?;
    assert_eq!(expired["entries"], 0);
    assert_eq!(expired["profile_count"], 0);
    assert!(
        !f.turn("analyst", "Which amber color do I prefer?")?
            .1
            .contains("TOPAZ123")
    );
    Ok(())
}
