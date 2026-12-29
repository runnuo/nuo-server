//! One pinned WebSocket per voice connection. No credentials, redirects,
//! fallback, automatic reconnection or provider-controlled error messages.
use super::{DENIED, PROTOCOL, Result};
use crate::providers::grants;
pub(super) use crate::providers::stream::send;
use crate::providers::stream::{self, Socket, UNAVAILABLE};
use nuo_protocol::voice::{Event, Format, VoiceModel};
use std::path::{Path, PathBuf};
const MAX_FRAME: usize = 4096;

#[derive(PartialEq, Eq)]
pub(super) struct Target {
    config: PathBuf,
    provider: String,
    revision: String,
    url: String,
    voice: VoiceModel,
}

impl Target {
    fn load(config: &Path, provider: &str) -> Option<Self> {
        let plugin = grants::voice(config, provider)?;
        let suffix = plugin.manifest.root_url.strip_prefix("http")?;
        Some(Self {
            config: config.into(),
            provider: provider.into(),
            revision: plugin.content_digest,
            url: format!("ws{suffix}/voice"),
            voice: plugin.manifest.voice?,
        })
    }

    pub async fn resolve(config: PathBuf, provider: String) -> Result<Self> {
        tokio::task::spawn_blocking(move || Self::load(&config, &provider))
            .await
            .map_err(|_| DENIED)?
            .ok_or(DENIED)
    }

    pub async fn check(&self) -> Result<()> {
        let current = Self::resolve(self.config.clone(), self.provider.clone()).await?;
        if *self != current {
            return Err(DENIED);
        }
        Ok(())
    }

    pub async fn connect(&self, mut formats: Vec<Format>) -> Result<(Socket, Format)> {
        formats.retain(|format| self.voice.formats.contains(format));
        if formats.is_empty() {
            return Err(PROTOCOL);
        }
        let mut socket = stream::connect(&self.url, MAX_FRAME).await?;
        self.check().await?;
        send(
            &mut socket,
            &serde_json::json!({
                "action": "open", "model": self.voice.model, "formats": formats,
            }),
        )
        .await?;
        loop {
            match next(&mut socket).await? {
                None => continue,
                Some(Event::Ready { format }) if formats.contains(&format) => {
                    self.check().await?;
                    return Ok((socket, format));
                }
                _ => return Err(PROTOCOL),
            }
        }
    }
}

pub(super) async fn next(socket: &mut Socket) -> Result<Option<Event>> {
    match stream::next(socket).await? {
        Some(Event::Error { .. }) => Err(UNAVAILABLE),
        other => Ok(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_host::fsutil::atomic_write_bytes;
    const ID: &str = "studio-voice";
    const POLICY: &[u8] =
        b"[[grants]]\nprovider='studio-voice'\nendpoint='https://studio.example/v1'\n";
    const MANIFEST: &str = "id='studio-voice'\nroot_url='https://studio.example/v1'\n[voice]\nmodel='echo-1'\nformats=['pcm16_16000']\n";

    #[tokio::test]
    async fn voice_grant_and_installed_revision_are_both_required() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let package = root.join("providers/studio-voice/provider.toml");
        let policy = root.join("voice.toml");
        atomic_write_bytes(&package, MANIFEST.as_bytes()).unwrap();
        atomic_write_bytes(&root.join("media.toml"), POLICY).unwrap();
        assert!(Target::load(root, ID).is_none());
        atomic_write_bytes(&policy, &[POLICY, POLICY].concat()).unwrap();
        assert!(Target::load(root, ID).is_none());
        atomic_write_bytes(&policy, POLICY).unwrap();
        let original = Target::load(root, ID).unwrap();
        assert_eq!(original.url, "wss://studio.example/v1/voice");
        original.check().await.unwrap();
        assert_eq!(
            original.connect(vec![Format::Pcm24Khz]).await.err(),
            Some(PROTOCOL)
        );
        atomic_write_bytes(&package, format!("{MANIFEST}# revision\n").as_bytes()).unwrap();
        assert_eq!(original.check().await, Err(DENIED));
        let updated = Target::load(root, ID).unwrap();
        std::fs::remove_file(&policy).unwrap();
        assert_eq!(updated.check().await, Err(DENIED));
    }
}
