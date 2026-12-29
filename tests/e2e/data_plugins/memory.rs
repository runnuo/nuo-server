use super::{Fixture, Result};
use serde_json::json;
use std::{fs, thread, time::Duration};

#[test]
#[ignore = "requires NUO_TEST_LONG_MEMORY_EXT"]
fn installed_notebook_keeps_project_memory_isolated() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Fixture::empty()?;
    let daemon = f.start()?;
    let (role, _) = super::install(
        &f,
        "NUO_TEST_LONG_MEMORY_EXT",
        "project-notes",
        "notebook",
        None,
    )?;
    crate::stop(daemon);

    let server = f.start()?;
    let project_a = f.sandbox.workspace();
    let project_b = project_a.with_file_name("project-b");
    fs::create_dir(&project_b)?;
    let export = |session: &str| {
        f.request(
            "memory",
            json!({"action":"export","session":session,"role":role}),
        )
    };
    let (a, prompt) = f.turn_in(&role, "I prefer cobalt RIVER862", project_a)?;
    assert!(prompt.contains("Use this project's notebook"));
    let saved = export(&a)?;
    assert_eq!(saved["scope"], "project");
    assert_eq!(saved["role"], role);
    assert_eq!(saved["entries"], 1);
    assert_eq!(saved["profile"][0]["value"], "cobalt RIVER862");
    let source = saved["exchanges"][0]["id"]
        .as_str()
        .ok_or("missing exchange")?;
    assert_eq!(saved["profile"][0]["source_id"], source);
    let citation = format!("context:{source}");
    assert!(
        f.request(
            "memory",
            json!({"action":"export","session":a,"role":"notebook"}),
        )
        .is_err()
    );

    let (b, prompt) = f.turn_in(&role, "I prefer cobalt FOREST495", &project_b)?;
    assert!(!prompt.contains("RIVER862") && !prompt.contains(&citation));
    let other = export(&b)?;
    assert_eq!(other["entries"], 1);
    assert_eq!(other["profile"][0]["value"], "cobalt FOREST495");
    let delete = |session: &str, confirm| {
        f.request(
            "memory",
            json!({"action":"delete","session":session,"role":role,"id":source,"confirm":confirm}),
        )
    };
    assert_eq!(delete(&b, true)?["removed"], 0);
    assert!(delete(&a, false).is_err());
    crate::stop(server);

    let server = f.start()?;
    let ask = "Which cobalt color do I prefer?";
    let (next, prompt) = f.turn_in(&role, ask, project_a)?;
    assert_ne!(next, a);
    assert!(prompt.contains("RIVER862") && prompt.contains(&citation));
    assert!(!prompt.contains("FOREST495"));
    assert_eq!(export(&next)?["entries"], 2);
    let deleted = delete(&a, true)?;
    assert_eq!(deleted["entries"], 1);
    assert_eq!(deleted["profile_count"], 0);
    let (_, prompt) = f.turn_in(&role, ask, project_a)?;
    assert!(!prompt.contains("RIVER862") && !prompt.contains(&citation));

    f.turn_in(&role, "I prefer amber TOPAZ123", project_a)?;
    assert_eq!(export(&a)?["profile"][0]["value"], "amber TOPAZ123");
    let retained = f.request(
        "memory",
        json!({"action":"retain","session":a,"role":role,"seconds":1,"confirm":true}),
    )?;
    assert_eq!(retained["retention_seconds"], 1);
    thread::sleep(Duration::from_millis(1100));
    let expired = export(&a)?;
    assert_eq!(expired["entries"], 0);
    assert_eq!(expired["profile_count"], 0);
    let (_, prompt) = f.turn_in(&role, "Which amber color do I prefer?", project_a)?;
    assert!(!prompt.contains("TOPAZ123"));
    assert_eq!(export(&b)?, other);
    let cleared = f.request(
        "memory",
        json!({"action":"clear","session":b,"role":role,"confirm":true}),
    )?;
    assert_eq!(cleared["entries"], 0);
    assert_eq!(cleared["profile_count"], 0);
    crate::stop(server);

    let _server = f.start()?;
    assert_eq!(export(&a)?["retention_seconds"], 1);
    assert_eq!(export(&b)?["entries"], 0);
    let (_, prompt) = f.turn_in(&role, ask, &project_b)?;
    assert!(!prompt.contains("FOREST495"));
    Ok(())
}
