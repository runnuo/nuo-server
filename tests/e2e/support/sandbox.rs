//! Isolated `NUO_HOME` and workspace fixtures.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tempfile::TempDir;

use crate::support::Result;

/// A private instance root plus a project workspace.
///
/// Layout:
///
/// ```text
/// <root>/
///   home/nuo-server/{config,state,data,cache,instance}
///   workspace/
/// ```
///
/// `command` exports `NUO_HOME` and removes any ambient per-category
/// `NUO_*_DIR` overrides, so a developer's shell configuration cannot leak
/// real state into a test.
pub struct Sandbox {
    root: TempDir,
    home: PathBuf,
    workspace: PathBuf,
}

impl Sandbox {
    /// Create a fresh sandbox.
    pub fn new() -> Result<Self> {
        let root = tempfile::tempdir()?;
        let home = root.path().join("home");
        let workspace = root.path().join("workspace");
        for dir in [
            home.join("nuo-server/config"),
            home.join("nuo-server/state"),
            home.join("nuo-server/data"),
            home.join("nuo-server/cache"),
            home.join("nuo-server/instance"),
        ] {
            fs::create_dir_all(&dir)?;
        }
        fs::create_dir_all(&workspace)?;
        Ok(Self {
            root,
            home,
            workspace,
        })
    }

    /// Instance root exported as `NUO_HOME`.
    pub fn home(&self) -> &Path {
        &self.home
    }

    /// The project directory the CLI runs in.
    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Resolved `<NUO_HOME>/nuo-server/config` directory.
    pub fn config_dir(&self) -> PathBuf {
        self.home.join("nuo-server/config")
    }

    /// Resolved `<NUO_HOME>/nuo-server/state` directory.
    pub fn state_dir(&self) -> PathBuf {
        self.home.join("nuo-server/state")
    }

    /// Resolved `<NUO_HOME>/nuo-server/data` directory.
    pub fn data_dir(&self) -> PathBuf {
        self.home.join("nuo-server/data")
    }

    /// Server discovery record.
    pub fn discovery_path(&self) -> PathBuf {
        self.home.join("nuo-server/instance/server.json")
    }

    /// Build a `nuo` command with the sandbox environment and workspace cwd.
    pub fn command(&self, bin: &Path) -> Command {
        let mut command = Command::new(bin);
        command
            .env("NUO_HOME", &self.home)
            // These take precedence over NUO_HOME and are interpreted as
            // application-suffixed roots, not category directories. Remove
            // every component's overrides so the ambient shell cannot leak
            // state into the server or its spawned CLI.
            .env_remove("NUO_SERVER_CONFIG_DIR")
            .env_remove("NUO_SERVER_STATE_DIR")
            .env_remove("NUO_SERVER_DATA_DIR")
            .env_remove("NUO_SERVER_CACHE_DIR")
            .env_remove("NUO_CLI_CONFIG_DIR")
            .env_remove("NUO_CLI_STATE_DIR")
            .env_remove("NUO_CLI_DATA_DIR")
            .env_remove("NUO_CLI_CACHE_DIR")
            .env_remove("NUO_DESKTOP_CONFIG_DIR")
            .env_remove("NUO_DESKTOP_STATE_DIR")
            .env_remove("NUO_DESKTOP_DATA_DIR")
            .env_remove("NUO_DESKTOP_CACHE_DIR")
            .env("HOME", self.root.path())
            .env("NUO_PORT", "0")
            .env("NUO_UPDATE_MANIFEST_URL", "disabled://offline.invalid")
            .env("NO_COLOR", "1")
            .env("TERM", "dumb")
            .current_dir(&self.workspace)
            .stdin(Stdio::null());
        command
    }

