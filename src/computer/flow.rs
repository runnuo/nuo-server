//! One observation permits a single proposal. Only the local owner receives
//! the fresh ticket, and approval carries no mutable operation parameters.
use super::{DENIED, PROTOCOL, Result, TIMEOUT};
use nuo_protocol::computer::{Action, Event, Surface};
use serde::{Deserialize, Serialize};
use tokio::time::{Duration, Instant};
use uuid::Uuid;

pub(super) const WINDOW: Duration = Duration::from_secs(30);
const MAX_EDITS: u8 = 32;

#[derive(Serialize)]
pub(super) struct Observation<'a> {
    action: &'static str,
    model: &'a str,
    observation: String,
    surface: Surface,
    operate: &'a [String],
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Reply {
    Propose {
        observation: String,
        #[serde(deserialize_with = "nuo_protocol::computer::operation_object")]
        operation: Action,
    },
    Done {
        observation: String,
    },
}

pub(super) struct Review {
    ticket: String,
    operation: Action,
    original: Surface,
    pub deadline: Instant,
}

impl<'a> Observation<'a> {
    pub fn new(
        model: &'a str,
        surface: &Surface,
        observe: &[String],
        operate: &'a [String],
    ) -> Result<Self> {
        let visible = surface.project(observe).map_err(|_| DENIED)?;
        if operate.iter().any(|id| !observe.contains(id)) {
            return Err(DENIED);
        }
        Ok(Self {
            action: "observe",
            model,
            observation: Uuid::new_v4().to_string(),
            surface: visible,
            operate,
        })
    }

    pub fn review(self, surface: &Surface, reply: Reply, edits: u8) -> Result<Option<Review>> {
        match reply {
            Reply::Done { observation } if self.observation == observation => Ok(None),
            Reply::Propose {
                observation,
                operation,
            } if self.observation == observation => {
                if !self.operate.iter().any(|id| id == operation.target()) {
                    return Err(DENIED);
                }
                if edits >= MAX_EDITS {
                    return Err("limit");
                }
                // Validate the hit against what the provider actually saw.
                // The owner's full form remains unchanged during review.
                let mut preview = self.surface;
                preview.apply(&operation).map_err(|_| DENIED)?;
                Ok(Some(Review {
                    ticket: Uuid::new_v4().to_string(),
                    operation,
                    original: surface.clone(),
                    deadline: Instant::now() + WINDOW,
                }))
            }
            _ => Err(PROTOCOL),
        }
    }
}

impl Review {
    pub fn event(&self) -> Event {
        Event::Review {
            ticket: self.ticket.clone(),
            operation: self.operation.clone(),
            ttl_ms: WINDOW.as_millis() as u64,
        }
    }

    /// Consume the exact reviewed operation once, after rechecking authority.
    pub fn apply(self, ticket: &str, current: &mut Surface) -> Result<()> {
        if Instant::now() >= self.deadline {
            return Err(TIMEOUT);
        }
        if ticket != self.ticket || self.original != *current {
            return Err(DENIED);
        }
        current.apply(&self.operation).map_err(|_| DENIED)
    }
}

#[cfg(test)]
mod tests;
