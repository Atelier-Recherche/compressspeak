//! Lecteur audio avec position / durée / seek (rodio + symphonia).
//!
//! `rodio::Decoder` est évité (byte_len=None → panic isomp4). Décodage via
//! [`SymphoniaPlaySource`]. Si symphonia échoue, repli FFmpeg → WAV cache.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::symphonia_source::SymphoniaPlaySource;

pub struct AudioPlayer {
    _stream: Option<rodio::OutputStream>,
    handle: Option<rodio::OutputStreamHandle>,
    sink: Option<rodio::Sink>,
    pub current: Option<PathBuf>,
    pub full_path: Option<PathBuf>,
    pub is_preview: bool,
    pub duration: Duration,
    pub return_position: Duration,
}

impl Default for AudioPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioPlayer {
    pub fn new() -> Self {
        match rodio::OutputStream::try_default() {
            Ok((stream, handle)) => Self {
                _stream: Some(stream),
                handle: Some(handle),
                sink: None,
                current: None,
                full_path: None,
                is_preview: false,
                duration: Duration::ZERO,
                return_position: Duration::ZERO,
            },
            Err(e) => {
                tracing::warn!("Audio output indisponible: {e}");
                Self {
                    _stream: None,
                    handle: None,
                    sink: None,
                    current: None,
                    full_path: None,
                    is_preview: false,
                    duration: Duration::ZERO,
                    return_position: Duration::ZERO,
                }
            }
        }
    }

    pub fn load(&mut self, path: &Path) -> Result<(), String> {
        self.load_inner(path, false)
    }

    pub fn load_preview(&mut self, path: &Path, return_pos: Duration) -> Result<(), String> {
        self.return_position = return_pos;
        self.load_inner(path, true)
    }

    fn load_inner(&mut self, path: &Path, preview: bool) -> Result<(), String> {
        tracing::debug!(?path, preview, "player.load");
        player_debug_log(&format!("load path={}", path.display()));
        self.stop_sink_only();
        let handle = self
            .handle
            .as_ref()
            .ok_or_else(|| "sortie audio indisponible".to_string())?;

        let (source, via) = open_playable(path)?;
        player_debug_log(&format!("open ok via={via}"));

        let duration = source
            .duration()
            .or_else(|| probe_duration_ffmpeg(path))
            .unwrap_or(Duration::ZERO);

        let sink = rodio::Sink::try_new(handle).map_err(|e| e.to_string())?;
        sink.append(source);
        sink.pause();
        self.sink = Some(sink);
        self.current = Some(path.to_path_buf());
        if !preview {
            self.full_path = Some(path.to_path_buf());
            self.is_preview = false;
        } else {
            self.is_preview = true;
        }
        self.duration = duration;
        tracing::debug!(secs = duration.as_secs_f64(), via, "player.duration");
        Ok(())
    }

    pub fn play(&mut self) {
        tracing::debug!("player.play");
        if let Some(s) = &self.sink {
            s.play();
        }
    }

    pub fn pause(&mut self) {
        if let Some(s) = &self.sink {
            s.pause();
        }
    }

    pub fn toggle(&mut self) {
        if self.is_paused() {
            self.play();
        } else {
            self.pause();
        }
    }

    pub fn stop(&mut self) {
        self.stop_sink_only();
        if let Some(path) = self.full_path.clone() {
            let _ = self.load(&path);
        } else {
            self.current = None;
            self.duration = Duration::ZERO;
            self.is_preview = false;
        }
    }

    fn stop_sink_only(&mut self) {
        if let Some(s) = self.sink.take() {
            s.stop();
        }
    }

    pub fn is_paused(&self) -> bool {
        self.sink.as_ref().map(|s| s.is_paused()).unwrap_or(true)
    }

    pub fn has_track(&self) -> bool {
        self.sink.is_some()
    }

    pub fn position(&self) -> Duration {
        self.sink
            .as_ref()
            .map(|s| s.get_pos())
            .unwrap_or(Duration::ZERO)
    }

    pub fn seek(&mut self, pos: Duration) {
        let Some(sink) = &self.sink else {
            return;
        };
        let _ = sink.try_seek(pos);
    }

