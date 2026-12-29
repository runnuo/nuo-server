//! Installed media provider, real owner IPC, no external service or API key.
mod provider;

use crate::{
    knowledge::Fixture,
    support::{
        ChildGuard, Cli, Result, serial,
        ws::{connect_ws, next_json},
    },
};
use futures::SinkExt;
use provider::{MP4, Mode, PNG, Studio};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::PathBuf,
    time::{Duration, Instant},
};
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

const PROVIDER: &str = "studio-media";
const PROMPT: &str = "Create a solid teal square for the private preview.";

struct Media {
    f: Fixture,
    studio: Studio,
}

impl Media {
    fn install() -> Result<(Self, ChildGuard)> {
        let f = Fixture::empty()?;
        let studio = Studio::start()?;
        let path = PathBuf::from(std::env::var("NUO_TEST_MEDIA_EXT")?);
        let manifest = fs::read_to_string(path.join("provider.toml"))?;
        let root = "https://studio.example/v1";
        assert_eq!(manifest.matches(root).count(), 1);
        f.sandbox.write_file(
            &f.sandbox.workspace().join(PROVIDER).join("provider.toml"),
            manifest.replace(root, &studio.endpoint()),
        )?;
        let media = Self { f, studio };
        media.grant(&media.studio.endpoint())?;
        let server = media.f.start()?;
        Cli::new(&crate::server_binary(), &media.f.sandbox)
            .args(["plugin", "install", PROVIDER])
            .success()?;
        Ok((media, server))
    }

    fn grant(&self, endpoint: &str) -> Result<()> {
        let path = self.f.sandbox.config_dir().join("media.toml");
        let mut policy = nuo_host::secure_file::create_private_file(&path)?;
        writeln!(
            policy,
            "[[grants]]\nprovider=\"{PROVIDER}\"\nendpoint=\"{endpoint}\""
        )?;
        Ok(())
    }

    fn submit(&self, kind: &str, id: &str) -> Result<Value> {
        let job = self
            .f
            .data(&["media", "submit", PROVIDER, kind, id, PROMPT])?;
        assert_eq!(job["id"], id);
        Ok(job)
    }

    fn wait(&self, id: &str, expected: &str) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let job = self.f.data(&["media", "status", id])?;
            assert_eq!(job["id"], id);
            if job["status"] == expected {
                return Ok(job);
            }
            assert_eq!(job["status"], "pending", "expected {expected}: {job}");
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {expected}: {job}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn denied(&self, args: &[&str]) -> Result<()> {
        let rejected = self
            .f
            .cli()
            .arg("data")
            .args(args.iter().copied())
            .output()?;
        assert!(
            !rejected.status.success(),
            "unexpected success for {args:?}"
        );
        Ok(())
    }

    fn inaccessible(&self, id: &str, expected: &str) -> Result<()> {
        let job = self.wait(id, expected)?;
        assert!(job["artifact"].is_null(), "{job}");
        self.denied(&["media", "download", id, "unavailable"])?;
        assert!(!self.f.sandbox.workspace().join("unavailable").exists());
        Ok(())
    }

