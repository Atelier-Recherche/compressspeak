//! Source audio rodio basée sur symphonia, avec `File` comme `MediaSource`
//! (byte_len renseigné) — évite le panic rodio 0.20 sur ISO MP4 / M4A.

use std::fs::File;
use std::path::Path;
use std::time::Duration;

use rodio::Source;
use symphonia::core::audio::{AudioBufferRef, SampleBuffer, SignalSpec};
use symphonia::core::codecs::{Decoder, DecoderOptions, CODEC_TYPE_NULL};
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::{Time, TimeBase};
use symphonia::default::{get_codecs, get_probe};

const MAX_DECODE_RETRIES: usize = 3;

pub struct SymphoniaPlaySource {
    decoder: Box<dyn Decoder>,
    format: Box<dyn FormatReader>,
    track_id: u32,
    current_frame_offset: usize,
    buffer: SampleBuffer<i16>,
    spec: SignalSpec,
    total_duration: Option<Duration>,
}

impl SymphoniaPlaySource {
    pub fn open(path: &Path) -> Result<Self, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        // File impl MediaSource avec byte_len — requis pour isomp4.
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let probed = get_probe()
            .format(
                &hint,
                mss,
                &FormatOptions {
                    enable_gapless: true,
                    ..Default::default()
                },
                &MetadataOptions::default(),
            )
            .map_err(|e| format!("format audio: {e}"))?;

        let mut format = probed.format;

        // Ne pas prendre la 1re piste non-NULL : sur MP4 c'est souvent la vidéo (H.264)
        // → "unsupported codec". On privilégie sample_rate / channels, sinon le 1er
        // codec réellement instanciable.
        let (track_id, mut decoder, total_duration) = pick_audio_decoder(format.as_ref())?;

        let mut decode_errors = 0usize;
        let decoded = loop {
            let packet = match format.next_packet() {
                Ok(p) => p,
                Err(SymphoniaError::IoError(_)) => {
                    return Err("fichier audio vide ou illisible".into());
                }
                Err(e) => return Err(format!("lecture paquet: {e}")),
            };
            if packet.track_id() != track_id {
                continue;
            }
            match decoder.decode(&packet) {
                Ok(d) => break d,
                Err(SymphoniaError::DecodeError(_)) => {
                    decode_errors += 1;
                    if decode_errors > MAX_DECODE_RETRIES {
                        return Err("décodage audio impossible".into());
                    }
                }
                Err(e) => return Err(format!("décodage: {e}")),
            }
        };

        let spec = *decoded.spec();
        let buffer = sample_buffer(decoded, &spec);

        Ok(Self {
            decoder,
            format,
            track_id,
            current_frame_offset: 0,
            buffer,
            spec,
            total_duration,
        })
    }

    pub fn duration(&self) -> Option<Duration> {
        self.total_duration
    }
}

fn pick_audio_decoder(
    format: &dyn FormatReader,
) -> Result<(u32, Box<dyn Decoder>, Option<Duration>), String> {
    let opts = DecoderOptions::default();
    let codecs = get_codecs();
    let tracks = format.tracks();
    if tracks.is_empty() {
        return Err("aucune piste dans le conteneur".into());
    }

    let mut diag = Vec::new();

    let try_make = |t: &symphonia::core::formats::Track| -> Result<Box<dyn Decoder>, String> {
        codecs
            .make(&t.codec_params, &opts)
            .map_err(|e| e.to_string())
    };

    // 1) Pistes qui ressemblent à de l'audio (sr / channels)
    for t in tracks {
        if t.codec_params.codec == CODEC_TYPE_NULL {
            continue;
        }
        let looks_audio =
            t.codec_params.sample_rate.is_some() || t.codec_params.channels.is_some();
        if !looks_audio {
            continue;
        }
        match try_make(t) {
            Ok(dec) => {
                return Ok((
                    t.id,
                    dec,
                    duration_from_params(t.codec_params.time_base, t.codec_params.n_frames),
                ));
            }
            Err(e) => diag.push(format!("id={} codec={:?} audio-like: {e}", t.id, t.codec_params.codec)),
        }
    }

    // 2) Fallback : toute piste instanciable
    for t in tracks {
        if t.codec_params.codec == CODEC_TYPE_NULL {
            continue;
        }
        match try_make(t) {
            Ok(dec) => {
                return Ok((
                    t.id,
                    dec,
                    duration_from_params(t.codec_params.time_base, t.codec_params.n_frames),
                ));
            }
            Err(e) => diag.push(format!("id={} codec={:?}: {e}", t.id, t.codec_params.codec)),
        }
    }

    Err(format!(
        "aucune piste audio décodable ({} pistes): {}",
        tracks.len(),
        diag.join(" | ")
    ))
}

