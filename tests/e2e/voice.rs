//! Independently installed voice provider, local IPC client and loopback
//! WebSocket service. All PCM is synthetic and no audio devices are opened.
mod fixture;

use crate::support::{Result, serial};
use fixture::Studio;
use nuo_protocol::voice::{
    Event,
    Format::{Pcm16Khz, Pcm24Khz},
    Request, encode,
};
use serde_json::json;
use std::time::Duration;
use tokio::time::timeout;

#[tokio::test]
#[ignore = "requires NUO_TEST_VOICE_EXT"]
async fn installed_provider_negotiates_and_streams_both_directions() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    let (mut client, mut peer) = studio.negotiate(vec![Pcm16Khz, Pcm24Khz]).await?;
    peer.send(json!({"event":"ready","format":"pcm16_24000"}))
        .await?;
    assert_eq!(client.next().await?, Event::Ready { format: Pcm24Khz });

    let mic = encode(&[0x42; 960]);
    let speaker = encode(&[0x31; 960]);
    for seq in 0..2 {
        client.capture(&mut peer, seq, &mic).await?;
        // The first playback frame is still unacknowledged when capture
        // advances. The second playback frame arrives before its capture Ack.
        if seq == 1 {
            client.send(Request::Played { seq: 0 }).await?;
            assert_eq!(peer.next().await?, json!({"action":"played","seq":0}));
        }
        peer.playback(&mut client, seq, &speaker).await?;
        peer.send(json!({"event":"ack","seq":seq})).await?;
        assert_eq!(client.next().await?, Event::Ack { seq });
    }
    client.send(Request::Played { seq: 1 }).await?;
    assert_eq!(peer.next().await?, json!({"action":"played","seq":1}));
    client.send(Request::Finish).await?;
    assert_eq!(peer.next().await?, json!({"action":"finish"}));
    // End of capture must still drain the provider's remaining playback.
    peer.playback(&mut client, 2, &speaker).await?;
    client.send(Request::Played { seq: 2 }).await?;
    assert_eq!(peer.next().await?, json!({"action":"played","seq":2}));
    peer.send(json!({"event":"ended"})).await?;
    client.terminal(Event::Ended).await?;
    peer.closed(None).await?;
    crate::stop(server);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_VOICE_EXT"]
async fn consent_owner_and_live_grant_gate_provider_access() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    studio.remote_denied().await?;
    studio.shared_ipc_denied().await?;
    studio.expect_denial(false, "invalid_request").await?;
    studio.grant(&format!("{}/other", studio.endpoint()?))?;
    studio.expect_denial(true, "denied").await?;
    studio.assert_no_contact().await;

    studio.grant(&studio.endpoint()?)?;
    studio.reject_redirect().await?;
    let (mut client, mut peer) = studio.ready().await?;
    let pcm = encode(&[0x32; 640]);
    client.capture(&mut peer, 0, &pcm).await?;
    // A stalled provider and idle owner cannot keep a revoked stream open.
    studio.revoke()?;
    client.rejected("denied").await?;
    peer.closed(None).await?;
    studio.expect_denial(true, "denied").await?;
    studio.assert_no_contact().await;
    crate::stop(server);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_VOICE_EXT"]
