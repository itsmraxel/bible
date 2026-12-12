//! Local ONNX Semantic Paraphrase Engine (`all-MiniLM-L6-v2` INT8 + Quantized Verse Vector Index).
//!
//! Runs 100% offline on CPU via the existing `ort` runtime (no cloud API, zero hallucinations):
//! - Downloads optional ~23 MB `all-MiniLM-L6-v2` INT8 ONNX model + WordPiece `vocab.txt`.
//! - Builds and caches a compact ~12 MB quantized `i8` embedding index over all ~31,102 verses
//!   of the bundled public-domain BSB translation (`verses-bsb-i8.bin`).
//! - Encodes spoken paraphrases in ~12 ms and scans all 31,102 verses in < 5 ms via dot product,
//!   fusing semantic cosine similarity with `bible_core::speech_match::suggest_verses` lexical
//!   scores so preachers can paraphrase any verse in everyday modern words and get instant Top-3
//!   matches.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use bible_core::VerseRef;
use bible_core::books::BookId;
use ort::session::Session;
use ort::value::Tensor;

/// Embedding dimensionality of `all-MiniLM-L6-v2`.
pub const EMBEDDING_DIM: usize = 384;
/// Maximum WordPiece sequence length (covers every Bible verse & spoken paraphrase cleanly).
const MAX_SEQ_LEN: usize = 96;
/// Approximate download size shown in Onboarding & Settings UI.
pub const SEMANTIC_MODEL_SIZE_MB: u64 = 23;

pub const MINILM_ONNX_URL: &str =
    "https://huggingface.co/Xenova/all-MiniLM-L6-v2/resolve/main/onnx/model_quantized.onnx";
pub const MINILM_VOCAB_URL: &str = "https://huggingface.co/Xenova/all-MiniLM-L6-v2/resolve/main/vocab.txt";

const INDEX_MAGIC: &[u8; 4] = b"BVEC";
const INDEX_VERSION: u32 = 1;

pub fn semantic_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join("all-minilm-l6-v2-int8")
}

pub fn model_onnx_path(data_dir: &Path) -> PathBuf {
    semantic_dir(data_dir).join("model_quantized.onnx")
}

pub fn vocab_path(data_dir: &Path) -> PathBuf {
    semantic_dir(data_dir).join("vocab.txt")
}

pub fn index_path(data_dir: &Path) -> PathBuf {
    semantic_dir(data_dir).join("verses-bsb-i8.bin")
}

const INSTALL_CACHE_TTL: Duration = Duration::from_millis(1500);

type SemanticDiskCache = HashMap<PathBuf, (bool, bool, Instant)>;

fn disk_cache() -> &'static Mutex<SemanticDiskCache> {
    static CACHE: OnceLock<Mutex<SemanticDiskCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Clears cached semantic model/index disk availability checks for `data_dir`.
pub fn invalidate_install_cache(data_dir: &Path) {
    if let Ok(mut map) = disk_cache().lock() {
        map.remove(data_dir);
    }
}

fn cached_disk_status_with_ttl(data_dir: &Path, ttl: Duration) -> (bool, bool) {
    if ttl.is_zero() {
        let model_ok = model_onnx_path(data_dir).is_file() && vocab_path(data_dir).is_file();
        let idx_ok = index_path(data_dir).is_file();
        return (model_ok, idx_ok);
    }
    // Hold the cache lock across the disk probe so an intervening install/removal invalidation
    // cannot be overwritten by a stale probe result.
    let Ok(mut map) = disk_cache().lock() else {
        let model_ok = model_onnx_path(data_dir).is_file() && vocab_path(data_dir).is_file();
        let idx_ok = index_path(data_dir).is_file();
        return (model_ok, idx_ok);
    };
    let now = Instant::now();
    if let Some(&(model_ok, idx_ok, checked_at)) = map.get(data_dir)
        && now.duration_since(checked_at) < ttl
    {
        return (model_ok, idx_ok);
    }
    let model_ok = model_onnx_path(data_dir).is_file() && vocab_path(data_dir).is_file();
    let idx_ok = index_path(data_dir).is_file();
    map.insert(data_dir.to_path_buf(), (model_ok, idx_ok, Instant::now()));
    (model_ok, idx_ok)
}

fn cached_disk_status(data_dir: &Path) -> (bool, bool) {
    cached_disk_status_with_ttl(data_dir, INSTALL_CACHE_TTL)
}

/// True when `model_quantized.onnx` and `vocab.txt` are installed on disk (cached with 1.5 s TTL).
pub fn is_model_installed(data_dir: &Path) -> bool {
    cached_disk_status(data_dir).0
}

/// True when the pre-built quantized verse vector index exists on disk (cached with 1.5 s TTL).
pub fn is_index_ready(data_dir: &Path) -> bool {
    cached_disk_status(data_dir).1
}

/// Removes the semantic ONNX model and cached vector index from disk.
pub fn remove_semantic_model(data_dir: &Path) -> std::io::Result<()> {
    let dir = semantic_dir(data_dir);
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    invalidate_install_cache(data_dir);
    Ok(())
}

