//! Isolated terminal form, real daemon and independently installed provider.
//! The provider sees only a projection. Every mutation stays in the form.
mod fixture;

use crate::support::{Result, serial};
use fixture::{Studio, surface};
use nuo_protocol::computer::{Action, Event, Request, State};
use serde_json::json;
use std::time::Duration;
use tokio::time::timeout;

fn text(target: &str, value: &str) -> Action {
    Action::SetText {
        target: target.into(),
        text: value.into(),
    }
}

fn click(x: u16, y: u16) -> Action {
    Action::Click {
        target: "priority".into(),
        x,
        y,
    }
}

#[tokio::test]
#[ignore = "requires NUO_TEST_COMPUTER_USE_EXT"]
async fn installed_provider_observes_only_permitted_controls_and_applies_reviewed_actions()
-> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    let (mut owner, mut peer, first) = studio.session().await?;
    let mut expected = surface();
    let ticket = owner
        .review(&mut peer, &first, text("team", "Rose"))
        .await?;
    owner
        .send(Request::Approve {
            ticket: ticket.clone(),
        })
        .await?;
    expected.controls[0].state = State::Text("Rose".into());
    assert_eq!(
        owner.next().await?,
        Event::Applied {
            surface: expected.clone()
        }
    );
    let second = peer.observe(&expected).await?;
    assert_ne!(second, first);
    let next_ticket = owner.review(&mut peer, &second, click(1, 3)).await?;
    assert_ne!(ticket, next_ticket);
    owner
        .send(Request::Approve {
            ticket: next_ticket,
        })
        .await?;
    expected.controls[1].state = State::Checkbox(true);
    assert_eq!(
        owner.next().await?,
        Event::Applied {
            surface: expected.clone()
        }
    );
    let third = peer.observe(&expected).await?;
    assert!(third != second && third != first);
    peer.send(json!({"event":"done","observation":third}))
        .await?;
    owner.ended(expected).await?;
    peer.closed(None).await?;
    crate::stop(server);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_COMPUTER_USE_EXT"]
async fn owner_consent_and_live_grant_are_mandatory() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    studio.remote_denied().await?;
    studio.shared_ipc_denied().await?;
    studio.client(false).await?.rejected().await?;
    studio.no_contact().await;

    let (mut owner, mut peer, observation) = studio.session().await?;
    let ticket = owner.review(&mut peer, &observation, click(2, 3)).await?;
    let (idle, waiting, _) = studio.session().await?;
    studio.revoke()?;
    // A periodic revocation check can close the connection before the
    // approval is sent. Either way the only permitted result is refusal.
    let _ = owner.send(Request::Approve { ticket }).await;
    owner.rejected().await?;
    peer.closed(None).await?;
    idle.rejected().await?;
    waiting.closed(None).await?;
    studio.client(true).await?.rejected().await?;
    studio.no_contact().await;
    crate::stop(server);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_COMPUTER_USE_EXT"]
async fn unpermitted_or_stale_proposals_terminate_the_session() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    for operation in [
        text("private", "not observed"),
        text("stock", "read only"),
        click(1, 4), // Right ID, wrong row.
        click(3, 3), // Outside the three checkbox cells.
        text("team", "bad\ncontent"),
    ] {
        let (owner, mut peer, observation) = studio.session().await?;
        peer.propose(&observation, &operation).await?;
        owner.rejected().await?;
        peer.closed(None).await?;
    }

    let (owner, mut peer, observation) = studio.session().await?;
    peer.send(json!({"event":"done","observation":observation,"operation":click(1,3)}))
        .await?;
    owner.rejected().await?;
    peer.closed(None).await?;

    let (mut owner, mut peer, observation) = studio.session().await?;
    owner.review(&mut peer, &observation, click(1, 3)).await?;
    peer.propose(&observation, &text("team", "replace pending"))
        .await?;
    owner.rejected().await?;
    peer.closed(None).await?;

    let (mut owner, mut peer, old) = studio.session().await?;
    let ticket = owner.review(&mut peer, &old, click(1, 3)).await?;
    owner.send(Request::Approve { ticket }).await?;
    let mut expected = surface();
    expected.controls[1].state = State::Checkbox(true);
    assert_eq!(
        owner.next().await?,
        Event::Applied {
            surface: expected.clone()
        }
    );
    assert_ne!(peer.observe(&expected).await?, old);
    peer.propose(&old, &text("team", "stale")).await?;
    owner.rejected().await?;
    peer.closed(None).await?;
    crate::stop(server);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_COMPUTER_USE_EXT"]
async fn takeover_disconnects_automation_and_keeps_manual_control() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    let (mut owner, peer, _) = studio.session().await?;
    owner
        .send(Request::Manual {
            operation: text("private", "before takeover"),
        })
        .await?;
    owner.rejected().await?;
    peer.closed(None).await?;

    for pending in [false, true] {
        let (mut owner, mut peer, observation) = studio.session().await?;
        if pending {
            owner.review(&mut peer, &observation, click(1, 3)).await?;
        }
        // Take over both while the provider stalls and while a review is
        // outstanding. Even the proposed checkbox must remain unchanged.
        owner.send(Request::Takeover).await?;
        assert_eq!(
            timeout(Duration::from_secs(2), owner.next()).await??,
            Event::TakenOver { surface: surface() }
        );
        peer.closed(None).await?;
        let mut expected = surface();
        owner
            .send(Request::Manual {
                operation: text("private", "owner changed this"),
            })
            .await?;
        expected.controls[3].state = State::Text("owner changed this".into());
        assert_eq!(
            owner.next().await?,
            Event::Applied {
                surface: expected.clone()
            }
        );
        owner.send(Request::Finish).await?;
        owner.ended(expected).await?;
    }

    let (mut owner, mut peer, observation) = studio.session().await?;
    let ticket = owner.review(&mut peer, &observation, click(1, 3)).await?;
    owner.send(Request::Takeover).await?;
    assert_eq!(owner.next().await?, Event::TakenOver { surface: surface() });
    peer.closed(None).await?;
    owner.send(Request::Approve { ticket }).await?;
    owner.rejected().await?;
    studio.no_contact().await;
    crate::stop(server);
    Ok(())
}

#[tokio::test]
#[ignore = "requires NUO_TEST_COMPUTER_USE_EXT"]
async fn disconnect_and_ticket_replay_cannot_commit_pending_actions() -> Result<()> {
    let _serial = serial();
    let (studio, server) = Studio::install().await?;
    let (mut owner, mut peer, observation) = studio.session().await?;
    let stale = owner.review(&mut peer, &observation, click(1, 3)).await?;
    drop(owner);
    peer.closed(None).await?;

    // Reproduce the same proposal and form on another connection. An
    // approval issued before disconnect cannot substitute for the new one.
    let (mut owner, mut peer, observation) = studio.session().await?;
    let fresh = owner.review(&mut peer, &observation, click(1, 3)).await?;
    assert_ne!(fresh, stale);
    owner.send(Request::Approve { ticket: stale }).await?;
    owner.rejected().await?;
    peer.closed(None).await?;

    let (mut owner, mut peer, observation) = studio.session().await?;
    owner.review(&mut peer, &observation, click(1, 3)).await?;
    drop(peer);
    owner.rejected().await?;
    studio.no_contact().await;
    crate::stop(server);
    Ok(())
}
