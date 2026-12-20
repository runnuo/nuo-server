//! Unit tests for the serve subsystem.
use super::*;
use crate::transport::serve::connection::{DeltaKind, queue_delta, take_delta};
use nuo_protocol::{AgentRequest, AgentResponse, ERR_PROTOCOL_MISMATCH};

#[test]
fn endpoint_reports_are_instance_scoped_and_credential_free() {
    let local = ListenerEndpoints {
        port: AtomicU16::new(0),
        local_endpoint: Some(nuo_host::ipc::LocalEndpoint::UnixSocket(
            "/tmp/test.sock".into(),
        )),
    };
    let remote = ListenerEndpoints {
        port: AtomicU16::new(9800),
        local_endpoint: None,
    };
    assert!(!local.report(true).tcp_active);
    assert!(local.report(true).local_endpoint.is_some());
    assert!(local.report(false).local_endpoint.is_none());
    assert_eq!(remote.report(false).tcp_port, 9800);
    assert!(
        serde_json::to_value(remote.report(true))
            .unwrap()
            .get("token")
            .is_none()
    );
}

/// Deltas coalesce only while they continue the same channel; a channel or
/// thread change displaces the run so the caller can preserve order.
#[test]
fn stream_deltas_coalesce_until_the_channel_changes() {
    let mut pending = None;
    let context = nuo_protocol::TurnContext::new(1, 0, 1_700_000_000_000);
    assert!(
        queue_delta(
            &mut pending,
            "t".into(),
            1,
            context,
            DeltaKind::Text,
            "he".into()
        )
        .is_none(),
        "the first delta opens a run"
    );
    assert!(
        queue_delta(
            &mut pending,
            "t".into(),
            1,
            context,
            DeltaKind::Text,
            "llo".into()
        )
        .is_none(),
        "a contiguous text delta joins the run"
    );
    assert_eq!(pending.as_ref().expect("run open").text, "hello");
    assert_eq!(pending.as_ref().expect("run open").generation, 1);

    let displaced = queue_delta(
        &mut pending,
        "t".into(),
        2,
        context,
        DeltaKind::Text,
        "gen2".into(),
    )
    .expect("a generation advance must displace the prior run rather than coalesce");
    assert_eq!(displaced.generation, 1);
    assert_eq!(displaced.text, "hello");
    assert_eq!(pending.as_ref().expect("run open").generation, 2);
    assert_eq!(pending.as_ref().expect("run open").text, "gen2");

    let displaced = queue_delta(
        &mut pending,
        "t".into(),
        2,
        context,
        DeltaKind::Reasoning,
        "why".into(),
    )
    .expect("a channel change displaces the text run");
    assert_eq!(displaced.kind, DeltaKind::Text);
    assert_eq!(displaced.generation, 2);
    assert_eq!(displaced.text, "gen2");
    assert_eq!(
        pending.as_ref().expect("run open").kind,
        DeltaKind::Reasoning
    );

    let displaced = queue_delta(
        &mut pending,
        "u".into(),
        2,
        context,
        DeltaKind::Reasoning,
        "x".into(),
    )
    .expect("a thread change displaces the run");
    assert_eq!(displaced.thread_id, "t");
    assert_eq!(displaced.text, "why");

    let next_turn = nuo_protocol::TurnContext::new(1, 1, 1_700_000_000_001);
    let displaced = queue_delta(
        &mut pending,
        "u".into(),
        2,
        next_turn,
        DeltaKind::Reasoning,
        "y".into(),
    )
    .expect("a turn change displaces the run: positions are not coalescible");
    assert_eq!(displaced.context, context);
}

/// Only the two streamed delta variants are coalescible; everything else
/// must be flushed through in order.
#[test]
fn take_delta_matches_only_stream_events() {
    for (event, expected_kind) in [
        (
            nuo_protocol::RoundEvent::StreamDelta("x".into()),
            DeltaKind::Text,
        ),
        (
            nuo_protocol::RoundEvent::StreamReasoningDelta("r".into()),
            DeltaKind::Reasoning,
        ),
    ] {
        let context = nuo_protocol::TurnContext::new(1, 0, 0);
        let (thread_id, seen, kind, text) = take_delta(AgentResponse::Round {
            thread_id: "s".into(),
            scope: nuo_protocol::RoundScope::Turn { context, event },
        })
        .expect("a stream delta");
        assert_eq!(thread_id, "s");
        assert_eq!(seen, context);
        assert_eq!(kind, expected_kind);
        assert!(!text.is_empty());
    }

    let non_delta = AgentResponse::Round {
        thread_id: "s".into(),
        scope: nuo_protocol::RoundScope::Turn {
            context: nuo_protocol::TurnContext::new(1, 0, 0),
            event: nuo_protocol::RoundEvent::StreamEnd("done".into()),
        },
    };
    assert!(
        take_delta(non_delta).is_err(),
        "a stream end is an ordering barrier, not a delta"
    );

    let session_delta = AgentResponse::Round {
        thread_id: "s".into(),
        scope: nuo_protocol::RoundScope::Session {
            event: nuo_protocol::RoundEvent::StreamDelta("x".into()),
        },
    };
    assert!(
        take_delta(session_delta).is_err(),
        "a stream delta without a turn context is a producer bug, not a coalescible run"
    );
}

#[test]
fn end_thread_serializes_as_a_nested_unit_variant() {
    // The envelope carries its payload in a named field; flattening it
    // forced the decoder to buffer every frame into an intermediate map.
    // A unit `AgentRequest` is an externally tagged variant, hence the
    // string body.
    let text = serde_json::to_string(&Wire::Request {
        thread_id: "t".into(),
        request: AgentRequest::EndThread,
    })
    .expect("serialize EndThread");
    assert_eq!(
        text,
        r#"{"type":"Request","thread_id":"t","request":"EndThread"}"#
    );
}
#[test]
fn thread_target_roundtrips() {
    let cases = [
        ThreadTarget::New { options: None },
        ThreadTarget::Attach {
            id: Some("abc".into()),
        },
        ThreadTarget::Attach { id: None },
        ThreadTarget::Picker { options: None },
    ];
    for target in cases {
        let json = serde_json::to_string(&target).unwrap();
        let back: ThreadTarget = serde_json::from_str(&json).unwrap();
        assert_eq!(back, target);
    }
}

#[test]
fn error_frame_carries_an_optional_code() {
    let with_code = serde_json::to_string(&Wire::Error {
        request_id: None,
        message: "m".to_string(),
        code: Some(ERR_PROTOCOL_MISMATCH.to_string()),
    })
    .unwrap();
    assert_eq!(
        with_code,
        r#"{"type":"Error","message":"m","code":"protocol_mismatch"}"#
    );
    // Absent code stays absent on the wire.
    let without = serde_json::to_string(&Wire::Error {
        request_id: None,
        message: "m".to_string(),
        code: None,
    })
    .unwrap();
    assert_eq!(without, r#"{"type":"Error","message":"m"}"#);
    // And a frame from an older server (no code) still parses.
    let back: Wire = serde_json::from_str(r#"{"type":"Error","message":"m"}"#).unwrap();
    assert!(matches!(back, Wire::Error { code: None, .. }));
}
