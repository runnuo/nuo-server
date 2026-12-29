//! An event claim survives a restart only with its original consumption marker.
use super::*;
use crate::schedules::tests::{at, plan};
use serde_json::{Value, json};

fn restore(raw: &Value) -> Result<Record, String> {
    Record::parse(&format!("{PREFIX}listener"), &raw.to_string())
}

fn check_marker(row: &Record, older: &EventId, wrong_kind: &EventId) {
    let raw = json!(row);
    let current = row.consumed.as_ref().unwrap();
    let saved = restore(&raw).unwrap();
    assert_eq!(saved.consumed.as_ref(), Some(current));
    assert!(!saved.accepts(current));

    let mut missing = raw.clone();
    missing.as_object_mut().unwrap().remove("consumed");
    assert!(restore(&missing).is_err(), "missing cursor");
    for other in [older, wrong_kind] {
        let mut changed = raw.clone();
        changed["consumed"] = json!(other);
        assert!(restore(&changed).is_err(), "changed cursor: {other:?}");
    }
    let mut changed = raw;
    let latest = if row.active.is_some() {
        &mut changed["active"]
    } else {
        &mut changed["history"][0]["attempt"]
    };
    latest["event"] = json!(wrong_kind);
    changed["consumed"] = json!(wrong_kind);
    assert!(restore(&changed).is_err(), "wrong trigger: {wrong_kind:?}");
}

#[test]
fn signal_cursor_must_match_the_active_or_interrupted_attempt() {
    let mut spec = plan("listener");
    // Clock-based history predates event cursors and needs no migration.
    let mut clock = Record::new(&spec, at(100));
    clock.claim(&spec, at(100)).unwrap();
    clock
        .settle(at(101), Outcome::Succeeded, "tick".into())
        .unwrap();
    assert!(restore(&json!(clock)).unwrap().consumed.is_none());

    spec.at = None;
    spec.on_event = Some("stock".into());
    let mut row = Record::new(&spec, at(100));
    let older = EventId::Signal(uuid::Uuid::new_v4().to_string());
    let signal = EventId::Signal(uuid::Uuid::new_v4().to_string());
    row.claim_event(&spec, older.clone(), at(100)).unwrap();
    row.settle(at(101), Outcome::Succeeded, "first".into())
        .unwrap();
    row.claim_event(&spec, signal, at(160)).unwrap();
    check_marker(&row, &older, &EventId::Change(1));
    let mut recovered = restore(&json!(row)).unwrap();
    recovered.interrupt_all(at(161), "restarted").unwrap();
    check_marker(&recovered, &older, &EventId::Change(1));
}

#[test]
fn change_cursor_must_match_the_latest_positive_source_attempt() {
    let mut spec = plan("listener");
    spec.at = None;
    spec.on_change = Some("source".into());
    let mut row = Record::new(&spec, at(100));
    let wrong = EventId::Signal(uuid::Uuid::new_v4().to_string());
    let older = EventId::Change(3);
    row.claim_event(&spec, older.clone(), at(100)).unwrap();
    row.settle(at(101), Outcome::Succeeded, "first".into())
        .unwrap();
    row.claim_event(&spec, EventId::Change(9), at(160)).unwrap();
    check_marker(&row, &older, &wrong);
    row.settle(at(161), Outcome::Succeeded, "newest".into())
        .unwrap();
    check_marker(&row, &older, &wrong);
    let mut changed = json!(row);
    changed["history"][0]["attempt"]["event"] = json!(EventId::Change(0));
    changed["consumed"] = json!(EventId::Change(0));
    assert!(restore(&changed).is_err());
    let mut initial = restore(&json!(Record::new(&spec, at(100)))).unwrap();
    assert!(!initial.accepts(&wrong));
    assert!(!initial.accepts(&EventId::Change(0)));
    assert!(
        initial
            .claim_event(&spec, EventId::Change(0), at(100))
            .is_err()
    );
}
