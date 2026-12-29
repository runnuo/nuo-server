//! Compare a fully funded run with the same workflow stopped at the first
//! settled charge. All evidence comes from the owner ledger and model requests.
use super::super::{streamed, wait_for};
use super::{Desk, PLANNER, REVIEWER, Result, Value, WORKFLOW, json};

const STEP_COST: u64 = 14;

fn run(desk: &Desk, version: u32, budget: u64) -> Result<(Value, Vec<Value>)> {
    let f = &desk.f;
    let sandbox = &f.sandbox;
    let url = f.mock.base_url();
    super::super::install_lab_pricing(sandbox, &url)?;
    sandbox.configure_openai_mock("mock-provider", "mock", "lab/mock-1", &url)?;
    let session = desk.seed()?;
    let before = streamed(&f.mock).len();
    desk.route();
    sandbox.write_file(
        &sandbox.config_dir().join("server.toml"),
        format!(
            r#"{}
[[schedules]]
id = "reorder"
session = "{session}"
role = "{}"
prompt = "Prepare an A1 reorder plan."
every_secs = 60
max_runs = 1
[schedules.app]
id = "{WORKFLOW}"
sha256 = "{}"
state_version = {version}
delegates = ["{}", "{}"]
max_tasks = 2
max_cost_nano_usd = {budget}
"#,
            desk.config(),
            desk.planner,
            desk.digest,
            desk.counter,
            desk.reviewer,
        ),
    )?;
    let daemon = f.start()?;
    let row = wait_for(sandbox, "reorder", |r| r["state"] == "finished")?;
    crate::stop(daemon);
    assert_eq!(row["session"], session);
    assert_eq!(row["attempts"], 1, "{row}");
    let app = &row["app"];
    assert_eq!(app["revision"], desk.digest, "{row}");
    assert_eq!(app["state_version"], version);
    assert_eq!(app["incomplete"], false);
    let calls = streamed(&f.mock).split_off(before);
    Ok((row, calls))
}

fn check_charges(app: &Value, roles: &[&str]) {
    let steps = roles.len() as u64;
    assert_eq!(app["tools"], 1, "{app}");
    assert_eq!(app["tasks"], steps);
    assert_eq!(app["requests"], steps);
    assert_eq!(app["tokens"], 6 * steps);
    assert_eq!(app["cost_nano_usd"], STEP_COST * steps);
    let charges = app["charges"].as_array().unwrap();
    assert_eq!(charges.len(), roles.len());
    for (charge, role) in charges.iter().zip(roles) {
        assert_eq!(charge["role"], *role);
        assert_eq!(charge["outcome"], "succeeded");
        assert_eq!(charge["cost_nano_usd"], STEP_COST);
    }
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn scheduled_reorder_commits_the_pinned_revision_and_metered_steps() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    let (row, calls) = run(&desk, 1, STEP_COST * 2)?;
    assert_eq!(row["last_outcome"], "succeeded", "{row}");
    assert_eq!(row["history"][0]["detail"], "A1: reorder 3 units");
    check_charges(&row["app"], &[&desk.planner, &desk.reviewer]);
    assert_eq!(
        row["app"]["state"],
        json!({"available":17,"target":20,"reorder":3})
    );
    assert_eq!(calls.len(), 2);
    let plan = calls[0]["messages"].to_string();
    let review = calls[1]["messages"].to_string();
    assert!(plan.contains(PLANNER) && plan.contains("A1 available=17 target=20"));
    assert!(review.contains(REVIEWER) && review.contains("Check: reorder 3"));
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn settled_planner_cost_blocks_review_without_committing_inventory() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    let (row, calls) = run(&desk, 1, STEP_COST)?;
    assert_eq!(row["last_outcome"], "failed", "{row}");
    assert_eq!(
        row["history"][0]["detail"],
        "Application budget exhausted or incomplete"
    );
    check_charges(&row["app"], &[&desk.planner]);
    assert!(row["app"]["state"].is_null());
    assert_eq!(calls.len(), 1);
    let prompt = calls[0]["messages"].to_string();
    assert!(prompt.contains(PLANNER) && !prompt.contains(REVIEWER));
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_WORKFLOW_EXT"]
fn incompatible_state_version_blocks_lookup_before_any_charge() -> Result<()> {
    let _serial = crate::support::serial();
    let desk = Desk::install()?;
    let (row, calls) = run(&desk, 2, STEP_COST * 2)?;
    assert_eq!(row["last_outcome"], "failed", "{row}");
    assert_eq!(
        row["history"][0]["detail"],
        "Application identity or grant mismatch"
    );
    let app = &row["app"];
    assert!(app["state"].is_null());
    assert!(app.get("tools").is_none());
    assert_eq!(app["tasks"], 0);
    assert_eq!(app["requests"], 0);
    assert_eq!(app["cost_nano_usd"], 0);
    assert!(calls.is_empty());
    Ok(())
}
