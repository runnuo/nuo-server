//! App output is staged separately from its human-readable report. Only
//! validated changes are eligible for inbox delivery or change followers.
use super::{Observation, Outcome, Record};
use crate::schedules::{
    app::End,
    tracking::{Finding, Object, Priority},
};
use jiff::Timestamp;
use nuo_persistence::config::Schedule;

impl From<nuo_app_sdk::Finding> for Finding {
    fn from(value: nuo_app_sdk::Finding) -> Self {
        use nuo_app_sdk::Priority as P;
        Self {
            key: value.key,
            summary: value.summary,
            url: value.url,
            priority: match value.priority {
                P::Low => Priority::Low,
                P::Normal => Priority::Normal,
                P::High => Priority::High,
            },
        }
    }
}
impl Record {
    pub(in crate::schedules) fn finish_app(
        &mut self,
        plan: &Schedule,
        now: Timestamp,
        end: End,
    ) -> Result<(), String> {
        let (state, report, success, findings, structured) = match end {
            End::Suspended if self.suspended() => return Ok(()),
            End::Suspended => return Err("missing workflow suspension".into()),
            End::Stop(outcome, message) => return self.settle(now, outcome, message.into()),
            End::Commit {
                state,
                report,
                success,
                findings,
                structured,
            } => (state, report, success, findings, structured),
        };
        let policy = plan.app.as_ref().ok_or("missing app plan")?;
        let answer = if success && let Some(tracking) = plan.tracking {
            let memory = self.memory.as_mut().ok_or("missing app memory")?;
            let items = findings
                .into_iter()
                .map(|f| Object(Finding::from(f)))
                .collect();
            let staged = match memory.stage(items) {
                Ok(value) => value,
                Err(reason) => {
                    return self.settle(
                        now,
                        Outcome::Failed,
                        format!("Invalid application changes: {reason}"),
                    );
                }
            };
            *memory = staged.memory;
            Some((
                Observation {
                    changes: staged.changes,
                    ..Default::default()
                },
                tracking.notify,
            ))
        } else {
            None
        };
        let app = self.app.as_mut().ok_or("missing app checkpoint")?;
        app.state = state;
        app.revision = policy.sha256.clone();
        self.role.clone_from(&plan.role);
        self.record(
            now,
            if success {
                Outcome::Succeeded
            } else {
                Outcome::Failed
            },
            report,
            answer,
            structured,
        )
    }
}
