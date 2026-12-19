//! Desert Ant Labs **Clear** — speech enhancement ONNX (studio / natural).
//! Frontend DSP type DeepFilterNet3 ; poids `desert-ant-labs/clear`.
//! Licence poids : Desert Ant Labs Source-Available (usage perso / dev OK ; commercial à l’échelle → licence).

mod dsp;
mod engine;

use cs_ffmpeg::{
    build_mono_wav_command, probe_duration_sec, resolve_ffmpeg, run_command_with_progress,
};
use engine::ClearSession;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use thiserror::Error;

pub use dsp::{CHUNK_FRAMES, SR};

#[derive(Debug, Error)]
pub enum ClearError {
    #[error("FFmpeg: {0}")]
    Ffmpeg(String),
    #[error("Clear: {0}")]
    Engine(String),
    #[error("téléchargement modèle: {0}")]
    Download(String),
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ClearVariant {
    #[default]
    Studio,
    Natural,
}

impl ClearVariant {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Studio => "studio",
            Self::Natural => "natural",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Studio => "Studio",
            Self::Natural => "Natural",
        }
    }

    pub fn onnx_file(self) -> &'static str {
        match self {
            Self::Studio => "clear-studio.onnx",
            Self::Natural => "clear-natural.onnx",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "natural" | "clear-natural" => Self::Natural,
            _ => Self::Studio,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClearParams {
    #[serde(default)]
    pub variant: ClearVariant,
    /// 0 = original, 1 = Clear complet.
    #[serde(default = "default_strength")]
    pub strength: f32,
}

fn default_strength() -> f32 {
    1.0
}

impl Default for ClearParams {
    fn default() -> Self {
        Self {
            variant: ClearVariant::Studio,
            strength: default_strength(),
        }
    }
}

impl ClearParams {
    pub fn normalize(&mut self) {
        if !self.strength.is_finite() {
            self.strength = default_strength();
        }
        self.strength = self.strength.clamp(0.0, 1.0);
    }
}

fn hf_url(file: &str) -> String {
    format!("https://huggingface.co/desert-ant-labs/clear/resolve/main/{file}")
}

pub fn models_dir() -> PathBuf {
    directories::ProjectDirs::from("com", "CompressSpeak", "Compress Speak")
        .map(|d| d.data_local_dir().join("models").join("clear"))
        .unwrap_or_else(|| PathBuf::from("models/clear"))
}

pub fn find_local_model(variant: ClearVariant) -> Option<PathBuf> {
    let p = models_dir().join(variant.onnx_file());
    if p.is_file() && p.metadata().map(|m| m.len() > 1_000_000).unwrap_or(false) {
        Some(p)
    } else {
        None
    }
}

pub fn model_ready(variant: ClearVariant) -> bool {
    find_local_model(variant).is_some()
}

pub fn ensure_model(variant: ClearVariant) -> Result<PathBuf, ClearError> {
    if let Some(p) = find_local_model(variant) {
        return Ok(p);
    }
    let dest_dir = models_dir();
    std::fs::create_dir_all(&dest_dir)?;
    let file = variant.onnx_file();
    let dest = dest_dir.join(file);
    let tmp = dest.with_extension("onnx.part");
    tracing::info!("Téléchargement Clear {file}…");
    let resp = ureq::get(&hf_url(file))
        .call()
        .map_err(|e| ClearError::Download(e.to_string()))?;
    let mut reader = resp.into_body().into_reader();
    let mut out = std::fs::File::create(&tmp)?;
    std::io::copy(&mut reader, &mut out)?;
    out.sync_all()?;
    drop(out);
    let len = std::fs::metadata(&tmp)?.len();
    if len < 1_000_000 {
        let _ = std::fs::remove_file(&tmp);
        return Err(ClearError::Download(format!(
            "fichier trop petit ({len} o) — téléchargement incomplet"
        )));
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

fn session_cache() -> &'static Mutex<HashMap<String, ClearSession>> {
    static CACHE: OnceLock<Mutex<HashMap<String, ClearSession>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn get_session(variant: ClearVariant) -> Result<(), ClearError> {
    let key = variant.as_str().to_string();
    {
        let cache = session_cache().lock();
        if cache.contains_key(&key) {
            return Ok(());
        }
    }
    let path = ensure_model(variant)?;
    let session = ClearSession::load(&path).map_err(ClearError::Engine)?;
    session_cache().lock().insert(key, session);
    Ok(())
}

pub fn apply_clear(
    input: &Path,
    output: &Path,
    params: &ClearParams,
    data_dir: Option<&Path>,
) -> Result<(), ClearError> {
    apply_clear_with_progress(input, output, params, data_dir, |_| {}, |_| {})
}

pub fn apply_clear_with_progress(
    input: &Path,
    output: &Path,
    params: &ClearParams,
    data_dir: Option<&Path>,
    mut on_progress: impl FnMut(u8),
    mut on_log: impl FnMut(String),
) -> Result<(), ClearError> {
    let mut params = params.clone();
    params.normalize();
    let variant = params.variant;

    on_progress(1);
    let ffmpeg = resolve_ffmpeg(data_dir).map_err(|e| ClearError::Ffmpeg(e.to_string()))?;
    let dur_in = probe_duration_sec(&ffmpeg, input).unwrap_or(0.0);
    on_log(format!(
        "Clear {}: FFmpeg → WAV mono 48 kHz (durée ≈ {:.0} s)…",
        variant.label(),
        dur_in
    ));
    let tmp = tempfile::tempdir()?;
    let wav_in = tmp.path().join("input_48k.wav");
    let cmd = build_mono_wav_command(&ffmpeg, input, &wav_in, SR as u32);
    run_command_with_progress(&cmd, dur_in, |p| {
        on_progress((1 + (p as u16 * 10) / 100).min(11) as u8);
    })
    .map_err(|e| ClearError::Ffmpeg(e.to_string()))?;
    on_progress(12);

    on_log(format!("Clear: chargement modèle {}…", variant.onnx_file()));
    if find_local_model(variant).is_none() {
        on_log("Clear: téléchargement ONNX (~25 Mo)…".into());
    }
    get_session(variant)?;
    let (audio, file_sr) = read_wav_mono_f32(&wav_in)?;
    if file_sr != SR as u32 {
        return Err(ClearError::Engine(format!(
            "sample rate {file_sr} != 48000"
        )));
    }
    let audio_sec = audio.len() as f64 / f64::from(SR as u32);
    on_log(format!(
        "Clear: {audio_sec:.0} s — chunks {CHUNK_FRAMES} frames (~2 s)…"
    ));
    on_progress(15);

    let enhanced = {
        let mut cache = session_cache().lock();
        let session = cache
            .get_mut(variant.as_str())
            .ok_or_else(|| ClearError::Engine("session absente".into()))?;
        on_log(format!("Clear: backend {}", session.backend));
        let t0 = std::time::Instant::now();
        let mut first = true;
        engine::enhance_mono_with_progress(&audio, session, params.strength, |done, total| {
            let t = total.max(1);
            let pct = 15u32 + (done as u32 * 80) / t as u32;
            on_progress(pct.min(95) as u8);
            if first || done == t || done % ((t / 10).max(1)) == 0 {
                first = false;
                let elapsed = t0.elapsed().as_secs_f64();
                let processed = audio_sec * (done as f64 / t as f64);
                let rtf = elapsed / processed.max(1e-6);
                let eta = (audio_sec - processed).max(0.0) * rtf / 60.0;
                on_log(format!(
                    "Clear: chunk {done}/{t} — RTF ≈ {rtf:.2}, reste ≈ {eta:.0} min"
                ));
            }
        })
        .map_err(ClearError::Engine)?
    };

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_wav_pcm16(output, &enhanced, SR as u32)?;
    on_progress(100);
    on_log(format!(
        "Clear OK {} (strength={:.0}%)",
        variant.label(),
        params.strength * 100.0
    ));
    Ok(())
}

fn read_wav_mono_f32(path: &Path) -> Result<(Vec<f32>, u32), ClearError> {
    let mut reader =
        hound::WavReader::open(path).map_err(|e| ClearError::Io(std::io::Error::other(e)))?;
    let spec = reader.spec();
    let sr = spec.sample_rate;
    let ch = spec.channels as usize;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().map(|s| s.unwrap_or(0.0)).collect(),
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample.min(31) - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.unwrap_or(0) as f32 / max)
                .collect()
        }
    };
    let mono = if ch <= 1 {
        samples
    } else {
        samples
            .chunks(ch)
            .map(|f| f.iter().sum::<f32>() / ch as f32)
            .collect()
    };
    Ok((mono, sr))
}

fn write_wav_pcm16(path: &Path, samples: &[f32], sr: u32) -> Result<(), ClearError> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sr,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut w =
        hound::WavWriter::create(path, spec).map_err(|e| ClearError::Io(std::io::Error::other(e)))?;
    for &s in samples {
        let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        w.write_sample(v)
            .map_err(|e| ClearError::Io(std::io::Error::other(e)))?;
    }
    w.finalize()
        .map_err(|e| ClearError::Io(std::io::Error::other(e)))?;
    Ok(())
}
