//! The installed workflow names roles. Only the local owner names the model
//! routes that can receive the private objective and the prior step's answer.
use super::super::{PARENT, wait_for};
use super::{
    Cli, MockProvider, Result, Sandbox, Value, binary_path, seed_parent, server_binary, start, stop,
};
use crate::support::mock::RecordedRequest;
use std::path::PathBuf;
use std::time::Duration;

const OBJECTIVE: &str = "PRIVATE_DISPATCH_792";
const DRAFT: &str = "DRAFT_FROM_LAB";
const REPORT: &str = "REVIEW_FROM_PEER";
const BASE_CONNECTIONS: &str = r#"
[[connections]]
name="mock"
provider="mock-provider"
[[connections]]
name="draft"
provider="relay-a"
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    SeparateRoles,
    ExpensivePrimary,
    AllowFallback,
    NoFallback,
    RevokePrivate,
    PriceIncrease,
    MovedEndpoint,
    PrimaryBudgetOnly,
    InsufficientBudget,
    ConnectionBudget,
    Redirect,
    LiveRevocation,
}

struct Pipeline {
    sandbox: Sandbox,
    bin: PathBuf,
    session: String,
    digest: String,
    default: MockProvider,
    first: MockProvider,
    second: MockProvider,
}

impl Pipeline {
    fn new() -> Result<Self> {
        let sandbox = Sandbox::new()?;
        let bin = binary_path()?;
        // Give the saved parent a working default route, separate from both
        // workflow routes, so an implicit fallback is observable on the wire.
        let default = MockProvider::with_response("unexpected default")?;
        let session = seed_parent(&sandbox, &default, &bin)?;
        let installed = Cli::new(&server_binary(), &sandbox)
            .args(["app", "install"])
            .arg(std::env::var("NUO_TEST_MULTI_MODEL_EXT")?)
            .success()?;
        let metadata: Value = serde_json::from_slice(&installed.stdout)?;
        let digest = metadata["sha256"]
            .as_str()
            .ok_or("missing digest")?
            .to_owned();
        sandbox.write_file(
            &sandbox.state_dir().join("credentials.toml"),
            r#"
[connections]
mock="test-key"
draft="draft-key"
review="review-key"
"#,
        )?;
        Ok(Self {
            sandbox,
            bin,
            session,
            digest,
            default,
            first: MockProvider::with_response(DRAFT)?,
            second: MockProvider::with_response(REPORT)?,
        })
    }

    fn providers(&self, case: Case) -> Result<()> {
        let mut connections = format!(
            r#"{BASE_CONNECTIONS}
[[connections]]
name="review"
provider="relay-b"
"#
        );
        if case == Case::ConnectionBudget {
            connections.push_str(
                r#"
[connections.budget]
mode="local"
period="total"
limit=0.00003
currency="USD"
"#,
            );
        }
        self.sandbox.write_file(
            &self.sandbox.state_dir().join("connections.toml"),
            connections,
        )?;
        let mut config = String::from("version=1\n");
        let destination = if case == Case::MovedEndpoint {
            &self.default
        } else {
            &self.second
        };
        for (provider, model, server) in [
            ("mock-provider", "mock-1", &self.default),
            ("relay-a", "lab/mock-1", &self.first),
            ("relay-b", "peer/mock-2", destination),
        ] {
            config.push_str(&format!(
                r#"
[providers.{provider}]
root_url="{}/v1"
default_protocol="openai-chat-completions"
catalog={{source="none"}}
[[model_providers.{provider}.inject]]
id="{model}"
context_window=8192
max_output_tokens=1024
"#,
                server.base_url()
            ));
        }
        self.sandbox.write_file(
            &self.sandbox.config_dir().join("model_providers.toml"),
            config,
        )?;

        // Price the upstream named by each relay. With 5 input + 1 output
        // token the two calls cost 14 and 28 nano-USD respectively.
        let lab_rate = if case == Case::ExpensivePrimary { 6 } else { 2 };
        let peer_rate = if case == Case::PriceIncrease { 6 } else { 4 };
        for (id, model, server, rate) in [
            ("lab", "mock-1", &self.first, lab_rate),
            ("peer", "mock-2", &self.second, peer_rate),
        ] {
            self.sandbox.write_file(
                &self
                    .sandbox
                    .config_dir()
                    .join(format!("providers/{id}/provider.toml")),
                format!(
                    r#"
schema_version=1
id="{id}"
name="{id}"
root_url="{}/v1"
default_protocol="openai-chat-completions"
models=["{model}"]
[[pricing]]
models=["{model}"]
[pricing.card]
currency="USD"
[[pricing.card.tiers]]
input_standard_nano_per_m={}
output_standard_nano_per_m={}
cache_read_nano_per_m=0
cache_write_nano_per_m=0
"#,
                    server.base_url(),
                    rate * 1_000_000,
                    rate * 2_000_000
                ),
            )?;
        }
        Ok(())
    }

