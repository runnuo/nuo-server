//! Exercise the sealed native tool through owner IPC and real model-facing turns.
//! Test packages are copied into independent workspaces before any mutation.
use crate::{
    knowledge::Fixture,
    support::{ChildGuard, Cli, Result, serial},
};
use nuo_protocol::{PluginAdmission, PluginInventory, PluginInventoryEntry};
use serde_json::{Value, json};
use std::{fs, path::PathBuf, time::Duration};

const ID: &str = "sealed-math";
const NAME: &str = "sealed_math";
const INSTALL: &[&str] = &["install", ID, "--isolated"];
const REPLACE: &[&str] = &["install", ID, "--isolated", "--force"];

fn prepare() -> Result<(Fixture, ChildGuard)> {
    let f = Fixture::empty()?;
    let root = PathBuf::from(std::env::var("NUO_TEST_MARKETPLACE_EXT")?);
    let package = f.sandbox.workspace().join(ID);
    fs::create_dir_all(package.join("bin"))?;
    for file in ["tool.toml", "bin/sealed-math"] {
        fs::copy(root.join(file), package.join(file))?;
    }
    f.sandbox.write_file(
        &f.sandbox.config_dir().join("roles/calculator/agent.toml"),
        r#"
schema_version = 5
id = "calculator"
name = "Calculator"
version = "1.0.0"
description = "Multiply integer pairs."
instructions = "Use sealed_math to calculate the requested product."
workspace = "bound"

[dependencies]
tools = ["sealed-math"]

[capabilities]
tools = ["sealed_math"]

[bindings.tools.sealed_math]
package = "sealed-math"
version = "^1"

[permissions]
confined = true
"#,
    )?;
    let server = f.start()?;
    Ok((f, server))
}

fn plugin(f: &Fixture, args: &[&str]) -> Result<Vec<u8>> {
    Ok(Cli::new(&crate::server_binary(), &f.sandbox)
        .arg("plugin")
        .args(args.iter().copied())
        .arg("--json")
        .success()?
        .stdout)
}

fn refused(f: &Fixture, args: &[&str]) -> Result<String> {
    let output = Cli::new(&crate::server_binary(), &f.sandbox)
        .arg("plugin")
        .args(args.iter().copied())
        .output()?;
    assert!(!output.status.success(), "unexpected success: {args:?}");
    Ok(String::from_utf8(output.stderr)?)
}

fn installed(f: &Fixture) -> Result<PluginInventoryEntry> {
    let inventory: PluginInventory = serde_json::from_slice(&plugin(f, &["list"])?)?;
    inventory
        .entries
        .into_iter()
        .find(|row| row.id == ID)
        .ok_or_else(|| "missing tool".into())
}

fn approve(f: &Fixture) -> Result<()> {
    plugin(f, &["approve", "tool", ID])?;
    assert_eq!(installed(f)?.admission, PluginAdmission::Trusted);
    Ok(())
}

