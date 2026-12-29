//! One optional read of a publishing patrol's committed ledger. The
//! subscriber's normal work and grants do not depend on this read.
use super::{Record, exploration};
use crate::schedules::{Worker, granted, ledger::PREFIX};
use jiff::Timestamp;
use nuo_persistence::{
    config::{Config, Schedule},
    db::{PersistenceHandle, read_store},
};

fn configured<'a>(cfg: &'a Config, id: &str) -> Option<&'a Schedule> {
    let mut matches = cfg.schedules.iter().filter(|s| s.id == id);
    let plan = matches.next()?;
    matches.next().is_none().then_some(plan)
}

pub(super) fn publisher<'a>(cfg: &'a Config, target: &Schedule) -> Option<&'a Schedule> {
    let team = target.team.as_ref()?;
    let id = team.exploration.as_ref()?.share_from.as_deref()?;
    if id == target.id
        || team.patrol.is_none()
        || configured(cfg, &target.id)? != target
        || !granted(cfg, target)
    {
        return None;
    }
    let source = configured(cfg, id)?;
    let team = source.team.as_ref()?;
    (source.session == target.session
        && team.patrol.is_some()
        && team.exploration.as_ref()?.publish_verified
        && granted(cfg, source))
    .then_some(source)
}

#[cfg(test)]
pub(super) fn sharing_allowed(cfg: &Config, target: &Schedule) -> bool {
    publisher(cfg, target).is_some()
}

pub(super) async fn read_shared(
    config: &crate::SharedConfig,
    db: &PersistenceHandle,
    target: &Schedule,
    now: Timestamp,
) -> Result<Vec<exploration::Shared>, String> {
    let source = {
        let cfg = config.read().await;
        let Some(source) = publisher(&cfg, target) else {
            return Ok(Vec::new());
        };
        source.clone()
    };
    let result = read_store(db, move |reader| {
        let key = format!("{PREFIX}{}", source.id);
        let Some(raw) = reader.get_kv(&key).map_err(|e| e.to_string())? else {
            return Ok((source, Vec::new()));
        };
        let row = Record::parse(&key, &raw)?;
        if !row.matches(&source) {
            return Err("publisher identity conflict".into());
        }
        let items = if row.attempts == 0 {
            Vec::new()
        } else {
            exploration::exports(&row, now)
        };
        Ok((source, items))
    })
    .await;

    // A configuration reload can revoke either side while SQLite is
    // busy. Keep the lock out of the read and compare both plans again.
    let cfg = config.read().await;
    let Some(current) = publisher(&cfg, target) else {
        return Ok(Vec::new());
    };
    // Parsing errors may quote untrusted ledger fields.
    let (source, items) = result.map_err(|_| "shared patrol ledger unavailable".to_owned())?;
    if current != &source {
        return Ok(Vec::new());
    }
    Ok(items)
}

