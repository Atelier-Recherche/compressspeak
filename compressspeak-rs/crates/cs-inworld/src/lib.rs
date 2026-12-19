//! Inworld Voice Isolator — moteur ONNX natif (pas de Python).
//! Modèle **realtime** : HuggingFace `moonbox-dev/voice-isolator-realtime-ONNX` (fp16).

mod engine;
mod stft;

use cs_ffmpeg::{
    build_mono_wav_command, probe_duration_sec, resolve_ffmpeg, run_command_with_progress,
};
use engine::InworldSession;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use thiserror::Error;

pub use stft::{window_starts, CHUNK, HOP, N_FFT, OVERLAP, SR};

#[derive(Debug, Error)]
pub enum InworldError {
    #[error("FFmpeg: {0}")]
    Ffmpeg(String),
    #[error("Inworld: {0}")]
    Engine(String),
    #[error("téléchargement modèle: {0}")]
    Download(String),
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InworldParams {
    /// Intensité du nettoyage : 0 = original, 1 = isolation complète.
    #[serde(default = "default_strength")]
    pub strength: f32,
    /// Plafond d’atténuation (dB) par rapport à l’original.
    #[serde(default = "default_voice_protect_db")]
    pub voice_protect_db: f32,
}

fn default_strength() -> f32 {
    0.75
}

fn default_voice_protect_db() -> f32 {
    6.0
}

impl Default for InworldParams {
    fn default() -> Self {
        Self {
            strength: default_strength(),
            voice_protect_db: default_voice_protect_db(),
        }
    }
}

impl InworldParams {
    pub fn normalize(&mut self) {
        if !self.strength.is_finite() {
            self.strength = default_strength();
        }
        self.strength = self.strength.clamp(0.0, 1.0);
        if !self.voice_protect_db.is_finite() {
            self.voice_protect_db = default_voice_protect_db();
        }
        self.voice_protect_db = self.voice_protect_db.clamp(0.0, 24.0);
    }
}

pub const MODEL_FILE: &str = "voice_isolator_realtime_fp16.onnx";
pub const MODEL_ID: &str = "voice_isolator_realtime_fp16";

fn hf_url() -> &'static str {
    "https://huggingface.co/moonbox-dev/voice-isolator-realtime-ONNX/resolve/main/fp16/model.onnx"
}