    async fn assert_owner_only(&self, id: &str) -> Result<()> {
        let mut ws = connect_ws(&self.f.sandbox).await?;
        let request = nuo_protocol::ControlRequest::ManageKnowledge {
            request: Box::new(nuo_protocol::knowledge::Request::Media(
                nuo_protocol::media::Request::Status { id: id.to_owned() },
            )),
        };
        ws.send(Message::Text(
            json!({"type":"Control","request_id":43,"request":request})
                .to_string()
                .into(),
        ))
        .await?;
        loop {
            let reply = next_json(&mut ws).await?;
            if reply["type"] == "ControlReply" && reply["request_id"] == 43 {
                assert_eq!(reply["ok"], false, "{reply}");
                assert_eq!(reply["code"], "owner_ipc_required");
                assert!(reply["payload"].is_null());
                return Ok(());
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires NUO_TEST_MEDIA_EXT"]
async fn installed_provider_recovers_image_and_video_without_resubmission() -> Result<()> {
    let _serial = serial();
    let (media, mut server) = Media::install()?;
    for (kind, model, mime, bytes) in [
        ("image", "paint-1", "image/png", PNG),
        ("video", "clip-1", "video/mp4", MP4),
    ] {
        let id = Uuid::new_v4().to_string();
        media.studio.set(Mode::Running);
        assert_eq!(media.submit(kind, &id)?["status"], "pending");
        media.studio.wait_for("GET", &id, 1)?;
        assert_eq!(media.submit(kind, &id)?["status"], "pending");
        media.denied(&["media", "submit", PROVIDER, kind, &id, "different prompt"])?;

        // Kill after the upstream acknowledged the PUT. No owner command
        // should be needed to resume polling the saved job on startup.
        drop(server);
        let polls = media.studio.count("GET", &id);
        server = media.f.start()?;
        media.studio.wait_for("GET", &id, polls + 1)?;
        media.studio.set(Mode::Ready);
        let job = media.wait(&id, "ready")?;
        media.assert_owner_only(&id).await?;
        let artifact = &job["artifact"];
        let artifact_id = artifact["id"].as_str().ok_or("missing private artifact")?;
        assert_ne!(artifact_id, id);
        assert_eq!(artifact["media_type"], mime);
        assert_eq!(artifact["bytes"], bytes.len());
        assert_eq!(artifact["sha256"], format!("{:x}", Sha256::digest(bytes)));
        assert_eq!(media.f.data(&["artifacts"])?, json!([]));
        media.denied(&["download", artifact_id, "ordinary"])?;
        assert!(!media.f.sandbox.workspace().join("ordinary").exists());
        let receipt = media.f.data(&["media", "download", &id, kind])?;
        assert_eq!(&receipt, artifact);
        assert_eq!(fs::read(media.f.sandbox.workspace().join(kind))?, bytes);
        media.denied(&["media", "download", &id, kind])?;
        assert_eq!(media.submit(kind, &id)?["status"], "ready");
        media.studio.assert_one_put(
            &id,
            json!({
                "id":id,"kind":kind,"model":model,"prompt":PROMPT
            }),
        );
        assert_eq!(media.studio.count("GET", &format!("{id}/content")), 1);
    }
    assert_eq!(media.f.mock.request_count(), 0);
    crate::stop(server);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_MEDIA_EXT"]
fn cancel_revoke_and_grant_removal_block_private_downloads() -> Result<()> {
    let _serial = serial();
    let (media, server) = Media::install()?;
    let id = Uuid::new_v4().to_string();
    let held = media.studio.hold_poll();
    media.submit("video", &id)?;
    let poll = held.recv_timeout(Duration::from_secs(20))?;
    media.studio.set(Mode::AcceptCancelOnce);
    let reply = media.f.data(&["media", "cancel", &id])?;
    assert_eq!(reply["status"], "cancelled");
    assert!(reply["cancel_confirmed"].is_null());
    // Neither the held GET nor an initial 202 should suppress cancellation.
    media.studio.wait_for("DELETE", &id, 2)?;
    poll.ready();
    media.inaccessible(&id, "cancelled")?;

    media.studio.set(Mode::Ready);
    let revoked = Uuid::new_v4().to_string();
    media.submit("image", &revoked)?;
    media.wait(&revoked, "ready")?;
    let reply = media.f.data(&["media", "revoke", &revoked])?;
    assert_eq!(reply["status"], "revoked");
    media.inaccessible(&revoked, "revoked")?;

    let withdrawn = Uuid::new_v4().to_string();
    media.submit("image", &withdrawn)?;
    media.wait(&withdrawn, "ready")?;
    fs::remove_file(media.f.sandbox.config_dir().join("media.toml"))?;
    media.inaccessible(&withdrawn, "revoked")?;
    media.grant(&media.studio.endpoint())?;
    crate::stop(server);
    let server = media.f.start()?;
    media.inaccessible(&withdrawn, "revoked")?;
    media.inaccessible(&revoked, "revoked")?;
    media.inaccessible(&id, "cancelled")?;
    assert_eq!(media.studio.count("PUT", &id), 1);
    assert_eq!(media.studio.count("GET", &format!("{id}/content")), 0);
    assert_eq!(media.wait(&id, "cancelled")?["cancel_confirmed"], true);
    crate::stop(server);
    Ok(())
}

#[test]
#[ignore = "requires NUO_TEST_MEDIA_EXT"]
fn untrusted_destinations_and_invalid_content_never_publish() -> Result<()> {
    let _serial = serial();
    let (media, server) = Media::install()?;
    let other = Studio::start()?;
    media.grant(&other.endpoint())?;
    let id = Uuid::new_v4().to_string();
    media.denied(&["media", "submit", PROVIDER, "image", &id, PROMPT])?;
    assert_eq!(media.studio.total(), 0);
    assert_eq!(other.total(), 0);

    media.grant(&media.studio.endpoint())?;
    media.studio.set(Mode::Redirect(other.endpoint()));
    let redirect = Uuid::new_v4().to_string();
    media.submit("image", &redirect)?;
    media.inaccessible(&redirect, "failed")?;
    assert_eq!(media.studio.count("PUT", &redirect), 1);
    assert_eq!(other.total(), 0, "the prompt followed a provider redirect");

    media.studio.set(Mode::Malformed);
    let invalid = Uuid::new_v4().to_string();
    media.submit("image", &invalid)?;
    media.inaccessible(&invalid, "failed")?;
    assert_eq!(media.studio.count("GET", &format!("{invalid}/content")), 1);
    assert_eq!(media.f.data(&["artifacts"])?, json!([]));
    crate::stop(server);
    Ok(())
}