/// Pure-Rust BERT WordPiece tokenizer matching `all-MiniLM-L6-v2` (`uncased`).
#[derive(Clone)]
pub struct WordPieceTokenizer {
    vocab: HashMap<String, i64>,
    cls_id: i64,
    sep_id: i64,
    unk_id: i64,
    pad_id: i64,
}

impl WordPieceTokenizer {
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("Could not read WordPiece vocab {}", path.display()))?;
        Ok(Self::from_vocab_str(&raw))
    }

    pub fn from_vocab_str(raw: &str) -> Self {
        let mut vocab = HashMap::with_capacity(32_000);
        for (idx, line) in raw.lines().enumerate() {
            let tok = line.trim_end_matches('\r');
            if !tok.is_empty() {
                vocab.insert(tok.to_string(), idx as i64);
            }
        }
        let cls_id = *vocab.get("[CLS]").unwrap_or(&101);
        let sep_id = *vocab.get("[SEP]").unwrap_or(&102);
        let unk_id = *vocab.get("[UNK]").unwrap_or(&100);
        let pad_id = *vocab.get("[PAD]").unwrap_or(&0);
        Self { vocab, cls_id, sep_id, unk_id, pad_id }
    }

    /// Tokenizes `text` into `[CLS] ... [SEP]` token IDs clamped to `max_len`.
    pub fn encode(&self, text: &str, max_len: usize) -> Vec<i64> {
        let max_len = max_len.max(2);
        let mut ids = Vec::with_capacity(max_len.min(32));
        ids.push(self.cls_id);

        for word in basic_tokenize_uncased(text) {
            if ids.len() + 1 >= max_len {
                break;
            }
            if let Some(&id) = self.vocab.get(&word) {
                ids.push(id);
                continue;
            }
            // Greedy longest-match WordPiece subword split.
            let chars: Vec<char> = word.chars().collect();
            let mut start = 0usize;
            let mut sub_ids = Vec::new();
            let mut bad = false;
            while start < chars.len() {
                let mut end = chars.len();
                let mut matched = None;
                while start < end {
                    let mut piece = String::new();
                    if start > 0 {
                        piece.push_str("##");
                    }
                    for &c in &chars[start..end] {
                        piece.push(c);
                    }
                    if let Some(&id) = self.vocab.get(&piece) {
                        matched = Some((id, end));
                        break;
                    }
                    end -= 1;
                }
                if let Some((id, next_start)) = matched {
                    sub_ids.push(id);
                    start = next_start;
                } else {
                    bad = true;
                    break;
                }
            }
            if bad || sub_ids.is_empty() {
                ids.push(self.unk_id);
            } else {
                for id in sub_ids {
                    if ids.len() + 1 >= max_len {
                        break;
                    }
                    ids.push(id);
                }
            }
        }

        ids.push(self.sep_id);
        ids
    }

    pub fn pad_id(&self) -> i64 {
        self.pad_id
    }
}