    pub fn position_secs(&self) -> f32 {
        self.position().as_secs_f32()
    }

    pub fn duration_secs(&self) -> f32 {
        self.duration.as_secs_f32().max(0.001)
    }

    pub fn format_time(secs: f32) -> String {
        let total = secs.max(0.0) as u64;
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        if h > 0 {
            format!("{h:02}:{m:02}:{s:02}")
        } else {
            format!("{m:02}:{s:02}")
        }
    }
}

/// Ouvre le fichier : symphonia d'abord, sinon demux FFmpeg→WAV puis symphonia.
fn open_playable(path: &Path) -> Result<(SymphoniaPlaySource, &'static str), String> {
    match SymphoniaPlaySource::open(path) {
        Ok(src) => return Ok((src, "symphonia")),
        Err(e) => {
            player_debug_log(&format!("symphonia fail: {e}"));
            tracing::warn!(error = %e, path = %path.display(), "player.symphonia → fallback ffmpeg");
        }
    }

    let wav = demux_to_wav_cache(path)?;
    let src = SymphoniaPlaySource::open(&wav)
        .map_err(|e| format!("après demux FFmpeg: {e}"))?;
    Ok((src, "ffmpeg+wav"))
}

fn demux_to_wav_cache(path: &Path) -> Result<PathBuf, String> {
    let data = cs_core::data_dir().join("player_cache");
    std::fs::create_dir_all(&data).map_err(|e| e.to_string())?;

    let mtime = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");
    let key = format!(
        "{}_{:x}_{mtime}",
        sanitize_name(stem),
        simple_hash(&path.to_string_lossy())
    );
    let demux_wav = data.join(format!("{key}.wav"));

    if demux_wav.is_file() && is_riff_wave(&demux_wav) {
        player_debug_log(&format!("cache hit {}", demux_wav.display()));
        return Ok(demux_wav);
    }
    let _ = std::fs::remove_file(&demux_wav);

    let ffmpeg = resolve_ffmpeg_for_player()?;
    player_debug_log(&format!(
        "demux ffmpeg={} → {}",
        ffmpeg.display(),
        demux_wav.display()
    ));
    let cmd = cs_ffmpeg::build_m4a_to_wav_command(&ffmpeg, path, &demux_wav);
    cs_ffmpeg::run_command(&cmd).map_err(|e| format!("Démux audio: {e}"))?;
    if !is_riff_wave(&demux_wav) {
        let _ = std::fs::remove_file(&demux_wav);
        return Err("Démux audio: sortie WAV invalide".into());
    }
    Ok(demux_wav)
}

fn is_riff_wave(path: &Path) -> bool {
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let mut hdr = [0u8; 12];
    if f.read_exact(&mut hdr).is_err() {
        return false;
    }
    &hdr[0..4] == b"RIFF" && &hdr[8..12] == b"WAVE"
}

fn resolve_ffmpeg_for_player() -> Result<PathBuf, String> {
    if let Ok(ff) = cs_ffmpeg::resolve_ffmpeg(Some(&cs_core::data_dir())) {
        return Ok(ff);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for c in [
                dir.join("ffmpeg.exe"),
                dir.join("ffmpeg"),
                dir.join("vendor")
                    .join("ffmpeg")
                    .join("windows")
                    .join("ffmpeg.exe"),
            ] {
                if c.is_file() {
                    return Ok(c);
                }
            }
        }
    }
    Err("FFmpeg requis pour le repli lecture (introuvable)".into())
}

fn probe_duration_ffmpeg(path: &Path) -> Option<Duration> {
    let ff = cs_ffmpeg::resolve_ffmpeg(Some(&cs_core::data_dir())).ok()?;
    let secs = cs_ffmpeg::probe_duration_sec(&ff, path)?;
    if secs.is_finite() && secs > 0.0 {
        Some(Duration::from_secs_f64(secs))
    } else {
        None
    }
}

fn player_debug_log(msg: &str) {
    let path = cs_core::data_dir().join("player_debug.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(
            f,
            "[{}] {msg}",
            chrono_lite_now()
        );
    }
}

fn chrono_lite_now() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

fn sanitize_name(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect()
}

fn simple_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}