fn advertised(request: &Value) -> bool {
    request["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["function"]["name"] == NAME))
}

fn unavailable(f: &Fixture) -> Result<()> {
    let start = f.mock.request_count();
    f.turn_in(
        "calculator",
        "Which tools are enabled?",
        f.sandbox.workspace(),
    )?;
    for request in f
        .mock
        .requests()
        .iter()
        .skip(start)
        .filter_map(|r| r.json())
    {
        assert!(!advertised(&request), "unapproved tool visible to model");
    }
    Ok(())
}

fn multiply(f: &Fixture, a: i32, b: i32, revoke: bool) -> Result<()> {
    let before = f.mock.request_count();
    let file = f.sandbox.workspace().join("private");
    let secret = "host-only-9381";
    fs::write(&file, secret)?;
    f.mock
        .first_tool_call(NAME, json!({"a":a, "b":b, "probe":file}));

    let ask = || f.turn_in("calculator", "Compute the product", f.sandbox.workspace());
    if revoke {
        // Hold the proposed call after the host has exposed this exact tool.
        // The already mounted adapter must recheck admission before dispatch.
        let held = f.mock.hold_request(r#""name":"sealed_math""#);
        std::thread::scope(|scope| -> Result<()> {
            let turn = scope.spawn(ask);
            let response = held.recv_timeout(Duration::from_secs(10))?;
            plugin(f, &["revoke", "tool", ID])?;
            response.send()?;
            turn.join().unwrap()?;
            Ok(())
        })?;
    } else {
        ask()?;
    }
    let requests: Vec<_> = f
        .mock
        .requests()
        .iter()
        .skip(before)
        .filter_map(|r| r.json())
        .filter(|r| r["stream"] == true)
        .collect();
    assert!(
        requests.first().is_some_and(advertised),
        "isolated tool not mounted"
    );
    let message = requests
        .last()
        .and_then(|r| r["messages"].as_array())
        .and_then(|messages| messages.iter().find(|m| m["role"] == "tool"))
        .and_then(|m| m["content"].as_str())
        .ok_or("missing tool result")?;
    assert!(!message.contains(secret));
    assert_eq!(fs::read_to_string(&file)?, secret);
    assert!(!file.with_extension("new").try_exists()?);
    if revoke {
        assert!(
            !message.contains("sealed_math = ") && message.contains("revoked"),
            "{message}"
        );
    } else {
        // The static guest returns this result only if open for reading,
        // writing and creation, fork and socket all received EPERM.
        assert!(message.contains("sentinel access denied"), "{message}");
        let expected = format!("sealed_math = {}", a * b);
        assert_eq!(message.lines().last(), Some(expected.as_str()), "{message}");
    }
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_MARKETPLACE_EXT and Linux x86_64 native isolation"]
fn installed_tool_computes_without_host_access() -> Result<()> {
    let _serial = serial();
    let (f, server) = prepare()?;
    plugin(&f, INSTALL)?;
    assert_eq!(installed(&f)?.runtime, "isolated-stdio");
    approve(&f)?;
    crate::stop(server);
    let _server = f.start()?;
    multiply(&f, 6, 7, false)?;
    multiply(&f, -19, 23, false)?;
    // An altered payload still has a valid static ELF header. Only the
    // digest check should prevent the next session from mounting it.
    let image = f
        .sandbox
        .config_dir()
        .join("tools/sealed-math/bin/sealed-math");
    let original = fs::read(&image)?;
    let mut changed = original.clone();
    changed.push(0);
    fs::write(&image, changed)?;
    assert_eq!(installed(&f)?.admission, PluginAdmission::DigestChanged);
    unavailable(&f)?;
    // Corruption must not block revocation or let the earlier approval
    // reappear when the original bytes are restored.
    fs::write(&image, b"damaged executable")?;
    refused(&f, &["approve", "tool", ID])?;
    plugin(&f, &["revoke", "tool", ID])?;
    fs::write(&image, original)?;
    assert_eq!(installed(&f)?.admission, PluginAdmission::Revoked);
    unavailable(&f)
}

#[test]
#[ignore = "requires NUO_TEST_MARKETPLACE_EXT and Linux x86_64 native isolation"]
fn approval_is_required_and_revocation_blocks_later_calls() -> Result<()> {
    let _serial = serial();
    let (f, _server) = prepare()?;
    plugin(&f, INSTALL)?;
    assert_eq!(installed(&f)?.admission, PluginAdmission::Pending);
    unavailable(&f)?;
    approve(&f)?;
    multiply(&f, 5, 9, true)?;
    assert_eq!(installed(&f)?.admission, PluginAdmission::Revoked);
    unavailable(&f)
}

#[test]
#[ignore = "requires NUO_TEST_MARKETPLACE_EXT and Linux x86_64 native isolation"]
fn upgrade_needs_new_approval_and_cannot_break_dependents() -> Result<()> {
    let _serial = serial();
    let (f, _server) = prepare()?;
    plugin(&f, INSTALL)?;
    approve(&f)?;
    let original = installed(&f)?;
    let path = f.sandbox.workspace().join(ID).join("tool.toml");
    let manifest = fs::read_to_string(&path)?;
    fs::write(&path, manifest.replace("1.0.0", "2.0.0"))?;
    let diagnostic = refused(&f, REPLACE)?;
    assert!(diagnostic.contains("calculator"), "{diagnostic}");
    assert_eq!(installed(&f)?, original);
    fs::write(&path, manifest.replace("1.0.0", "1.0.1"))?;
    // Even a compatible upgrade must stop when a dependent's version
    // constraints cannot be determined.
    let agent = f.sandbox.config_dir().join("roles/calculator/agent.toml");
    let valid = fs::read(&agent)?;
    fs::write(&agent, b"[bindings.tools.sealed_math")?;
    refused(&f, REPLACE)?;
    fs::write(&agent, valid)?;
    assert_eq!(installed(&f)?, original);
    plugin(&f, REPLACE)?;
    let updated = installed(&f)?;
    assert_eq!(updated.version.as_deref(), Some("1.0.1"));
    assert_ne!(updated.digest, original.digest);
    assert_ne!(updated.admission, PluginAdmission::Trusted);
    unavailable(&f)?;
    approve(&f)?;
    multiply(&f, 13, 11, false)
}

#[test]
#[ignore = "requires NUO_TEST_MARKETPLACE_EXT and Linux x86_64 native isolation"]
fn isolated_install_rejects_unsafe_profiles_and_downgrades() -> Result<()> {
    let _serial = serial();
    let (f, _server) = prepare()?;
    let path = f.sandbox.workspace().join(ID).join("tool.toml");
    let manifest = fs::read_to_string(&path)?;
    let legacy = manifest.replace("isolated-stdio", "stdio");
    fs::write(&path, &legacy)?;
    refused(&f, INSTALL)?;
    fs::write(&path, &manifest)?;
    plugin(&f, INSTALL)?;
    approve(&f)?;
    let original = installed(&f)?;
    for change in [
        manifest.replace("1.0.0", "0.9.9"),
        manifest.replace("1.0.0", "1.0.0+rebuild"),
        manifest.replace("Sealed Math", "Reissued Math"),
        manifest
            .replace("1.0.0", "1.0.1")
            .replace("confined = true", "confined = true\nexec = true"),
        legacy.replace("1.0.0", "1.0.1"),
    ] {
        fs::write(&path, change)?;
        refused(&f, REPLACE)?;
        // Ordinary --force must not permit an isolated-to-trusted downgrade.
        refused(&f, &["install", ID, "--force"])?;
        assert_eq!(installed(&f)?, original);
    }
    Ok(())
}
