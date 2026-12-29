//! Metered legacy `team` migration assessment, `ManageWorkflow` compatibility,
//! dual-ledger reconciliation, and rollback refusal drill.
use super::*;

#[test]
#[ignore = "requires NUO_TEST_SCOUT_APP, NUO_TEST_WEB_PACKAGE, and Python 3.11"]
fn metered_migration_assess_manage_and_rollback_refusal_drill() -> Result<()> {
    let _serial = crate::support::serial();
    let scout_pkg =
        std::path::PathBuf::from(std::env::var("NUO_TEST_SCOUT_APP")?).canonicalize()?;
    let web_pkg =
        std::path::PathBuf::from(std::env::var("NUO_TEST_WEB_PACKAGE")?).canonicalize()?;
    let mock = MockProvider::with_response(ANSWER)?;
    let sandbox = Sandbox::new()?;
    let bin = binary_path()?;
    let server = server_binary();

    // Local synthetic USD pricing card so both legacy and replacement plans
    // record exact, complete (`incomplete: false`) nano-USD spend.
    sandbox.write_file(
        &sandbox.config_dir().join("providers/lab/provider.toml"),
        format!(
            r#"
schema_version = 1
id = "lab"
name = "Lab"
root_url = "{}/v1"
default_protocol = "openai-chat-completions"
models = ["mock-1"]
[[pricing]]
models = ["mock-1"]
[pricing.card]
currency = "USD"
[[pricing.card.tiers]]
input_standard_nano_per_m = 2000000
output_standard_nano_per_m = 4000000
cache_read_nano_per_m = 0
cache_write_nano_per_m = 0
"#,
            mock.base_url()
        ),
    )?;
    let session = super::super::seed_with_model(&sandbox, &mock, &bin, "lab/mock-1")?;

    // Install Web tool and activate Scout's composite bundle so migrated plans
    // use real runtime agent bindings and pass `ManageWorkflow` input checks.
    let setup_daemon = start(&sandbox, &bin)?;
    let plugin = |args: &[&str]| -> Result<Vec<u8>> {
        Ok(Cli::new(&server, &sandbox)
            .arg("plugin")
            .args(args.iter().copied())
            .success()?
            .stdout)
    };
    let web_str = web_pkg.to_string_lossy().into_owned();
    let scout_str = scout_pkg.to_string_lossy().into_owned();
    plugin(&["install", &web_str])?;
    plugin(&["approve", "tool", "web"])?;
    let checked: Value = serde_json::from_slice(&plugin(&["check", &scout_str])?)?;
    let ext_rev = checked["digest"].as_str().unwrap();
    plugin(&["install", &scout_str])?;
    for (group, member) in [
        ("agents", "scout"),
        ("agents", "reviewer"),
        ("workflows", "scout"),
    ] {
        plugin(&["activate", ext_rev, group, member])?;
    }
    let inventory: nuo_protocol::PluginInventory =
        serde_json::from_slice(&plugin(&["list", "--json"])?)?;
    stop(setup_daemon);
    let wf = inventory
        .bundles
        .iter()
        .find(|b| b.manifest.id == "scout")
        .ok_or("activated scout workflow missing")?;
    let wf_digest = wf.digest.clone();
    let scout_rt = wf
        .manifest
        .agent_bindings
        .get("scout")
        .ok_or("missing scout runtime binding")?
        .clone();
    let reviewer_rt = wf
        .manifest
        .agent_bindings
        .get("reviewer")
        .ok_or("missing reviewer runtime binding")?
        .clone();

    // Legacy `reviewer` role for the legacy team schedule.
    sandbox.write_file(
        &sandbox.config_dir().join("roles/reviewer/role.toml"),
        std::fs::read_to_string(scout_pkg.join("agents/reviewer/agent.toml"))?,
    )?;

    let path = sandbox.config_dir().join("server.toml");
    let legacy_cfg = format!(
        r#"
[collaboration]
spawn=["scout","reviewer","{scout_rt}","{reviewer_rt}"]

[[schedules]]
id="legacy-metered"
session="{session}"
role="reviewer"
prompt="Survey"
every_secs=600
max_runs=9
tracking={{notify="all"}}
[schedules.team]
scouts=[{{domain="one",role="scout"}},{{domain="two",role="scout"}}]
[schedules.team.patrol]
runs_per_cycle=3
recheck_after_secs=600
cycle_budget_nano_usd=200
total_budget_nano_usd=500

[[schedules]]
id="legacy-watch"
enabled=false
session="{session}"
role="reviewer"
prompt="Watch"
every_secs=600
max_runs=6
tracking={{notify="all"}}
[schedules.team]
scouts=[{{domain="one",role="scout"}},{{domain="two",role="scout"}}]
[schedules.team.patrol]
runs_per_cycle=3
recheck_after_secs=600
[schedules.team.watch]
max_deferrals=1
sources=[
  {{domain="one",url="https://one.example/a"}},
  {{domain="two",url="https://two.example/b"}}
]

[[schedules]]
id="legacy-evolving"
enabled=false
session="{session}"
role="reviewer"
prompt="Evolve"
every_secs=600
max_runs=18
tracking={{notify="all"}}
[schedules.team]
scouts=[{{domain="one",role="scout"}},{{domain="two",role="scout"}}]
[schedules.team.patrol]
runs_per_cycle=6
recheck_after_secs=600
[schedules.team.patrol.planning]
min_interval_secs=300
max_interval_secs=1200
[schedules.team.governance]
candidates=[{{domain="three",role="scout"}}]
auto_add=["three"]
[schedules.team.exploration]
idle_cycles=2
[schedules.team.agenda]
auto_start=true
max_probes=2
lifetime_cycles=6
[schedules.team.strategy]
max_probes=4
milestones=[{{id="m1",domain="one",objective="Track",weight=2}}]
[schedules.team.strategy.evolution]
max_changes=2
"#
    );
    sandbox.write_file(&path, &legacy_cfg)?;

    // Run 1 priced legacy cycle so `legacy-metered` accrues real metered cost.
    let answer = json!({"findings":[],"leads":[]});
    mock.queue_json_replies([answer.clone(), answer, json!({"report":"COMPLETE"})]);
    let daemon = start(&sandbox, &bin)?;
    wait_success(&sandbox, "legacy-metered", "waiting", 3)?;
    stop(daemon);

    // Pause `legacy-metered` before snapshot & migration.
    let paused_cfg = legacy_cfg.replace("max_runs=9", "max_runs=9\nenabled=false");
    sandbox.write_file(&path, &paused_cfg)?;
    let before_snap = inspect(&sandbox, &["snapshot", "legacy-metered"])?;
    let legacy_cost = before_snap["committed"]["usage"]["cost_nano_usd"]
        .as_u64()
        .unwrap_or(0);
    assert!(
        legacy_cost > 0,
        "expected metered legacy spend: {before_snap}"
    );
    assert_eq!(before_snap["committed"]["usage"]["incomplete"], false);

    let archive = sandbox.home().join("before-metered.json");
    let receipt = sandbox.home().join("migration-metered.json");
    let python = std::path::Path::new("python3");
    let run_py = |script: &str| {
        Cli::new(python, &sandbox)
            .arg("-B")
            .arg(scout_pkg.join(script))
            .arg("--server")
            .arg(&server)
    };

    run_py("snapshot.py")
        .args(["capture", "legacy-metered"])
        .arg(&archive)
        .success()?;

    // 1. Verify capability matrix classification across all three tiers.
    let assess_tier = |id: &str, snap: Option<&std::path::Path>| -> Result<Value> {
        let mut cmd = Cli::new(python, &sandbox)
            .arg("-B")
            .arg(scout_pkg.join("migrate.py"))
            .arg(&path)
            .args([id, "--assess"]);
        if let Some(s) = snap {
            cmd = cmd.arg("--snapshot").arg(s);
        }
        Ok(serde_json::from_slice(&cmd.success()?.stdout)?)
    };
    let a_watch = assess_tier("legacy-watch", None)?;
    assert_eq!(a_watch["tier"], "direct_fixed_watch", "{a_watch}");
    assert_eq!(a_watch["can_retire_legacy_for_plan"], true);

    let a_metered = assess_tier("legacy-metered", Some(&archive))?;
    assert_eq!(
        a_metered["tier"], "snapshot_assisted_with_review",
        "{a_metered}"
    );
    assert_eq!(a_metered["can_retire_legacy_for_plan"], true);

    let a_evolving = assess_tier("legacy-evolving", None)?;
    assert_eq!(a_evolving["tier"], "retain_legacy_executor", "{a_evolving}");
    assert_eq!(a_evolving["can_retire_legacy_for_plan"], false);
    let blockers = a_evolving["unsupported_retain_legacy"].to_string();
    assert!(
        blockers.contains("governance.auto_add")
            && blockers.contains("agenda.auto_start")
            && blockers.contains("strategy.evolution"),
        "{a_evolving}"
    );

    // 2. Generate two paused replacement drafts bound to activated runtime agents:
    //    - `replacement-dry` verifies ManageWorkflow compatibility and zero-spend rollback (exit 0);
    //    - `replacement-paid` incurs real metered spend and proves rollback refusal (exit 1).
    let make_draft = |new_id: &str, receipt_path: &std::path::Path| -> Result<String> {
        let out = run_py("migrate.py")
            .arg(&path)
            .args(["legacy-metered", new_id, &wf_digest, "Survey", "--snapshot"])
            .arg(&archive)
            .arg("--receipt")
            .arg(receipt_path)
            .args([
                "--scout-agent",
                &scout_rt,
                "--reviewer-agent",
                &reviewer_rt,
                "--page",
                "one=https://one.example/a",
                "--page",
                "two=https://two.example/b",
                "--publisher",
                "one=first",
                "--publisher",
                "two=second",
            ])
            .success()?;
        Ok(String::from_utf8(out.stdout)?)
    };
    let receipt_paid = sandbox.home().join("migration-paid.json");
    let draft_dry = make_draft("replacement-dry", &receipt)?;
    let draft_paid = make_draft("replacement-paid", &receipt_paid)?;
    assert!(
        draft_dry.contains("discover = false")
            && draft_dry.contains("proposals = false")
            && draft_dry.contains("rejected = []"),
        "{draft_dry}"
    );
    sandbox.write_file(&path, format!("{paused_cfg}\n{draft_dry}\n{draft_paid}"))?;

    // 3. Confirm Stage 10-12 `ManageWorkflow` View & Edit work on the migrated draft.
    let daemon = start(&sandbox, &bin)?;
    let managed: Value = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args(["action", "--manage", "replacement-dry", "--json"])
            .success()?
            .stdout,
    )?;
    assert_eq!(managed["runtime"]["state"], "paused", "{managed}");
    let edit_preview: Value = serde_json::from_slice(
        &Cli::new(&bin, &sandbox)
            .args([
                "action",
                "--manage",
                "replacement-dry",
                "edit",
                "--set",
                "proposals=true",
                "--json",
            ])
            .success()?
            .stdout,
    )?;
    assert!(
        edit_preview["confirm"].is_string(),
        "migrated draft must pass ManageWorkflow edit preview: {edit_preview}"
    );
    stop(daemon);

    // 4. Dry-run `replacement-dry` with `selected = []` (0 spend), pause, and reconcile -> exit 0.
    let active_dry = draft_dry.replace("enabled = false", "enabled = true");
    sandbox.write_file(&path, format!("{paused_cfg}\n{active_dry}\n{draft_paid}"))?;
    let daemon = start(&sandbox, &bin)?;
    let dry_row = super::super::wait_for(&sandbox, "replacement-dry", |row| {
        row["attempts"].as_u64().unwrap_or(0) >= 1 && row["active"].is_null()
    })?;
    stop(daemon);
    assert_eq!(dry_row["app"]["tasks"], 0, "{dry_row}");
    assert_eq!(dry_row["app"]["cost_nano_usd"], 0, "{dry_row}");
    sandbox.write_file(&path, format!("{paused_cfg}\n{draft_dry}\n{draft_paid}"))?;

    let rec0 = run_py("reconcile.py")
        .arg(&archive)
        .arg(&receipt)
        .success()?;
    let r0: Value = serde_json::from_slice(&rec0.stdout)?;
    assert_eq!(r0["original_budget_reusable"], true, "{r0}");
    assert_eq!(r0["legacy_cost_nano_usd"], legacy_cost);
    assert_eq!(r0["replacement_cost_nano_usd"], 0);
    assert_eq!(r0["replacement_attempts"], 1);
    assert_eq!(r0["balance_nano_usd"], 500 - legacy_cost);

    // 5. Activate sources on `replacement-paid`, incur real priced spend, pause -> reconcile exits 1.
    let active_paid = draft_paid
        .replace("enabled = false", "enabled = true")
        .replace("active_domains = []", r#"active_domains = ["one", "two"]"#);
    assert!(
        active_paid.contains(r#"active_domains = ["one", "two"]"#),
        "{active_paid}"
    );
    sandbox.write_file(&path, format!("{paused_cfg}\n{draft_dry}\n{active_paid}"))?;
    let bad_json = json!({"key":"rust-version","summary":"1.85.1","url":"https://one.example/a"});
    mock.queue_json_replies([bad_json.clone(), bad_json]);
    let daemon = start(&sandbox, &bin)?;
    let rep_row = super::super::wait_for(&sandbox, "replacement-paid", |row| {
        row["attempts"].as_u64().unwrap_or(0) >= 1 && row["active"].is_null()
    })?;
    stop(daemon);
    let rep_cost = rep_row["app"]["cost_nano_usd"].as_u64().unwrap_or(0);
    assert!(
        rep_cost > 0,
        "replacement should incur real metered spend: {rep_row}"
    );
    assert_eq!(rep_row["app"]["incomplete"], false, "{rep_row}");

    // Pause replacement without mutating identity fields; verify rollback is REFUSED (exit 1).
    let paused_paid = active_paid.replace("enabled = true", "enabled = false");
    sandbox.write_file(&path, format!("{paused_cfg}\n{draft_dry}\n{paused_paid}"))?;
    let rec1 = run_py("reconcile.py")
        .arg(&archive)
        .arg(&receipt_paid)
        .output()?;
    assert_eq!(
        rec1.status.code(),
        Some(1),
        "reconcile must refuse original budget reuse after replacement spend; stderr={}",
        String::from_utf8_lossy(&rec1.stderr)
    );
    let r1: Value = serde_json::from_slice(&rec1.stdout)?;
    assert_eq!(r1["original_budget_reusable"], false, "{r1}");
    assert_eq!(r1["legacy_cost_nano_usd"], legacy_cost);
    assert_eq!(r1["replacement_cost_nano_usd"], rep_cost);
    assert_eq!(r1["replacement_attempts"], 1);
    assert_eq!(r1["balance_nano_usd"], 500 - legacy_cost - rep_cost);
    assert!(
        String::from_utf8_lossy(&rec1.stderr)
            .contains("Original lifetime allowance cannot be reused"),
        "{}",
        String::from_utf8_lossy(&rec1.stderr)
    );
    // Legacy snapshot remains bit-for-bit untouched throughout the drill.
    assert_eq!(
        inspect(&sandbox, &["snapshot", "legacy-metered"])?,
        before_snap
    );
    Ok(())
}
