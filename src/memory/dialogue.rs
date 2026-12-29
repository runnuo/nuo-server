//! Role dialogue selection, salience, reinforcement and retention.
use nuo_persistence::role_memory::{
    MemoryResult, MemoryStats, MemoryTransaction, RoleMemoryEntry, RoleMemoryStore,
};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default decay stability factor in days (7 days).
const DEFAULT_BASE_TAU_DAYS: f64 = 7.0;

/// Immediate working memory window in seconds (12 hours = 43,200s).
/// Interactions within this window maintain full retention without decay.
const WORKING_MEMORY_WINDOW_SECS: i64 = 43_200;

/// Forgetting threshold: below this retention score, un-reinforced memories
/// are eligible for pruning when database capacity is constrained.
const FORGETTING_THRESHOLD: f64 = 0.05;

/// Default capacity cap per role to prevent unbounded memory growth.
const DEFAULT_MAX_MEMORIES_PER_ROLE: usize = 1000;

pub(super) fn current_time_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Calculate Ebbinghaus memory retention score in [0.0, 1.0].
///
/// Formula:
/// If within working memory window (<= 12h), retention is 1.0.
/// Beyond 12h, memory decays continuously without a cliff drop:
/// R = exp( - (elapsed_s - working_window_s) / (strength * tau_days * 86400) )
fn calculate_retention(elapsed_s: i64, strength: f64, tau_days: f64) -> f64 {
    let decay_elapsed_s = elapsed_s.saturating_sub(WORKING_MEMORY_WINDOW_SECS);
    if decay_elapsed_s <= 0 {
        return 1.0;
    }
    let decay_days = (decay_elapsed_s as f64) / 86400.0;
    let s = strength.max(0.1);
    let tau = tau_days.max(0.1);
    (-decay_days / (s * tau)).exp().clamp(0.0, 1.0)
}

