//! Optional local, quantized multilingual embeddings. SQLite owns visibility.
use super::dialogue::DialogueMemory;
use nuo_persistence::role_memory::RoleMemoryStore;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

const DIM: usize = 256;
const MIN_COSINE: f32 = 0.32;
type Vector = [f32; DIM];
struct Model {
    data: Vec<u8>,
    vocab: HashMap<Box<str>, usize>,
    max_bytes: HashMap<char, usize>,
}
fn float(b: &[u8]) -> f32 {
    f32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

impl Model {
    fn load(path: &Path) -> Option<Self> {
        let data = std::fs::read(path).ok()?;
        if !data.starts_with(b"NUOVEC01")
            || format!("{:x}", Sha256::digest(&data))
                != "d2e462c2fea165e3e3356e30feba24241e656f8528cc44eb44baa540aefcdd43"
        {
            return None;
        }
        let mut vocab = HashMap::with_capacity(500000);
        let mut max_bytes = HashMap::<char, usize>::new();
        let mut pos = 8;
        while pos < data.len() {
            let end = pos + 9 + data[pos] as usize;
            let token = std::str::from_utf8(data.get(pos + 9..end)?).ok()?;
            let max = max_bytes.entry(token.chars().next()?).or_default();
            *max = (*max).max(token.len());
            vocab.insert(token.into(), pos);
            pos = end + DIM;
        }
        (pos == data.len()).then_some(Self {
            data,
            vocab,
            max_bytes,
        })
    }

    // Highest-scoring unigram segmentation with one-character unknown fallback.
    fn embed(&self, text: &str) -> Option<Vector> {
        let input: String = std::iter::once('▁')
            .chain(
                text.trim()
                    .chars()
                    .take(512)
                    .map(|c| if c.is_whitespace() { '▁' } else { c }),
            )
            .collect();
        let mut best = vec![(f32::NEG_INFINITY, 0, None); input.len() + 1];
        best[0].0 = 0.;
        for (i, ch) in input.char_indices() {
            let current = best[i].0;
            let next = i + ch.len_utf8();
            if current - 30. > best[next].0 {
                best[next] = (current - 30., i, None)
            }
            let max = self.max_bytes.get(&ch).copied().unwrap_or(0);
            for (end, state) in best.iter_mut().enumerate().take(i + max + 1).skip(next) {
                if let Some(token) = input.get(i..end)
                    && let Some(&pos) = self.vocab.get(token)
                {
                    let score = current + float(&self.data[pos + 1..]);
                    if score > state.0 {
                        *state = (score, i, Some(pos))
                    }
                }
            }
        }
        let mut vector = [0.; DIM];
        let mut end = input.len();
        while end > 0 {
            let (_, prev, token) = best[end];
            if let Some(pos) = token {
                let scale = float(&self.data[pos + 5..]);
                let start = pos + 9 + self.data[pos] as usize;
                for (v, q) in vector.iter_mut().zip(&self.data[start..start + DIM]) {
                    *v += (*q as i8) as f32 * scale
                }
            }
            end = prev;
        }
        let norm = dot(&vector, &vector).sqrt();
        (norm > 0.).then(|| vector.map(|v| v / norm))
    }
}
fn dot(a: &Vector, b: &Vector) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

type SharedModel = Arc<OnceLock<Option<Model>>>;
static MODEL: OnceLock<(PathBuf, SharedModel)> = OnceLock::new();
static CACHE: Mutex<()> = Mutex::new(());
pub(super) struct Index {
    dir: PathBuf,
    model: Option<SharedModel>,
}
impl Index {
    pub(super) fn new(dirs: &nuo_host::paths::Dirs, role: &str) -> Self {
        let path = dirs.memory_model();
        let model = if path.is_file() {
            let (loaded, model) = MODEL.get_or_init(|| {
                let model = Arc::new(OnceLock::new());
                let slot = model.clone();
                let file = path.clone();
                std::thread::spawn(move || {
                    let m = Model::load(&file);
                    if m.is_none() {
                        tracing::warn!("invalid personal memory model")
                    }
                    let _ = slot.set(m);
                });
                (path.clone(), model)
            });
            (loaded == &path).then(|| model.clone())
        } else {
            None
        };
        Self {
            dir: dirs.role_cache_dir(role),
            model,
        }
    }
    pub(super) fn path(&self, key: &str) -> Option<PathBuf> {
        if self.dir.is_symlink() || self.dir.parent()?.is_symlink() {
            return None;
        }
        let path = self
            .dir
            .join(format!("potion-v1-{:x}.vec", Sha256::digest(key)));
        (!path.is_symlink()).then_some(path)
    }
    pub(super) fn search(
        &self,
        store: &RoleMemoryStore,
        key: &str,
        query: &str,
        limit: usize,
    ) -> Vec<(String, f64)> {
        let Some(model) = self
            .model
            .as_ref()
            .and_then(|m| m.get())
            .and_then(Option::as_ref)
        else {
            return vec![];
        };
        let Some(q) = model.embed(query) else {
            return vec![];
        };
        // Avoid concurrent rebuilds. Lexical search remains available under load.
        let Ok(_guard) = CACHE.try_lock() else {
            return vec![];
        };
        let path = self.path(key);
        let Ok(inputs) = store.transaction(|tx| tx.vector_inputs(key)) else {
            return vec![];
        };
        let mut cache = path.as_deref().and_then(read_cache).unwrap_or_default();
        let mut scores = Vec::new();
        let mut updated = Vec::new();
        let mut changed = false;
        for (id, text) in inputs {
            let Some(v) = cache.remove(&id).or_else(|| {
                changed = true;
                model.embed(&text)
            }) else {
                continue;
            };
            let score = dot(&v, &q);
            if score >= MIN_COSINE {
                scores.push((id.clone(), f64::from(score) * 3.))
            }
            updated.push((id, v));
        }
        if (changed || !cache.is_empty())
            && let Some(path) = path
            && write_cache(&path, &updated).is_err()
        {
            tracing::warn!("role vector cache unavailable")
        }
        scores.sort_by(|a, b| b.1.total_cmp(&a.1));
        scores.truncate(limit);
        scores
    }
}

fn read_cache(path: &Path) -> Option<HashMap<String, Vector>> {
    const ROW: usize = 16 + DIM * 4;
    if std::fs::metadata(path).ok()?.len() > (1000 * ROW + 32) as u64 {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let (digest, body) = bytes.split_at_checked(32)?;
    if Sha256::digest(body)[..] != *digest || !body.len().is_multiple_of(ROW) {
        return None;
    }
    let mut cache = HashMap::new();
    for row in body.as_chunks::<ROW>().0 {
        let id = uuid::Uuid::from_slice(&row[..16]).ok()?.to_string();
        cache.insert(id, std::array::from_fn(|i| float(&row[16 + i * 4..])));
    }
    Some(cache)
}
fn write_cache(path: &Path, rows: &[(String, Vector)]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    RoleMemoryStore::prepare_cache(dir)?;
    let mut body = Vec::new();
    for (id, vector) in rows {
        let Ok(id) = uuid::Uuid::parse_str(id) else {
            continue;
        };
        body.extend(id.as_bytes());
        for v in vector {
            body.extend(v.to_le_bytes())
        }
    }
    let mut f = tempfile::NamedTempFile::new_in(dir)?;
    f.write_all(&Sha256::digest(&body))?;
    f.write_all(&body)?;
    f.persist(path)?;
    Ok(())
}
impl DialogueMemory {
    pub(super) fn invalidate(&self, key: &str) -> Result<(), String> {
        let _guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = &self.semantic
            && let Some(path) = index.path(key)
            && let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err("Memory removed, but the vector cache could not be deleted.".into());
        }
        Ok(())
    }
    pub(super) fn semantic_status(&self) -> &str {
        match self.semantic.as_ref().and_then(|idx| idx.model.as_ref()) {
            None => "offline (lexical only)",
            Some(m) => match m.get() {
                None => "warming up",
                Some(None) => "invalid model",
                Some(Some(_)) => "ready",
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_model_finds_reworded_chinese_and_rebuilds_cache() {
        let Some(file) = std::env::var_os("NUO_TEST_MEMORY_MODEL") else {
            return;
        };
        let model = Model::load(Path::new(&file)).unwrap();
        let query = "去年修车花了多少钱";
        let dir = tempfile::tempdir().unwrap();
        let mut m = DialogueMemory::new(RoleMemoryStore::open_in_memory().unwrap());
        for prompt in [
            "更换变速箱报价两万元",
            "我读完了康德的著作",
            "新耳机的保修期是三个月",
        ] {
            eprintln!(
                "{prompt} {}",
                dot(&model.embed(query).unwrap(), &model.embed(prompt).unwrap())
            );
            m.record_turn("p", Some("thread"), prompt, "ok", false)
                .unwrap();
        }
        assert!(m.recall("p", query, 3).unwrap().is_empty());
        let index = Index {
            dir: dir.path().join("role"),
            model: Some(Arc::new(OnceLock::from(Some(model)))),
        };
        let path = index.path("p").unwrap();
        m.semantic = Some(index);
        for pass in 0..3 {
            let hits = m.recall("p", query, 3).unwrap();
            assert!(hits[0].0.user_prompt.contains("变速箱"));
            assert_eq!(read_cache(&path).unwrap().len(), 3);
            assert_eq!(hits.len(), 1);
            if pass == 1 {
                std::fs::write(&path, b"broken").unwrap();
            }
            assert!(m.recall("other", query, 3).unwrap().is_empty());
        }
        m.manage("p", "clear confirm", true).unwrap();
        assert!(!path.exists());
        assert!(m.recall("p", query, 3).unwrap().is_empty());
    }
}
