//! Reopen the completed headless thread and ask the host to reverse its edit.
use crate::support::{
    Result, Sandbox,
    ws::{WsStream, connect_ws, next_json},
};
use futures::SinkExt;
use nuo_protocol::{
    AgentRequest, AgentResponse, CommandResult, RoundEvent, ThreadPhase, ThreadTarget, wire::Wire,
};
use tokio_tungstenite::tungstenite::Message;

async fn send(ws: &mut WsStream, frame: Wire) -> Result<()> {
    ws.send(Message::Text(serde_json::to_string(&frame)?.into()))
        .await?;
    Ok(())
}

async fn response(ws: &mut WsStream, session: &str) -> Result<AgentResponse> {
    loop {
        match serde_json::from_value::<Wire>(next_json(ws).await?)? {
            Wire::Subscribed { thread_id, .. } => assert_eq!(thread_id, session),
            Wire::Response {
                thread_id,
                response,
                ..
            } => {
                assert_eq!(thread_id, session);
                match response {
                    AgentResponse::Error(message) => return Err(message.into()),
                    AgentResponse::Exit => return Err("thread exited before reply".into()),
                    other => return Ok(other),
                }
            }
            Wire::Error { message, .. } => return Err(message.into()),
            other => return Err(format!("unexpected thread frame: {other:?}").into()),
        }
    }
}

async fn command(ws: &mut WsStream, session: &str, name: &str) -> Result<CommandResult> {
    send(
        ws,
        Wire::Request {
            thread_id: session.into(),
            request: AgentRequest::SlashCommand(format!("/{name}")),
        },
    )
    .await?;
    loop {
        if let AgentResponse::Round { scope, .. } = response(ws, session).await? {
            match scope.into_event() {
                RoundEvent::CommandResult {
                    name: cmd, result, ..
                } if cmd == name => {
                    return Ok(result);
                }
                RoundEvent::Error(message) => return Err(message.into()),
                _ => {}
            }
        }
    }
}

pub(super) enum Expected {
    AlreadyRestored,
    Restore,
    Conflict,
}

pub(super) async fn check(sandbox: &Sandbox, session: &str, expected: Expected) -> Result<()> {
    let mut ws = connect_ws(sandbox).await?;
    send(
        &mut ws,
        Wire::Subscribe {
            request_id: 1,
            target: ThreadTarget::Attach {
                id: Some(session.into()),
            },
            project: None,
        },
    )
    .await?;
    loop {
        if let AgentResponse::ThreadPhase(update) = response(&mut ws, session).await? {
            match update.phase {
                ThreadPhase::Ready => break,
                ThreadPhase::Failed { message, .. } => return Err(message.into()),
                ThreadPhase::Preparing { .. } => {}
            }
        }
    }

    let diff = command(&mut ws, session, "diff").await?;
    let CommandResult::WorkspaceChanges {
        reversible,
        irreversible,
        unconfirmed,
    } = diff
    else {
        return Err(format!("unexpected /diff result: {diff:?}").into());
    };
    assert!(unconfirmed.is_empty(), "{unconfirmed:?}");
    assert!(irreversible.is_empty(), "{irreversible:?}");
    if matches!(expected, Expected::AlreadyRestored) {
        assert!(reversible.is_empty(), "{reversible:?}");
        let undo = command(&mut ws, session, "undo").await?;
        assert!(matches!(undo, CommandResult::UndoOutcome {
            nothing_to_undo: true, restored, refused
        } if restored.is_empty() && refused.is_empty()));
        return Ok(());
    }
    assert_eq!(reversible.len(), 1, "{reversible:?}");
    let edit = &reversible[0];
    assert_eq!(edit.path, "math.wat");
    assert_eq!(edit.tool, "checked_edit");
    assert!(!edit.created && !edit.deleted);

    let undo = command(&mut ws, session, "undo").await?;
    let CommandResult::UndoOutcome {
        restored,
        refused,
        nothing_to_undo,
    } = undo
    else {
        return Err(format!("unexpected /undo result: {undo:?}").into());
    };
    assert!(!nothing_to_undo);
    if matches!(expected, Expected::Conflict) {
        assert!(restored.is_empty());
        assert_eq!(refused.len(), 1, "{refused:?}");
        assert_eq!(refused[0].path, edit.path);
        assert!(refused[0].reason.contains("changed"), "{refused:?}");
    } else {
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(restored, reversible);
    }
    Ok(())
}
