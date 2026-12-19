//! Inworld Voice Isolator **realtime** (causal streaming ONNX).
//! Port de moonbox-dev/voice-isolator-realtime-ONNX `fp16/pipeline.py`.

use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::{DynValue, Tensor, TensorRef};
use rustfft::{num_complex::Complex32, Fft, FftPlanner};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const SR: u32 = 48_000;
pub const N_FFT: usize = 2048;
pub const HOP: usize = 480;
pub const HALF: usize = N_FFT / 2;
pub const BINS: usize = N_FFT / 2 + 1; // 1025

const BANDS: usize = 46;
const HEADS: usize = 8;
const HEAD_DIM: usize = 64;
const INNER: usize = 1024;
const D_STATE: usize = 16;
const D_CONV: usize = 3;
const ATTENTION_BLOCKS: usize = 4;
const MAMBA_BLOCKS: usize = 3;
const WINDOW_FRAMES: usize = 600;
/// Crossfade = 1 bloc : (WINDOW - CROSSFADE) % BLOCK == 0 obligatoire (F fixe DirectML).
/// 100 casserait l’alignement avec BLOCK=200 et forcerait F=100 (RTF DirectML ≫ 1).
const CROSSFADE_FRAMES: usize = 200;
const CAPACITY: usize = WINDOW_FRAMES + CROSSFADE_FRAMES; // 800
const CORRECTION_BOUND: f32 = 0.5;
/// Frames par pas ONNX (fichier).
/// 200 (= 2 s) : aligne fenêtre 600 / crossfade 200, amort les appels DirectML,
/// et garde F constant (sinon RTF explose à chaque changement de shape).
const BLOCK_FRAMES: usize = 200;
/// look-ahead 20 ms = 2 frames → index 1 dans (0, 2, 4)
const LOOKAHEAD_FRAMES: i64 = 2;
const LOOKAHEAD_INDEX: i64 = 1;

static DML_DEAD: AtomicBool = AtomicBool::new(false);

fn environment() -> Result<&'static Arc<ort::environment::Environment>, String> {
    cs_ort::environment()
}

fn cpu_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

/// DirectML : trop de threads CPU autour du graphe GPU peut nuire (mesuré).
fn gpu_intra_threads() -> usize {
    2
}

pub fn is_dml_device_loss(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("887a0006")
        || e.contains("device_hung")
        || e.contains("device_removed")
        || e.contains("dml gpu")
        || e.contains("dxgi_error")
        || e.contains("ne répondra")
        || e.contains("gpu will not respond")
}

fn zeros_f32(shape: &[usize]) -> Result<DynValue, String> {
    let n: usize = shape.iter().product();
    let t = Tensor::from_array((shape.to_vec(), vec![0f32; n])).map_err(|e| e.to_string())?;
    Ok(t.into_dyn())
}

/// Copie un tenseur f32 en réutilisant `scratch` pour éviter une alloc intermédiaire.
fn clone_dyn_f32_reusing(v: &DynValue, scratch: &mut Vec<f32>) -> Result<DynValue, String> {
    let (shape, data) = v.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
    let shape: Vec<usize> = shape.iter().map(|d| *d as usize).collect();
    scratch.clear();
    scratch.extend_from_slice(data);
    let owned = std::mem::take(scratch);
    let t = Tensor::from_array((shape, owned)).map_err(|e| e.to_string())?;
    Ok(t.into_dyn())
}

fn periodic_hann() -> Vec<f32> {
    let n = N_FFT as f32;
    (0..N_FFT)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n).cos())
        .collect()
}

/// Correction complexe (changement spectral) — VoiceIsolatorNetwork.correction.
fn correction_frame(raw: &[f32], spec: Complex32) -> Complex32 {
    // raw: 4 floats
    let mask_re = 2.0 * raw[0].tanh();
    let mask_im = 2.0 * raw[1].tanh();
    let c0 = raw[2].tanh();
    let c1 = raw[3].tanh();
    let norm = (c0 * c0 + c1 * c1).sqrt().max(1.0);
    let bound = CORRECTION_BOUND * spec.norm();
    let res = Complex32::new(c0 / norm * bound, c1 / norm * bound);
    let mask = Complex32::new(mask_re, mask_im);
    spec * mask + res
}

struct Lane {
    attention: Vec<(DynValue, DynValue)>,
    mamba: Vec<(DynValue, DynValue)>,
    frames: i64,
}

