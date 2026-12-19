//! Session ONNX Clear + boucle d’enhancement par chunks de 200 frames.

use crate::dsp::{DfState, CHUNK_FRAMES, FREQ_BINS, HOP, NB_DF, NB_ERB, NORM_ALPHA};
use num_complex::Complex32;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::TensorRef;
use std::path::Path;

pub struct ClearSession {
    session: Session,
    pub backend: String,
}

fn cpu_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
}

impl ClearSession {
    pub fn load(path: &Path) -> Result<Self, String> {
        #[cfg(windows)]
        {
            match Self::load_gpu(path) {
                Ok(s) => return Ok(s),
                Err(e) => tracing::warn!("Clear DirectML indisponible ({e}) — CPU"),
            }
        }
        Self::load_cpu(path)
    }

    #[cfg(windows)]
    fn load_gpu(path: &Path) -> Result<Self, String> {
        use ort::ep::directml::{DeviceFilter, PerformancePreference};
        use ort::ep::DirectML;

        let env = cs_ort::environment()?;
        let session = Session::builder(env)
            .map_err(|e| e.to_string())?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| e.to_string())?
            .with_memory_pattern(true)
            .map_err(|e| e.to_string())?
            .with_execution_providers([DirectML::default()
                .with_device_filter(DeviceFilter::Gpu)
                .with_performance_preference(PerformancePreference::HighPerformance)
                .build()])
            .map_err(|e| e.to_string())?
            .with_intra_threads(2)
            .map_err(|e| e.to_string())?
            .commit_from_file(path)
            .map_err(|e| format!("ONNX GPU {}: {e}", path.display()))?;
        Ok(Self {
            session,
            backend: "GPU DirectML".into(),
        })
    }

    fn load_cpu(path: &Path) -> Result<Self, String> {
        let n = cpu_threads();
        let env = cs_ort::environment()?;
        let session = Session::builder(env)
            .map_err(|e| e.to_string())?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|e| e.to_string())?
            .with_intra_threads(n)
            .map_err(|e| e.to_string())?
            .commit_from_file(path)
            .map_err(|e| format!("ONNX CPU {}: {e}", path.display()))?;
        Ok(Self {
            session,
            backend: format!("CPU ({n} threads)"),
        })
    }

    fn run_chunk(
        &mut self,
        spec: &[f32],
        feat_erb: &[f32],
        feat_spec: &[f32],
        out: &mut [f32],
    ) -> Result<(), String> {
        let t = CHUNK_FRAMES;
        let spec_t =
            TensorRef::from_array_view(([1usize, 1, t, FREQ_BINS, 2], spec)).map_err(|e| e.to_string())?;
        let erb_t =
            TensorRef::from_array_view(([1usize, 1, t, NB_ERB], feat_erb)).map_err(|e| e.to_string())?;
        let fsp_t = TensorRef::from_array_view(([1usize, 1, t, NB_DF, 2], feat_spec))
            .map_err(|e| e.to_string())?;

        let outputs = self
            .session
            .run(ort::inputs![
                "spec" => spec_t,
                "feat_erb" => erb_t,
                "feat_spec" => fsp_t,
            ])
            .map_err(|e| e.to_string())?;

        let out_val = outputs
            .get("spec_enhanced")
            .ok_or_else(|| "sortie 'spec_enhanced' absente".to_string())?;
        let (_, slice) = out_val
            .try_extract_tensor::<f32>()
            .map_err(|e| e.to_string())?;
        if slice.len() != out.len() {
            return Err(format!(
                "spec_enhanced len {} != expected {}",
                slice.len(),
                out.len()
            ));
        }
        out.copy_from_slice(slice);
        Ok(())
    }
}

/// Délai algo DeepFilterNet3 : STFT (fft−hop) + look-ahead 2 frames.
/// Sans compensation, le contenu est décalé et la fin est tronquée.
const LOOKAHEAD_FRAMES: usize = 2;
fn algorithmic_delay_samples() -> usize {
    crate::dsp::FFT_SIZE - HOP + LOOKAHEAD_FRAMES * HOP // 1440 @ 48 kHz = 30 ms
}

