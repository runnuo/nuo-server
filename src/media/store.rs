//! The daemon process lock gives this instance a single writer. The service
//! serializes local transitions, never holding its lock across HTTP calls.
use super::provider::Status;
use nuo_host::{artifact::ArtifactStore, fsutil, secure_file};
use nuo_protocol::{
    knowledge::{
        Principal,
        artifact::{ArtifactRef, validate_id},
    },
    media::{Kind, Request},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
};

const MAX_ACTIVE: usize = 64;
const LIFETIME: u32 = 24 * 60 * 60;
const DENIED: &str = "media provider not authorized";
const UNAVAILABLE: &str = "media job unavailable";
const STORAGE: &str = "media checkpoint unavailable";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Target {
    pub provider: String,
    pub endpoint: String,
    pub kind: Kind,
    pub model: String,
    revision: String,
}

impl Target {
    /// The grant and the installed manifest are separate sources of authority.
    /// Never use an endpoint or a model supplied by a job status response.
    fn resolve(config: &Path, provider: &str, kind: Kind) -> Option<Self> {
        let plugin = crate::providers::grants::media(config, provider)?;
        Some(Self {
            provider: provider.into(),
            endpoint: plugin.manifest.root_url,
            model: plugin.manifest.media.as_ref()?.model(kind)?.into(),
            kind,
            revision: plugin.content_digest,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum State {
    Queued { prompt: String },
    Pending,
    Ready { artifact: ArtifactRef },
    Cancelling { attempted: bool },
    Cancelled { confirmed: bool },
    Failed,
    Revoked,
    Expired,
}

impl State {
    fn active(&self) -> bool {
        matches!(
            self,
            Self::Queued { .. } | Self::Pending | Self::Cancelling { .. }
        )
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    version: u8,
    id: String,
    target: Target,
    fingerprint: String,
    deadline: i64,
    state: State,
}

fn now() -> i64 {
    jiff::Timestamp::now().as_second()
}

fn fingerprint(id: &str, prompt: &str) -> String {
    hex::encode(
        Sha256::new()
            .chain_update(id)
            .chain_update(prompt)
            .finalize(),
    )
}

impl Job {
    fn view(&self) -> Result<String, String> {
        // Never serialize a checkpoint directly to the owner connection.
        let (status, artifact, confirmed) = match &self.state {
            State::Queued { .. } | State::Pending => ("pending", None, None),
            State::Ready { artifact } => ("ready", Some(artifact), None),
            State::Cancelling { .. } => ("cancelled", None, None),
            State::Cancelled { confirmed } => ("cancelled", None, Some(*confirmed)),
            State::Failed => ("failed", None, None),
            State::Revoked => ("revoked", None, None),
            State::Expired => ("expired", None, None),
        };
        Ok(serde_json::json!({
            "id": self.id, "provider": self.target.provider, "kind": self.target.kind,
            "model": self.target.model, "status": status, "artifact": artifact,
            "cancel_confirmed": confirmed,
        })
        .to_string())
    }
}

pub(super) enum Work {
    Submit(Target, String),
    Poll(Target),
}

pub(super) struct Store {
    root: PathBuf,
    config: PathBuf,
    active: BTreeSet<String>,
    cancellations: BTreeSet<String>,
    submitting: BTreeSet<String>,
    recovered: bool,
}

impl Store {
    pub fn new(root: PathBuf, config: PathBuf) -> Self {
        Self {
            root,
            config,
            active: BTreeSet::new(),
            cancellations: BTreeSet::new(),
            submitting: BTreeSet::new(),
            recovered: false,
        }
    }

    pub fn has_work(&self) -> bool {
        !self.active.is_empty()
    }

    pub fn cancellations(&mut self) -> Result<Vec<String>, String> {
        self.pending()?;
        Ok(self
            .cancellations
            .difference(&self.submitting)
            .cloned()
            .collect())
    }

    fn jobs(&self) -> Result<PathBuf, String> {
        let jobs = self.root.join("jobs");
        if self.root.is_symlink() || jobs.is_symlink() {
            return Err(STORAGE.into());
        }
        Ok(jobs)
    }

    // The ordinary data/artifacts store must not offer an alternate read path.
    fn artifacts(&self) -> ArtifactStore {
        ArtifactStore::new(self.root.join("artifacts"))
    }

    pub fn purge(&self) -> Result<(), String> {
        self.jobs()?;
        self.artifacts().purge_expired().map(|_| ())
    }

    fn load(&mut self, id: &str) -> Result<Option<Job>, String> {
        validate_id(id)?;
        let path = self.jobs()?.join(id);
        if path.is_symlink() {
            return Err(STORAGE.into());
        }
        let bytes = match secure_file::read_private(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(STORAGE.into()),
        };
        let job: Job = serde_json::from_slice(&bytes).map_err(|_| STORAGE)?;
        if job.version != 1 || job.id != id {
            return Err(STORAGE.into());
        }
        // A transient read failure during startup must not strand a job
        // that becomes readable again during a later owner request.
        self.index(&job);
        Ok(Some(job))
    }

    fn save(&mut self, job: &Job) -> Result<(), String> {
        let path = self.jobs()?.join(&job.id);
        fsutil::atomic_write_json(&path, job).map_err(|_| STORAGE)?;
        self.index(job);
        fsutil::sync_parent(&path).map_err(|_| STORAGE.to_string())
    }

    fn index(&mut self, job: &Job) {
        if matches!(job.state, State::Cancelling { .. }) {
            self.cancellations.insert(job.id.clone());
        } else {
            self.cancellations.remove(&job.id);
        }
        if job.state.active() {
            self.active.insert(job.id.clone());
        } else {
            self.active.remove(&job.id);
        }
    }

    /// The ID remains occupied after settlement, cancellation or expiry.
    /// Losing the in-memory index loses no dispatch or cancellation intent.
    pub fn pending(&mut self) -> Result<Vec<String>, String> {
        if !self.recovered {
            let entries = match fs::read_dir(self.jobs()?) {
                Ok(entries) => Some(entries),
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(_) => return Err(STORAGE.into()),
            };
            for entry in entries.into_iter().flatten() {
                let entry = entry.map_err(|_| STORAGE)?;
                let Some(id) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                if validate_id(&id).is_ok() {
                    if self.load(&id).is_err() {
                        tracing::warn!("unreadable media checkpoint, skipping");
                    }
                } else if let Some((job, suffix)) = id.split_once(".tmp.")
                    && validate_id(job).is_ok()
                    && let Some((pid, seq)) = suffix.split_once('.')
                    && pid.parse::<u32>().is_ok()
                    && seq.parse::<u64>().is_ok()
                    && entry.file_type().is_ok_and(|t| t.is_file())
                {
                    // After acquiring the daemon lock no prior atomic writer
                    // can still be using these abandoned private snapshots.
                    let _ = fs::remove_file(entry.path());
                }
            }
            self.recovered = true;
        }
        Ok(self.active.iter().cloned().collect())
    }

    fn settle(&mut self, job: &mut Job, state: State) -> Result<(), String> {
        let old = std::mem::replace(&mut job.state, state);
        // Persist denial before deleting bytes. An interrupted deletion leaves
        // an inaccessible object for the expiry sweep.
        self.save(job)?;
        if let State::Ready { artifact } = old {
            let _ = self.artifacts().delete(&Principal::Owner, &artifact.id);
        }
        Ok(())
    }

    fn check(&mut self, job: &mut Job) -> Result<(), String> {
        let expired = match &job.state {
            State::Ready { artifact } => jiff::Timestamp::now() >= artifact.expires_at,
            state if state.active() => now() >= job.deadline,
            _ => return Ok(()),
        };
        if expired
            || Target::resolve(&self.config, &job.target.provider, job.target.kind).as_ref()
                != Some(&job.target)
        {
            let state = if matches!(job.state, State::Cancelling { .. }) {
                State::Cancelled { confirmed: false }
            } else if expired {
                State::Expired
            } else {
                State::Revoked
            };
            self.settle(job, state)?;
        }
        Ok(())
    }

    fn current(&mut self, id: &str) -> Result<Job, String> {
        let mut job = self.load(id)?.ok_or(UNAVAILABLE)?;
        self.check(&mut job)?;
        Ok(job)
    }

    pub fn manage(&mut self, request: Request) -> Result<String, String> {
        request.validate()?;
        match request {
            Request::Submit {
                id,
                provider,
                kind,
                prompt,
            } => {
                let fingerprint = fingerprint(&id, &prompt);
                if let Some(mut job) = self.load(&id)? {
                    if job.target.provider != provider
                        || job.target.kind != kind
                        || job.fingerprint != fingerprint
                    {
                        return Err("media job ID already used for a different request".into());
                    }
                    self.check(&mut job)?;
                    return job.view();
                }
                if self.pending()?.len() >= MAX_ACTIVE {
                    return Err("media queue full".into());
                }
                let target = Target::resolve(&self.config, &provider, kind).ok_or(DENIED)?;
                let job = Job {
                    version: 1,
                    id,
                    target,
                    fingerprint,
                    deadline: now() + i64::from(LIFETIME),
                    state: State::Queued { prompt },
                };
                self.save(&job)?;
                job.view()
            }
            Request::Status { id } => self.current(&id)?.view(),
            Request::Cancel { id } => {
                let mut job = self.current(&id)?;
                match job.state {
                    State::Pending => {
                        job.deadline = now() + i64::from(LIFETIME);
                        self.settle(&mut job, State::Cancelling { attempted: false })?;
                    }
                    State::Queued { .. } => {
                        self.settle(&mut job, State::Cancelled { confirmed: true })?
                    }
                    State::Ready { .. } => {
                        self.settle(&mut job, State::Cancelled { confirmed: false })?
                    }
                    _ => {}
                }
                job.view()
            }
            Request::Revoke { id } => {
                let mut job = self.load(&id)?.ok_or(UNAVAILABLE)?;
                self.settle(&mut job, State::Revoked)?;
                job.view()
            }
            Request::Read { id, offset, limit } => {
                let mut job = self.current(&id)?;
                let State::Ready { artifact } = &job.state else {
                    return Err(UNAVAILABLE.into());
                };
                let page = self
                    .artifacts()
                    .read(&Principal::Owner, &artifact.id, offset, limit)?;
                if page.artifact != *artifact {
                    return Err(UNAVAILABLE.into());
                }
                self.check(&mut job)?;
                if !matches!(job.state, State::Ready { .. }) {
                    return Err(UNAVAILABLE.into());
                }
                serde_json::to_string(&page).map_err(|_| UNAVAILABLE.into())
            }
        }
    }

    pub fn claim(&mut self, id: &str) -> Result<Option<Work>, String> {
        let mut job = self.current(id)?;
        Ok(match job.state {
            State::Queued { ref prompt } => {
                let prompt = prompt.clone();
                let request = Request::Submit {
                    id: id.to_owned(),
                    provider: job.target.provider.clone(),
                    kind: job.target.kind,
                    prompt: prompt.clone(),
                };
                if request.validate().is_err() || fingerprint(id, &prompt) != job.fingerprint {
                    self.settle(&mut job, State::Failed)?;
                    return Ok(None);
                }
                // Even a lost PUT response must never cause a second submit.
                // Clear the private prompt before the outbound request.
                job.state = State::Pending;
                self.save(&job)?;
                self.submitting.insert(id.into());
                Some(Work::Submit(job.target, prompt))
            }
            State::Pending => Some(Work::Poll(job.target)),
            _ => None,
        })
    }

    pub fn can_fetch(&mut self, id: &str, target: &Target) -> Result<bool, String> {
        let job = self.current(id)?;
        Ok(job.target == *target && matches!(job.state, State::Pending))
    }

    pub fn finish(
        &mut self,
        id: &str,
        target: &Target,
        result: Status,
        data: Option<Vec<u8>>,
    ) -> Result<(), String> {
        let mut job = self.current(id)?;
        if job.target != *target || !matches!(job.state, State::Pending) {
            return Ok(());
        }
        let state = match (result, data) {
            (Status::Pending, _) => return Ok(()),
            (Status::Cancelled, _) => State::Cancelled { confirmed: true },
            (Status::Ready, Some(bytes)) => {
                let artifact = self.artifacts().put(
                    &Principal::Owner,
                    target.kind.media_type(),
                    LIFETIME,
                    &bytes[..],
                )?;
                self.check(&mut job)?;
                if !matches!(job.state, State::Pending) {
                    let _ = self.artifacts().delete(&Principal::Owner, &artifact.id);
                    return Ok(());
                }
                State::Ready { artifact }
            }
            _ => State::Failed,
        };
        self.settle(&mut job, state)
    }

    pub fn submitted(&mut self, id: &str) {
        self.submitting.remove(id);
    }

    pub fn cancel_target(&mut self, id: &str) -> Result<Option<Target>, String> {
        if self.submitting.contains(id) {
            return Ok(None);
        }
        let mut job = self.current(id)?;
        let State::Cancelling { attempted } = job.state else {
            return Ok(None);
        };
        if !attempted {
            // Start the retry budget at the first attempt, not while waiting
            // on the provider to acknowledge the original PUT.
            job.deadline = now() + 60;
            self.settle(&mut job, State::Cancelling { attempted: true })?;
        }
        Ok(Some(job.target))
    }

    pub fn cancelled(&mut self, id: &str, confirmed: bool) -> Result<(), String> {
        let mut job = self.current(id)?;
        if matches!(job.state, State::Cancelling { .. }) {
            self.settle(&mut job, State::Cancelled { confirmed })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