    /// Write a file under the sandbox, creating parent directories.
    pub fn write_file(&self, path: &Path, contents: impl AsRef<[u8]>) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, contents)?;
        Ok(())
    }

    /// Configure one user-declared OpenAI-compatible provider and make it the
    /// default connection.
    ///
    /// Writes the four files a `--headless` turn needs:
    /// `model_providers.toml`, `connections.toml`, `credentials.toml`, and
    /// `client.toml`. The provider's catalog is static (`source = "none"`), so
    /// no live `/models` request is made.
    pub fn configure_openai_mock(
        &self,
        provider: &str,
        connection: &str,
        model: &str,
        base_url: &str,
    ) -> Result<()> {
        atom(provider, "provider id")?;
        atom(connection, "connection name")?;
        string_value(model, "model id")?;
        string_value(base_url, "base url")?;

        let api_root = format!("{}/v1", base_url.trim_end_matches('/'));
        let providers = format!(
            "version = 1\n\
             \n\
             [providers.{provider}]\n\
             root_url = \"{api_root}\"\n\
             default_protocol = \"openai-chat-completions\"\n\
             catalog = {{ source = \"none\" }}\n\
             \n\
             [[model_providers.{provider}.inject]]\n\
             id = \"{model}\"\n"
        );
        self.write_file(&self.config_dir().join("model_providers.toml"), providers)?;

        let connections = format!(
            "[[connections]]\n\
             name = \"{connection}\"\n\
             provider = \"{provider}\"\n"
        );
        self.write_file(&self.state_dir().join("connections.toml"), connections)?;

        let credentials = format!("[connections]\n{connection} = \"test-key\"\n");
        self.write_file(&self.state_dir().join("credentials.toml"), credentials)?;

        let client = format!(
            "[connection]\n\
             default_connection = \"{connection}\"\n\
             default_model = \"{model}\"\n"
        );
        self.write_file(&self.config_dir().join("client.toml"), client)?;
        Ok(())
    }

    /// Launch the standalone host and retain ownership of the exact child.
    pub fn spawn_server_fg(&self, server: &Path) -> Result<crate::support::ChildGuard> {
        Ok(crate::support::ChildGuard::new(
            self.command(server).args(["--port", "0"]).spawn()?,
        ))
    }
}

fn atom(value: &str, field: &str) -> Result<()> {
    if !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
    {
        Ok(())
    } else {
        Err(
            format!("{field} `{value}` must contain only ASCII letters, digits, `-`, or `_`")
                .into(),
        )
    }
}

fn string_value(value: &str, field: &str) -> Result<()> {
    if value.is_empty() || value.chars().any(|c| matches!(c, '"' | '\\' | '\n' | '\r')) {
        Err(format!("{field} `{value}` cannot be represented in TOML").into())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_exports_an_isolated_instance_root() {
        let sandbox = Sandbox::new().unwrap();
        assert!(sandbox.config_dir().is_dir());
        assert!(sandbox.workspace().is_dir());

        let mut command = sandbox.command(Path::new("/bin/true"));
        let environment: std::collections::HashMap<_, _> = command.get_envs().collect();
        assert_eq!(
            environment
                .get(std::ffi::OsStr::new("NUO_HOME"))
                .copied()
                .flatten(),
            Some(sandbox.home().as_os_str())
        );
        let _ = command.args(["--version"]);
    }

    #[test]
    fn openai_mock_configuration_writes_a_complete_default_route() {
        let sandbox = Sandbox::new().unwrap();
        sandbox
            .configure_openai_mock("mock-provider", "mock", "mock-1", "http://127.0.0.1:1")
            .unwrap();

        let providers =
            fs::read_to_string(sandbox.config_dir().join("model_providers.toml")).unwrap();
        assert!(providers.contains("[providers.mock-provider]"));
        assert!(providers.contains("root_url = \"http://127.0.0.1:1/v1\""));
        assert!(providers.contains("[[model_providers.mock-provider.inject]]"));

        let connections = fs::read_to_string(sandbox.state_dir().join("connections.toml")).unwrap();
        assert!(connections.contains("provider = \"mock-provider\""));

        let client = fs::read_to_string(sandbox.config_dir().join("client.toml")).unwrap();
        assert!(client.contains("default_connection = \"mock\""));
        assert!(client.contains("default_model = \"mock-1\""));
    }

    #[test]
    fn invalid_toml_tokens_are_rejected() {
        let sandbox = Sandbox::new().unwrap();
        assert!(
            sandbox
                .configure_openai_mock("bad\nprovider", "mock", "m", "http://127.0.0.1:1")
                .is_err()
        );
        assert!(
            sandbox
                .configure_openai_mock("mock", "mock", "bad\nmodel", "http://127.0.0.1:1")
                .is_err()
        );
    }
}
