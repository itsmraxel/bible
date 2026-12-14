//! On-demand speech model manager (downloads and caches ONNX models under `<data_dir>/models/`).
//!
//! No model weights are bundled in the `bible-rs` binary. Models are downloaded once on user
//! request, verified for their required ONNX/vocab files, and run 100% locally on CPU.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Available local ONNX speech recognition models (all non-Whisper, fast CPU inference).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SttModelId {
    /// NVIDIA Parakeet TDT 0.6B v3 (INT8 quantized, ~464 MB).
    /// Best accuracy across Nigerian, African, British, American, and global accents.
    #[default]
    ParakeetV3Int8,
    /// Moonshine Medium Streaming EN (~290 MB). Strong accuracy with lower memory footprint.
    MoonshineMedium,
    /// Moonshine Tiny Streaming EN (~60 MB). Ultra-lightweight download for quick setup.
    MoonshineTiny,
}

impl SttModelId {
    pub const ALL: [SttModelId; 3] =
        [SttModelId::ParakeetV3Int8, SttModelId::MoonshineMedium, SttModelId::MoonshineTiny];

    pub fn dir_name(self) -> &'static str {
        match self {
            SttModelId::ParakeetV3Int8 => "parakeet-tdt-0.6b-v3-int8",
            SttModelId::MoonshineMedium => "moonshine-medium-streaming-en",
            SttModelId::MoonshineTiny => "moonshine-tiny-streaming-en",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            SttModelId::ParakeetV3Int8 => "Parakeet TDT 0.6B v3 (INT8)",
            SttModelId::MoonshineMedium => "Moonshine Medium Streaming",
            SttModelId::MoonshineTiny => "Moonshine Tiny Streaming",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            SttModelId::ParakeetV3Int8 => "Parakeet v3",
            SttModelId::MoonshineMedium => "Moonshine Med",
            SttModelId::MoonshineTiny => "Moonshine Tiny",
        }
    }

    pub fn tier_label(self) -> &'static str {
        match self {
            SttModelId::ParakeetV3Int8 => "Best Accuracy",
            SttModelId::MoonshineMedium => "Balanced",
            SttModelId::MoonshineTiny => "Light & Fast",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            SttModelId::ParakeetV3Int8 => {
                "~464 MB · Best accuracy for African, British, American & global accents"
            }
            SttModelId::MoonshineMedium => {
                "~290 MB · Great everyday balance of speed and accuracy with lower RAM"
            }
            SttModelId::MoonshineTiny => "~60 MB · Smallest and fastest — built for older or low-RAM laptops",
        }
    }

    pub fn approx_size_mb(self) -> u64 {
        match self {
            SttModelId::ParakeetV3Int8 => 464,
            SttModelId::MoonshineMedium => 290,
            SttModelId::MoonshineTiny => 60,
        }
    }

    pub fn archive_url(self) -> &'static str {
        match self {
            SttModelId::ParakeetV3Int8 => "https://blob.handy.computer/parakeet-v3-int8.tar.gz",
            SttModelId::MoonshineMedium => "https://blob.handy.computer/moonshine-medium-streaming-en.tar.gz",
            SttModelId::MoonshineTiny => "https://blob.handy.computer/moonshine-tiny-streaming-en.tar.gz",
        }
    }
}

/// Official Silero VAD v4 ONNX weights (~1.8 MB). If absent, the engine seamlessly falls back
/// to the built-in pure-Rust `EnergyVad`.
pub const SILERO_VAD_URL: &str = "https://blob.handy.computer/silero_vad_v4.onnx";
pub const SILERO_VAD_FILENAME: &str = "silero_vad_v4.onnx";

/// Progress update emitted by a background model download task.
#[derive(Debug, Clone)]
pub enum DownloadEvent {
    Progress { model: SttModelId, stage: String, bytes_done: u64, bytes_total: Option<u64> },
    Finished { model: SttModelId, result: Result<(), String> },
}

/// Root models cache directory: `<data_dir>/models`.
pub fn models_root(data_dir: &Path) -> PathBuf {
    data_dir.join("models")
}

/// Directory containing the extracted files for `model`.
pub fn model_dir(data_dir: &Path, model: SttModelId) -> PathBuf {
    models_root(data_dir).join(model.dir_name())
}