fn duration_from_params(tb: Option<TimeBase>, n_frames: Option<u64>) -> Option<Duration> {
    let (base, frames) = tb.zip(n_frames)?;
    let Time { seconds, frac } = base.calc_time(frames);
    let secs = seconds as f64 + frac;
    if secs.is_finite() && secs > 0.0 {
        Some(Duration::from_secs_f64(secs))
    } else {
        None
    }
}

fn sample_buffer(decoded: AudioBufferRef<'_>, spec: &SignalSpec) -> SampleBuffer<i16> {
    let mut buffer = SampleBuffer::<i16>::new(decoded.capacity() as u64, *spec);
    buffer.copy_interleaved_ref(decoded);
    buffer
}

impl Iterator for SymphoniaPlaySource {
    type Item = i16;

    fn next(&mut self) -> Option<i16> {
        if self.current_frame_offset >= self.buffer.len() {
            let packet = loop {
                let p = self.format.next_packet().ok()?;
                if p.track_id() == self.track_id {
                    break p;
                }
            };
            let mut decoded = self.decoder.decode(&packet);
            for _ in 0..MAX_DECODE_RETRIES {
                if decoded.is_err() {
                    let packet = loop {
                        let p = self.format.next_packet().ok()?;
                        if p.track_id() == self.track_id {
                            break p;
                        }
                    };
                    decoded = self.decoder.decode(&packet);
                }
            }
            let decoded = decoded.ok()?;
            decoded.spec().clone_into(&mut self.spec);
            self.buffer = sample_buffer(decoded, &self.spec);
            self.current_frame_offset = 0;
        }
        let sample = *self.buffer.samples().get(self.current_frame_offset)?;
        self.current_frame_offset += 1;
        Some(sample)
    }
}

impl Source for SymphoniaPlaySource {
    fn current_frame_len(&self) -> Option<usize> {
        Some(self.buffer.samples().len().saturating_sub(self.current_frame_offset))
    }

    fn channels(&self) -> u16 {
        self.spec.channels.count() as u16
    }

    fn sample_rate(&self) -> u32 {
        self.spec.rate
    }

    /// Ne jamais utiliser la formule rodio `Duration::new(secs, (1/frac) as u32)` (panic).
    fn total_duration(&self) -> Option<Duration> {
        self.total_duration
    }

    fn try_seek(&mut self, pos: Duration) -> Result<(), rodio::source::SeekError> {
        let time: Time = pos.as_secs_f64().into();
        let seek_res = self
            .format
            .seek(
                SeekMode::Accurate,
                SeekTo::Time {
                    time,
                    track_id: Some(self.track_id),
                },
            )
            .map_err(seek_other)?;

        let mut samples_to_pass = seek_res.required_ts.saturating_sub(seek_res.actual_ts);
        let packet = loop {
            let candidate = self.format.next_packet().map_err(seek_other)?;
            if candidate.track_id() != self.track_id {
                continue;
            }
            if candidate.dur() > samples_to_pass {
                break candidate;
            }
            samples_to_pass -= candidate.dur();
        };

        let mut decoded = self.decoder.decode(&packet);
        for _ in 0..MAX_DECODE_RETRIES {
            if decoded.is_err() {
                let packet = loop {
                    let p = self.format.next_packet().map_err(seek_other)?;
                    if p.track_id() == self.track_id {
                        break p;
                    }
                };
                decoded = self.decoder.decode(&packet);
            }
        }
        let decoded = decoded.map_err(seek_other)?;
        decoded.spec().clone_into(&mut self.spec);
        self.buffer = sample_buffer(decoded, &self.spec);
        self.current_frame_offset = samples_to_pass as usize * self.channels() as usize;
        Ok(())
    }
}

fn seek_other(e: impl std::fmt::Display) -> rodio::source::SeekError {
    rodio::source::SeekError::Other(Box::new(std::io::Error::other(e.to_string())))
}
