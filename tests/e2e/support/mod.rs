//! Hermetic test harness for Nuo's integration and E2E tiers.
//!
//! This crate is deliberately **not** part of the shipped graph: it is a
//! dev-dependency only; production crates must not declare it in
//! `[dependencies]` or `[build-dependencies]`.
//!
//! The harness has three responsibilities:
//!
//! - [`Sandbox`] gives every test a private `NUO_HOME` (config, state, data,
//!   cache, instance) and workspace, and can write the minimal provider files
//!   an E2E run needs.
//! - [`MockProvider`] is a deterministic OpenAI-compatible HTTP/SSE surface.
//!   E2E tests never reach a live provider.
//! - [`Cli`] runs the freshly built `nuo` binary with a bounded timeout and
//!   captures stdout/stderr without pipe deadlocks.
//!
//! Tests that mutate process-global environment variables must not use this
//! crate; E2E tests pass the sandbox environment to child processes instead,
//! so they are safe to run concurrently under nextest.
//!
//! One distinction worth stating, because it is easy to get backwards: a test
//! may *own* a process-wide resource (a child process, a socket) — what it may
//! not do is *measure* a process-wide resource another test can move.

// Dev-only test harness; Unix process-group cleanup uses `libc::kill`.
pub mod cli;
pub mod mock;
pub mod sandbox;
pub(crate) mod streaming;

pub use cli::{ChildGuard, Cli};
pub use mock::MockProvider;
pub use sandbox::Sandbox;

use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Find the enclosing Cargo workspace root using this crate's compile-time
/// location, which is independent of the test process's current directory.
fn workspace_root() -> std::path::PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The freshly built `nuo` binary this test run must exercise.
///
/// Three resolutions, in order of how much the runner guarantees:
///
/// 1. **`NUO_TEST_BIN`** — the nextest `e2e` profile's setup script builds the
///    binary and exports its exact path. This is the guaranteed-fresh path and
///    the one CI uses.
/// 2. **`CARGO_BIN_EXE_nuo`** — set by Cargo for tests of the package that owns
///    the binary.
/// 3. **A freshness-verified probe** of the target directory this test binary
///    was built into (the private `probe_target_binary`). This exists so the E2E tier
///    is runnable through plain libtest (`cargo test`) without a runner-specific
///    environment variable — but it **refuses** a candidate older than the
///    newest source that could have produced it, because testing a stale binary
///    is worse than not testing at all.
pub fn binary_path() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("NUO_TEST_BIN") {
        return Ok(PathBuf::from(path));
    }
    if let Some(path) = option_env!("CARGO_BIN_EXE_nuo") {
        return Ok(PathBuf::from(path));
    }
    probe_target_binary()
}

fn cli_root() -> PathBuf {
    std::env::var_os("NUO_CLI_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let root = workspace_root();
            root.with_file_name(if root.ends_with("nuo-server-local") {
                "nuo-cli-local"
            } else {
                "nuo-cli"
            })
        })
}

/// Resolve `target/<profile>/nuo` from the running test executable's own path,
/// accepting it only when it is **not older than the newest workspace source**.
///
/// The staleness rule is the whole point of this function. `cargo test` does not
/// build a foreign package's binary, so the located file may be from an older
/// commit; a suite that ran it anyway would report green for code nobody built.
/// Comparing against the newest sibling CLI `crates/**/*.rs` (and every `Cargo.toml`)
/// modification time can only produce false *refusals*, never a false pass, so
/// the failure mode is "rebuild it", not "silently test the wrong thing".
fn probe_target_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("cannot locate this test executable to find `nuo`: {e}"))?;
    let name = if cfg!(windows) { "nuo.exe" } else { "nuo" };

    // Walk up to the profile directory (`target/<profile>`), which is the
    // nearest ancestor holding the binary. Nextest's per-test directory
    // (`target/<profile>/build/<pkg>/<hash>/out`) and libtest's
    // (`target/<profile>/deps`) both sit under it.
    let mut candidate = None;
    // An explicit or local CLI checkout must win over stale shared targets.
    if std::env::var_os("NUO_CLI_ROOT").is_none() && !workspace_root().ends_with("nuo-server-local")
    {
        for ancestor in exe.ancestors().skip(1) {
            let path = ancestor.join(name);
            if path.is_file() {
                candidate = Some(path.canonicalize().unwrap_or(path));
                break;
            }
        }
    }
    if candidate.is_none() {
        let sibling = cli_root().join("target/debug").join(name);
        if sibling.is_file() {
            candidate = Some(sibling.canonicalize().unwrap_or(sibling));
        }
    }
    let Some(candidate) = candidate else {
        return Err(format!(
            "no `nuo` binary beside this test executable ({}); build it with \
             `cargo build --locked --bin nuo` in the matching CLI checkout, or enter E2E through \
             `cargo nextest run --profile e2e` in the server workspace (its setup script exports \
             NUO_TEST_BIN)",
            exe.display()
        )
        .into());
    };

    // Freshness: the binary must be at least as new as any source that could
    // have produced it.
    if let (Some(binary_time), Some((source, source_time))) = (mtime(&candidate), newest_source())
        && binary_time < source_time
    {
        let age = source_time
            .duration_since(binary_time)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        return Err(format!(
            "the `nuo` binary at {} is stale: {source} is newer than it by {age}s, so the \
             binary does not correspond to the code under test. Rebuild it with \
             `cargo build --locked --bin nuo` in the matching CLI checkout, or enter E2E through \
             `cargo nextest run --profile e2e` in the server workspace",
            candidate.display(),
            source = source.display()
        )
        .into());
    }

    Ok(candidate)
}

