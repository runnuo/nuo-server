//! Resolve one thread's declared sources into ephemeral, attributed evidence.
use futures::{StreamExt, stream::FuturesUnordered};
use nuo_agent::{Agent, RoundMaterial, RoundRetrieval};
use nuo_agent_tools::memory::RoleMemory;
use nuo_host::data::{Reader, Source as DataSource};
use nuo_persistence::thread::ThreadSession;
pub(crate) use nuo_protocol::knowledge::memory::scope;
#[cfg(test)]
use nuo_protocol::tokenizer::count_tokens;
use nuo_protocol::{AgentMemoryWrite, knowledge::merge};
use nuo_tool_sdk::plugin_protocol::{RetrievalPassage as Passage, RetrievalQuery};
use nuo_tool_sdk::{Tool, ToolContext, ToolOutput};
use serde_json::json;
use std::{collections::HashMap, sync::Arc, time::Duration};

pub(super) struct Retrieval {
    pub session: Arc<ThreadSession>,
    pub readers: HashMap<String, Arc<dyn Tool>>,
}

enum Source {
    Data(DataSource, Reader),
    Memory(Arc<dyn RoleMemory>, String),
    Local(Arc<dyn Tool>),
}

impl Source {
    async fn search(
        self,
        query: &str,
        k: usize,
        deadline: tokio::time::Instant,
    ) -> Option<Vec<Passage>> {
        // A preceding reader can consume the remaining time in one poll.
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        match self {
            Self::Data(source, reader) => {
                source
                    .search(nuo_host::paths::get().data_dir, reader, query, k, deadline)
                    .await
            }
            Self::Memory(memory, key) => {
                let q = query.to_owned();
                let hits = tokio::task::spawn_blocking(move || memory.recall(&key, &q, k))
                    .await
                    .ok()?
                    .ok()?;
                Some(
                    hits.into_iter()
                        .take(k)
                        .map(|hit| Passage {
                            citation: format!(
                                "past dialogue ({}s ago) context:{}",
                                hit.age_s, hit.id
                            ),
                            text: format!(
                                "User: {}\nAssistant: {}",
                                hit.user_prompt, hit.role_response
                            ),
                        })
                        .collect(),
                )
            }
            Self::Local(tool) => {
                let ctx = ToolContext::new(uuid::Uuid::new_v4().to_string());
                let ToolOutput::Structured {
                    value,
                    failed: false,
                    ..
                } = tool
                    .execute(
                        &ctx,
                        json!(RetrievalQuery {
                            query: query.to_owned(),
                            limit: Some(k)
                        }),
                    )
                    .await
                    .ok()?
                else {
                    return None;
                };
                if value.as_array()?.len() > k {
                    return None;
                }
                let hits: Vec<Passage> = serde_json::from_value(value).ok()?;
                hits.iter().all(Passage::valid).then_some(hits)
            }
        }
    }
}

#[async_trait::async_trait]
impl RoundRetrieval for Retrieval {
    async fn prepare(&self, agent: &Agent, session: &str, query: &str) -> RoundMaterial {
        let mut result = RoundMaterial::default();
        let Some((id, m, root)) = self.session.role_binding().await else {
            return result;
        };
        if agent.active_role().as_deref() != Some(&m.role_id) || id != session {
            return result;
        }
        let key = scope(&m, session, root.as_deref());
        if m.memory
            .as_ref()
            .is_some_and(|p| p.write == AgentMemoryWrite::Turn)
        {
            result.write_key = key.clone();
        }
        let denies = m.permissions.parsed_deny_rules();
        if let Some(key) = key.clone()
            && m.memory.as_ref().is_some_and(|p| p.profile)
            && !agent.retrieval_denied("recall_memory")
            && !denies.iter().any(|(t, _)| t == "recall_memory" || t == "*")
        {
            result.update_profile = result.write_key.is_some();
            let memory = agent.host.memory_arc();
            match tokio::task::spawn_blocking(move || memory.profile(&key)).await {
                Ok(Ok(profile)) => result.evidence = profile,
                _ => tracing::warn!("role profile unavailable"),
            }
        }
        let Some(policy) = m.retrieval.filter(|p| p.auto && p.validate().is_ok()) else {
            return result;
        };
        if query.trim().is_empty() || query.len() > 16384 {
            return result;
        }
        let mut sources = Vec::new();

        let deadline = tokio::time::Instant::now() + Duration::from_millis(policy.max_latency_ms);

        for (i, id) in policy.producers.iter().enumerate() {
            let data = DataSource::parse(id);
            let name = match &data {
                Some(source) => source.permission(),
                None => id.split_once('/').map_or("recall_memory", |(_, name)| name),
            };
            if agent.retrieval_denied(name) || denies.iter().any(|(t, _)| t == name || t == "*") {
                continue;
            }

            let source = if let Some(source) = data {
                Source::Data(source, Reader::new(&m.role_id, session))
            } else if id == "memory" {
                let Some(key) = key.clone() else { continue };
                Source::Memory(agent.host.memory_arc(), key)
            } else {
                let Some(active) = agent.retrieval_tool(name) else {
                    continue;
                };
                let Some(reader) = self.readers.get(id) else {
                    tracing::warn!(source=%id,"retrieval source unavailable");
                    continue;
                };
                if !Arc::ptr_eq(reader, &active) || !m.tools.iter().any(|n| n == name) {
                    continue;
                }
                Source::Local(active)
            };
            sources.push((i, source));
        }
        if let Some(evidence) = collect(&policy, sources, query, deadline).await {
            let text = result.evidence.get_or_insert_with(String::new);
            if !text.is_empty() {
                text.push_str("\n\n")
            }
            text.push_str(&evidence);
        }
        result
    }
}