    fn run(&self, case: Case) -> Result<Value> {
        self.run_with(case, || Ok(()))
    }

    fn run_with(&self, case: Case, after_start: impl FnOnce() -> Result<()>) -> Result<Value> {
        self.providers(case)?;
        let id = format!("review-{case:?}").to_ascii_lowercase();
        let trigger = if case == Case::SeparateRoles {
            r#"on_event="review-request""#
        } else {
            "every_secs=60"
        };
        let roles = if case == Case::SeparateRoles {
            r#"["skill"]"#
        } else {
            r#"["explore","skill"]"#
        };
        let budget = match case {
            Case::InsufficientBudget => 1,
            // Full-window reserves are 20,480 for lab and 40,960 for peer.
            Case::PrimaryBudgetOnly => 30_000,
            _ => 1_000_000_000,
        };
        self.sandbox.write_file(
            &self.sandbox.config_dir().join("server.toml"),
            format!(
                r#"
[collaboration]
spawn=["explore","skill"]
[[schedules]]
id="{id}"
session="{}"
agent="explore"
prompt="{OBJECTIVE}"
{trigger}
max_runs=1
[schedules.app]
id="dual-review"
sha256="{}"
state_version=1
max_tasks=2
delegates=["skill"]
max_cost_nano_usd={budget}
[schedules.app.routing]
private=true
max_nano_per_m=10000000
fallback_on_rate_limit={}
[[schedules.app.routing.routes]]
roles=["explore"]
connection="draft"
provider="relay-a"
model="lab/mock-1"
endpoint="{}/v1"
allow_private=true
[[schedules.app.routing.routes]]
roles={roles}
connection="review"
provider="relay-b"
model="peer/mock-2"
endpoint="{}/v1"
allow_private={}
"#,
                self.session,
                self.digest,
                !matches!(case, Case::NoFallback | Case::ExpensivePrimary),
                self.first.base_url(),
                self.second.base_url(),
                case != Case::RevokePrivate
            ),
        )?;
        let prior = self.default.request_count();
        let daemon = start(&self.sandbox, &self.bin)?;
        if case == Case::SeparateRoles {
            Cli::new(&self.bin, &self.sandbox)
                .args(["action", &id, "run", "review-001"])
                .success()?;
        }
        after_start()?;
        let row = wait_for(&self.sandbox, &id, |r| r["state"] == "finished")?;
        stop(daemon);
        assert_eq!(
            self.default.request_count(),
            prior,
            "{case:?}: unexpected default call"
        );
        assert_eq!(row["attempts"], 1, "{row}");
        Ok(row)
    }
}

fn check_request(request: &RecordedRequest, model: &str, credential: &str) {
    assert_eq!(request.path, "/v1/chat/completions");
    assert_eq!(request.headers["authorization"], credential);
    let body = request.json().unwrap();
    assert_eq!(body["model"], model);
    assert_ne!(body["stream"], true);
    assert!(body["tools"].is_null() || body["tools"].as_array().unwrap().is_empty());
    assert!(body["messages"].to_string().contains(OBJECTIVE));
    assert!(!request.body.contains(PARENT));
}

#[test]
#[ignore = "requires NUO_TEST_MULTI_MODEL_EXT"]
fn installed_pipeline_routes_and_prices_each_step() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Pipeline::new()?;
    let row = f.run(Case::SeparateRoles)?;
    assert_eq!(row["last_outcome"], "succeeded", "{row}");
    let first = f.first.requests();
    let second = f.second.requests();
    assert_eq!((first.len(), second.len()), (1, 1));
    check_request(&first[0], "lab/mock-1", "Bearer draft-key");
    check_request(&second[0], "peer/mock-2", "Bearer review-key");
    assert!(!first[0].body.contains(DRAFT));
    assert!(second[0].body.contains(DRAFT));
    assert_eq!(row["history"][0]["detail"], REPORT);
    let app = &row["app"];
    assert_eq!(app["tasks"], 2);
    assert_eq!(app["requests"], 2);
    assert_eq!(app["tokens"], 12);
    assert_eq!(app["cost_nano_usd"], 42);
    assert_eq!(app["incomplete"], false);
    for (i, role, cost) in [(0, "explore", 14), (1, "skill", 28)] {
        let charge = &app["charges"][i];
        assert_eq!(charge["role"], role);
        assert_eq!(charge["requests"], 1);
        assert_eq!(charge["tokens"], 6);
        assert_eq!(charge["cost_nano_usd"], cost);
    }
    // A successful draft cannot grant permission to share it in step two.
    let denied = f.run(Case::RevokePrivate)?;
    assert_eq!(denied["last_outcome"], "failed", "{denied}");
    assert_eq!(denied["app"]["cost_nano_usd"], 14);
    assert_eq!(f.first.request_count(), 2);
    assert_eq!(f.second.request_count(), 1);

    // Nothing left the host for the disallowed price. Moving to the next
    // eligible route requires no opt-in to replay a sent request.
    let local = f.run(Case::ExpensivePrimary)?;
    assert_eq!(local["last_outcome"], "succeeded", "{local}");
    assert_eq!(f.first.request_count(), 2);
    assert_eq!(f.second.request_count(), 3);
    assert_eq!(local["app"]["requests"], 2);
    assert_eq!(local["app"]["cost_nano_usd"], 56);
    assert_eq!(local["app"]["incomplete"], false);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_MULTI_MODEL_EXT"]