impl Lane {
    fn new() -> Result<Self, String> {
        let mut attention = Vec::with_capacity(ATTENTION_BLOCKS);
        for _ in 0..ATTENTION_BLOCKS {
            attention.push((
                zeros_f32(&[BANDS, HEADS, CAPACITY, HEAD_DIM])?,
                zeros_f32(&[BANDS, HEADS, CAPACITY, HEAD_DIM])?,
            ));
        }
        let mut mamba = Vec::with_capacity(MAMBA_BLOCKS);
        for _ in 0..MAMBA_BLOCKS {
            mamba.push((
                zeros_f32(&[BANDS, INNER, D_CONV])?,
                zeros_f32(&[BANDS, INNER, D_STATE])?,
            ));
        }
        Ok(Self {
            attention,
            mamba,
            frames: 0,
        })
    }

    fn empty_attention() -> Result<Vec<(DynValue, DynValue)>, String> {
        let mut attention = Vec::with_capacity(ATTENTION_BLOCKS);
        for _ in 0..ATTENTION_BLOCKS {
            attention.push((
                zeros_f32(&[BANDS, HEADS, CAPACITY, HEAD_DIM])?,
                zeros_f32(&[BANDS, HEADS, CAPACITY, HEAD_DIM])?,
            ));
        }
        Ok(attention)
    }

    /// Seconde voie avant frontière : Mamba copié, attention réutilisée (past_len=0).
    fn second(
        &self,
        spare_attention: Option<Vec<(DynValue, DynValue)>>,
        spare_mamba: Option<Vec<(DynValue, DynValue)>>,
        scratch: &mut Vec<f32>,
    ) -> Result<Self, String> {
        // Libère les coquilles mamba de l'ancienne lane ; ORT exige des tenseurs
        // distincts (on ne peut pas muter en place les DynValue d'entrée).
        drop(spare_mamba);
        let mut mamba = Vec::with_capacity(MAMBA_BLOCKS);
        for i in 0..MAMBA_BLOCKS {
            mamba.push((
                clone_dyn_f32_reusing(&self.mamba[i].0, scratch)?,
                clone_dyn_f32_reusing(&self.mamba[i].1, scratch)?,
            ));
        }
        Ok(Self {
            attention: match spare_attention {
                Some(a) => a,
                None => Self::empty_attention()?,
            },
            mamba,
            frames: 0,
        })
    }
}

pub struct InworldSession {
    session: Session,
    fft: Arc<dyn Fft<f32>>,
    ifft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    pub backend: String,
    pub is_gpu: bool,
}

impl InworldSession {
    pub fn load(path: &Path) -> Result<Self, String> {
        #[cfg(windows)]
        {
            if !DML_DEAD.load(Ordering::Relaxed) {
                match Self::load_gpu(path) {
                    Ok(s) => return Ok(s),
                    Err(e) => {
                        tracing::warn!("Inworld DirectML indisponible ({e}) — repli CPU");
                    }
                }
            }
        }
        Self::load_cpu(path)
    }

    pub fn load_cpu_only(path: &Path) -> Result<Self, String> {
        DML_DEAD.store(true, Ordering::Relaxed);
        Self::load_cpu(path)
    }

    #[cfg(windows)]
    fn load_gpu(path: &Path) -> Result<Self, String> {
        use ort::ep::directml::{DeviceFilter, PerformancePreference};
        use ort::ep::DirectML;

        let env = environment()?;
        // F/C figés → DirectML pré-alloue et ne recompile pas le graphe à chaque pas.
        let session = Session::builder(env)
            .map_err(|e| e.to_string())?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| e.to_string())?
            .with_memory_pattern(true)
            .map_err(|e| e.to_string())?
            .with_dimension_override("F", BLOCK_FRAMES as i64)
            .map_err(|e| e.to_string())?
            .with_dimension_override("C", CAPACITY as i64)
            .map_err(|e| e.to_string())?
            .with_execution_providers([DirectML::default()
                .with_device_filter(DeviceFilter::Gpu)
                .with_performance_preference(PerformancePreference::HighPerformance)
                .build()])
            .map_err(|e| e.to_string())?
            .with_intra_threads(gpu_intra_threads())
            .map_err(|e| e.to_string())?
            .commit_from_file(path)
            .map_err(|e| format!("ONNX GPU {}: {e}", path.display()))?;