async fn collect(
    policy: &nuo_protocol::AgentRetrievalPolicy,
    sources: Vec<(usize, Source)>,
    query: &str,
    deadline: tokio::time::Instant,
) -> Option<String> {
    let mut jobs = FuturesUnordered::new();
    let mut batches: Vec<_> = policy.producers.iter().map(|_| Vec::new()).collect();
    for (i, source) in sources {
        let k = policy.top_k;
        jobs.push(async move { (i, source.search(query, k, deadline).await) });
    }
    while !jobs.is_empty() {
        // timeout_at polls a ready future first, even at the deadline. Give
        // the timer priority and also reject a batch that finished too late.
        let next = tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => None,
            item = jobs.next() => item,
        };
        let Some((i, hits)) = next.filter(|_| tokio::time::Instant::now() < deadline) else {
            tracing::warn!("retrieval deadline reached");
            break;
        };
        match hits {
            Some(hits) => batches[i] = hits,
            None => tracing::warn!(source=%policy.producers[i],"retrieval failed"),
        }
    }
    drop(jobs);
    merge(policy, &batches)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nuo_protocol::{
        AgentMemoryPolicy, AgentMemoryScope, AgentRetrievalPolicy, ThreadAgentSnapshot,
    };

    fn policy() -> AgentRetrievalPolicy {
        AgentRetrievalPolicy {
            auto: true,
            producers: vec!["memory".into(), "library/search".into()],
            top_k: 3,
            ..Default::default()
        }
    }

    #[test]
    fn scope_is_frozen_and_never_falls_back_to_global_memory() {
        let mut m = ThreadAgentSnapshot::developer();
        assert_eq!(scope(&m, "s", None), None);
        m.memory = Some(AgentMemoryPolicy {
            scope: AgentMemoryScope::Project,
            write: AgentMemoryWrite::Off,
            strategy: "hybrid".into(),
            profile: false,
        });
        m.retrieval = Some(policy());
        let json = serde_json::to_string(&m).unwrap();
        let mut restored: ThreadAgentSnapshot = serde_json::from_str(&json).unwrap();
        assert_eq!(restored, m);
        assert_eq!(scope(&m, "s", None), None);
        let a = scope(&m, "s", Some("/A".as_ref()));
        assert!(a.is_some());
        assert_ne!(a, scope(&m, "s", Some("/a".as_ref())));
        restored.memory.as_mut().unwrap().scope = AgentMemoryScope::Session;
        assert_ne!(scope(&restored, "s", None), scope(&restored, "t", None));
    }

    #[test]
    fn fair_merge_deduplicates_and_counts_the_envelope() {
        let mut p = policy();
        let hit = |s: &str| Passage {
            citation: "chapter".into(),
            text: s.into(),
        };
        let batches = vec![
            vec![hit("one"), hit("two"), hit("extra")],
            vec![hit("three"), hit("two")],
        ];
        let result = merge(&p, &batches).unwrap();
        let rows: Vec<_> = result
            .lines()
            .skip(1)
            .map(|s| serde_json::from_str::<serde_json::Value>(s).unwrap())
            .collect();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1]["source"], "library/search");
        assert_eq!(rows[2]["text"], "two");
        p.budget_tokens = 1;
        assert!(merge(&p, &batches).is_none());
        p.budget_tokens = 180;
        p.producers.truncate(1);
        let result = merge(&p, &[vec![hit(&"康德\n".repeat(300))]]).unwrap();
        assert!(count_tokens(&result) <= 180);
        assert!(result.contains("\"truncated\":true"));
    }

    struct Reader(Option<serde_json::Value>);
    #[async_trait::async_trait]
    impl Tool for Reader {
        fn name(&self) -> &str {
            "search"
        }
        fn description(&self) -> &str {
            "fixture"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            json!({})
        }
        async fn execute(
            &self,
            _: &ToolContext,
            _: serde_json::Value,
        ) -> nuo_tool_sdk::Result<ToolOutput> {
            match &self.0 {
                None => std::future::pending().await,
                Some(v) => Ok(ToolOutput::structured("ignored", v.clone())),
            }
        }
    }

    struct TimedReader(std::sync::atomic::AtomicBool);

    #[async_trait::async_trait]
    impl Tool for TimedReader {
        fn name(&self) -> &str {
            "timed"
        }
        fn description(&self) -> &str {
            "fixture"
        }
        fn parameters_schema(&self) -> serde_json::Value {
            json!({})
        }
        async fn execute(
            &self,
            _: &ToolContext,
            _: serde_json::Value,
        ) -> nuo_tool_sdk::Result<ToolOutput> {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            tokio::time::advance(Duration::from_millis(5)).await;
            Ok(ToolOutput::structured(
                "ignored",
                json!([{"citation":"late","text":"expired result"}]),
            ))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn expired_round_never_starts_a_reader() {
        let reader = Arc::new(TimedReader(Default::default()));
        let jobs = vec![(1, Source::Local(reader.clone()))];
        let result = collect(&policy(), jobs, "private", tokio::time::Instant::now()).await;
        assert!(!reader.0.load(std::sync::atomic::Ordering::SeqCst));
        assert!(result.is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn ready_at_deadline_cannot_replace_completed_evidence() {
        let mut p = policy();
        p.producers = vec!["local/timed".into(), "library/search".into()];
        p.top_k = 1;
        let fast = Reader(Some(json!([{"citation":"guide","text":"completed"}])));
        let jobs = vec![
            (1, Source::Local(Arc::new(fast))),
            (0, Source::Local(Arc::new(TimedReader(Default::default())))),
        ];
        let deadline = tokio::time::Instant::now() + Duration::from_millis(5);
        let result = collect(&p, jobs, "q", deadline).await.unwrap();
        assert!(
            result.contains("completed") && !result.contains("expired result"),
            "{result}"
        );
    }

    #[tokio::test]
    async fn invalid_local_batch_is_rejected_as_a_unit() {
        let valid = json!({"citation":"book","text":"usable"});
        for invalid in [
            json!({"citation":" ", "text":"body"}),
            json!({"citation":"book", "text":"\n"}),
            json!({"citation":"书".repeat(171), "text":"body"}),
            json!({"citation":"book", "text":"文".repeat(2731)}),
            json!({"citation":"book", "text":"body", "source":"forged"}),
            json!({"text":"missing citation"}),
            json!(null),
        ] {
            let source = Source::Local(Arc::new(Reader(Some(json!([valid, invalid])))));
            let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
            assert!(source.search("query", 2, deadline).await.is_none());
        }
        let source = Source::Local(Arc::new(Reader(Some(json!([valid, valid])))));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        assert!(source.search("query", 1, deadline).await.is_none());
    }

    #[tokio::test]
    async fn slow_and_malformed_sources_do_not_erase_completed_results() {
        let mut p = policy();
        p.producers = vec![
            "slow/search".into(),
            "invalid/search".into(),
            "fast/search".into(),
        ];
        let local = |v| Source::Local(Arc::new(Reader(v)));
        let jobs = vec![
            (0, local(None)),
            (1, local(Some(json!([{"text":"no attribution"}])))),
            (2, local(Some(json!([{"citation":"book","text":"usable"}])))),
        ];
        let result = collect(
            &p,
            jobs,
            "q",
            tokio::time::Instant::now() + Duration::from_millis(20),
        )
        .await
        .unwrap();
        assert!(result.contains("usable"));
        assert!(!result.contains("no attribution"));
    }
}