impl Worker {
    pub(super) async fn shared_discoveries(
        &self,
        now: Timestamp,
    ) -> Result<Vec<exploration::Shared>, String> {
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => Ok(Vec::new()),
            result = read_shared(&self.config, &self.db, &self.plan, now) => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use tokio::sync::{RwLock, Semaphore, broadcast, mpsc};
    use tokio_util::sync::CancellationToken;

    fn patrol(id: &str, exploration: serde_json::Value) -> Schedule {
        let plan: Schedule = serde_json::from_value(json!({
            "id":id, "session":"parent", "role":format!("{id}-reviewer"),
            "prompt":"owner research", "tracking":{}, "max_runs":12, "every_secs":120,
            "team":{
                "scouts":[
                    {"domain":"compiler", "role":format!("{id}-scout")},
                    {"domain":"cargo", "role":format!("{id}-scout")}
                ],
                "patrol":{"runs_per_cycle":4, "recheck_after_secs":300,
                    "planning":{"min_interval_secs":60, "max_interval_secs":240}},
                "exploration":exploration
            }
        }))
        .unwrap();
        plan.validate().unwrap();
        plan
    }

    fn config() -> Config {
        let mut cfg = Config {
            schedules: vec![
                patrol("source", json!({"publish_verified":true})),
                patrol("target", json!({"share_from":"source"})),
            ],
            ..Default::default()
        };
        cfg.collaboration.spawn = Some(
            [
                "source-scout",
                "source-reviewer",
                "target-scout",
                "target-reviewer",
            ]
            .map(String::from)
            .to_vec(),
        );
        cfg
    }

    #[test]
    fn only_a_live_explicit_edge_in_the_same_session_can_share() {
        let mut cfg = config();
        let target = cfg.schedules[1].clone();
        assert!(sharing_allowed(&cfg, &target));
        assert!(!sharing_allowed(&cfg, &cfg.schedules[0]));
        for index in 0..2 {
            cfg.schedules.push(cfg.schedules[index].clone());
            assert!(!sharing_allowed(&cfg, &target));
            cfg.schedules.pop();
            cfg.schedules[index].enabled = false;
            assert!(!sharing_allowed(&cfg, &cfg.schedules[1]));
            cfg.schedules[index].enabled = true;
        }
        for index in 0..4 {
            let mut missing = config();
            missing.collaboration.spawn.as_mut().unwrap().remove(index);
            assert!(!sharing_allowed(&missing, &target));
        }
        cfg.schedules[1].prompt.push_str(" changed");
        assert!(!sharing_allowed(&cfg, &target));
        cfg.schedules[1] = target.clone();
        cfg.schedules[0].session = "another-parent".into();
        assert!(!sharing_allowed(&cfg, &target));
        cfg.schedules[0].session.clone_from(&target.session);
        cfg.schedules[0].team.as_mut().unwrap().patrol = None;
        assert!(!sharing_allowed(&cfg, &target));
        cfg.schedules[0] = patrol("source", json!({}));
        assert!(!sharing_allowed(&cfg, &target));
        cfg.schedules.remove(0);
        assert!(!sharing_allowed(&cfg, &target));
        let edge = cfg.schedules[0]
            .team
            .as_mut()
            .unwrap()
            .exploration
            .as_mut()
            .unwrap();
        edge.publish_verified = true;
        edge.share_from = Some("target".into());
        assert!(!sharing_allowed(&cfg, &cfg.schedules[0]));
    }

    fn worker(dir: &tempfile::TempDir) -> Worker {
        let cfg = config();
        Worker {
            plan: cfg.schedules[1].clone(),
            db: PersistenceHandle::spawn(dir.path().join("sharing.db"), None),
            config: Arc::new(RwLock::new(cfg)),
            execute: Arc::new(|_, _| panic!("sharing does not dispatch work")),
            slots: Arc::new(Semaphore::new(1)),
            changes: broadcast::Sender::new(1),
            notices: mpsc::channel(1).0,
            stop: CancellationToken::new(),
        }
    }

    #[tokio::test]
    async fn read_is_exact_and_rejects_mismatched_or_damaged_ledgers_without_echoing_them() {
        let dir = tempfile::tempdir().unwrap();
        let worker = worker(&dir);
        let now = Timestamp::MIN;
        let key = format!("{PREFIX}source");
        worker
            .db
            .set_kv(format!("{key}-other"), "{".into())
            .await
            .unwrap();
        assert!(worker.shared_discoveries(now).await.unwrap().is_empty());
        let mut plan = worker.config.read().await.schedules[0].clone();
        for changed in [false, true] {
            if changed {
                plan.prompt.push_str(" changed");
            }
            let raw = serde_json::to_string(&Record::new(&plan, now)).unwrap();
            worker.db.set_kv(key.clone(), raw).await.unwrap();
            let result = worker.shared_discoveries(now).await;
            if changed {
                assert!(result.is_err());
            } else {
                assert!(result.unwrap().is_empty());
            }
        }
        worker
            .db
            .set_kv(key, r#"{"private field":123}"#.into())
            .await
            .unwrap();
        let err = worker.shared_discoveries(now).await.err().unwrap();
        assert!(!err.contains("private field"));
        worker.stop.cancel();
        assert!(worker.shared_discoveries(now).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn revocation_between_authorization_and_return_suppresses_the_read_result() {
        let dir = tempfile::tempdir().unwrap();
        let worker = worker(&dir);
        worker
            .db
            .set_kv(format!("{PREFIX}source"), "{".into())
            .await
            .unwrap();
        // Queue a writer immediately after the initial authorization read.
        // FIFO lock ordering guarantees it precedes the post-read check.
        let lock = worker.config.write().await;
        let mut read = std::pin::pin!(worker.shared_discoveries(Timestamp::MIN));
        assert!(futures::poll!(&mut read).is_pending());
        let mut revoke = std::pin::pin!(worker.config.write());
        assert!(futures::poll!(&mut revoke).is_pending());
        drop(lock);
        assert!(futures::poll!(&mut read).is_pending());
        let std::task::Poll::Ready(mut cfg) = futures::poll!(&mut revoke) else {
            panic!("shared read kept the configuration lock while awaiting the database");
        };
        cfg.schedules[0].enabled = false;
        drop(cfg);
        assert!(read.await.unwrap().is_empty());
    }
}