pub(crate) struct DialogueMemory {
    pub(super) store: RoleMemoryStore,
    pub(super) semantic: Option<super::semantic::Index>,
    capacity: usize,
}
impl DialogueMemory {
    pub(crate) fn open(dirs: &nuo_host::paths::Dirs, role: &str) -> Result<Self, String> {
        let mut m = Self::new(RoleMemoryStore::open_role(dirs, role)?);
        m.semantic = Some(super::semantic::Index::new(dirs, role));
        Ok(m)
    }
    pub(crate) fn new(store: RoleMemoryStore) -> Self {
        Self {
            store,
            semantic: None,
            capacity: DEFAULT_MAX_MEMORIES_PER_ROLE,
        }
    }
    /// Sweep only the selected scope, in the same transaction as its next
    /// read or write. Release the database lock before taking the cache lock.
    pub(super) fn scoped<T>(
        &self,
        key: &str,
        now: i64,
        operation: impl FnOnce(&MemoryTransaction<'_>) -> MemoryResult<T>,
    ) -> Result<T, String> {
        let (removed, value) = self
            .store
            .transaction(|tx| Ok((tx.purge_expired(key, now)?, operation(tx)?)))?;
        if removed != 0 {
            self.invalidate(key)?;
        }
        Ok(value)
    }
    #[cfg(test)]
    pub fn record_dialogue(
        &self,
        role: &str,
        id: Option<&str>,
        q: &str,
        a: &str,
    ) -> Result<Option<RoleMemoryEntry>, String> {
        self.record_turn(role, id, q, a, false)
    }
    pub fn record_turn(
        &self,
        role: &str,
        session_id: Option<&str>,
        user_prompt: &str,
        role_response: &str,
        update_profile: bool,
    ) -> Result<Option<RoleMemoryEntry>, String> {
        let user_prompt = user_prompt.trim();
        let role_response = role_response.trim();
        if user_prompt.is_empty() || role_response.is_empty() {
            return Ok(None);
        }

        let role = role.trim().to_lowercase();
        let now_s = current_time_s();
        let lower = user_prompt.to_lowercase();
        let importance = if lower.contains("remember")
            || lower.contains("core")
            || lower.contains("principle")
            || lower.contains("fundamental")
            || user_prompt.contains("记住")
            || user_prompt.contains("核心")
            || user_prompt.contains("原则")
            || user_prompt.contains("重要")
        {
            1.5
        } else {
            1.0
        };

        let entry_id = uuid::Uuid::new_v4().to_string();
        let entry = RoleMemoryEntry {
            id: entry_id.clone(),
            role: role.clone(),
            session_id: session_id.map(str::to_string),
            user_prompt: user_prompt.to_string(),
            role_response: role_response.to_string(),
            created_at_s: now_s,
            last_accessed_at_s: now_s,
            access_count: 1,
            strength: 1.0,
            importance,
        };

        let mut evicted = false;
        let saved = self.scoped(&role, now_s, |tx| {
            let observation = if update_profile {
                super::profile::observe(user_prompt, &entry_id, now_s)
            } else {
                None
            };
            if observation.is_none()
                && let Some(id) =
                    tx.duplicate_since(&role, session_id, user_prompt, role_response, now_s - 60)?
            {
                tx.touch(&id, now_s, 0.0, 0)?;
                return Ok(None);
            }
            tx.insert(&entry)?;
            if let Some(item) = observation {
                tx.put_profile(&role, &item)?;
            }
            if tx.count(&role)? > self.capacity {
                for id in eviction_ids(tx.stats(&role)?, now_s, self.capacity) {
                    tx.delete_exchange(&role, &id)?;
                    evicted = true;
                }
            }
            Ok(Some(entry))
        })?;
        if evicted {
            self.invalidate(&role)?;
        }
        Ok(saved)
    }
    pub fn recall(
        &self,
        role: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(RoleMemoryEntry, f64)>, String> {
        self.lookup(role, query, limit, true)
    }

    pub(crate) fn lookup(
        &self,
        role: &str,
        query: &str,
        limit: usize,
        reinforce: bool,
    ) -> Result<Vec<(RoleMemoryEntry, f64)>, String> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }

        let role = role.trim().to_lowercase();
        let now_s = current_time_s();
        let limit = limit.clamp(1, 20);

        if let Some(id) = query.strip_prefix("context:")
            && uuid::Uuid::parse_str(id).is_ok()
        {
            return self.scoped(&role, now_s, |tx| {
                Ok(tx
                    .neighbors(&role, id)?
                    .into_iter()
                    .map(|e| (e, 1.))
                    .collect())
            });
        }
        let terms = search_terms(query);
        let dense = self
            .semantic
            .as_ref()
            .map(|idx| idx.search(&self.store, &role, query, limit))
            .unwrap_or_default();
        self.scoped(&role, now_s, |tx| {
            let mut candidates = tx.search(&role, &terms, limit)?;
            for (id, score) in dense {
                if let Some((_, weight)) = candidates.iter_mut().find(|(e, _)| e.id == id) {
                    *weight += score;
                } else if let Some(e) = tx.entry(&role, &id)? {
                    candidates.push((e, score));
                }
            }
            let mut hits = rank(candidates, &terms, now_s);
            hits.truncate(limit);
            // Passive reads may time out or be dropped from the prompt.
            if reinforce {
                for (item, _) in &hits {
                    tx.touch(&item.id, now_s, 1.0, 1)?;
                }
            }
            Ok(hits)
        })
    }
}
// Full prompts often contain uninterrupted Han text. Keep the number of
// fallback LIKE scans bounded and use overlapping pairs for partial matches.
fn search_terms(query: &str) -> String {
    let mut terms = Vec::new();
    let is_han = |c: char| ('\u{4e00}'..='\u{9fff}').contains(&c);
    for word in query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
    {
        let mut previous = None;
        let mut paired = false;
        for ch in word.chars() {
            if is_han(ch)
                && let Some(prev) = previous
            {
                paired = true;
                let pair = format!("{prev}{ch}");
                if !terms.contains(&pair) {
                    terms.push(pair)
                }
                if terms.len() == 24 {
                    return terms.join(" ");
                }
            }
            previous = is_han(ch).then_some(ch);
        }
        if !paired || !word.chars().all(is_han) {
            terms.push(word.to_string())
        }
        if terms.len() == 24 {
            break;
        }
    }
    terms.join(" ")
}

fn rank(
    entries: Vec<(RoleMemoryEntry, f64)>,
    query: &str,
    now_s: i64,
) -> Vec<(RoleMemoryEntry, f64)> {
    let terms: Vec<String> = query
        .split_whitespace()
        .filter_map(|t| {
            let s: String = t
                .chars()
                .filter(|c| c.is_alphanumeric() || ('\u{4e00}'..='\u{9fff}').contains(c))
                .collect();
            if s.is_empty() {
                None
            } else {
                Some(s.to_lowercase())
            }
        })
        .collect();

    // Step 3: Fetch candidate details and compute Ebbinghaus cognitive scores
    let mut candidates = Vec::new();

    for (entry, base_rel) in entries {
        let elapsed_s = now_s.saturating_sub(entry.last_accessed_at_s).max(0);
        let retention = calculate_retention(elapsed_s, entry.strength, DEFAULT_BASE_TAU_DAYS);
        let text = format!("{} {}", entry.user_prompt, entry.role_response).to_lowercase();
        let term_matches = terms.iter().filter(|t| text.contains(t.as_str())).count() as f64;
        let term_boost = 1.0 + (term_matches * 0.5);

        let relevance = base_rel * term_boost;

        // Cognitive score: relevance * (0.2 baseline + 0.8 * retention) * importance
        let score = relevance * (0.2 + 0.8 * retention) * entry.importance;

        candidates.push((entry, score));
    }
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.id.cmp(&b.0.id)));
    candidates
}