/// Path to the optional Silero VAD ONNX model file.
pub fn silero_vad_path(data_dir: &Path) -> PathBuf {
    models_root(data_dir).join(SILERO_VAD_FILENAME)
}

/// Short TTL cache for `is_installed` so UI panels drawing at 60 FPS don't hit disk `stat()`
/// on every frame while still reacting immediately to installs/removals and within 1.5s to
/// manual filesystem changes.
const INSTALL_CACHE_TTL: Duration = Duration::from_millis(1500);

type InstallCacheMap = HashMap<(PathBuf, SttModelId), (bool, Instant)>;

fn install_cache() -> &'static Mutex<InstallCacheMap> {
    static CACHE: OnceLock<Mutex<InstallCacheMap>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Invalidates cached installation status for `data_dir` (for one `model` or all models).
pub fn invalidate_install_cache(data_dir: &Path, model: Option<SttModelId>) {
    if let Ok(mut map) = install_cache().lock() {
        match model {
            Some(m) => {
                map.remove(&(data_dir.to_path_buf(), m));
            }
            None => {
                map.retain(|(d, _), _| d != data_dir);
            }
        }
    }
}

fn is_installed_uncached(data_dir: &Path, model: SttModelId) -> bool {
    let dir = model_dir(data_dir, model);
    if !dir.is_dir() {
        return false;
    }
    match model {
        SttModelId::ParakeetV3Int8 => {
            dir.join("vocab.txt").is_file()
                && dir.join("nemo128.onnx").is_file()
                && (dir.join("encoder-model.int8.onnx").is_file() || dir.join("encoder-model.onnx").is_file())
                && (dir.join("decoder_joint-model.int8.onnx").is_file()
                    || dir.join("decoder_joint-model.onnx").is_file())
        }
        SttModelId::MoonshineMedium | SttModelId::MoonshineTiny => {
            dir.join("streaming_config.json").is_file()
                && (dir.join("encoder.ort").is_file() || dir.join("encoder.onnx").is_file())
                && (dir.join("frontend.ort").is_file() || dir.join("frontend.onnx").is_file())
        }
    }
}

/// Returns true if the required model files for `model` exist on disk (TTL-cached for UI frames).
pub fn is_installed(data_dir: &Path, model: SttModelId) -> bool {
    is_installed_with_ttl(data_dir, model, INSTALL_CACHE_TTL)
}

fn is_installed_with_ttl(data_dir: &Path, model: SttModelId, ttl: Duration) -> bool {
    if ttl.is_zero() {
        return is_installed_uncached(data_dir, model);
    }
    // Hold the cache mutex across the fast `stat()` probe so a concurrent `remove_model` or
    // `spawn_download` invalidation can never be overwritten by a stale probe result.
    if let Ok(mut map) = install_cache().lock() {
        let key = (data_dir.to_path_buf(), model);
        let now = Instant::now();
        if let Some(&(val, checked_at)) = map.get(&key)
            && now.duration_since(checked_at) < ttl
        {
            return val;
        }
        let val = is_installed_uncached(data_dir, model);
        map.insert(key, (val, now));
        return val;
    }
    is_installed_uncached(data_dir, model)
}

/// Keep the user's choice when possible. Under pressure try the smallest installed model first.
pub fn first_installed(data_dir: &Path, preferred: SttModelId) -> Option<SttModelId> {
    choose_model(preferred, super::hardware::available_mib(), |m| is_installed(data_dir, m))
}

fn choose_model(
    preferred: SttModelId,
    available: Option<u64>,
    installed: impl Fn(SttModelId) -> bool,
) -> Option<SttModelId> {
    std::iter::once(preferred)
        .chain(SttModelId::ALL.into_iter().rev())
        .find(|&m| super::hardware::fits(m, available) && installed(m))
}

#[test]
fn model_selection_under_pressure() {
    use SttModelId::*;
    assert_eq!(choose_model(ParakeetV3Int8, Some(511), |_| true), None);
    assert_eq!(choose_model(ParakeetV3Int8, Some(512), |_| true), Some(MoonshineTiny));
    assert_eq!(choose_model(MoonshineMedium, Some(1536), |_| true), Some(MoonshineMedium));
    assert_eq!(choose_model(MoonshineTiny, Some(900), |m| m != MoonshineTiny), None);
    assert_eq!(choose_model(MoonshineMedium, None, |_| true), Some(MoonshineMedium));
}