        let n = gpu_intra_threads();
        Self::from_session(session, format!("GPU DirectML ({n} threads)"), true)
    }

    fn load_cpu(path: &Path) -> Result<Self, String> {
        let n = cpu_threads();
        let env = environment()?;
        let session = Session::builder(env)
            .map_err(|e| e.to_string())?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| e.to_string())?
            .with_intra_threads(n)
            .map_err(|e| e.to_string())?
            .commit_from_file(path)
            .map_err(|e| format!("ONNX CPU {}: {e}", path.display()))?;

        Self::from_session(session, format!("CPU ({n} threads)"), false)
    }

    fn from_session(session: Session, backend: String, is_gpu: bool) -> Result<Self, String> {
        let mut planner = FftPlanner::<f32>::new();
        Ok(Self {
            session,
            fft: planner.plan_fft_forward(N_FFT),
            ifft: planner.plan_fft_inverse(N_FFT),
            window: periodic_hann(),
            backend,
            is_gpu,
        })
    }

    fn step(&mut self, lane: &mut Lane, spectra: &[Complex32]) -> Result<Vec<f32>, String> {
        // spectra = [F × BINS] complexes, pas F tout seul
        if !spectra.len().is_multiple_of(BINS) {
            return Err(format!(
                "spectra len {} non multiple de {BINS}",
                spectra.len()
            ));
        }
        let f = spectra.len() / BINS;
        if f == 0 {
            return Ok(Vec::new());
        }
        if lane.frames + f as i64 > CAPACITY as i64 {
            return Err(format!(
                "lane cache dépassé ({}+{f} > {CAPACITY})",
                lane.frames
            ));
        }

        // spec [1, 1025, F, 2] — layout moonbox (bins, frames)
        let mut spec = vec![0f32; BINS * f * 2];
        for t in 0..f {
            for k in 0..BINS {
                let c = spectra[t * BINS + k];
                let base = (k * f + t) * 2;
                spec[base] = c.re;
                spec[base + 1] = c.im;
            }
        }

        let spec_t = TensorRef::from_array_view(([1usize, BINS, f, 2], spec.as_slice()))
            .map_err(|e| e.to_string())?;
        let la = [LOOKAHEAD_INDEX];
        let la_t = TensorRef::from_array_view(([1usize], la.as_slice())).map_err(|e| e.to_string())?;
        let pl = [lane.frames];
        let pl_t = TensorRef::from_array_view(([1usize], pl.as_slice())).map_err(|e| e.to_string())?;

        let mut outputs = self
            .session
            .run(ort::inputs![
                "spec" => spec_t,
                "lookahead_index" => la_t,
                "past_len" => pl_t,
                "past_key.0" => &lane.attention[0].0,
                "past_value.0" => &lane.attention[0].1,
                "past_key.1" => &lane.attention[1].0,
                "past_value.1" => &lane.attention[1].1,
                "past_key.2" => &lane.attention[2].0,
                "past_value.2" => &lane.attention[2].1,
                "past_key.3" => &lane.attention[3].0,
                "past_value.3" => &lane.attention[3].1,
                "conv_state.0" => &lane.mamba[0].0,
                "ssm_state.0" => &lane.mamba[0].1,
                "conv_state.1" => &lane.mamba[1].0,
                "ssm_state.1" => &lane.mamba[1].1,
                "conv_state.2" => &lane.mamba[2].0,
                "ssm_state.2" => &lane.mamba[2].1,
            ])
            .map_err(|e| e.to_string())?;

        let raw_v = outputs
            .remove("raw")
            .ok_or_else(|| "sortie raw absente".to_string())?;
        let (raw_shape, raw_data) = raw_v.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        // raw [1, 1025, F, 4] → per-frame [F, 1025, 4] as flat F*1025*4
        let mut raw_out = vec![0f32; f * BINS * 4];
        // layout from model: likely [1, 1025, F, 4] or transposed dims
        let dims: Vec<usize> = raw_shape.iter().map(|d| *d as usize).collect();
        if dims.len() != 4 {
            return Err(format!("raw shape inattendue: {dims:?}"));
        }
        // Normalize to [F, BINS, 4]
        // Common: [1, 1025, F, 4]
        if dims[1] == BINS && dims[2] == f && dims[3] == 4 {
            for t in 0..f {
                for k in 0..BINS {
                    for c in 0..4 {
                        raw_out[(t * BINS + k) * 4 + c] =
                            raw_data[((k * f + t) * 4) + c];
                    }
                }
            }
        } else if dims[1] == f && dims[2] == BINS && dims[3] == 4 {
            let n = raw_out.len();
            raw_out.copy_from_slice(&raw_data[..n]);
        } else if dims[1] == f && dims[2] == BINS {
            let n = raw_out.len();
            raw_out.copy_from_slice(&raw_data[..n]);
        } else {
            return Err(format!("raw shape non gérée: {dims:?}"));
        }

        for i in 0..ATTENTION_BLOCKS {
            let k = outputs
                .remove(format!("present_key.{i}"))
                .ok_or_else(|| format!("present_key.{i} absent"))?;
            let v = outputs
                .remove(format!("present_value.{i}"))
                .ok_or_else(|| format!("present_value.{i} absent"))?;
            lane.attention[i] = (k, v);
        }
        for j in 0..MAMBA_BLOCKS {
            let c = outputs
                .remove(format!("conv_state_out.{j}"))
                .ok_or_else(|| format!("conv_state_out.{j} absent"))?;
            let s = outputs
                .remove(format!("ssm_state_out.{j}"))
                .ok_or_else(|| format!("ssm_state_out.{j} absent"))?;
            lane.mamba[j] = (c, s);
        }
        lane.frames += f as i64;
        Ok(raw_out)
    }

    /// Isolate mono i16 @ 48 kHz → f32 same length (streaming realtime).
    pub fn isolate_i16_with_progress<P>(
        &mut self,
        audio: &[i16],
        mut on_progress: P,
    ) -> Result<Vec<f32>, String>
    where
        P: FnMut(usize, usize),
    {
        if audio.is_empty() {
            return Ok(Vec::new());
        }
        let mut samples: Vec<f32> = audio.iter().map(|&s| s as f32 / 32768.0).collect();
        let total = samples.len();
        // Pad silence pour que le nombre de frames STFT soit multiple de BLOCK_FRAMES
        // → F toujours identique (critique pour DirectML).
        let frame_hop_samples = HOP;
        let n_frames_raw = total / frame_hop_samples + 2;
        let n_frames_pad = n_frames_raw.div_ceil(BLOCK_FRAMES) * BLOCK_FRAMES;
        let need_samples = n_frames_pad * frame_hop_samples + N_FFT;
        if samples.len() < need_samples {
            samples.resize(need_samples, 0.0);
        }
        let mut stream = Stream::new(self)?;
        let mut out = Vec::with_capacity(samples.len());
        // Pousser par blocs ≈ BLOCK_FRAMES (2 s) pour matcher le pas ONNX
        let push_n = BLOCK_FRAMES * HOP;
        let chunks = (samples.len() + push_n - 1) / push_n;
        for (ci, chunk) in samples.chunks(push_n).enumerate() {
            let piece = stream.push(chunk)?;
            out.extend_from_slice(&piece);
            on_progress(ci + 1, chunks.max(1));
        }
        out.extend_from_slice(&stream.flush()?);
        out.truncate(total);
        if out.len() < total {
            out.resize(total, 0.0);
        }
        on_progress(chunks.max(1), chunks.max(1));
        Ok(out)
    }
}