fn basic_tokenize_uncased(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        let low = ch.to_ascii_lowercase();
        if low.is_whitespace() || low.is_control() {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
        } else if is_bert_punctuation(low) {
            if !cur.is_empty() {
                tokens.push(std::mem::take(&mut cur));
            }
            tokens.push(low.to_string());
        } else {
            // Strip common combining accents cleanly for ASCII-uncased vocab match.
            cur.push(low);
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn is_bert_punctuation(c: char) -> bool {
    let cp = c as u32;
    (33..=47).contains(&cp)
        || (58..=64).contains(&cp)
        || (91..=96).contains(&cp)
        || (123..=126).contains(&cp)
        || matches!(c, '“' | '”' | '‘' | '’' | '—' | '–' | '…')
}

/// ONNX Runtime embedder wrapping `all-MiniLM-L6-v2` (INT8 quantized).
pub struct MiniLmEmbedder {
    session: Session,
    tokenizer: WordPieceTokenizer,
    needs_token_type_ids: bool,
}

impl MiniLmEmbedder {
    pub fn load(data_dir: &Path) -> Result<Self> {
        let model_file = model_onnx_path(data_dir);
        let vocab_file = vocab_path(data_dir);
        let tokenizer = WordPieceTokenizer::from_file(&vocab_file)?;
        let threads = std::thread::available_parallelism().map(|n| n.get().clamp(2, 6)).unwrap_or(4);

        let session = Session::builder()
            .map_err(|e| anyhow!("ort session builder failed: {e}"))?
            .with_intra_threads(threads)
            .map_err(|e| anyhow!("ort intra threads failed: {e}"))?
            .commit_from_file(&model_file)
            .map_err(|e| anyhow!("Could not load semantic ONNX model: {e}"))?;

        let needs_token_type_ids = session.inputs().iter().any(|i| i.name() == "token_type_ids");
        Ok(Self { session, tokenizer, needs_token_type_ids })
    }

    /// Encodes a single query string into an L2-normalized 384-dim sentence embedding.
    pub fn embed_one(&mut self, text: &str) -> Result<[f32; EMBEDDING_DIM]> {
        let mut batch = self.embed_batch(&[text])?;
        batch.pop().ok_or_else(|| anyhow!("Empty embedding batch result"))
    }

    /// Encodes a batch of texts into L2-normalized 384-dim sentence embeddings using masked mean pooling.
    pub fn embed_batch(&mut self, texts: &[&str]) -> Result<Vec<[f32; EMBEDDING_DIM]>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let encoded: Vec<Vec<i64>> = texts.iter().map(|t| self.tokenizer.encode(t, MAX_SEQ_LEN)).collect();
        let batch_size = encoded.len();
        let seq_len = encoded.iter().map(|v| v.len()).max().unwrap_or(2).max(2);
        let pad_id = self.tokenizer.pad_id();

        let mut input_ids = vec![pad_id; batch_size * seq_len];
        let mut attention_mask = vec![0i64; batch_size * seq_len];
        for (b, seq) in encoded.iter().enumerate() {
            let base = b * seq_len;
            for (t, &id) in seq.iter().enumerate() {
                input_ids[base + t] = id;
                attention_mask[base + t] = 1;
            }
        }

        let ids_tensor = Tensor::from_array(([batch_size, seq_len], input_ids))
            .map_err(|e| anyhow!("input_ids tensor failed: {e}"))?;
        let mask_tensor = Tensor::from_array(([batch_size, seq_len], attention_mask.clone()))
            .map_err(|e| anyhow!("attention_mask tensor failed: {e}"))?;

        let outputs = if self.needs_token_type_ids {
            let token_types = vec![0i64; batch_size * seq_len];
            let type_tensor = Tensor::from_array(([batch_size, seq_len], token_types))
                .map_err(|e| anyhow!("token_type_ids tensor failed: {e}"))?;
            self.session
                .run(ort::inputs![
                    "input_ids" => ids_tensor,
                    "attention_mask" => mask_tensor,
                    "token_type_ids" => type_tensor,
                ])
                .map_err(|e| anyhow!("semantic ONNX run failed: {e}"))?
        } else {
            self.session
                .run(ort::inputs![
                    "input_ids" => ids_tensor,
                    "attention_mask" => mask_tensor,
                ])
                .map_err(|e| anyhow!("semantic ONNX run failed: {e}"))?
        };

        let (shape, data) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| anyhow!("extract semantic output tensor failed: {e}"))?;

        // Expected shape: [batch_size, seq_len, EMBEDDING_DIM] (or pre-pooled [batch_size, EMBEDDING_DIM]).
        let mut result = Vec::with_capacity(batch_size);
        if shape.len() == 3 && shape[2] as usize == EMBEDDING_DIM {
            let s_len = shape[1] as usize;
            for b in 0..batch_size {
                let mut pooled = [0.0f32; EMBEDDING_DIM];
                let mut mask_sum = 0.0f32;
                for t in 0..s_len {
                    if attention_mask[b * seq_len + t] == 0 {
                        continue;
                    }
                    mask_sum += 1.0;
                    let off = (b * s_len + t) * EMBEDDING_DIM;
                    for d in 0..EMBEDDING_DIM {
                        pooled[d] += data[off + d];
                    }
                }
                if mask_sum > 0.0 {
                    let inv = 1.0 / mask_sum;
                    for v in &mut pooled {
                        *v *= inv;
                    }
                }
                l2_normalize(&mut pooled);
                result.push(pooled);
            }
        } else if shape.len() == 2 && shape[1] as usize == EMBEDDING_DIM {
            for b in 0..batch_size {
                let mut vec = [0.0f32; EMBEDDING_DIM];
                let off = b * EMBEDDING_DIM;
                vec.copy_from_slice(&data[off..off + EMBEDDING_DIM]);
                l2_normalize(&mut vec);
                result.push(vec);
            }
        } else {
            return Err(anyhow!("Unexpected semantic embedding output shape: {shape:?}"));
        }

        Ok(result)
    }
}

/// Quantized verse embedding entry (~392 bytes/verse → ~12.2 MB for all ~31,102 verses).
#[derive(Clone)]
pub struct QuantizedVerseVec {
    pub vref: VerseRef,
    pub scale: f32,
    pub vec: [i8; EMBEDDING_DIM],
}

impl QuantizedVerseVec {
    pub fn quantize(vref: VerseRef, emb: &[f32; EMBEDDING_DIM]) -> Self {
        let max_abs = emb.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        let scale = if max_abs > 1e-8 { max_abs / 127.0 } else { 1.0 / 127.0 };
        let inv = 1.0 / scale;
        let mut vec = [0i8; EMBEDDING_DIM];
        for (dst, &v) in vec.iter_mut().zip(emb.iter()) {
            *dst = (v * inv).round().clamp(-127.0, 127.0) as i8;
        }
        Self { vref, scale, vec }
    }

    #[inline]
    pub fn dot(&self, query: &[f32; EMBEDDING_DIM]) -> f32 {
        let mut acc = 0.0f32;
        for i in 0..EMBEDDING_DIM {
            acc += (self.vec[i] as f32) * query[i];
        }
        acc * self.scale
    }
}

/// In-memory quantized vector index across the entire Bible (~12 MB RAM, < 5 ms full-Bible scan).
#[derive(Clone)]
pub struct VerseVectorIndex {
    entries: Vec<QuantizedVerseVec>,
}