pub fn unavailable_reason(data_dir: &Path) -> String {
    let hw = super::hardware::recommendation();
    if SttModelId::ALL.into_iter().any(|m| is_installed(data_dir, m))
        || !super::hardware::fits(SttModelId::MoonshineTiny, super::hardware::available_mib())
    {
        return super::hardware::LOW_MEMORY.into();
    }
    format!(
        "Download {} (~{} MB) in Settings › Present to transcribe offline.",
        hw.model.tier_label(),
        hw.model.approx_size_mb()
    )
}

/// Removes an installed model directory from disk.
pub fn remove_model(data_dir: &Path, model: SttModelId) -> io::Result<()> {
    let dir = model_dir(data_dir, model);
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    invalidate_install_cache(data_dir, Some(model));
    Ok(())
}

/// Spawns a background thread to download & extract `model` (plus Silero VAD if missing).
/// Calls `wake()` on progress and completion so the UI repaints promptly.
pub fn spawn_download(
    data_dir: PathBuf,
    model: SttModelId,
    tx: Sender<DownloadEvent>,
    wake: impl Fn() + Send + 'static,
) {
    let _ = std::thread::Builder::new().name("stt-model-download".into()).spawn(move || {
        let res = download_and_extract(&data_dir, model, &tx, &wake);
        invalidate_install_cache(&data_dir, Some(model));
        let _ = tx.send(DownloadEvent::Finished { model, result: res.map_err(|e| e.to_string()) });
        wake();
    });
}

fn download_and_extract(
    data_dir: &Path,
    model: SttModelId,
    tx: &Sender<DownloadEvent>,
    wake: &impl Fn(),
) -> anyhow::Result<()> {
    let root = models_root(data_dir);
    fs::create_dir_all(&root)?;

    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(1800)))
        .build()
        .new_agent();

    // 1. Download Silero VAD v4 (~1.8 MB) if not already cached (best-effort; EnergyVad fallback exists).
    let vad_dst = silero_vad_path(data_dir);
    if !vad_dst.is_file() {
        let _ = tx.send(DownloadEvent::Progress {
            model,
            stage: "Downloading voice activity detector…".into(),
            bytes_done: 0,
            bytes_total: Some(1_800_000),
        });
        wake();
        let vad_tmp = root.join(format!("{SILERO_VAD_FILENAME}.tmp"));
        if let Ok(mut resp) = agent.get(SILERO_VAD_URL).call()
            && let Ok(mut out) = File::create(&vad_tmp)
        {
            if io::copy(&mut resp.body_mut().as_reader(), &mut out).is_ok() {
                let _ = fs::rename(&vad_tmp, &vad_dst);
            } else {
                let _ = fs::remove_file(&vad_tmp);
            }
        }
    }

    // 2. Download model tar.gz to a temporary file while streaming progress updates.
    let tmp_archive = root.join(format!("{}.tar.gz.tmp", model.dir_name()));
    let _ = fs::remove_file(&tmp_archive);

    let _ = tx.send(DownloadEvent::Progress {
        model,
        stage: format!("Connecting to download {}…", model.short_label()),
        bytes_done: 0,
        bytes_total: None,
    });
    wake();

    let mut resp =
        agent.get(model.archive_url()).call().map_err(|e| anyhow::anyhow!("Download failed: {e}"))?;

    let total = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    {
        let mut reader = resp.body_mut().as_reader();
        let mut out = File::create(&tmp_archive)?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done: u64 = 0;
        let mut last_reported: u64 = 0;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            io::Write::write_all(&mut out, &buf[..n])?;
            done += n as u64;
            // Report every ~512 KB to avoid flooding the UI channel.
            if done.saturating_sub(last_reported) >= 512 * 1024 {
                last_reported = done;
                let _ = tx.send(DownloadEvent::Progress {
                    model,
                    stage: format!("Downloading {}…", model.short_label()),
                    bytes_done: done,
                    bytes_total: total,
                });
                wake();
            }
        }
        let _ = tx.send(DownloadEvent::Progress {
            model,
            stage: format!("Extracting {}…", model.short_label()),
            bytes_done: done,
            bytes_total: total.or(Some(done)),
        });
        wake();
    }

    // 3. Extract tar.gz safely into a staging directory, unwrapping a single top-level directory if present.
    let stage_dir = root.join(format!("{}.extract.tmp", model.dir_name()));
    let _ = fs::remove_dir_all(&stage_dir);
    fs::create_dir_all(&stage_dir)?;

    extract_tar_gz(&tmp_archive, &stage_dir)?;
    let _ = fs::remove_file(&tmp_archive);

    let final_dir = model_dir(data_dir, model);
    if final_dir.exists() {
        fs::remove_dir_all(&final_dir)?;
    }

    // If archive extracted a single top-level folder (e.g. `parakeet-v3-int8/...`), move that inner
    // folder directly into `final_dir` so `vocab.txt` / `streaming_config.json` live at `final_dir/`.
    let mut top_entries: Vec<PathBuf> = fs::read_dir(&stage_dir)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().and_then(|n| n.to_str()).is_some_and(|n| !n.starts_with('.') && n != "__MACOSX")
        })
        .collect();
    if top_entries.len() == 1 && top_entries[0].is_dir() {
        let inner = top_entries.remove(0);
        fs::rename(&inner, &final_dir)?;
        let _ = fs::remove_dir_all(&stage_dir);
    } else {
        fs::rename(&stage_dir, &final_dir)?;
    }

    invalidate_install_cache(data_dir, Some(model));
    if !is_installed_uncached(data_dir, model) {
        anyhow::bail!(
            "Downloaded archive for {} did not contain the expected ONNX model files",
            model.label()
        );
    }

    Ok(())
}

