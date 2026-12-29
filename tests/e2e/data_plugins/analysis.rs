use super::{Fixture, Result, evidence, install};
use crate::support::MockProvider;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

// The mock model must construct the tool call from the actual request. It
// neither sees the upload nor supplies a precomputed sum, count or result.
fn route(body: &str) -> Option<Value> {
    let request: Value = serde_json::from_str(body).ok()?;
    let messages = request["messages"].as_array()?;
    if messages.iter().any(|m| m["role"] == "tool") {
        return None;
    }
    let entry = messages
        .iter()
        .find_map(|m| evidence(m["content"].as_str()?, "artifacts"))?;
    let summary: Value = serde_json::from_str(entry["text"].as_str()?).ok()?;
    Some(MockProvider::tool_delta(
        "exact_mean",
        json!({
            "sum":summary["integer_column"]["sum"].as_str()?,
            "count":summary["lines"].as_u64()?
        }),
    ))
}

#[test]
#[ignore = "requires NUO_TEST_ANALYSIS_EXT"]
fn installed_analyst_computes_mean_from_authorized_summary() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Fixture::empty()?;
    let daemon = f.start()?;
    let (role, _) = install(
        &f,
        "NUO_TEST_ANALYSIS_EXT",
        "column-analysis",
        "analyst",
        Some("column-math"),
    )?;
    crate::stop(daemon);
    let _server = f.start()?;
    let numbers = "12345678\n-12345675\n".repeat(230_000);
    f.sandbox
        .write_file(&f.sandbox.workspace().join("column"), &numbers)?;
    let artifact = f.data(&["upload", "column", "text/plain", "300"])?;
    let digest = format!("{:x}", Sha256::digest(numbers.as_bytes()));
    assert_eq!(artifact["sha256"], digest);
    let id = artifact["id"].as_str().ok_or("missing artifact")?;
    f.mock.set_stream_router(route);
    let ask = || -> Result<(String, Vec<Value>)> {
        let before = f.mock.request_count();
        let (_, prompt) = f.turn(&role, &format!("mean of artifact:{id}"))?;
        assert!(prompt.contains("Use exact_mean only on an authorized integer-column summary."));
        assert!(!prompt.contains("12345678\n-12345675"));
        let mut replies = Vec::new();
        for req in f
            .mock
            .requests()
            .iter()
            .skip(before)
            .filter_map(|r| r.json())
        {
            if req["stream"] == true {
                replies.extend(
                    req["messages"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|m| m["role"] == "tool")
                        .cloned(),
                );
            }
        }
        Ok((prompt, replies))
    };
    let unavailable = || -> Result<()> {
        let (prompt, replies) = ask()?;
        assert!(!prompt.contains(&digest) && evidence(&prompt, "artifacts").is_none());
        assert!(replies.is_empty());
        Ok(())
    };
    let change = |action| {
        f.request(
            "artifact",
            json!({"action":action,"id":id,"reader":{"role":role}}),
        )
    };
    unavailable()?;
    change("grant")?;
    let (prompt, replies) = ask()?;
    let entry = evidence(&prompt, "artifacts").ok_or("missing artifact summary")?;
    assert_eq!(entry["citation"], format!("artifact:{id}@{digest}"));
    assert_eq!(entry["truncated"], false);
    let summary: Value = serde_json::from_str(entry["text"].as_str().unwrap())?;
    assert_eq!(summary["lines"], 460000);
    assert_eq!(summary["integer_column"]["sum"], "690000");
    assert_eq!(replies.len(), 1, "{replies:?}");
    assert_eq!(
        replies[0]["content"].as_str().unwrap().lines().last(),
        Some("Exact mean = 3/2")
    );
    change("revoke")?;
    unavailable()?;
    change("grant")?;
    f.request("artifact", json!({"action":"delete","id":id}))?;
    unavailable()?;
    assert_eq!(f.data(&["artifacts"])?, json!([]));
    Ok(())
}