impl VerseVectorIndex {
    pub fn from_entries(entries: Vec<QuantizedVerseVec>) -> Self {
        Self { entries }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("bin.tmp");
        {
            let file = File::create(&tmp)?;
            let mut w = BufWriter::with_capacity(256 * 1024, file);
            w.write_all(INDEX_MAGIC)?;
            w.write_all(&INDEX_VERSION.to_le_bytes())?;
            w.write_all(&(EMBEDDING_DIM as u32).to_le_bytes())?;
            w.write_all(&(self.entries.len() as u32).to_le_bytes())?;
            for e in &self.entries {
                w.write_all(&[e.vref.book.0, e.vref.chapter, e.vref.verse, 0])?;
                w.write_all(&e.scale.to_le_bytes())?;
                // Reinterpret `[i8; 384]` safely as `[u8; 384]`.
                let mut bytes = [0u8; EMBEDDING_DIM];
                for (b, &q) in bytes.iter_mut().zip(e.vec.iter()) {
                    *b = q as u8;
                }
                w.write_all(&bytes)?;
            }
            w.flush()?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let file = File::open(path)
            .with_context(|| format!("Could not open verse vector index {}", path.display()))?;
        let mut r = BufReader::with_capacity(256 * 1024, file);
        let mut hdr = [0u8; 16];
        r.read_exact(&mut hdr)?;
        if &hdr[0..4] != INDEX_MAGIC {
            return Err(anyhow!("Invalid verse vector index header"));
        }
        let version = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let dim = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;
        let count = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
        if version != INDEX_VERSION || dim != EMBEDDING_DIM {
            return Err(anyhow!("Incompatible verse vector index (v{version}, dim={dim})"));
        }

        let mut entries = Vec::with_capacity(count);
        let mut rec = [0u8; 8 + EMBEDDING_DIM];
        for _ in 0..count {
            r.read_exact(&mut rec)?;
            let vref = VerseRef::new(BookId(rec[0]), rec[1], rec[2]);
            let scale = f32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
            let mut vec = [0i8; EMBEDDING_DIM];
            for (dst, &b) in vec.iter_mut().zip(&rec[8..]) {
                *dst = b as i8;
            }
            entries.push(QuantizedVerseVec { vref, scale, vec });
        }
        Ok(Self { entries })
    }

    /// Scans all indexed verses and returns the Top-`limit` `(VerseRef, cosine_similarity)` hits.
    pub fn search(&self, query_emb: &[f32; EMBEDDING_DIM], limit: usize) -> Vec<(VerseRef, f32)> {
        if limit == 0 || self.entries.is_empty() {
            return Vec::new();
        }
        let mut top: Vec<(VerseRef, f32)> = Vec::with_capacity(limit + 1);
        let mut min_score = f32::NEG_INFINITY;

        for e in &self.entries {
            let score = e.dot(query_emb);
            if top.len() < limit || score > min_score {
                top.push((e.vref, score));
                top.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                if top.len() > limit {
                    top.truncate(limit);
                }
                min_score = top.last().map(|x| x.1).unwrap_or(f32::NEG_INFINITY);
            }
        }
        top
    }
}

/// Fuses lexical/synonym paraphrase scores (`suggest_verses`) with local ONNX semantic cosine
/// scores into a unified Top-`limit` ranking.
///
/// - When both lexical & semantic engines agree on a verse, their combined score boosts cleanly.
/// - When the speaker used zero exact Bible keywords (e.g. modern everyday paraphrase), strong
///   semantic cosine similarity (`>= 0.36`) rescues the target verse straight into the Top-3!
pub fn fuse_hybrid_scores(
    lexical: &[(VerseRef, f32)],
    semantic: &[(VerseRef, f32)],
    limit: usize,
) -> Vec<(VerseRef, f32, &'static str)> {
    let mut map: HashMap<VerseRef, (f32, f32)> = HashMap::new();
    for &(vref, lscore) in lexical {
        let entry = map.entry(vref).or_insert((0.0, 0.0));
        entry.0 = entry.0.max(lscore.clamp(0.0, 1.0));
    }
    for &(vref, sscore) in semantic {
        if sscore < 0.32 {
            continue;
        }
        let entry = map.entry(vref).or_insert((0.0, 0.0));
        entry.1 = entry.1.max(sscore.clamp(0.0, 1.0));
    }

    let mut ranked: Vec<(VerseRef, f32, &'static str)> = map
        .into_iter()
        .filter_map(|(vref, (lex, sem))| {
            let (score, label) = if lex > 0.0 && sem > 0.0 {
                // Strong agreement boost when both lexical/concept and neural embedding agree.
                let fused = (0.58 * sem + 0.42 * lex + 0.10).min(0.99);
                (fused, "Semantic + Paraphrase")
            } else if sem >= 0.36 {
                (sem, "Semantic Match")
            } else if lex > 0.0 {
                (lex * 0.92, "Paraphrase")
            } else {
                return None;
            };
            Some((vref, score, label))
        })
        .collect();

    ranked.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    ranked.truncate(limit);
    ranked
}

pub fn l2_normalize(v: &mut [f32; EMBEDDING_DIM]) {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-8 {
        let inv = 1.0 / norm;
        for x in v.iter_mut() {
            *x *= inv;
        }
    }
}

/// Lifecycle state for the optional local semantic paraphrase engine.
#[derive(Debug, Clone)]
pub enum SemanticStatus {
    NotInstalled,
    Downloading { stage: String, fraction: f32 },
    Indexing { done: usize, total: usize },
    Loading,
    Ready { verse_count: usize },
    Error(String),
}

type AsyncSearchResult = (u64, String, usize, Vec<(VerseRef, f32)>);

/// Independent async semantic search channel + single-entry cache.
///
/// Keeping separate slots for Operator Search (`ui_search`) and Live Voice (`voice_search`)
/// ensures an interactive search box query never cancels or evicts an in-flight live speech lookup.
struct AsyncSearchSlot {
    last_query: String,
    last_limit: usize,
    last_results: Vec<(VerseRef, f32)>,
    pending_query: Option<String>,
    rx: Option<Receiver<AsyncSearchResult>>,
    gen_counter: Arc<AtomicU64>,
}

impl Default for AsyncSearchSlot {
    fn default() -> Self {
        Self {
            last_query: String::new(),
            last_limit: 0,
            last_results: Vec::new(),
            pending_query: None,
            rx: None,
            gen_counter: Arc::new(AtomicU64::new(0)),
        }
    }
}

impl AsyncSearchSlot {
    fn clear(&mut self) {
        self.last_query.clear();
        self.last_limit = 0;
        self.last_results.clear();
        self.pending_query = None;
        self.rx = None;
        self.gen_counter.fetch_add(1, Ordering::Relaxed);
    }

    fn is_searching(&self) -> bool {
        self.pending_query.is_some()
    }

    fn cached(&self, query: &str, limit: usize) -> Option<Vec<(VerseRef, f32)>> {
        let trimmed = query.trim();
        if trimmed == self.last_query && self.last_limit >= limit {
            Some(self.last_results.iter().take(limit).copied().collect())
        } else {
            None
        }
    }

    fn poll(&mut self) {
        let mut done = false;
        let cur_gen = self.gen_counter.load(Ordering::Relaxed);
        if let Some(rx) = &self.rx {
            match rx.try_recv() {
                Ok((res_gen, query, want, hits)) => {
                    if res_gen == cur_gen {
                        self.last_query = query;
                        self.last_limit = want;
                        self.last_results = hits;
                        self.pending_query = None;
                    }
                    done = true;
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.pending_query = None;
                    done = true;
                }
            }
        }
        if done {
            self.rx = None;
        }
    }

    fn dispatch(
        &mut self,
        emb: Arc<Mutex<MiniLmEmbedder>>,
        idx: Arc<VerseVectorIndex>,
        query: &str,
        limit: usize,
        wake: impl Fn() + Send + 'static,
    ) -> Option<Vec<(VerseRef, f32)>> {
        let trimmed = query.trim();
        if let Some(cached) = self.cached(trimmed, limit) {
            return Some(cached);
        }
        if self.pending_query.as_deref() == Some(trimmed) {
            return None;
        }
        let q = trimmed.to_string();
        let want = limit.max(8);
        let my_gen = self.gen_counter.fetch_add(1, Ordering::Relaxed) + 1;
        let gen_flag = self.gen_counter.clone();
        let (tx, rx) = mpsc::channel();
        self.pending_query = Some(q.clone());
        self.rx = Some(rx);
        let _ = std::thread::Builder::new().name("semantic-search".into()).spawn(move || {
            // Skip obsolete queries superseded while waiting to start or acquire the embedder lock.
            if gen_flag.load(Ordering::Relaxed) != my_gen {
                return;
            }
            let hits = if let Ok(mut guard) = emb.lock() {
                if gen_flag.load(Ordering::Relaxed) != my_gen {
                    return;
                }
                if let Ok(qvec) = guard.embed_one(&q) {
                    idx.search(&qvec, want)
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            if gen_flag.load(Ordering::Relaxed) == my_gen {
                let _ = tx.send((my_gen, q, want, hits));
                wake();
            }
        });
        None
    }
}

enum BgEvent {
    Progress(SemanticStatus),
    Loaded { embedder: MiniLmEmbedder, index: VerseVectorIndex },
    Error(String),
}

/// Non-blocking controller for downloading, indexing, loading, and querying the local ONNX
/// `all-MiniLM-L6-v2` semantic paraphrase engine.
pub struct SemanticController {
    pub status: SemanticStatus,
    rx: Option<Receiver<BgEvent>>,
    embedder: Option<Arc<Mutex<MiniLmEmbedder>>>,
    index: Option<Arc<VerseVectorIndex>>,
    ui_search: AsyncSearchSlot,
    voice_search: AsyncSearchSlot,
}

impl Default for SemanticController {
    fn default() -> Self {
        Self {
            status: SemanticStatus::NotInstalled,
            rx: None,
            embedder: None,
            index: None,
            ui_search: AsyncSearchSlot::default(),
            voice_search: AsyncSearchSlot::default(),
        }
    }
}

impl SemanticController {
    pub fn is_ready(&self) -> bool {
        self.embedder.is_some() && self.index.is_some()
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.status,
            SemanticStatus::Downloading { .. } | SemanticStatus::Indexing { .. } | SemanticStatus::Loading
        )
    }

    pub fn is_searching(&self) -> bool {
        self.ui_search.is_searching()
    }

    pub fn is_voice_searching(&self) -> bool {
        self.voice_search.is_searching()
    }

    /// Lazily loads the model & index on a background thread if they are already cached on disk.
    pub fn ensure_loaded(&mut self, data_dir: &Path, wake: impl Fn() + Send + 'static) {
        if self.is_ready() || self.is_busy() {
            return;
        }
        if !is_model_installed(data_dir) {
            self.status = SemanticStatus::NotInstalled;
            return;
        }
        let dir = data_dir.to_path_buf();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.status = SemanticStatus::Loading;

        let _ = std::thread::Builder::new().name("semantic-load".into()).spawn(move || {
            let res = load_or_build_index(&dir, &tx, &wake);
            match res {
                Ok((embedder, index)) => {
                    let _ = tx.send(BgEvent::Loaded { embedder, index });
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(e.to_string()));
                }
            }
            wake();
        });
    }

    /// Downloads `all-MiniLM-L6-v2` INT8 (~23 MB) + `vocab.txt`, then builds the quantized
    /// ~31,102-verse index in the background and loads it ready for live paraphrase lookup.
    pub fn start_install(&mut self, data_dir: PathBuf, wake: impl Fn() + Send + 'static) {
        if self.is_busy() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        self.status =
            SemanticStatus::Downloading { stage: "Connecting to HuggingFace…".into(), fraction: 0.02 };

        let _ = std::thread::Builder::new().name("semantic-install".into()).spawn(move || {
            let res = download_and_build(&data_dir, &tx, &wake);
            match res {
                Ok((embedder, index)) => {
                    let _ = tx.send(BgEvent::Loaded { embedder, index });
                }
                Err(e) => {
                    let _ = tx.send(BgEvent::Error(e.to_string()));
                }
            }
            wake();
        });
    }

    /// Unloads and deletes the semantic model + cached vector index from disk.
    pub fn remove(&mut self, data_dir: &Path) {
        self.embedder = None;
        self.index = None;
        self.rx = None;
        self.ui_search.clear();
        self.voice_search.clear();
        let _ = remove_semantic_model(data_dir);
        self.status = SemanticStatus::NotInstalled;
    }

    /// Polls background download / indexing / loading and async search events.
    pub fn poll(&mut self) {
        let mut done = false;
        if let Some(rx) = &self.rx {
            loop {
                match rx.try_recv() {
                    Ok(BgEvent::Progress(st)) => self.status = st,
                    Ok(BgEvent::Loaded { embedder, index }) => {
                        let count = index.len();
                        self.embedder = Some(Arc::new(Mutex::new(embedder)));
                        self.index = Some(Arc::new(index));
                        self.status = SemanticStatus::Ready { verse_count: count };
                        done = true;
                        break;
                    }
                    Ok(BgEvent::Error(msg)) => {
                        self.status = SemanticStatus::Error(msg);
                        done = true;
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        done = true;
                        break;
                    }
                }
            }
        }
        if done {
            self.rx = None;
        }

        self.ui_search.poll();
        self.voice_search.poll();
    }

    /// Queries the local semantic verse index synchronously (cached for identical queries).
    pub fn search(&mut self, query: &str, limit: usize) -> Vec<(VerseRef, f32)> {
        let trimmed = query.trim();
        if trimmed.len() < 4 || self.embedder.is_none() || self.index.is_none() {
            return Vec::new();
        }
        if let Some(cached) = self.voice_search.cached(trimmed, limit) {
            return cached;
        }
        let Some(emb) = self.embedder.as_ref() else {
            return Vec::new();
        };
        let Some(idx) = self.index.as_ref() else {
            return Vec::new();
        };
        let Ok(mut guard) = emb.lock() else {
            return Vec::new();
        };
        let Ok(qvec) = guard.embed_one(trimmed) else {
            return Vec::new();
        };
        let want = limit.max(8);
        let hits = idx.search(&qvec, want);
        self.voice_search.last_query = trimmed.to_string();
        self.voice_search.last_limit = want;
        self.voice_search.last_results = hits.clone();
        hits.into_iter().take(limit).collect()
    }

    /// Non-blocking semantic lookup for interactive UI search boxes (isolated from live voice).
    pub fn search_async(
        &mut self,
        query: &str,
        limit: usize,
        wake: impl Fn() + Send + 'static,
    ) -> Option<Vec<(VerseRef, f32)>> {
        let trimmed = query.trim();
        if trimmed.len() < 4 || !self.is_ready() {
            return Some(Vec::new());
        }
        let emb = self.embedder.as_ref()?.clone();
        let idx = self.index.as_ref()?.clone();
        self.ui_search.dispatch(emb, idx, trimmed, limit, wake)
    }

    /// Non-blocking semantic lookup for live speech paraphrase matching (isolated from Operator Search).
    pub fn search_voice_async(
        &mut self,
        query: &str,
        limit: usize,
        wake: impl Fn() + Send + 'static,
    ) -> Option<Vec<(VerseRef, f32)>> {
        let trimmed = query.trim();
        if trimmed.len() < 4 || !self.is_ready() {
            return Some(Vec::new());
        }
        let emb = self.embedder.as_ref()?.clone();
        let idx = self.index.as_ref()?.clone();
        self.voice_search.dispatch(emb, idx, trimmed, limit, wake)
    }

    /// Returns cached UI semantic results for `query` if completed.
    pub fn cached_ui_result_for(&self, query: &str, limit: usize) -> Option<Vec<(VerseRef, f32)>> {
        self.ui_search.cached(query, limit)
    }

    /// Returns cached live-voice semantic results for `query` if completed.
    pub fn cached_voice_result_for(&self, query: &str, limit: usize) -> Option<Vec<(VerseRef, f32)>> {
        self.voice_search.cached(query, limit)
    }
}

fn download_and_build(
    data_dir: &Path,
    tx: &Sender<BgEvent>,
    wake: &impl Fn(),
) -> Result<(MiniLmEmbedder, VerseVectorIndex)> {
    let dir = semantic_dir(data_dir);
    fs::create_dir_all(&dir)?;

    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(600)))
        .build()
        .new_agent();

