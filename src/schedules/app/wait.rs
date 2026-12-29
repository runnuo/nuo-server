//! The unresolved prompt and all receipts live in one schedule CAS row.
//! Answering records only the reviewed values. A subsequent dispatch must first
//! replace the suspension with a durable reservation in that same row.
use super::*;
use crate::schedules::{authorized, ledger::EventId};
use crate::workflows::runner::{
    MAX_WORKFLOW_HUMAN_PROMPTS, MAX_WORKFLOW_PAGES, MAX_WORKFLOW_TOOLS,
};
use nuo_persistence::config::Config;
use nuo_protocol::plugin::inputs::Values;
use nuo_protocol::workflow::Resolution;
use sha2::{Digest, Sha256};

/// Translate the independent WASM contract into an owner-only wait. The
/// guest supplies the field schema, never the wait ID, deadline or operation.
pub(super) fn question(
    action: Action,
    now: Timestamp,
    until: Timestamp,
) -> Result<HumanWait, String> {
    match action {
        Action::AwaitHuman {
            prompt,
            header,
            options,
        } => {
            let options = options
                .into_iter()
                .map(|o| Choice {
                    label: o.label,
                    description: o.description,
                })
                .collect();
            HumanWait::new(prompt, header, options, now, until)
        }
        Action::AwaitForm {
            prompt,
            header,
            fields,
        } => {
            use nuo_app_sdk::FormField as Guest;
            use nuo_protocol::workflow::FormField;
            let fields = fields
                .into_iter()
                .map(|field| match field {
                    Guest::Text {
                        key,
                        label,
                        max_bytes,
                    } => FormField::Text {
                        key,
                        label,
                        max_bytes,
                    },
                    Guest::Integer {
                        key,
                        label,
                        min,
                        max,
                    } => FormField::Integer {
                        key,
                        label,
                        min,
                        max,
                    },
                    Guest::Choice {
                        key,
                        label,
                        options,
                    } => FormField::Choice {
                        key,
                        label,
                        options,
                    },
                })
                .collect();
            HumanWait::new_form(prompt, header, fields, now, until)
        }
        _ => Err("expected a workflow question".into()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Suspension {
    question: HumanWait,
    choice: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    submitted: Option<Values>,
    pub(super) event: Event,
    checks: BTreeSet<String>,
    evidence: Option<String>,
    binding: String,
}

impl Suspension {
    pub(super) fn new(
        question: HumanWait,
        event: Event,
        checks: BTreeSet<String>,
        guard: Option<&EvidenceGuard>,
        config: &Config,
        plan: &Schedule,
    ) -> Result<Self, String> {
        let evidence = match guard {
            None => None,
            Some(EvidenceGuard::Change(source)) => Some(source.fingerprint()?),
            Some(_) => return Err("unsupported workflow evidence".into()),
        };
        let mut next = Self {
            question,
            choice: None,
            submitted: None,
            event,
            checks,
            evidence,
            binding: String::new(),
        };
        next.binding = next.fingerprint(config, plan)?;
        Ok(next)
    }

    fn fingerprint(&self, config: &Config, plan: &Schedule) -> Result<String, String> {
        let bytes = serde_json::to_vec(&(
            "workflow-wait-v1",
            plan,
            &config.collaboration.delegated_tools,
            &self.question,
            &self.event,
            &self.checks,
            &self.evidence,
        ))
        .map_err(|e| e.to_string())?;
        let initial = hex::encode(Sha256::digest(bytes));
        Self::answer_binding(&initial, self.choice.as_deref(), self.submitted.as_ref())
    }

    // Preserve pending and form bindings. A saved choice with a legacy
    // pending binding cannot prove which label the owner actually selected.
    fn answer_binding(
        initial: &str,
        choice: Option<&str>,
        submitted: Option<&Values>,
    ) -> Result<String, String> {
        let bytes = match (choice, submitted) {
            (None, None) => return Ok(initial.to_owned()),
            (Some(label), None) => serde_json::to_vec(&("workflow-choice-v1", initial, label)),
            (None, Some(values)) => serde_json::to_vec(&("workflow-form-v1", initial, values)),
            (Some(_), Some(_)) => return Err("ambiguous workflow answer".into()),
        }
        .map_err(|e| e.to_string())?;
        Ok(hex::encode(Sha256::digest(bytes)))
    }

    fn receipt(choice: Option<String>, form: Option<Values>, observed_at: Option<i64>) -> Receipt {
        Receipt {
            role: "human".into(),
            ok: Some(true),
            human_choice: choice,
            human_form: form,
            observed_at,
            ..Default::default()
        }
    }

    // Leave an oversized answer unconsumed. Budget both timestamps at
    // their maximum encoded widths because recovery may happen later.
    fn check_receipt(&self, choice: Option<String>, form: Option<Values>) -> Result<(), String> {
        let mut event = self.event.clone();
        event.now = i64::MIN;
        event
            .results
            .push(Self::receipt(choice, form, Some(i64::MIN)));
        if !serde_json::to_vec(&event).is_ok_and(|bytes| bytes.len() <= nuo_app_sdk::MAX_INPUT) {
            return Err("human receipt exceeds workflow input limit".into());
        }
        Ok(())
    }

    pub(super) fn valid(&self, row: &Record) -> bool {
        let event = &self.event;
        row.active.as_ref().is_some_and(|a| {
            a.started <= self.question.issued_at
                && a.number == event.cycle
                && a.number > 0
                && match (&a.event, &event.change) {
                    (Some(EventId::Change(n)), Some(c)) => {
                        *n == c.attempt && row.on_change.as_ref() == Some(&c.source)
                    }
                    (None | Some(EventId::Signal(_)), None) => row.on_change.is_none(),
                    _ => false,
                }
        }) && self.question.validate().is_ok()
            && (!self.question.is_form() || event.abi == nuo_app_sdk::ABI_V4)
            && self.submitted.as_ref().is_none_or(|fields| {
                self.question
                    .validate_submission(fields, self.question.issued_at)
                    .is_ok()
            })
            && self.binding.len() == 64
            && self
                .choice
                .as_ref()
                .is_none_or(|c| self.question.options.iter().any(|o| &o.label == c))
            && self.evidence.is_some() == event.change.is_some()
            && event.instance == row.id
            && event.now >= event.started
            && event
                .results
                .iter()
                .filter(|r| r.human_choice.is_some() || r.human_form.is_some())
                .count()
                < MAX_WORKFLOW_HUMAN_PROMPTS as usize
            && event.results.iter().filter(|r| r.tool.is_some()).count()
                <= MAX_WORKFLOW_TOOLS as usize
            && self.checks.len() <= MAX_WORKFLOW_PAGES
            && self.checks.iter().all(|url| event.pages.contains(url))
            && serde_json::to_vec(event).is_ok_and(|b| b.len() <= nuo_app_sdk::MAX_INPUT)
    }

    pub(super) fn matches(&self, config: &Config, plan: &Schedule) -> Result<bool, String> {
        Ok(authorized(config, plan, &plan.role) && self.fingerprint(config, plan)? == self.binding)
    }

    pub(super) fn same_source(&self, guard: Option<&EvidenceGuard>) -> Result<bool, String> {
        Ok(match (&self.evidence, guard) {
            (None, None) => true,
            (Some(saved), Some(EvidenceGuard::Change(g))) => *saved == g.fingerprint()?,
            _ => false,
        })
    }

    pub(super) fn resume(
        mut self,
        now: Timestamp,
        diagnostics: bool,
    ) -> Option<(Event, BTreeSet<String>)> {
        let (human_choice, human_form) = match (self.choice.take(), self.submitted.take()) {
            (Some(choice), None) => {
                self.question
                    .resolve(&self.question.id, Some(&choice), now)
                    .ok()?;
                (Some(choice), None)
            }
            (None, Some(values)) if self.event.abi == nuo_app_sdk::ABI_V4 => {
                self.question.validate_submission(&values, now).ok()?;
                (None, Some(values))
            }
            _ => return None,
        };
        self.event.results.push(Self::receipt(
            human_choice,
            human_form,
            diagnostics.then(|| now.as_second()),
        ));
        Some((self.event, self.checks))
    }
}

impl Record {
    fn suspension(&self) -> Option<&Suspension> {
        self.app.as_ref()?.suspension.as_deref()
    }

    pub(in crate::schedules) fn suspended(&self) -> bool {
        self.suspension().is_some()
    }

    pub(in crate::schedules) fn human_wait(&self) -> Option<&HumanWait> {
        let wait = self.suspension()?;
        (wait.choice.is_none() && wait.submitted.is_none()).then_some(&wait.question)
    }

    pub(in crate::schedules) fn wait_remaining(&self, now: Timestamp) -> Duration {
        self.suspension()
            .and_then(|s| Duration::try_from(s.question.expires_at.duration_since(now)).ok())
            .unwrap_or_default()
    }

    pub(in crate::schedules) fn wait_resolution(
        &self,
        cfg: &Config,
        plan: &Schedule,
        id: &str,
        choice: Option<&str>,
        now: Timestamp,
    ) -> Result<Resolution, String> {
        let wait = self.pending_wait(cfg, plan)?;
        let answer = wait.question.resolve(id, choice, now)?;
        if let Resolution::Selected(label) = &answer {
            wait.check_receipt(Some(label.clone()), None)?;
        }
        Ok(answer)
    }

    fn pending_wait(&self, cfg: &Config, plan: &Schedule) -> Result<&Suspension, String> {
        let wait = self.suspension().ok_or("no suspended workflow")?;
        if self.human_wait().is_none() || !self.matches(plan) || !wait.matches(cfg, plan)? {
            return Err("workflow question was answered, changed or revoked".into());
        }
        Ok(wait)
    }

    pub(in crate::schedules) fn form_resolution(
        &self,
        cfg: &Config,
        plan: &Schedule,
        input: &Values,
        now: Timestamp,
    ) -> Result<Resolution, String> {
        let wait = self.pending_wait(cfg, plan)?;
        let values = wait.question.form_values(input)?;
        wait.question.validate_submission(&values, now)?;
        wait.check_receipt(None, Some(values.clone()))?;
        Ok(Resolution::Submitted(values))
    }

    pub(in crate::schedules) fn resolve_wait(
        &mut self,
        answer: Resolution,
        now: Timestamp,
    ) -> Result<(), String> {
        let wait = self
            .app
            .as_mut()
            .and_then(|a| a.suspension.as_mut())
            .ok_or("no suspended workflow")?;
        if wait.choice.is_some() || wait.submitted.is_some() {
            return Err("workflow question already answered".into());
        }
        match answer {
            Resolution::Selected(label) => {
                wait.question
                    .resolve(&wait.question.id, Some(&label), now)?;
                wait.binding = Suspension::answer_binding(&wait.binding, Some(&label), None)?;
                wait.choice = Some(label);
                Ok(())
            }
            Resolution::Submitted(values) => {
                wait.question.validate_submission(&values, now)?;
                wait.binding = Suspension::answer_binding(&wait.binding, None, Some(&values))?;
                wait.submitted = Some(values);
                Ok(())
            }
            Resolution::Cancelled => self.settle(
                now,
                Outcome::Cancelled,
                "Workflow question cancelled by owner".into(),
            ),
        }
    }

    /// The schedule can have exhausted its final run when it asks. Finish
    /// this claim even if it will never become eligible for a new claim.
    pub(in crate::schedules) fn expire_wait(
        &mut self,
        now: Timestamp,
        config: &Config,
    ) -> Result<bool, String> {
        let Some(wait) = self.suspension() else {
            return Ok(false);
        };
        let (outcome, reason) = if now >= wait.question.expires_at || now < wait.question.issued_at
        {
            (Outcome::TimedOut, "Workflow question expired")
        } else if let Some(plan) = config.schedules.iter().find(|p| p.id == self.id)
            && self.matches(plan)
            && wait.matches(config, plan)?
        {
            return Ok(false);
        } else {
            (Outcome::Cancelled, "Workflow question revoked")
        };
        self.settle(now, outcome, reason.into())?;
        Ok(true)
    }
}

impl Worker {
    /// Yield the admission permit while waiting. Owner responses use a
    /// separate CAS writer, so always re-read before trying to consume one.
    pub(in crate::schedules) async fn await_resolution(
        &self,
        cursor: &mut Cursor,
    ) -> Result<(), String> {
        while cursor.record.suspended() {
            let cfg = self.config.read().await;
            if cursor.record.expire_wait(Timestamp::now(), &cfg)? {
                cursor.commit(&self.db).await?;
                self.publish(&cursor.record);
                return Ok(());
            }
            drop(cfg);
            if cursor.record.human_wait().is_none() || self.stop.is_cancelled() {
                return Ok(());
            }
            // A one-second question must still allow a prompt answer to be
            // observed before expiry. Avoid a tight loop at the boundary.
            let remaining = cursor.record.wait_remaining(Timestamp::now());
            let poll = (remaining / 4).clamp(Duration::from_millis(50), Duration::from_secs(1));
            tokio::select! {
                _ = self.stop.cancelled() => {},
                _ = tokio::time::sleep(poll.min(remaining)) => {},
            }
            *cursor = Cursor::existing(&self.db, &self.plan)
                .await?
                .ok_or("suspended workflow ledger missing")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedules::{
        ledger::{self, PREFIX},
        tests::{at, config, db, plan},
        view,
    };
    use serde_json::json;

    fn example() -> Schedule {
        let mut schedule = plan("review");
        schedule.max_runs = Some(1);
        schedule.app = Some(
            serde_json::from_value(json!({
                "id": "draft", "sha256": "b".repeat(64), "state_version": 1, "max_tasks": 1,
                "pages": ["https://example.org/example"], "human_wait_secs": 3600
            }))
            .unwrap(),
        );
        schedule
    }

    fn suspend(row: &mut Record, plan: &Schedule, cfg: &Config, now: Timestamp) -> String {
        row.claim(plan, now).unwrap();
        let policy = plan.app.as_ref().unwrap();
        let mut event = cycle_event(
            plan,
            policy,
            row.attempts,
            Value::Null,
            now.as_second(),
            None,
            nuo_app_sdk::ABI_V4,
        );
        event.remaining = 0;
        event.results.push(Receipt {
            role: plan.role.clone(),
            answer: Some("private draft".to_owned()),
            ..Default::default()
        });
        let checks = BTreeSet::from([policy.pages[0].clone()]);
        let wait = HumanWait::new(
            "Publish this draft?".to_owned(),
            None,
            ["Yes", "No"]
                .map(|s| Choice {
                    label: s.to_owned(),
                    description: None,
                })
                .to_vec(),
            now,
            now.checked_add(Duration::from_secs(3600)).unwrap(),
        )
        .unwrap();
        let id = wait.id.clone();
        let app = row.app.as_mut().unwrap();
        app.tasks = 1;
        app.requests = 1;
        app.checks = 1;
        app.tokens = 10;
        app.cost_nano_usd = 100;
        app.suspension = Some(Box::new(
            Suspension::new(wait, event, checks, None, cfg, plan).unwrap(),
        ));
        id
    }

    #[tokio::test]
    async fn answers_survive_recovery_and_competing_replies_are_fenced() {
        let (_dir, db) = db();
        let plan = example();
        let live = config(vec![plan.clone()]);
        let cfg = live.read().await.clone();
        let now = Timestamp::now();
        let mut first = Cursor::load(&db, &plan).await.unwrap();
        let id = suspend(&mut first.record, &plan, &cfg, now);
        first.commit(&db).await.unwrap();
        let key = format!("{PREFIX}{}", plan.id);
        let display = view::project(
            &cfg,
            vec![(key, serde_json::to_string(&first.record).unwrap())],
            Some(&plan.id),
        )
        .unwrap();
        assert!(display.to_string().contains(&id));
        assert!(!display.to_string().contains("private draft"));
        ledger::recover_with_config(&db, &live).await.unwrap();
        let mut a = Cursor::load(&db, &plan).await.unwrap();
        let mut b = Cursor::load(&db, &plan).await.unwrap();
        assert!(a.record.finished(&plan));
        assert!(
            a.record
                .wait_resolution(&cfg, &plan, &id, Some("Maybe"), now)
                .is_err()
        );
        assert!(
            a.record
                .wait_resolution(&cfg, &plan, "stale", Some("Yes"), now)
                .is_err()
        );
        let yes = a
            .record
            .wait_resolution(&cfg, &plan, &id, Some("Yes"), now)
            .unwrap();
        let cancel = b
            .record
            .wait_resolution(&cfg, &plan, &id, None, now)
            .unwrap();
        a.record.resolve_wait(yes, now).unwrap();
        b.record.resolve_wait(cancel, now).unwrap();
        a.commit(&db).await.unwrap();
        assert!(b.commit(&db).await.is_err());
        ledger::recover_with_config(&db, &live).await.unwrap();
        let mut saved = Cursor::load(&db, &plan).await.unwrap().record;
        assert!(saved.human_wait().is_none());
        assert!(
            saved
                .wait_resolution(&cfg, &plan, &id, Some("No"), now)
                .is_err()
        );
        assert_eq!(saved.active.as_ref().unwrap().number, 1);
        assert!(saved.history.is_empty());
        let app = saved.app.as_mut().unwrap();
        let resume = app.suspension.take().unwrap();
        let (event, checks) = resume.resume(now, true).unwrap();
        assert_eq!(event.cycle, 1);
        assert_eq!(event.remaining, 0);
        assert_eq!(event.results[0].answer.as_deref(), Some("private draft"));
        assert_eq!(event.results[1].human_choice.as_deref(), Some("Yes"));
        assert_eq!(event.results[1].ok, Some(true));
        assert!(checks.contains("https://example.org/example"));
        assert_eq!(
            (app.tasks, app.requests, app.tokens, app.cost_nano_usd),
            (1, 1, 10, 100)
        );
    }

    #[tokio::test]
    async fn form_recovery_rechecks_fields_grants_and_single_use() {
        let (_dir, db) = db();
        let plan = example();
        let live = config(vec![plan.clone()]);
        let cfg = live.read().await.clone();
        let now = Timestamp::now();
        let mut cursor = Cursor::load(&db, &plan).await.unwrap();
        suspend(&mut cursor.record, &plan, &cfg, now);
        let form = question(
            Action::AwaitForm {
                prompt: "Enter the team".into(),
                header: None,
                fields: vec![nuo_app_sdk::FormField::Text {
                    key: "team".into(),
                    label: "Team".into(),
                    max_bytes: 12,
                }],
            },
            now,
            now.checked_add(Duration::from_secs(3600)).unwrap(),
        )
        .unwrap();
        let values = Values::from([
            ("wait".into(), form.id.clone()),
            ("field.team".into(), "Orchid".into()),
        ]);
        let saved = cursor
            .record
            .app
            .as_mut()
            .unwrap()
            .suspension
            .as_mut()
            .unwrap();
        saved.question = form.clone();
        saved.binding = saved.fingerprint(&cfg, &plan).unwrap();
        cursor.commit(&db).await.unwrap();
        let mut concurrent = Cursor::load(&db, &plan).await.unwrap();
        let row = &mut cursor.record;
        let mut denied = cfg.clone();
        denied.collaboration.spawn = Some(Vec::new());
        assert!(row.form_resolution(&denied, &plan, &values, now).is_err());
        assert!(
            row.form_resolution(&cfg, &plan, &values, form.expires_at)
                .is_err()
        );
        assert!(
            row.wait_resolution(&cfg, &plan, &form.id, Some("Orchid"), now)
                .is_err()
        );
        let mut changed = row.clone();
        changed
            .app
            .as_mut()
            .unwrap()
            .suspension
            .as_mut()
            .unwrap()
            .question
            .prompt = "Different question".into();
        assert!(changed.form_resolution(&cfg, &plan, &values, now).is_err());

        // The suspended event fits, but the encoded receipt would cross the ABI limit.
        let mut full = row.clone();
        let pending = full.app.as_mut().unwrap().suspension.as_mut().unwrap();
        let remaining = nuo_app_sdk::MAX_INPUT - serde_json::to_vec(&pending.event).unwrap().len();
        pending.event.objective.push_str(&"a".repeat(remaining));
        pending.binding = pending.fingerprint(&cfg, &plan).unwrap();
        assert!(full.suspension().unwrap().valid(&full));
        assert!(
            full.form_resolution(&cfg, &plan, &values, now)
                .unwrap_err()
                .contains("input limit")
        );
        assert!(full.human_wait().is_some());

        let resolution = row.form_resolution(&cfg, &plan, &values, now).unwrap();
        row.resolve_wait(resolution, now).unwrap();
        assert!(row.form_resolution(&cfg, &plan, &values, now).is_err());
        cursor.commit(&db).await.unwrap();
        let cancel = concurrent
            .record
            .wait_resolution(&cfg, &plan, &form.id, None, now)
            .unwrap();
        concurrent.record.resolve_wait(cancel, now).unwrap();
        assert!(concurrent.commit(&db).await.is_err());

        ledger::recover_with_config(&db, &live).await.unwrap();
        let mut row = Cursor::load(&db, &plan).await.unwrap().record;
        assert!(row.human_wait().is_none());
        let projection = view::project(
            &cfg,
            vec![(
                format!("{PREFIX}{}", plan.id),
                serde_json::to_string(&row).unwrap(),
            )],
            Some(&plan.id),
        )
        .unwrap();
        assert!(!projection.to_string().contains("Orchid"));
        let suspended = row.app.as_mut().unwrap().suspension.take().unwrap();
        assert!(suspended.matches(&cfg, &plan).unwrap());
        let mut altered = suspended.clone();
        altered
            .submitted
            .as_mut()
            .unwrap()
            .insert("team".into(), "Iris".into());
        assert!(!altered.matches(&cfg, &plan).unwrap());
        let mut corrupt = suspended.clone();
        corrupt
            .submitted
            .as_mut()
            .unwrap()
            .insert("extra".into(), "unauthorized".into());
        assert!(corrupt.resume(now, false).is_none());
        assert!(suspended.clone().resume(form.expires_at, false).is_none());
        let (event, _) = suspended.resume(now, false).unwrap();
        assert_eq!(event.remaining, 0);
        let receipt = &event.results[1];
        assert!(receipt.valid_for_abi(nuo_app_sdk::ABI_V4));
        assert_eq!(
            receipt.human_form,
            Some(Values::from([("team".into(), "Orchid".into())]))
        );
        assert!(receipt.human_choice.is_none() && receipt.answer.is_none());
    }

    #[test]
    fn recovery_binds_the_exact_confirmed_choice() {
        let plan = example();
        let cfg = Config {
            schedules: vec![plan.clone()],
            ..Default::default()
        };
        let mut row = Record::new(&plan, at(100));
        let id = suspend(&mut row, &plan, &cfg, at(100));
        let initial = row.suspension().unwrap().binding.clone();
        let answer = row
            .wait_resolution(&cfg, &plan, &id, Some("No"), at(101))
            .unwrap();
        row.resolve_wait(answer, at(101)).unwrap();
        let saved = serde_json::to_value(&row).unwrap();
        let restore =
            |value: &Value| Record::parse(&format!("{PREFIX}review"), &value.to_string()).unwrap();
        let mut recovered = restore(&saved);
        assert!(!recovered.expire_wait(at(102), &cfg).unwrap());
        assert_eq!(
            recovered.suspension().unwrap().choice.as_deref(),
            Some("No")
        );
        for (key, replacement) in [
            ("choice", json!("Yes")),
            ("choice", Value::Null),
            // Older records could carry a label alongside a pending binding.
            ("binding", json!(initial)),
        ] {
            let mut changed = saved.clone();
            changed["app"]["suspension"][key] = replacement;
            let mut recovered = restore(&changed);
            assert!(recovered.expire_wait(at(102), &cfg).unwrap(), "{key}");
            assert_eq!(recovered.history[0].outcome, Outcome::Cancelled);
            assert!(!recovered.suspended());
        }
    }

    #[test]
    fn oversized_choice_receipt_leaves_the_question_cancellable() {
        let plan = example();
        let cfg = Config {
            schedules: vec![plan.clone()],
            ..Default::default()
        };
        let mut row = Record::new(&plan, at(100));
        let id = suspend(&mut row, &plan, &cfg, at(100));
        let pending = row.app.as_mut().unwrap().suspension.as_mut().unwrap();
        let remaining = nuo_app_sdk::MAX_INPUT - serde_json::to_vec(&pending.event).unwrap().len();
        pending.event.objective.push_str(&"a".repeat(remaining));
        pending.binding = pending.fingerprint(&cfg, &plan).unwrap();
        assert!(row.suspension().unwrap().valid(&row));
        assert!(
            row.wait_resolution(&cfg, &plan, &id, Some("Yes"), at(101))
                .unwrap_err()
                .contains("input limit")
        );
        let cancel = row
            .wait_resolution(&cfg, &plan, &id, None, at(102))
            .unwrap();
        row.resolve_wait(cancel, at(102)).unwrap();
        assert_eq!(row.history[0].outcome, Outcome::Cancelled);
    }

    #[test]
    fn a_saved_decision_still_requires_a_live_grant_and_deadline() {
        let plan = example();
        let mut cfg = Config {
            schedules: vec![plan.clone()],
            ..Default::default()
        };
        let mut row = Record::new(&plan, at(100));
        let id = suspend(&mut row, &plan, &cfg, at(100));
        let answer = row
            .wait_resolution(&cfg, &plan, &id, Some("Yes"), at(101))
            .unwrap();
        row.resolve_wait(answer, at(101)).unwrap();
        let mut overdue = row.clone();
        assert!(overdue.expire_wait(at(3700), &cfg).unwrap());
        assert_eq!(overdue.history[0].outcome, Outcome::TimedOut);
        assert!(!overdue.suspended());
        cfg.collaboration.spawn = Some(vec![]);
        assert!(row.expire_wait(at(102), &cfg).unwrap());
        assert_eq!(row.history[0].outcome, Outcome::Cancelled);
        assert!(!row.suspended());
        cfg.collaboration.spawn = None;
        assert!(
            row.wait_resolution(&cfg, &plan, &id, Some("Yes"), at(103))
                .is_err()
        );
        let app = row.app.unwrap();
        assert_eq!((app.tasks, app.requests, app.cost_nano_usd), (1, 1, 100));
    }

    #[test]
    fn expired_revoked_or_changed_plans_cannot_resume() {
        let plan = example();
        let cfg = Config {
            schedules: vec![plan.clone()],
            ..Default::default()
        };
        let mut row = Record::new(&plan, at(100));
        let id = suspend(&mut row, &plan, &cfg, at(100));
        for invalid in [at(99), at(3700)] {
            assert!(
                row.wait_resolution(&cfg, &plan, &id, Some("Yes"), invalid)
                    .is_err()
            );
            let mut expired = row.clone();
            assert!(expired.expire_wait(invalid, &cfg).unwrap());
            assert_eq!(expired.history[0].outcome, Outcome::TimedOut);
            assert!(!expired.suspended());
        }
        for change in 0..5 {
            let mut altered = cfg.clone();
            let plan = &mut altered.schedules[0];
            match change {
                0 => plan.enabled = false,
                1 => altered.collaboration.spawn = Some(vec![]),
                2 => plan.app.as_mut().unwrap().sha256 = "c".repeat(64),
                3 => plan.prompt = "new objective".into(),
                _ => plan.app.as_mut().unwrap().human_wait_secs = None,
            }
            let plan = &altered.schedules[0];
            assert!(
                row.wait_resolution(&altered, plan, &id, Some("Yes"), at(101))
                    .is_err()
            );
            let mut revoked = row.clone();
            assert!(revoked.expire_wait(at(101), &altered).unwrap());
            assert_eq!(revoked.history[0].outcome, Outcome::Cancelled);
            assert!(revoked.human_wait().is_none());
        }
        let mut tampered = row.clone();
        tampered
            .app
            .as_mut()
            .unwrap()
            .suspension
            .as_mut()
            .unwrap()
            .event
            .remaining = 1;
        assert!(
            tampered
                .wait_resolution(&cfg, &plan, &id, Some("Yes"), at(101))
                .is_err()
        );
        let mut raw = serde_json::to_value(row).unwrap();
        raw["app"]["suspension"]["choice"] = json!("Maybe");
        assert!(Record::parse(&format!("{PREFIX}review"), &raw.to_string()).is_err());
        raw["app"]["suspension"]["choice"] = Value::Null;
        raw["app"]["pending"] = json!("run");
        assert!(Record::parse(&format!("{PREFIX}review"), &raw.to_string()).is_err());
    }
}
