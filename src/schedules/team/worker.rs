//! Only this worker mutates a team's cursor. Each pending child owns its
//! global permit and its own deadline. There is no detached task or writer.
use super::{Decisions, Usage, Work, patrol::learning};
use crate::schedules::{Worker, ledger::Cursor, signals};
use futures::{StreamExt, stream::FuturesUnordered};
use jiff::Timestamp;

impl Worker {
    pub(in crate::schedules) async fn run_team(&self, cursor: &mut Cursor) -> Result<(), String> {
        let mut scan = self.scan_sources(cursor).await?;
        let mut tasks = FuturesUnordered::new();
        loop {
            let state = cursor.record.team.as_ref().ok_or("missing team")?;
            let next = state.next(&state.turns);
            let ready =
                !self.stop.is_cancelled() && (state.completion().is_some() || next.is_some());
            if !ready && tasks.is_empty() {
                if self.stop.is_cancelled() {
                    return Ok(());
                }
                return Err("team has no eligible work or active claims".into());
            }
            tokio::select! {
                biased;
                Some((index, outcome, detail, usage, page)) = tasks.next(), if !tasks.is_empty() => {
                    cursor.record.finish_team(index, Timestamp::now(), outcome, detail, usage)?;
                    if let Some(digest) = page {
                        cursor.record.team.as_mut().ok_or("missing team")?.record_page(index, digest);
                    }
                    cursor.commit(&self.db).await?;
                    self.publish(&cursor.record);
                    if cursor.record.completion(cursor.record.attempts).is_some() {
                        return Ok(());
                    }
                }
                _ = self.stop.cancelled(), if ready => continue,
                permit = self.slots.clone().acquire_owned(), if ready => {
                    let permit = permit.map_err(|_| "schedule admission closed")?;
                    // The first claim seals all owner decisions.
                    // Recheck grants after waiting for the owner's lock.
                    let decisions = state.policy.governance.is_some()
                        || learning::enabled(&state.policy) || state.policy.agenda.is_some();
                    let ballot = if decisions && state.completion().is_some() {
                        let id = self.plan.id.clone();
                        tokio::select! {
                            biased;
                            _ = self.stop.cancelled() => return Ok(()),
                            result = tokio::task::spawn_blocking(move || signals::ballot(&id)) => {
                                Some(result.map_err(|e|e.to_string())??)
                            }
                        }
                    } else { None };
                    // A shared clue can open ordinary exploration, but it
                    // cannot make a local agenda question eligible.
                    let seek_shared = matches!(next, Some(Work::Explore { .. }))
                        || (state.policy.agenda.is_none() && matches!(next, Some(Work::Synthesize)));
                    let shared = if seek_shared
                        && state.can_explore(&state.turns)
                        && state.policy.exploration.as_ref().is_some_and(|p| p.share_from.is_some())
                    {
                        self.shared_discoveries(Timestamp::now()).await.unwrap_or_else(|_| {
                            tracing::warn!(schedule = %self.plan.id, "sharing unavailable, continuing local research");
                            Vec::new()
                        })
                    } else {
                        Vec::new()
                    };
                    if !self.current().await {
                        self.stop.cancel();
                        continue;
                    }
                    let decisions = ballot.as_ref().map(Decisions::from).unwrap_or_default();
                    let now = Timestamp::now();
                    if let Some(result) = scan.take()
                        && cursor.record.finish_scan(result, &decisions, now)?
                    {
                        cursor.commit(&self.db).await?;
                        return Ok(());
                    }
                    let (index, dispatch) = cursor.record.allocate_team(
                        &self.plan, now, &decisions, &shared,
                    )?;
                    cursor.commit(&self.db).await?;
                    drop(ballot);
                    tasks.push(async move {
                        let _permit = permit;
                        let meter = dispatch.meter.clone();
                        let (outcome, detail) = self.execute_claim(dispatch).await;
                        let page = meter.as_ref().and_then(|m| m.observed_page());
                        let usage = meter.map(|m| {
                            let u = m.snapshot();
                            Usage {
                                requests: u.requests,
                                tokens: u.tokens,
                                cost_nano_usd: u.cost_nano_usd,
                                incomplete: u.incomplete,
                            }
                        });
                        (index, outcome, detail, usage, page)
                    });
                }
            }
        }
    }
}