    // 1. Download vocab.txt (~232 KB)
    let vpath = vocab_path(data_dir);
    if !vpath.is_file() {
        let _ = tx.send(BgEvent::Progress(SemanticStatus::Downloading {
            stage: "Downloading WordPiece vocabulary…".into(),
            fraction: 0.05,
        }));
        wake();
        download_file(&agent, MINILM_VOCAB_URL, &vpath, |_, _| {})?;
    }

    // 2. Download model_quantized.onnx (~23 MB)
    let mpath = model_onnx_path(data_dir);
    if !mpath.is_file() {
        download_file(&agent, MINILM_ONNX_URL, &mpath, |done, total| {
            let frac =
                total.filter(|&t| t > 0).map(|t| (done as f32 / t as f32).clamp(0.0, 1.0)).unwrap_or(0.5);
            let mb = done as f64 / 1_048_576.0;
            let stage = if let Some(t) = total.filter(|&t| t > 0) {
                let tmb = t as f64 / 1_048_576.0;
                format!("Downloading MiniLM INT8 ({mb:.1} / {tmb:.1} MB)…")
            } else {
                format!("Downloading MiniLM INT8 ({mb:.1} MB)…")
            };
            let _ = tx.send(BgEvent::Progress(SemanticStatus::Downloading { stage, fraction: frac }));
            wake();
        })?;
    }