/// Enhance mono f32 @ 48 kHz → same-length mono (aligné temporellement).
pub fn enhance_mono_with_progress<P>(
    samples: &[f32],
    session: &mut ClearSession,
    strength: f32,
    mut on_progress: P,
) -> Result<Vec<f32>, String>
where
    P: FnMut(usize, usize),
{
    let strength = strength.clamp(0.0, 1.0);
    let mut state = DfState::new();
    let hop = HOP;
    let delay = algorithmic_delay_samples();
    // Assez de hops pour couvrir audio + délai (flush silence), aligné sur CHUNK_FRAMES.
    let n_frames_needed = (samples.len() + delay).div_ceil(hop).max(1);
    let n_pad = n_frames_needed.div_ceil(CHUNK_FRAMES) * CHUNK_FRAMES;
    let need_samples = n_pad * hop;
    let mut input = samples.to_vec();
    if input.len() < need_samples {
        input.resize(need_samples, 0.0);
    }

    let mut spec_chunk = vec![0f32; CHUNK_FRAMES * FREQ_BINS * 2];
    let mut erb_chunk = vec![0f32; CHUNK_FRAMES * NB_ERB];
    let mut fsp_chunk = vec![0f32; CHUNK_FRAMES * NB_DF * 2];
    let mut enh_chunk = vec![0f32; CHUNK_FRAMES * FREQ_BINS * 2];
    let mut frame_spec = vec![Complex32::new(0., 0.); FREQ_BINS];
    let mut frame_erb = vec![0f32; NB_ERB];
    let mut frame_cplx = vec![Complex32::new(0., 0.); NB_DF];
    let mut hop_out = vec![0f32; hop];
    let mut wet = Vec::with_capacity(need_samples + hop);

    let chunks = n_pad / CHUNK_FRAMES;
    for c in 0..chunks {
        for t in 0..CHUNK_FRAMES {
            let frame_i = c * CHUNK_FRAMES + t;
            let start = frame_i * hop;
            let hop_in = &input[start..start + hop];
            state.analysis(hop_in, &mut frame_spec);
            state.feat_erb(&frame_spec, NORM_ALPHA, &mut frame_erb);
            state.feat_cplx(&frame_spec[..NB_DF], NORM_ALPHA, &mut frame_cplx);

            let so = t * FREQ_BINS * 2;
            for (k, bin) in frame_spec.iter().enumerate() {
                spec_chunk[so + k * 2] = bin.re;
                spec_chunk[so + k * 2 + 1] = bin.im;
            }
            erb_chunk[t * NB_ERB..(t + 1) * NB_ERB].copy_from_slice(&frame_erb);
            let fo = t * NB_DF * 2;
            for (k, bin) in frame_cplx.iter().enumerate() {
                fsp_chunk[fo + k * 2] = bin.re;
                fsp_chunk[fo + k * 2 + 1] = bin.im;
            }
        }

        session.run_chunk(&spec_chunk, &erb_chunk, &fsp_chunk, &mut enh_chunk)?;

        for t in 0..CHUNK_FRAMES {
            let so = t * FREQ_BINS * 2;
            for k in 0..FREQ_BINS {
                frame_spec[k] = Complex32::new(enh_chunk[so + k * 2], enh_chunk[so + k * 2 + 1]);
            }
            state.synthesis_from(&frame_spec, &mut hop_out);
            wet.extend_from_slice(&hop_out);
        }
        on_progress(c + 1, chunks);
    }

    // Aligne sur l’entrée : jette le préfixe de délai, garde exactement samples.len().
    let mut aligned = if wet.len() > delay {
        let end = (delay + samples.len()).min(wet.len());
        wet[delay..end].to_vec()
    } else {
        wet
    };
    aligned.resize(samples.len(), 0.0);

    if (strength - 1.0).abs() < 1e-3 {
        return Ok(aligned);
    }
    let mut out = samples.to_vec();
    for (d, w) in out.iter_mut().zip(aligned.iter()) {
        *d = *d * (1.0 - strength) + *w * strength;
    }
    Ok(out)
}
