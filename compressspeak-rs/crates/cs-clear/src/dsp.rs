//! Frontend STFT / ERB DeepFilterNet3 (adapté de libDF / deep-filter-rt, MIT/Apache-2.0).

use itertools::izip;
use num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub const SR: usize = 48_000;
pub const FFT_SIZE: usize = 960;
pub const HOP: usize = 480;
pub const FREQ_BINS: usize = FFT_SIZE / 2 + 1; // 481
pub const NB_ERB: usize = 32;
pub const NB_DF: usize = 96;
pub const MIN_NB_FREQS: usize = 2;
pub const NORM_ALPHA: f32 = 0.99;
pub const CHUNK_FRAMES: usize = 200;

const MEAN_NORM_INIT: [f32; 2] = [-60., -90.];
const UNIT_NORM_INIT: [f32; 2] = [0.001, 0.0001];

fn freq2erb(freq_hz: f32) -> f32 {
    9.265 * (freq_hz / (24.7 * 9.265)).ln_1p()
}
fn erb2freq(n_erb: f32) -> f32 {
    24.7 * 9.265 * ((n_erb / 9.265).exp() - 1.)
}

pub fn erb_fb(sr: usize, fft_size: usize, nb_bands: usize, min_nb_freqs: usize) -> Vec<usize> {
    let nyq_freq = sr / 2;
    let freq_width = sr as f32 / fft_size as f32;
    let erb_low = freq2erb(0.);
    let erb_high = freq2erb(nyq_freq as f32);
    let mut erb = vec![0; nb_bands];
    let step = (erb_high - erb_low) / nb_bands as f32;
    let min_nb_freqs = min_nb_freqs as i32;
    let mut prev_freq = 0;
    let mut freq_over = 0;
    for i in 1..nb_bands + 1 {
        let f = erb2freq(erb_low + i as f32 * step);
        let fb = (f / freq_width).round() as usize;
        let mut nb_freqs = fb as i32 - prev_freq as i32 - freq_over;
        if nb_freqs < min_nb_freqs {
            freq_over = min_nb_freqs - nb_freqs;
            nb_freqs = min_nb_freqs;
        } else {
            freq_over = 0;
        }
        erb[i - 1] = nb_freqs as usize;
        prev_freq = fb;
    }
    erb[nb_bands - 1] += 1;
    let too_large = erb.iter().sum::<usize>() - (fft_size / 2 + 1);
    if too_large > 0 {
        erb[nb_bands - 1] -= too_large;
    }
    debug_assert_eq!(erb.iter().sum::<usize>(), fft_size / 2 + 1);
    erb
}

pub struct DfState {
    pub frame_size: usize,
    pub window_size: usize,
    pub freq_size: usize,
    fft_forward: Arc<dyn RealToComplex<f32>>,
    fft_inverse: Arc<dyn ComplexToReal<f32>>,
    window: Vec<f32>,
    wnorm: f32,
    erb: Vec<usize>,
    analysis_mem: Vec<f32>,
    analysis_scratch: Vec<Complex32>,
    analysis_buf: Vec<f32>,
    synthesis_mem: Vec<f32>,
    synthesis_scratch: Vec<Complex32>,
    synthesis_buf: Vec<f32>,
    synthesis_spec: Vec<Complex32>,
    mean_norm_state: Vec<f32>,
    unit_norm_state: Vec<f32>,
}

impl DfState {
    pub fn new() -> Self {
        let sr = SR;
        let fft_size = FFT_SIZE;
        let hop_size = HOP;
        let nb_bands = NB_ERB;
        let min_nb_freqs = MIN_NB_FREQS;
        let mut fft = RealFftPlanner::<f32>::new();
        let frame_size = hop_size;
        let window_size = fft_size;
        let window_size_h = fft_size / 2;
        let freq_size = fft_size / 2 + 1;
        let forward = fft.plan_fft_forward(fft_size);
        let backward = fft.plan_fft_inverse(fft_size);
        let analysis_mem = vec![0.; fft_size - frame_size];
        let synthesis_mem = vec![0.; fft_size - frame_size];
        let analysis_scratch = forward.make_scratch_vec();
        let synthesis_scratch = backward.make_scratch_vec();
        let analysis_buf = forward.make_input_vec();
        let synthesis_buf = backward.make_output_vec();
        let synthesis_spec = backward.make_input_vec();
        let erb = erb_fb(sr, fft_size, nb_bands, min_nb_freqs);
        let pi = std::f64::consts::PI;
        let mut window = vec![0.0; fft_size];
        for (i, w) in window.iter_mut().enumerate() {
            let sin = (0.5 * pi * (i as f64 + 0.5) / window_size_h as f64).sin();
            *w = (0.5 * pi * sin * sin).sin() as f32;
        }
        let wnorm = 1. / (window_size.pow(2) as f32 / (2 * frame_size) as f32);
        let mut s = Self {
            frame_size,
            window_size,
            freq_size,
            fft_forward: forward,
            fft_inverse: backward,
            window,
            wnorm,
            erb,
            analysis_mem,
            analysis_scratch,
            analysis_buf,
            synthesis_mem,
            synthesis_scratch,
            synthesis_buf,
            synthesis_spec,
            mean_norm_state: Vec::new(),
            unit_norm_state: Vec::new(),
        };
        s.init_norm_states(NB_DF);
        s
    }