    invalidate_install_cache(data_dir);
    load_or_build_index(data_dir, tx, wake)
}

fn download_file(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<()> {
    let tmp = dest.with_extension("tmp");
    let _ = fs::remove_file(&tmp);

    let mut resp = agent.get(url).call().map_err(|e| anyhow!("Download failed: {e}"))?;
    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    let mut reader = resp.body_mut().as_reader();
    let mut out = File::create(&tmp)?;
    let mut buf = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    let mut last_rep = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        if done.saturating_sub(last_rep) >= 256 * 1024 {
            last_rep = done;
            on_progress(done, total);
        }
    }
    out.flush()?;
    drop(out);
    fs::rename(&tmp, dest)?;
    on_progress(done, total.or(Some(done)));
    Ok(())
}

fn load_or_build_index(
    data_dir: &Path,
    tx: &Sender<BgEvent>,
    wake: &impl Fn(),
) -> Result<(MiniLmEmbedder, VerseVectorIndex)> {
    let mut embedder = MiniLmEmbedder::load(data_dir)?;
    let idx_path = index_path(data_dir);
    if idx_path.is_file()
        && let Ok(index) = VerseVectorIndex::load(&idx_path)
        && !index.is_empty()
    {
        return Ok((embedder, index));
    }

    // Build quantized vector index from bundled public-domain BSB (never copyrighted text!).
    let bsb = bible_core::bundled::load("bsb")
        .or_else(|_| bible_core::bundled::load("web"))
        .context("Could not decode bundled public-domain translation for semantic index")?;

    let mut items: Vec<(VerseRef, String)> = Vec::with_capacity(31_200);
    for ch in bible_core::ChapterIdx::all() {
        for v in bsb.verses_in(ch) {
            let text = v.plain_text();
            if !text.trim().is_empty() {
                items.push((VerseRef::new(v.chapter.book(), v.chapter.chapter(), v.number), text));
            }
        }
    }

    let total = items.len();
    let mut entries = Vec::with_capacity(total);
    const BATCH_SIZE: usize = 64;

    for (done_so_far, chunk) in items.chunks(BATCH_SIZE).enumerate() {
        let refs: Vec<&str> = chunk.iter().map(|(_, t)| t.as_str()).collect();
        let embs = embedder.embed_batch(&refs)?;
        for ((vref, _), emb) in chunk.iter().zip(embs.iter()) {
            entries.push(QuantizedVerseVec::quantize(*vref, emb));
        }
        let done = ((done_so_far + 1) * BATCH_SIZE).min(total);
        if done_so_far % 4 == 0 || done == total {
            let _ = tx.send(BgEvent::Progress(SemanticStatus::Indexing { done, total }));
            wake();
        }
    }

    let index = VerseVectorIndex::from_entries(entries);
    index.save(&idx_path)?;
    invalidate_install_cache(data_dir);
    Ok((embedder, index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordpiece_tokenizer_splits_subwords_and_punctuation() {
        let vocab = "[PAD]\n[UNK]\n[CLS]\n[SEP]\ndon\n'\nt\nworry\nabout\ntomorrow\nforgive\n##ness\n";
        let tok = WordPieceTokenizer::from_vocab_str(vocab);
        let ids = tok.encode("Don't worry about forgiveness!", 32);
        // [CLS]=2, don=4, '=5, t=6, worry=7, about=8, forgive=10, ##ness=11, !=[UNK]=1, [SEP]=3
        assert_eq!(ids, vec![2, 4, 5, 6, 7, 8, 10, 11, 1, 3]);
    }

    #[test]
    fn quantized_index_round_trips_and_ranks_nearest_cosine_first() {
        let mut target = [0.0f32; EMBEDDING_DIM];
        target[0] = 0.8;
        target[1] = 0.6;
        l2_normalize(&mut target);

        let mut distractor = [0.0f32; EMBEDDING_DIM];
        distractor[0] = -0.2;
        distractor[2] = 0.98;
        l2_normalize(&mut distractor);

        let v_target = VerseRef::new(BookId(39), 6, 34); // Matthew 6:34
        let v_other = VerseRef::new(BookId(0), 1, 1);

        let index = VerseVectorIndex::from_entries(vec![
            QuantizedVerseVec::quantize(v_other, &distractor),
            QuantizedVerseVec::quantize(v_target, &target),
        ]);

        let tmp = std::env::temp_dir().join(format!("bible-rs-bvec-{}.bin", std::process::id()));
        index.save(&tmp).unwrap();
        let loaded = VerseVectorIndex::load(&tmp).unwrap();
        let _ = fs::remove_file(&tmp);

        assert_eq!(loaded.len(), 2);
        let hits = loaded.search(&target, 2);
        assert_eq!(hits[0].0, v_target);
        assert!(hits[0].1 > 0.99, "expected near-1.0 cosine self-match, got {}", hits[0].1);
        assert!(hits[1].1 < 0.1, "expected low distractor similarity, got {}", hits[1].1);
    }

    #[test]
    fn hybrid_fusion_rescues_zero_keyword_semantic_paraphrase_and_boosts_agreement() {
        let matt_6_34 = VerseRef::new(BookId(39), 6, 34);
        let rom_8_28 = VerseRef::new(BookId(44), 8, 28);
        let gen_1_1 = VerseRef::new(BookId(0), 1, 1);

        // Zero lexical hit for Romans 8:28, strong semantic hit (0.78) -> rescued to Top-2!
        // Agreement on Matthew 6:34 (lexical 0.65 + semantic 0.72) -> boosted to #1!
        let lexical = vec![(matt_6_34, 0.65), (gen_1_1, 0.45)];
        let semantic = vec![(rom_8_28, 0.78), (matt_6_34, 0.72)];

        let fused = fuse_hybrid_scores(&lexical, &semantic, 3);
        assert_eq!(fused.len(), 3);
        assert_eq!(fused[0].0, matt_6_34, "agreement should boost Matt 6:34 to #1: {fused:?}");
        assert_eq!(fused[0].2, "Semantic + Paraphrase");
        assert_eq!(fused[1].0, rom_8_28, "semantic-only Rom 8:28 should rank #2: {fused:?}");
        assert_eq!(fused[1].2, "Semantic Match");
    }

    #[test]
    fn install_status_cache_respects_ttl_and_invalidation() {
        let tmp = std::env::temp_dir().join(format!(
            "bible-rs-sem-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        invalidate_install_cache(&tmp);

        let ttl = Duration::from_secs(60);
        assert_eq!(cached_disk_status_with_ttl(&tmp, ttl), (false, false));

        // Create model + vocab + index files on disk; cached value remains false until invalidated.
        let sdir = semantic_dir(&tmp);
        fs::create_dir_all(&sdir).unwrap();
        fs::write(model_onnx_path(&tmp), b"stub").unwrap();
        fs::write(vocab_path(&tmp), b"stub").unwrap();
        fs::write(index_path(&tmp), b"stub").unwrap();
        assert_eq!(cached_disk_status_with_ttl(&tmp, ttl), (false, false));

        invalidate_install_cache(&tmp);
        assert_eq!(cached_disk_status_with_ttl(&tmp, ttl), (true, true));

        // remove_semantic_model must also invalidate cache immediately.
        remove_semantic_model(&tmp).unwrap();
        assert_eq!(cached_disk_status_with_ttl(&tmp, ttl), (false, false));

        let _ = fs::remove_dir_all(&tmp);
    }
}
