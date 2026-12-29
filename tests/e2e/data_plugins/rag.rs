use super::{Fixture, Result, evidence, install};
use serde_json::{Value, json};

#[test]
#[ignore = "requires NUO_TEST_RAG_EXT"]
fn installed_librarian_combines_glossary_and_authorized_manual() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Fixture::empty()?;
    let daemon = f.start()?;
    let (role, tool) = install(
        &f,
        "NUO_TEST_RAG_EXT",
        "policy-desk",
        "librarian",
        Some("policy-glossary"),
    )?;
    crate::stop(daemon);
    let _server = f.start()?;
    let source = format!("{}/lookup_policy_term", tool.ok_or("missing glossary")?);
    let doc = f.request(
        "documents",
        json!({"action":"put","scope":"manual","document":{
            "id":"refund","source":"policies/refund.md","text":"退款期限 INTERNAL-721"
        }}),
    )?;
    let revision = doc["revision"]
        .as_str()
        .ok_or("missing document revision")?;
    let ask = || -> Result<String> {
        let (_, prompt) = f.turn(&role, "退款期限")?;
        assert!(prompt.contains("Cite the public glossary and authorized manual separately."));
        let entry = evidence(&prompt, &source).ok_or("missing activated glossary evidence")?;
        assert_eq!(entry["citation"], "glossary/v1#refund");
        assert!(
            entry["text"]
                .as_str()
                .unwrap()
                .contains("returns funds from the merchant")
        );
        Ok(prompt)
    };
    let private_absent = || -> Result<()> {
        let prompt = ask()?;
        assert!(evidence(&prompt, "knowledge:manual").is_none());
        assert!(!prompt.contains("INTERNAL-721") && !prompt.contains(revision));
        Ok(())
    };
    let share = |readers: Value| {
        f.request(
            "documents",
            json!({"action":"set_readers","scope":"manual","id":"refund","readers":readers}),
        )
    };
    private_absent()?;
    share(json!([{"role":"librarian"}]))?;
    private_absent()?;
    let grant = json!([{"role":role}]);
    share(grant.clone())?;
    let entry = evidence(&ask()?, "knowledge:manual").ok_or("missing authorized manual")?;
    assert_eq!(
        entry["citation"],
        format!("knowledge refund@{revision}#1 · policies/refund.md")
    );
    assert_eq!(entry["text"], "退款期限 INTERNAL-721");
    share(json!([]))?;
    private_absent()?;
    share(grant)?;
    f.request(
        "documents",
        json!({"action":"delete","scope":"manual","id":"refund"}),
    )?;
    private_absent()
}