struct Stream<'a> {
    iso: &'a mut InworldSession,
    block: usize,
    window: usize,
    crossfade: usize,
    lookahead: usize,
    lane: Lane,
    lane_b: Option<Lane>,
    /// Attention + mamba de l'ancienne lane — réalloc évitée au prochain crossfade.
    spare_attention: Option<Vec<(DynValue, DynValue)>>,
    spare_mamba: Option<Vec<(DynValue, DynValue)>>,
    clone_scratch: Vec<f32>,
    audio: Vec<f32>,
    audio_base: usize,
    frames: usize,
    emitted: usize,
    raw: Vec<f32>,      // pending raw frames flat [n_pending * BINS * 4]
    spectra: Vec<Complex32>, // pending spectra [n_pending * BINS]
    pending_base: usize,
    ola: Vec<f32>,
    env: Vec<f32>,
    ola_base: usize,
    released: usize,
    closed: bool,
}

impl<'a> Stream<'a> {
    fn new(iso: &'a mut InworldSession) -> Result<Self, String> {
        Ok(Self {
            iso,
            block: BLOCK_FRAMES,
            window: WINDOW_FRAMES,
            crossfade: CROSSFADE_FRAMES,
            lookahead: LOOKAHEAD_FRAMES as usize,
            lane: Lane::new()?,
            lane_b: None,
            spare_attention: None,
            spare_mamba: None,
            clone_scratch: Vec::new(),
            audio: Vec::new(),
            audio_base: 0,
            frames: 0,
            emitted: 0,
            raw: Vec::new(),
            spectra: Vec::new(),
            pending_base: 0,
            ola: vec![0f32; N_FFT],
            env: vec![0f32; N_FFT],
            ola_base: 0,
            released: 0,
            closed: false,
        })
    }