async fn invalid_formats_and_overdrawn_credits_close_both_sides() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    // A successful WebSocket handshake alone does not authorize samples.
    let (mut client, peer) = studio.negotiate(vec![Pcm16Khz]).await?;
    client
        .send(Request::Audio {
            seq: 0,
            pcm: encode(&[0x41; 640]),
        })
        .await?;
    client.rejected("protocol").await?;
    peer.closed(None).await?;

    let (client, mut peer) = studio.negotiate(vec![Pcm16Khz]).await?;
    peer.send(json!({"event":"ready","format":"pcm16_24000"}))
        .await?;
    client.rejected("protocol").await?;
    peer.closed(None).await?;

    let (client, mut peer) = studio.ready().await?;
    peer.send(json!({"event":"audio","seq":0,"pcm":encode(&[0x41; 960])}))
        .await?;
    client.rejected("protocol").await?;
    peer.closed(None).await?;

    let pcm = encode(&[0x11; 640]);
    // Keep the state valid for each control message. The malformed shape
    // or undeclared samples alone must close both ends of the stream.
    for invalid in [
        json!(["ack", 0]),
        json!({"event":"ack","seq":0,"pcm":pcm}),
        json!({"event":"ack","seq":0,"url":"https://studio.example/play"}),
    ] {
        let (mut client, mut peer) = studio.ready().await?;
        client.capture(&mut peer, 0, &pcm).await?;
        peer.send(invalid).await?;
        client.rejected("protocol").await?;
        peer.closed(None).await?;
    }
    let (mut client, mut peer) = studio.ready().await?;
    client.send(Request::Finish).await?;
    assert_eq!(peer.next().await?, json!({"action":"finish"}));
    peer.send(json!({"event":"ended","pcm":pcm})).await?;
    client.rejected("protocol").await?;
    peer.closed(None).await?;

    let (mut client, mut peer) = studio.ready().await?;
    client.capture(&mut peer, 0, &pcm).await?;
    client
        .send(Request::Audio {
            seq: 1,
            pcm: pcm.clone(),
        })
        .await?;
    client.rejected("protocol").await?;
    peer.closed(None).await?;

    let (mut client, mut peer) = studio.ready().await?;
    peer.playback(&mut client, 0, &pcm).await?;
    peer.send(json!({"event":"audio","seq":1,"pcm":pcm}))
        .await?;
    client.rejected("protocol").await?;
    peer.closed(None).await?;
    crate::stop(server);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_VOICE_EXT"]
async fn interrupt_and_cancel_drop_pending_audio_without_waiting() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    // Cancel while the provider has accepted Open but has not sent Ready.
    let (mut client, peer) = studio.negotiate(vec![Pcm16Khz]).await?;
    client.send(Request::Cancel).await?;
    timeout(Duration::from_secs(2), client.terminal(Event::Cancelled)).await??;
    peer.closed(Some("cancel")).await?;

    for (command, action, expected) in [
        (Request::Interrupt, "interrupt", Event::Interrupted),
        (Request::Cancel, "cancel", Event::Cancelled),
    ] {
        let (mut client, mut peer) = studio.ready().await?;
        let pcm = encode(&[0x21; 640]);
        client.capture(&mut peer, 0, &pcm).await?;
        peer.playback(&mut client, 0, &pcm).await?;
        // Neither side replenishes the other's credit. The daemon must not
        // wait for Ack, Played, a remote cancellation reply or idle timeout.
        client.send(command).await?;
        timeout(Duration::from_secs(2), client.terminal(expected)).await??;
        peer.closed(Some(action)).await?;
    }
    crate::stop(server);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_VOICE_EXT"]
async fn disconnect_requires_a_fresh_consented_session() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    let (mut client, mut peer) = studio.ready().await?;
    let pcm = encode(&[0x19; 640]);
    client.capture(&mut peer, 0, &pcm).await?;
    drop(client);
    peer.closed(None).await?;

    let (mut client, mut peer) = studio.ready().await?;
    peer.playback(&mut client, 0, &pcm).await?;
    drop(peer);
    client.rejected("provider_unavailable").await?;
    studio.expect_denial(false, "invalid_request").await?;
    studio.assert_no_contact().await;

    // A new consent and negotiation start sequence zero with fresh samples.
    let (mut client, mut peer) = studio.ready().await?;
    let fresh = encode(&[0x30; 640]);
    client.capture(&mut peer, 0, &fresh).await?;
    client.send(Request::Cancel).await?;
    client.terminal(Event::Cancelled).await?;
    peer.closed(Some("cancel")).await?;
    crate::stop(server);
    Ok(())
}