fn rate_limit_fallback_rechecks_grants_prices_and_budget() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Pipeline::new()?;
    f.first.rate_limit();
    let row = f.run(Case::AllowFallback)?;
    assert_eq!(row["last_outcome"], "succeeded", "{row}");
    assert_eq!(f.first.request_count(), 1);
    check_request(&f.first.requests()[0], "lab/mock-1", "Bearer draft-key");
    let second = f.second.requests();
    assert_eq!(second.len(), 2);
    for request in &second {
        check_request(request, "peer/mock-2", "Bearer review-key");
    }
    assert!(!second[0].body.contains(REPORT));
    assert!(second[1].body.contains(REPORT));
    assert_eq!(row["history"][0]["detail"], REPORT);
    let app = &row["app"];
    assert_eq!(app["requests"], 3);
    assert_eq!(app["tokens"], 12);
    assert_eq!(app["cost_nano_usd"], 56);
    assert_eq!(app["incomplete"], false);
    assert_eq!(app["charges"][0]["requests"], 2);
    assert_eq!(app["charges"][0]["cost_nano_usd"], 28);

    // Restart with a fresh one-shot schedule. Each change independently
    // prevents the same private objective from reaching the fallback.
    for case in [
        Case::SeparateRoles,
        Case::NoFallback,
        Case::RevokePrivate,
        Case::PriceIncrease,
        Case::MovedEndpoint,
        Case::PrimaryBudgetOnly,
        Case::ConnectionBudget,
        Case::InsufficientBudget,
    ] {
        let before = f.first.request_count();
        let row = f.run(case)?;
        let sent = usize::from(case != Case::InsufficientBudget);
        assert_eq!(f.first.request_count() - before, sent, "{case:?}: {row}");
        assert_eq!(f.second.request_count(), second.len(), "{case:?}: {row}");
        assert_eq!(row["last_outcome"], "failed", "{case:?}: {row}");
        assert_eq!(row["app"]["requests"], sent, "{case:?}: {row}");
        assert_eq!(row["app"]["cost_nano_usd"], 0, "{case:?}: {row}");
        assert_eq!(row["app"]["incomplete"], case == Case::NoFallback, "{row}");
    }
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_MULTI_MODEL_EXT"]
fn fallback_rechecks_live_connection_and_never_follows_redirects() -> Result<()> {
    let _serial = crate::support::serial();
    let f = Pipeline::new()?;
    f.first.rate_limit();
    for case in [Case::Redirect, Case::LiveRevocation] {
        let before = f.first.request_count();
        let held = f.first.hold_request(OBJECTIVE);
        let row = f.run_with(case, || {
            let pending = held.recv_timeout(Duration::from_secs(20))?;
            assert_eq!(f.second.request_count(), 0);
            if case == Case::Redirect {
                // Even an eligible fallback is not a valid redirect target.
                pending.redirect(&format!("{}/v1/chat/completions", f.second.base_url()))?;
            } else {
                // Withdraw only the review connection while the primary's
                // unbilled 429 is still in flight. Its credential remains.
                f.sandbox.write_file(
                    &f.sandbox.state_dir().join("connections.toml"),
                    BASE_CONNECTIONS,
                )?;
                pending.send()?;
            }
            Ok(())
        })?;
        assert_eq!(f.first.request_count(), before + 1, "{case:?}: {row}");
        check_request(
            &f.first.requests()[before],
            "lab/mock-1",
            "Bearer draft-key",
        );
        assert_eq!(f.second.request_count(), 0, "{case:?}: {row}");
        assert_eq!(row["last_outcome"], "failed", "{case:?}: {row}");
        assert_eq!(row["app"]["requests"], 1, "{row}");
        assert_eq!(row["app"]["cost_nano_usd"], 0, "{row}");
        // A redirect leaves billing unknown. Only the explicit 429 was unbilled.
        assert_eq!(row["app"]["incomplete"], case == Case::Redirect, "{row}");
    }
    Ok(())
}