    fn analyze(&self, first: usize, count: usize) -> Vec<Complex32> {
        let start = first as isize * HOP as isize - HALF as isize;
        let stop = (first + count - 1) as isize * HOP as isize - HALF as isize + N_FFT as isize;
        let total = self.audio_base + self.audio.len();
        let lo = start.max(self.audio_base as isize).min(total as isize);
        let hi = stop.min(total as isize).max(lo);
        let mut seg = vec![0f32; (stop - start) as usize];
        if hi > lo {
            let src = &self.audio[(lo as usize - self.audio_base)..(hi as usize - self.audio_base)];
            let dst_off = (lo - start) as usize;
            seg[dst_off..dst_off + src.len()].copy_from_slice(src);
        }

        let mut out = vec![Complex32::new(0.0, 0.0); count * BINS];
        let mut buf = vec![Complex32::new(0.0, 0.0); N_FFT];
        for t in 0..count {
            for n in 0..N_FFT {
                let idx = t * HOP + n;
                buf[n] = Complex32::new(seg[idx] * self.iso.window[n], 0.0);
            }
            self.iso.fft.process(&mut buf);
            for k in 0..BINS {
                out[t * BINS + k] = buf[k];
            }
        }
        out
    }

    fn run_net(&mut self, spectra: &[Complex32]) -> Result<Vec<f32>, String> {
        let frames = spectra.len() / BINS;
        let first = self.frames % self.window;
        let crossfade_start = self.window - self.crossfade;

        if first >= crossfade_start && self.lane_b.is_none() {
            let attn = self.spare_attention.take();
            let mamba = self.spare_mamba.take();
            self.lane_b = Some(self.lane.second(attn, mamba, &mut self.clone_scratch)?);
        }

        if first < crossfade_start {
            return self.iso.step(&mut self.lane, spectra);
        }

        let raw = self.iso.step(&mut self.lane, spectra)?;
        let raw_b = {
            let lane_b = self.lane_b.as_mut().unwrap();
            self.iso.step(lane_b, spectra)?
        };

        let mut blended = raw.clone();
        for t in 0..frames {
            let w = ((first + t) as f32 - crossfade_start as f32 + 1.0) / self.crossfade as f32;
            let w = w.clamp(0.0, 1.0);
            for i in 0..BINS * 4 {
                let idx = t * BINS * 4 + i;
                blended[idx] = raw[idx] * (1.0 - w) + raw_b[idx] * w;
            }
        }

        if first + frames == self.window {
            // swap lanes : récupère attention + mamba de l'ancienne pour le prochain fork
            let old = std::mem::replace(&mut self.lane, self.lane_b.take().unwrap());
            self.spare_attention = Some(old.attention);
            self.spare_mamba = Some(old.mamba);
        }
        Ok(blended)
    }

    fn grow_ola(&mut self, needed: usize) {
        if needed > self.ola.len() {
            self.ola.resize(needed, 0.0);
            self.env.resize(needed, 0.0);
        }
    }

    fn synthesize(&mut self, first: usize, count: usize, sources: &[usize]) -> Result<(), String> {
        // sources[k] indexes absolute frame for raw; spectra from first..
        let mut frames_td = vec![0f32; count * N_FFT];
        for (k, &src) in sources.iter().enumerate() {
            let raw_i = src - self.pending_base;
            let spec_i = first + k - self.pending_base;
            let raw = &self.raw[raw_i * BINS * 4..(raw_i + 1) * BINS * 4];
            let mut buf = vec![Complex32::new(0.0, 0.0); N_FFT];
            for b in 0..BINS {
                let spec = self.spectra[spec_i * BINS + b];
                let r = &raw[b * 4..b * 4 + 4];
                let change = correction_frame(r, spec);
                buf[b] = change;
            }
            for b in BINS..N_FFT {
                buf[b] = buf[N_FFT - b].conj();
            }
            // Nyquist/DC imag = 0 already from correction on those bins if needed
            buf[0].im = 0.0;
            if N_FFT % 2 == 0 {
                buf[BINS - 1].im = 0.0;
            }
            self.iso.ifft.process(&mut buf);
            let scale = 1.0 / N_FFT as f32;
            for n in 0..N_FFT {
                frames_td[k * N_FFT + n] = buf[n].re * scale * self.iso.window[n];
            }
        }

        let start = first * HOP - self.ola_base;
        self.grow_ola(start + (count - 1) * HOP + N_FFT);
        for k in 0..count {
            let at = start + k * HOP;
            for n in 0..N_FFT {
                let w = self.iso.window[n];
                self.ola[at + n] += frames_td[k * N_FFT + n];
                self.env[at + n] += w * w;
            }
        }
        self.emitted = first + count;
        Ok(())
    }