    pub fn init_norm_states(&mut self, nb_df_freqs: usize) {
        let min = MEAN_NORM_INIT[0];
        let max = MEAN_NORM_INIT[1];
        let nb_erb = self.erb.len();
        let step = (max - min) / (nb_erb - 1) as f32;
        self.mean_norm_state = (0..nb_erb).map(|i| min + i as f32 * step).collect();
        let min = UNIT_NORM_INIT[0];
        let max = UNIT_NORM_INIT[1];
        let step = (max - min) / (nb_df_freqs - 1) as f32;
        self.unit_norm_state = (0..nb_df_freqs).map(|i| min + i as f32 * step).collect();
    }

    pub fn analysis(&mut self, input: &[f32], output: &mut [Complex32]) {
        debug_assert_eq!(input.len(), self.frame_size);
        debug_assert_eq!(output.len(), self.freq_size);
        let buf = &mut self.analysis_buf;
        let (buf_first, buf_second) = buf.split_at_mut(self.window_size - self.frame_size);
        let (window_first, window_second) = self.window.split_at(self.window_size - self.frame_size);
        let analysis_split = self.analysis_mem.len() - self.frame_size;
        for (&y, &w, x) in izip!(
            self.analysis_mem.iter(),
            window_first.iter(),
            buf_first.iter_mut(),
        ) {
            *x = y * w;
        }
        for ((&y, &w), x) in input
            .iter()
            .zip(window_second.iter())
            .zip(buf_second.iter_mut())
        {
            *x = y * w;
        }
        if analysis_split > 0 {
            self.analysis_mem.rotate_left(self.frame_size);
        }
        for (x, &y) in self.analysis_mem[analysis_split..].iter_mut().zip(input) {
            *x = y;
        }
        self.fft_forward
            .process_with_scratch(buf, output, &mut self.analysis_scratch)
            .expect("FFT forward");
        let norm = self.wnorm;
        for x in output.iter_mut() {
            *x *= norm;
        }
    }

    pub fn synthesis_from(&mut self, input: &[Complex32], output: &mut [f32]) {
        debug_assert_eq!(input.len(), self.freq_size);
        debug_assert_eq!(output.len(), self.frame_size);
        let mut spec = std::mem::take(&mut self.synthesis_spec);
        spec.copy_from_slice(input);
        let x = &mut self.synthesis_buf;
        let _ = self
            .fft_inverse
            .process_with_scratch(&mut spec, x, &mut self.synthesis_scratch);
        for (xi, &w) in x.iter_mut().zip(self.window.iter()) {
            *xi *= w;
        }
        let (x_first, x_second) = x.split_at(self.frame_size);
        for ((&xi, &mem), out) in x_first
            .iter()
            .zip(self.synthesis_mem.iter())
            .zip(output.iter_mut())
        {
            *out = xi + mem;
        }
        let split = self.synthesis_mem.len() - self.frame_size;
        if split > 0 {
            self.synthesis_mem.rotate_left(self.frame_size);
        }
        let (s_first, s_second) = self.synthesis_mem.split_at_mut(split);
        let (xs_first, xs_second) = x_second.split_at(split);
        for (&xi, mem) in xs_first.iter().zip(s_first.iter_mut()) {
            *mem += xi;
        }
        for (&xi, mem) in xs_second.iter().zip(s_second.iter_mut()) {
            *mem = xi;
        }
        self.synthesis_spec = spec;
    }

    pub fn feat_erb(&mut self, input: &[Complex32], alpha: f32, output: &mut [f32]) {
        compute_band_corr(output, input, input, &self.erb);
        for o in output.iter_mut() {
            *o = (*o + 1e-10).log10() * 10.;
        }
        for (x, s) in output.iter_mut().zip(self.mean_norm_state.iter_mut()) {
            *s = *x * (1. - alpha) + *s * alpha;
            *x -= *s;
            *x /= 40.;
        }
    }

    pub fn feat_cplx(&mut self, input: &[Complex32], alpha: f32, output: &mut [Complex32]) {
        output.copy_from_slice(input);
        for (x, s) in output.iter_mut().zip(self.unit_norm_state.iter_mut()) {
            *s = x.norm() * (1. - alpha) + *s * alpha;
            *x = if *s > 0. {
                *x / s.sqrt()
            } else {
                Complex32::new(0., 0.)
            };
        }
    }
}

fn compute_band_corr(out: &mut [f32], x: &[Complex32], p: &[Complex32], erb_fb: &[usize]) {
    out.fill(0.0);
    let mut bcsum = 0;
    for (&band_size, out_b) in erb_fb.iter().zip(out.iter_mut()) {
        let k = 1. / band_size as f32;
        for j in 0..band_size {
            let idx = bcsum + j;
            *out_b += (x[idx].re * p[idx].re + x[idx].im * p[idx].im) * k;
        }
        bcsum += band_size;
    }
}
