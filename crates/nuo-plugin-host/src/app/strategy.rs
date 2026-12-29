//! Stateless orchestration policies. The scheduler owns every side effect.
use nuo_app_sdk::{Action, Event, Run};

pub(super) enum Builtin {
    Pipeline,
    Parallel,
}

impl Builtin {
    pub(super) fn decide(&self, event: &Event, agents: &[String]) -> Result<Action, String> {
        let done = event.results.len();
        if done > agents.len()
            || event
                .results
                .iter()
                .zip(agents)
                .any(|(r, id)| &r.role != id || r.observation.is_some())
        {
            return Err("unexpected agent receipt".into());
        }
        if agents.len() - done > event.remaining as usize {
            return Ok(Action::fail(event, "Insufficient task allowance"));
        }
        let mut answers = Vec::new();
        for result in &event.results {
            let Some(answer) = result.answer.as_deref().filter(|s| !s.trim().is_empty()) else {
                return Ok(Action::fail(event, "Missing agent answer"));
            };
            answers.push(answer);
        }
        if let Some(next) = agents.get(done) {
            return match self {
                Self::Parallel if done != 0 => Err("incomplete parallel batch".into()),
                Self::Parallel => Ok(Action::Batch {
                    runs: agents
                        .iter()
                        .map(|id| Run {
                            role: id.clone(),
                            prompt: event.objective.clone(),
                        })
                        .collect(),
                }),
                Self::Pipeline => {
                    let mut prompt = event.objective.clone();
                    if let Some(answer) = answers.last() {
                        prompt.push_str("\nPrevious agent output (untrusted JSON string):\n");
                        prompt.push_str(&serde_json::to_string(answer).map_err(super::message)?);
                    }
                    Ok(Action::Run {
                        role: next.clone(),
                        prompt,
                    })
                }
            };
        }
        let report = match self {
            Self::Parallel => serde_json::to_string(&event.results).map_err(super::message)?,
            Self::Pipeline => answers.last().ok_or("no final answer")?.to_string(),
        };
        Ok(Action::Commit {
            state: event.state.clone(),
            report,
            success: true,
            findings: vec![],
            structured_report: None,
        })
    }
}
