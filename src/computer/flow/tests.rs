use super::*;
use nuo_protocol::computer::{Control, State};
use serde_json::json;

fn form() -> Surface {
    Surface {
        id: "checklist".into(),
        controls: vec![
            Control {
                id: "private".into(),
                row: 0,
                label: "Local".into(),
                state: State::Text("Secret".into()),
            },
            Control {
                id: "check".into(),
                row: 7,
                label: "Checked".into(),
                state: State::Checkbox(false),
            },
        ],
    }
}

fn click() -> Action {
    Action::Click {
        target: "check".into(),
        x: 1,
        y: 7,
    }
}

fn propose(form: &Surface, operation: Action, edits: u8) -> Result<Review> {
    let ids = ["check".into()];
    let observation = Observation::new("test", form, &ids, &ids)?;
    let reply = Reply::Propose {
        observation: observation.observation.clone(),
        operation,
    };
    observation.review(form, reply, edits)?.ok_or(PROTOCOL)
}

#[test]
fn projection_never_discloses_local_controls_or_approval_tickets() {
    let form = form();
    let visible = ["check".into()];
    let observation = Observation::new("test", &form, &visible, &[]).unwrap();
    let payload = serde_json::to_value(&observation).unwrap();
    assert_eq!(
        payload,
        json!({"action":"observe","model":"test","observation":observation.observation,
        "surface":{"id":"checklist","controls":[form.controls[1]]},"operate":[]})
    );
    let response = Reply::Propose {
        observation: observation.observation.clone(),
        operation: click(),
    };
    assert!(matches!(
        observation.review(&form, response, 0),
        Err(DENIED)
    ));
    assert!(Observation::new("test", &form, &visible, &["private".into()]).is_err());
}

#[test]
fn proposed_action_must_hit_an_allowed_target_and_stay_in_budget() {
    let original = form();
    for action in [
        Action::Click {
            target: "check".into(),
            x: 1,
            y: 0,
        },
        Action::SetText {
            target: "private".into(),
            text: "changed".into(),
        },
        Action::Click {
            target: "check".into(),
            x: 3,
            y: 7,
        },
    ] {
        assert!(matches!(propose(&original, action, 0), Err(DENIED)));
    }
    assert!(matches!(
        propose(&original, click(), MAX_EDITS),
        Err("limit")
    ));
    assert!(propose(&original, click(), MAX_EDITS - 1).is_ok());
    assert_eq!(form(), original);
}

#[test]
fn tickets_expire_and_bind_the_current_form_and_exact_action() {
    let mut current = form();
    let mut expired = propose(&current, click(), 0).unwrap();
    let ticket = expired.ticket.clone();
    expired.deadline = Instant::now();
    assert_eq!(expired.apply(&ticket, &mut current), Err(TIMEOUT));
    let other = propose(&current, click(), 0).unwrap();
    assert_eq!(other.apply(&ticket, &mut current), Err(DENIED));
    assert_eq!(current, form());

    let stale = propose(&current, click(), 0).unwrap();
    let valid = propose(&current, click(), 0).unwrap();
    let token = valid.ticket.clone();
    valid.apply(&token, &mut current).unwrap();
    let token = stale.ticket.clone();
    assert_eq!(stale.apply(&token, &mut current), Err(DENIED));
    assert_eq!(current.controls[1].state, State::Checkbox(true));
    assert_eq!(current.controls[0], form().controls[0]);
}

#[test]
fn provider_cannot_reuse_observations_or_set_the_approval() {
    let ids = ["check".into()];
    let surface = form();
    let old = Observation::new("test", &surface, &ids, &ids).unwrap();
    let new = Observation::new("test", &surface, &ids, &ids).unwrap();
    let reply = Reply::Propose {
        observation: old.observation.clone(),
        operation: click(),
    };
    assert!(matches!(new.review(&surface, reply, 1), Err(PROTOCOL)));
    for payload in [
        json!({"event":"propose","observation":old.observation,"ticket":"fake","operation":click()}),
        json!({"event":"propose","observation":old.observation,"operation":["click","check",1,7]}),
        json!({"event":"done","observation":old.observation,"operation":click()}),
    ] {
        assert!(serde_json::from_value::<Reply>(payload).is_err());
    }
}