fn eviction_ids(stats: Vec<MemoryStats>, now_s: i64, max_capacity: usize) -> Vec<String> {
    let mut to_delete = Vec::new();
    let mut remaining = Vec::new();
    for MemoryStats {
        id,
        last_accessed,
        strength,
        access_count,
        importance,
    } in stats
    {
        let elapsed_s = now_s.saturating_sub(last_accessed).max(0);
        let retention = calculate_retention(elapsed_s, strength, DEFAULT_BASE_TAU_DAYS);

        if retention < FORGETTING_THRESHOLD && access_count <= 1 {
            to_delete.push(id);
        } else {
            remaining.push((id, retention * importance, last_accessed));
        }
    }
    remaining.sort_by(|a, b| {
        a.1.total_cmp(&b.1)
            .then(a.2.cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });
    let excess = remaining.len().saturating_sub(max_capacity);
    to_delete.extend(remaining.into_iter().take(excess).map(|r| r.0));
    to_delete
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebbinghaus_working_memory_and_decay() {
        // Within working memory window (e.g. 1 hour = 3600s or 12 hours = 43200s), retention is 1.0
        let r_working = calculate_retention(3600, 1.0, DEFAULT_BASE_TAU_DAYS);
        assert!((r_working - 1.0).abs() < f64::EPSILON);
        let r_12h = calculate_retention(WORKING_MEMORY_WINDOW_SECS, 1.0, DEFAULT_BASE_TAU_DAYS);
        assert!((r_12h - 1.0).abs() < f64::EPSILON);

        // Continuous decay: 7 days after the 12h working window with S=1.0, retention is exp(-7 / 7) = exp(-1) ~ 0.368
        let r_7d = calculate_retention(WORKING_MEMORY_WINDOW_SECS + 7 * 86400, 1.0, 7.0);
        assert!((r_7d - (-1.0f64).exp()).abs() < 0.01);

        // After 7 decay days with reinforced S=2.0, retention is exp(-7 / (2*7)) = exp(-0.5) ~ 0.606
        let r_7d_reinforced = calculate_retention(WORKING_MEMORY_WINDOW_SECS + 7 * 86400, 2.0, 7.0);
        assert!((r_7d_reinforced - (-0.5f64).exp()).abs() < 0.01);
        assert!(r_7d_reinforced > r_7d);
    }

    #[test]
    fn salience_importance_boost() {
        let store = DialogueMemory::new(RoleMemoryStore::open_in_memory().unwrap());
        let normal = store
            .record_dialogue("philosophist", None, "What is time?", "Time is flux.")
            .unwrap()
            .unwrap();
        assert_eq!(normal.importance, 1.0);

        let salient = store
            .record_dialogue(
                "philosophist",
                None,
                "Please remember this core principle: virtue is knowledge.",
                "Socrates identified virtue with wisdom.",
            )
            .unwrap()
            .unwrap();
        assert_eq!(salient.importance, 1.5);
    }

    #[test]
    fn records_and_recalls_role_memory() {
        let store = DialogueMemory::new(RoleMemoryStore::open_in_memory().unwrap());

        let entry = store
            .record_dialogue(
                "philosophist",
                Some("sess-1"),
                "What is Camus's view of the Absurd?",
                "Camus defines the Absurd as the collision between humanity's search for meaning and the cold indifference of the universe.",
            )
            .unwrap();
        assert!(entry.is_some());

        // Unrelated role should have 0 memories
        assert_eq!(
            store.store.transaction(|tx| tx.count("developer")).unwrap(),
            0
        );
        assert_eq!(
            store
                .store
                .transaction(|tx| tx.count("philosophist"))
                .unwrap(),
            1
        );

        // Recall with related query
        let hits = store
            .recall("philosophist", "Camus Absurd meaning", 5)
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0.user_prompt, "What is Camus's view of the Absurd?");
        assert!(hits[0].1 > 0.0);

        // After recall, access_count and strength increased
        assert_eq!(hits[0].0.access_count, 1); // was 1 at recall, updated to 2 in db
        let hits_again = store.recall("philosophist", "Camus", 5).unwrap();
        assert_eq!(hits_again[0].0.access_count, 2);
        assert!(hits_again[0].0.strength >= 2.0);
    }

    #[test]
    fn isolates_dialogue_by_role() {
        let store = DialogueMemory::new(RoleMemoryStore::open_in_memory().unwrap());

        store
            .record_dialogue(
                "philosophist",
                None,
                "Is determinism true?",
                "We examined soft vs hard determinism.",
            )
            .unwrap();

        store
            .record_dialogue(
                "developer",
                None,
                "How to compile rust code?",
                "Run cargo build --release.",
            )
            .unwrap();

        let phil_hits = store.recall("philosophist", "determinism", 5).unwrap();
        assert_eq!(phil_hits.len(), 1);
        assert_eq!(phil_hits[0].0.role, "philosophist");

        let dev_hits = store.recall("developer", "determinism", 5).unwrap();
        assert!(dev_hits.is_empty());

        let dev_code_hits = store.recall("developer", "cargo build", 5).unwrap();
        assert_eq!(dev_code_hits.len(), 1);
        assert_eq!(dev_code_hits[0].0.role, "developer");
    }

    #[test]
    fn cjk_fallback_and_recalls() {
        let store = DialogueMemory::new(RoleMemoryStore::open_in_memory().unwrap());

        store
            .record_dialogue(
                "philosophist",
                None,
                "你如何看待存在主义中的自由与美？",
                "存在先于本质，人是被判定为自由的，必须为自己的选择承担全部责任。",
            )
            .unwrap();

        let hits = store.recall("philosophist", "存在主义 自由", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].0.role_response.contains("存在先于本质"));

        let passive = store
            .lookup("philosophist", "我们上次说的存在主义是什么？", 5, false)
            .unwrap();
        let again = store.lookup("philosophist", "存在主义", 5, false).unwrap();
        assert_eq!(passive[0].0.access_count, again[0].0.access_count);

        // Single character CJK search should also match cleanly
        let hits_single = store.recall("philosophist", "美", 5).unwrap();
        assert_eq!(hits_single.len(), 1);
    }

    #[test]
    fn eviction_discards_derived_profile_and_cached_vectors() {
        use nuo_host::paths::{Dirs, PathsOverride};
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::resolve(&PathsOverride {
            data_dir: Some(tmp.path().join("data")),
            cache_dir: Some(tmp.path().join("cache")),
            ..Default::default()
        });
        let mut memory = DialogueMemory::open(&dirs, "analyst").unwrap();
        memory.capacity = 1;
        let saved = memory
            .record_turn("analyst", Some("s"), "I prefer tea", "ok", true)
            .unwrap()
            .unwrap();
        assert!(memory.profile("analyst").unwrap().is_some());
        let cache = memory.semantic.as_ref().unwrap().path("analyst").unwrap();
        RoleMemoryStore::prepare_cache(cache.parent().unwrap()).unwrap();
        std::fs::write(&cache, b"cached").unwrap();
        memory
            .record_dialogue("analyst", Some("s"), "remember cobalt", "ok")
            .unwrap();
        assert!(!cache.exists());
        assert!(memory.profile("analyst").unwrap().is_none());
        assert!(
            memory
                .store
                .transaction(|tx| tx.entry("analyst", &saved.id))
                .unwrap()
                .is_none()
        );
        assert_eq!(memory.recall("analyst", "cobalt", 1).unwrap().len(), 1);
    }

    #[test]
    fn capacity_bounding_and_pruning() {
        let mut store = DialogueMemory::new(RoleMemoryStore::open_in_memory().unwrap());
        store.capacity = 5;
        for i in 0..10 {
            store
                .record_dialogue(
                    "philosophist",
                    None,
                    &format!("Question {i}"),
                    &format!("Answer {i}"),
                )
                .unwrap();
        }
        assert_eq!(
            store
                .store
                .transaction(|tx| tx.count("philosophist"))
                .unwrap(),
            5
        );
    }
    #[test]
    fn duplicate_dialogue_updates_access_without_inserting() {
        let store = DialogueMemory::new(RoleMemoryStore::open_in_memory().unwrap());
        assert!(
            store
                .record_dialogue("A", None, "prompt", "answer")
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .record_dialogue("a", None, "prompt", "answer")
                .unwrap()
                .is_none()
        );
    }
}