    fn trim(&mut self) {
        let drop = self.emitted - self.pending_base;
        if drop > 0 {
            self.raw.drain(0..drop * BINS * 4);
            self.spectra.drain(0..drop * BINS);
            self.pending_base = self.emitted;
        }
        let keep_from = self.released.saturating_sub(self.ola_base);
        if keep_from > 0 {
            if keep_from <= self.ola.len() {
                self.ola.drain(0..keep_from);
                self.env.drain(0..keep_from);
            } else {
                self.ola.clear();
                self.env.clear();
            }
            self.ola_base = self.released;
        }
        let needed_from = self
            .released
            .min(self.frames.saturating_mul(HOP).saturating_sub(HALF));
        if needed_from > self.audio_base {
            let d = needed_from - self.audio_base;
            if d < self.audio.len() {
                self.audio.drain(0..d);
            } else {
                self.audio.clear();
            }
            self.audio_base = needed_from;
        }
    }

    fn advance(&mut self, limit: usize) -> Result<(), String> {
        // Toujours exactement BLOCK_FRAMES (F fixe DirectML). Pas de pas partiels.
        while self.frames + self.block <= limit {
            let count = self.block;
            let spectra = self.analyze(self.frames, count);
            let raw = self.run_net(&spectra)?;
            self.raw.extend_from_slice(&raw);
            self.spectra.extend_from_slice(&spectra);
            self.frames += count;

            let n_synth = self.frames.saturating_sub(self.lookahead + self.emitted);
            if n_synth > 0 {
                let sources: Vec<usize> = (self.emitted + self.lookahead
                    ..self.emitted + self.lookahead + n_synth)
                    .collect();
                self.synthesize(self.emitted, n_synth, &sources)?;
            }
            self.trim();
        }
        Ok(())
    }

    fn release(&mut self, upto: usize) -> Vec<f32> {
        let total = self.audio_base + self.audio.len();
        let start = self.released;
        let stop = upto.min(total);
        if stop <= start {
            return Vec::new();
        }
        let off = HALF as isize - self.ola_base as isize;
        let mut out = vec![0f32; stop - start];
        for i in start..stop {
            let oi = (i as isize + off) as usize;
            let delta = if oi < self.ola.len() {
                self.ola[oi] / self.env[oi].max(1e-11)
            } else {
                0.0
            };
            let dry = self.audio[i - self.audio_base];
            out[i - start] = dry + delta;
        }
        self.released = stop;
        out
    }

    fn push(&mut self, samples: &[f32]) -> Result<Vec<f32>, String> {
        if self.closed {
            return Err("stream flushed".into());
        }
        self.audio.extend_from_slice(samples);
        let total = self.audio_base + self.audio.len();
        let limit = total.saturating_sub(HALF) / HOP + 1;
        self.advance(limit)?;
        // emitted=0 → ne pas faire `0 * HOP - HALF` (underflow usize en release).
        let out = match (self.emitted * HOP).checked_sub(HALF) {
            Some(upto) => self.release(upto),
            None => Vec::new(),
        };
        self.trim();
        Ok(out)
    }

    fn flush(&mut self) -> Result<Vec<f32>, String> {
        if self.closed {
            return Ok(Vec::new());
        }
        self.closed = true;
        let audio_end = self.audio_base + self.audio.len();
        let mut limit = audio_end / HOP + 1;
        limit = limit.div_ceil(self.block) * self.block;
        let need = limit * HOP + HALF;
        if audio_end < need {
            self.audio.resize(self.audio.len() + (need - audio_end), 0.0);
        }
        self.advance(limit)?;
        let last = self.frames.saturating_sub(1);
        while self.emitted < self.frames {
            let i = self.emitted;
            let src = (i + self.lookahead).min(last);
            self.synthesize(i, 1, &[src])?;
        }
        Ok(self.release(audio_end))
    }
}