/// The newest modification time across the sources that could have produced the
/// `nuo` binary: every `crates/**/*.rs` except test-only code, and every
/// `Cargo.toml`.
///
/// Test-only modules (`tests.rs`, `tests/`, `testdata/`) are compiled out of
/// the library and the binary, so edits to them cannot make `nuo` stale.
///
/// Without the second exclusion, editing any test — the most common edit in this
/// repository — would refuse a perfectly current binary, and a check that cries
/// wolf gets bypassed.
///
/// Cached: `binary_path()` is called once per E2E test, and the tree walk reads
/// thousands of metadata records.
fn newest_source() -> Option<(std::path::PathBuf, std::time::SystemTime)> {
    static NEWEST: std::sync::OnceLock<Option<(std::path::PathBuf, std::time::SystemTime)>> =
        std::sync::OnceLock::new();
    NEWEST
        .get_or_init(|| {
            let cli = cli_root();
            let lib = workspace_root().join("../nuo-lib");
            let mut newest: Option<(std::path::PathBuf, std::time::SystemTime)> = None;
            let mut consider = |path: &std::path::Path| {
                if let Some(time) = mtime(path)
                    && newest.as_ref().is_none_or(|(_, current)| time > *current)
                {
                    newest = Some((path.to_path_buf(), time));
                }
            };
            let mut stack = vec![cli.join("crates"), cli.join("src")];
            consider(&cli.join("Cargo.toml"));
            consider(&cli.join("Cargo.lock"));
            if std::env::var_os("NUO_CLI_ROOT").is_some() {
                consider(&lib.join("Cargo.toml"));
                for name in ["nuo-protocol", "nuo-host", "nuo-ui-view"] {
                    stack.push(lib.join("crates").join(name));
                }
            }
            while let Some(dir) = stack.pop() {
                // Test-only trees: never compiled into the library or the binary.
                let excluded = dir
                    .file_name()
                    .is_some_and(|name| name == "tests" || name == "testdata");
                if excluded {
                    continue;
                }
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        stack.push(path);
                        continue;
                    }
                    // Every manifest, plus every source that is not a test module
                    // (see the doc comment for why those two classes are the ones
                    // that can change the binary).
                    let is_manifest = path.file_name().is_some_and(|name| name == "Cargo.toml");
                    let is_test_only = path.file_name().is_some_and(|name| name == "tests.rs");
                    let is_source = path.extension().is_some_and(|ext| ext == "rs");
                    if is_manifest || (is_source && !is_test_only) {
                        consider(&path);
                    }
                }
            }
            newest
        })
        .clone()
}

fn mtime(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Boxed error used by test helpers. Tests can return `crate::support::Result<()>`
/// from a `#[test]` function, so setup failures report the underlying cause.
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// A held claim on a **process-wide fact**: the test that takes it runs alone.
///
/// Some suites cannot be isolated, only serialized: a test that impersonates
/// the server (`process::id()` in a discovery record), that reads the ambient
/// `nuo_host::paths::get()`, or that measures a process-wide resource such as a
/// file-descriptor census. Two of those in flight at once do not merely race —
/// they *change each other's inputs*, so the failure looks like a product bug
/// and moves between runs.
///
/// Nextest expresses this with the `e2e-serial` test group; this guard is the
/// same rule stated in code, so the constraint also holds under plain libtest
/// and cannot be lost by editing a runner config. Every E2E test takes it as its
/// first statement.
///
/// The lock is *not* poisoning-sensitive on purpose: one failing test must not
/// turn every later test into a mystery failure.
#[must_use = "the claim ends the moment the guard is dropped; bind it for the test's body"]
pub fn serial() -> SerialGuard {
    static CLAIM: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SerialGuard {
        _guard: CLAIM
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()),
    }
}

/// Proof that this test holds the process-wide claim; see [`serial`].
pub struct SerialGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// Poll `probe` until it yields `Some`, or fail after `timeout`.
///
/// Used for process-level facts (discovery file written, server stopped) that
/// have no in-process notification edge.
pub fn eventually<T>(timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> Result<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return Ok(value);
        }
        if Instant::now() >= deadline {
            return Err(format!("condition was not met within {timeout:?}").into());
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
pub(crate) mod ws;
