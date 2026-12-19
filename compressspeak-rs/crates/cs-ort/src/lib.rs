//! Un seul [`Environment`] ORT pour tout le process (Inworld / DPDF / UVR).

use ort::environment::Environment;
use std::sync::{Arc, OnceLock};

static ENV: OnceLock<Arc<Environment>> = OnceLock::new();

pub fn environment() -> Result<&'static Arc<Environment>, String> {
    if let Some(env) = ENV.get() {
        return Ok(env);
    }
    let env = ort::init()
        .with_name("compressspeak")
        .build()
        .map_err(|e| e.to_string())?;
    let _ = ENV.set(Arc::new(env));
    ENV.get().ok_or_else(|| "ORT env".into())
}

pub use ort;
