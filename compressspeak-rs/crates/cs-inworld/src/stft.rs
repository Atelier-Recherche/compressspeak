//! Constantes audio partagées (réexport depuis le moteur realtime).

pub use crate::engine::{HOP, N_FFT, SR};

/// Anciennes constantes offline (8 s) — conservées pour compat API.
pub const CHUNK: usize = 8 * SR as usize;
pub const OVERLAP: usize = 2 * SR as usize;

pub fn window_starts(n: usize) -> Vec<usize> {
    if n <= CHUNK {
        return vec![0];
    }
    let mut starts = Vec::new();
    let step = CHUNK - OVERLAP;
    let mut s = 0;
    while s < n - CHUNK {
        starts.push(s);
        s += step;
    }
    starts.push(n - CHUNK);
    starts
}