pub fn models_dir() -> PathBuf {
    let base = directories::ProjectDirs::from("com", "CompressSpeak", "Compress Speak")
        .map(|d| d.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    // Installs existants : …/data/models/inworld
    let legacy = base.join("data").join("models").join("inworld");
    if legacy.is_dir() {
        legacy
    } else {
        base.join("models").join("inworld")
    }
}

pub fn find_local_model() -> Option<PathBuf> {
    let p = models_dir().join(MODEL_FILE);
    if p.is_file() && p.metadata().map(|m| m.len() > 50_000_000).unwrap_or(false) {
        Some(p)
    } else {
        None
    }
}

pub fn model_is_ready() -> bool {
    find_local_model().is_some()
}

pub fn is_available() -> bool {
    true
}

/// Télécharge le modèle ONNX realtime (~117 Mo) si absent.
pub fn ensure_model() -> Result<PathBuf, InworldError> {
    if let Some(p) = find_local_model() {
        return Ok(p);
    }
    let dest_dir = models_dir();
    std::fs::create_dir_all(&dest_dir)?;
    let dest = dest_dir.join(MODEL_FILE);
    if dest.is_file() && dest.metadata()?.len() > 50_000_000 {
        return Ok(dest);
    }

    tracing::info!("Téléchargement Inworld Voice Isolator realtime ONNX…");
    let resp = ureq::get(hf_url())
        .call()
        .map_err(|e| InworldError::Download(e.to_string()))?;
    let mut body = resp.into_body().into_reader();
    let tmp = dest.with_extension("onnx.part");
    {
        let mut file = std::fs::File::create(&tmp)?;
        let mut buf = [0u8; 1024 * 256];
        let mut total = 0u64;
        loop {
            let n = std::io::Read::read(&mut body, &mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            total += n as u64;
        }
        file.flush()?;
        if total < 50_000_000 {
            let _ = std::fs::remove_file(&tmp);
            return Err(InworldError::Download(format!(
                "fichier trop petit ({total} octets)"
            )));
        }
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
}

static SESSION: OnceLock<Mutex<Option<InworldSession>>> = OnceLock::new();

fn session_slot() -> &'static Mutex<Option<InworldSession>> {
    SESSION.get_or_init(|| Mutex::new(None))
}

/// Mélange dry (i16) dans `wet` (f32) en place — pas de 3ᵉ buffer plein fichier.
pub fn blend_voice_i16_in_place(dry: &[i16], wet: &mut [f32], params: &InworldParams) {
    let mut p = params.clone();
    p.normalize();
    let strength = p.strength;
    let floor = if p.voice_protect_db > 0.0 {
        10f32.powf(-p.voice_protect_db / 20.0)
    } else {
        0.0
    };
    let n = dry.len().min(wet.len());
    for i in 0..n {
        let d = dry[i] as f32 / 32768.0;
        let w = wet[i];
        let mut y = d + strength * (w - d);
        if floor > 0.0 {
            let a = d.abs();
            if a > 1e-6 {
                let min_amp = a * floor;
                if y.abs() < min_amp {
                    let sign = if y != 0.0 {
                        y.signum()
                    } else if w != 0.0 {
                        w.signum()
                    } else {
                        d.signum()
                    };
                    y = sign * min_amp;
                }
            }
        }
        wet[i] = y;
    }
}

pub fn apply_inworld(
    input: &Path,
    output: &Path,
    params: &InworldParams,
    data_dir: Option<&Path>,
) -> Result<(), InworldError> {
    apply_inworld_with_progress(input, output, params, data_dir, |_| {}, |_| {})
}

/// Progression 0–100 + messages de log pour l’UI.
pub fn apply_inworld_with_progress(
    input: &Path,
    output: &Path,
    params: &InworldParams,
    data_dir: Option<&Path>,
    mut on_progress: impl FnMut(u8),
    mut on_log: impl FnMut(String),
) -> Result<(), InworldError> {
    let mut params = params.clone();
    params.normalize();

    on_progress(1);
    let ffmpeg = resolve_ffmpeg(data_dir).map_err(|e| InworldError::Ffmpeg(e.to_string()))?;
    let dur_in = probe_duration_sec(&ffmpeg, input).unwrap_or(0.0);
    on_log(format!(
        "Inworld realtime: FFmpeg → WAV mono 48 kHz (durée ≈ {:.0} s)…",
        dur_in
    ));

    let tmp = tempfile::tempdir()?;
    let wav_in = tmp.path().join("input_48k.wav");
    let cmd = build_mono_wav_command(&ffmpeg, input, &wav_in, SR);
    run_command_with_progress(&cmd, dur_in, |p| {
        let mapped = 1 + ((p as u16 * 11) / 100) as u8;
        on_progress(mapped.min(12));
    })
    .map_err(|e| InworldError::Ffmpeg(e.to_string()))?;
    on_progress(13);

    let wav_bytes = std::fs::metadata(&wav_in).map(|m| m.len()).unwrap_or(0);
    on_log(format!(
        "Inworld realtime: lecture WAV i16 ({:.1} Mo)…",
        wav_bytes as f64 / (1024.0 * 1024.0)
    ));
    let (audio, file_sr) = read_wav_mono_i16(&wav_in)?;
    if file_sr != SR {
        return Err(InworldError::Engine(format!(
            "sample rate {file_sr} != {SR} après resampling FFmpeg"
        )));
    }
    let audio_sec = audio.len() as f64 / f64::from(SR);
    on_log(format!(
        "Inworld realtime: {audio_sec:.0} s — streaming causal (blocs 2 s, F fixe DirectML)"
    ));
    on_progress(15);

    if find_local_model().is_none() {
        on_log("Inworld realtime: téléchargement modèle ONNX (~117 Mo)…".into());
    }
    let model_path = ensure_model()?;

    // Nouvelle session à chaque fichier (état streaming). On garde le graphe ONNX en cache.
    let mut wet = {
        let mut slot = session_slot().lock();
        if slot.is_none() {
            on_log("Inworld realtime: chargement ONNX (GPU DirectML, sinon CPU)…".into());
            let s = InworldSession::load(&model_path).map_err(InworldError::Engine)?;
            on_log(format!("Inworld realtime: modèle chargé — backend {}", s.backend));
            *slot = Some(s);
        } else {
            let backend = slot
                .as_ref()
                .map(|s| s.backend.as_str())
                .unwrap_or("?");
            on_log(format!("Inworld realtime: réutilisation session ({backend})."));
        }

        on_log("Inworld realtime: isolation streaming…".into());
        match run_isolation(slot.as_mut(), &audio, &mut on_progress, &mut on_log) {
            Ok(wet) => wet,
            Err(e) if slot.as_ref().is_some_and(|s| s.is_gpu) && engine::is_dml_device_loss(&e) => {
                on_log(format!(
                    "Inworld realtime: GPU planté — reprise CPU… ({e})"
                ));
                *slot = None;
                let s = InworldSession::load_cpu_only(&model_path).map_err(InworldError::Engine)?;
                on_log(format!("Inworld realtime: rechargé — {}", s.backend));
                *slot = Some(s);
                run_isolation(slot.as_mut(), &audio, &mut on_progress, &mut on_log)
                    .map_err(InworldError::Engine)?
            }
            Err(e) => return Err(InworldError::Engine(e)),
        }
    };

    on_log("Inworld realtime: mixage dry/wet + écriture WAV…".into());
    blend_voice_i16_in_place(&audio, &mut wet, &params);
    drop(audio);
    on_progress(95);

    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    write_wav_pcm16(output, &wet, SR)?;
    on_progress(100);
    on_log(format!(
        "Inworld realtime OK (strength={:.0}%, protect={:.0} dB)",
        params.strength * 100.0,
        params.voice_protect_db
    ));
    Ok(())
}

fn run_isolation(
    session: Option<&mut InworldSession>,
    audio: &[i16],
    on_progress: &mut impl FnMut(u8),
    on_log: &mut impl FnMut(String),
) -> Result<Vec<f32>, String> {
    let session = session.ok_or_else(|| "session absente".to_string())?;
    let t0 = std::time::Instant::now();
    let mut first_logged = false;
    let audio_sec = audio.len() as f64 / f64::from(SR);
    session.isolate_i16_with_progress(audio, |done, total| {
        let t = total.max(1);
        let pct = 15u32 + (done as u32 * 77) / t as u32;
        on_progress(pct.min(92) as u8);
        // Chaque « chunk » ≈ 2 s audio (BLOCK_FRAMES)
        let processed = audio_sec * (done as f64 / t as f64);
        if !first_logged && done >= 1 {
            first_logged = true;
            let elapsed = t0.elapsed().as_secs_f64();
            let rtf = if processed > 0.1 {
                elapsed / processed
            } else {
                0.0
            };
            let eta = if rtf > 0.0 {
                (audio_sec - processed).max(0.0) * rtf / 60.0
            } else {
                0.0
            };
            on_log(format!(
                "Inworld realtime: chunk {done}/{t} ({processed:.1} s audio) en {elapsed:.1} s — RTF ≈ {rtf:.2} → ETA ≈ {eta:.0} min"
            ));
        } else if done == t || done % ((t / 10).max(1)) == 0 {
            let elapsed = t0.elapsed().as_secs_f64();
            let rtf = elapsed / processed.max(1e-6);
            let eta = (audio_sec - processed).max(0.0) * rtf / 60.0;
            on_log(format!(
                "Inworld realtime: chunk {done}/{t} — RTF ≈ {rtf:.2}, reste ≈ {eta:.0} min"
            ));
        }
    })
}

fn read_wav_mono_i16(path: &Path) -> Result<(Vec<i16>, u32), InworldError> {
    let mut reader =
        hound::WavReader::open(path).map_err(|e| InworldError::Io(std::io::Error::other(e)))?;
    let spec = reader.spec();
    let sr = spec.sample_rate;
    let ch = spec.channels as usize;
    let samples: Vec<i16> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .map(|s| {
                let v = s.unwrap_or(0.0).clamp(-1.0, 1.0);
                (v * 32767.0).round() as i16
            })
            .collect(),
        hound::SampleFormat::Int => {
            let bits = spec.bits_per_sample;
            reader
                .samples::<i32>()
                .map(|s| {
                    let v = s.unwrap_or(0);
                    if bits <= 16 {
                        v as i16
                    } else {
                        (v >> (bits - 16)) as i16
                    }
                })
                .collect()
        }
    };
    if ch <= 1 {
        return Ok((samples, sr));
    }
    let frames = samples.len() / ch;
    let mut mono = Vec::with_capacity(frames);
    for i in 0..frames {
        let mut sum = 0i32;
        for c in 0..ch {
            sum += i32::from(samples[i * ch + c]);
        }
        mono.push((sum / ch as i32) as i16);
    }
    Ok((mono, sr))
}

fn write_wav_pcm16(path: &Path, samples: &[f32], sr: u32) -> Result<(), InworldError> {
    let mut peak = 0f32;
    for &s in samples {
        peak = peak.max(s.abs());
    }
    let scale = if peak > 1.0 { 1.0 / peak } else { 1.0 };
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: sr,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer =
        hound::WavWriter::create(path, spec).map_err(|e| InworldError::Io(std::io::Error::other(e)))?;
    for &s in samples {
        let v = (s * scale).clamp(-1.0, 1.0);
        writer
            .write_sample((v * 32767.0).round() as i16)
            .map_err(|e| InworldError::Io(std::io::Error::other(e)))?;
    }
    writer
        .finalize()
        .map_err(|e| InworldError::Io(std::io::Error::other(e)))?;
    Ok(())
}