/// Safely extracts a `.tar.gz` archive into `dest`, rejecting path traversal entries.
pub(crate) fn extract_tar_gz(archive_path: &Path, dest: &Path) -> anyhow::Result<()> {
    let file = File::open(archive_path)?;
    let gz = flate2::read::GzDecoder::new(file);
    let mut archive = tar::Archive::new(gz);
    for entry in archive.entries()? {
        let mut entry = entry?;
        let rel = entry.path()?.into_owned();
        if rel.is_absolute() || rel.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            anyhow::bail!("Unsafe path in model archive: {}", rel.display());
        }
        let target = dest.join(&rel);
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(&target)?;
        } else if entry.header().entry_type().is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            entry.unpack(&target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_check_detects_parakeet_and_moonshine() {
        let tmp = std::env::temp_dir().join(format!("bible-rs-stt-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);

        assert!(!is_installed(&tmp, SttModelId::ParakeetV3Int8));
        assert!(choose_model(SttModelId::ParakeetV3Int8, Some(4096), |m| is_installed(&tmp, m)).is_none());

        let pdir = model_dir(&tmp, SttModelId::ParakeetV3Int8);
        fs::create_dir_all(&pdir).unwrap();
        fs::write(pdir.join("vocab.txt"), "<blk> 0\n").unwrap();
        fs::write(pdir.join("nemo128.onnx"), b"stub").unwrap();
        fs::write(pdir.join("encoder-model.int8.onnx"), b"stub").unwrap();
        fs::write(pdir.join("decoder_joint-model.int8.onnx"), b"stub").unwrap();
        // Manual disk write outside `spawn_download` is cached until invalidated.
        assert!(!is_installed(&tmp, SttModelId::ParakeetV3Int8));
        invalidate_install_cache(&tmp, Some(SttModelId::ParakeetV3Int8));
        assert!(is_installed(&tmp, SttModelId::ParakeetV3Int8));
        assert_eq!(
            choose_model(SttModelId::MoonshineTiny, Some(4096), |m| is_installed(&tmp, m)),
            Some(SttModelId::ParakeetV3Int8)
        );

        // `remove_model` invalidates the cache immediately.
        remove_model(&tmp, SttModelId::ParakeetV3Int8).unwrap();
        assert!(!is_installed(&tmp, SttModelId::ParakeetV3Int8));

        let mdir = model_dir(&tmp, SttModelId::MoonshineTiny);
        fs::create_dir_all(&mdir).unwrap();
        fs::write(mdir.join("streaming_config.json"), "{}").unwrap();
        fs::write(mdir.join("encoder.ort"), b"stub").unwrap();
        fs::write(mdir.join("frontend.ort"), b"stub").unwrap();
        invalidate_install_cache(&tmp, None);
        assert!(is_installed(&tmp, SttModelId::MoonshineTiny));

        let _ = fs::remove_dir_all(&tmp);
    }
}
