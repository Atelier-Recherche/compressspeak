//! Cohere Transcribe 2.x — runtime Python (Transformers) + modèles HF optionnels.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const WORKER_SCRIPT: &str = include_str!("../../../scripts/cohere_transcribe_worker.py");

#[derive(Debug, Error)]
pub enum CohereError {
    #[error("Python 3.11+ introuvable (installez Python puis Dépendances → Cohere runtime)")]
    PythonNotFound,
    #[error("runtime Cohere non prêt: {0}")]
    Runtime(String),
    #[error("modèle: {0}")]
    Model(String),
    #[error("transcription: {0}")]
    Failed(String),
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CohereModelKind {
    #[default]
    #[serde(rename = "cohere-transcribe-2.0", alias = "2.0", alias = "full")]
    Full,
    #[serde(rename = "cohere-transcribe-2.0-nano", alias = "nano")]
    Nano,
}

impl CohereModelKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "cohere-transcribe-2.0",
            Self::Nano => "cohere-transcribe-2.0-nano",
        }
    }

    pub fn repo_id(self) -> &'static str {
        match self {
            Self::Full => "CohereLabs/cohere-transcribe-2.0",
            Self::Nano => "CohereLabs/cohere-transcribe-2.0-nano",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Full => "Cohere Transcribe 2.0",
            Self::Nano => "Cohere Transcribe 2.0 Nano",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        let t = s.trim().to_ascii_lowercase();
        if t.contains("nano") {
            Self::Nano
        } else {
            Self::Full
        }
    }

    pub const ALL: &'static [Self] = &[Self::Full, Self::Nano];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum TranscriptMode {
    #[default]
    Verbatim,
    Clean,
}

impl TranscriptMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verbatim => "verbatim",
            Self::Clean => "clean",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "clean" => Self::Clean,
            _ => Self::Verbatim,
        }
    }
}

pub fn data_root() -> PathBuf {
    directories::ProjectDirs::from("com", "CompressSpeak", "Compress Speak")
        .map(|d| d.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn venv_dir() -> PathBuf {
    data_root().join("python").join("cohere-venv")
}

pub fn models_dir() -> PathBuf {
    data_root().join("models").join("cohere")
}

pub fn model_local_dir(kind: CohereModelKind) -> PathBuf {
    models_dir().join(kind.as_str())
}

fn worker_path() -> PathBuf {
    data_root().join("python").join("cohere_transcribe_worker.py")
}

fn ensure_worker_script() -> Result<PathBuf, CohereError> {
    let path = worker_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let needs_write = match std::fs::read_to_string(&path) {
        Ok(existing) => existing != WORKER_SCRIPT,
        Err(_) => true,
    };
    if needs_write {
        std::fs::write(&path, WORKER_SCRIPT)?;
    }
    Ok(path)
}

fn configure_no_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd;
}

fn venv_python() -> PathBuf {
    let venv = venv_dir();
    if cfg!(windows) {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    }
}

fn venv_pip() -> PathBuf {
    let venv = venv_dir();
    if cfg!(windows) {
        venv.join("Scripts").join("pip.exe")
    } else {
        venv.join("bin").join("pip")
    }
}

/// Candidate host Pythons (3.11+ required by Cohere ASR v2).
fn find_host_python() -> Option<(PathBuf, Vec<String>)> {
    // (executable, extra args before -c / -m)
    #[cfg(windows)]
    {
        for (exe, prefix) in [
            ("py", vec!["-3.12".into()]),
            ("py", vec!["-3.11".into()]),
            ("py", vec!["-3".into()]),
            ("python", vec![]),
            ("python3", vec![]),
        ] {
            if which::which(exe).is_ok() {
                let mut cmd = Command::new(exe);
                cmd.args(&prefix).args([
                    "-c",
                    "import sys; raise SystemExit(0 if sys.version_info[:2] >= (3,11) else 1)",
                ]);
                configure_no_window(&mut cmd);
                if cmd.status().ok().is_some_and(|s| s.success()) {
                    let path = which::which(exe).ok()?;
                    return Some((path, prefix));
                }
            }
        }
        return None;
    }
    #[cfg(not(windows))]
    {
        for exe in ["python3.12", "python3.11", "python3", "python"] {
            if let Ok(path) = which::which(exe) {
                let mut cmd = Command::new(&path);
                cmd.args([
                    "-c",
                    "import sys; raise SystemExit(0 if sys.version_info[:2] >= (3,11) else 1)",
                ]);
                configure_no_window(&mut cmd);
                if cmd.status().ok().is_some_and(|s| s.success()) {
                    return Some((path, vec![]));
                }
            }
        }
        None
    }
}

fn run_capture(mut cmd: Command) -> Result<(bool, String, String), CohereError> {
    configure_no_window(&mut cmd);
    let output = cmd.output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    Ok((output.status.success(), stdout, stderr))
}

/// True if venv python exists and worker --install-check passes.
pub fn runtime_ready() -> bool {
    let py = venv_python();
    if !py.is_file() {
        return false;
    }
    let Ok(worker) = ensure_worker_script() else {
        return false;
    };
    let mut cmd = Command::new(&py);
    cmd.arg(&worker).arg("--install-check");
    run_capture(cmd)
        .map(|(ok, out, _)| ok && out.trim().starts_with("OK"))
        .unwrap_or(false)
}

pub fn model_is_ready(kind: CohereModelKind) -> bool {
    let dir = model_local_dir(kind);
    let weights = dir.join("model.safetensors");
    let cfg = dir.join("config.json");
    weights.is_file()
        && cfg.is_file()
        && weights.metadata().map(|m| m.len() > 50_000_000).unwrap_or(false)
}

pub fn is_available(kind: CohereModelKind) -> bool {
    runtime_ready() && model_is_ready(kind)
}

pub fn detection_status(kind: CohereModelKind) -> String {
    let rt = runtime_ready();
    let model = model_is_ready(kind);
    match (rt, model) {
        (true, true) => format!("Cohere prêt ({})", kind.label()),
        (true, false) => format!(
            "runtime OK — modèle {} absent (Dépendances)",
            kind.as_str()
        ),
        (false, true) => "modèle présent — runtime Python manquant (Dépendances)".into(),
        (false, false) => "Cohere runtime + modèle absents".into(),
    }
}

/// Create venv and install torch / soundfile / huggingface_hub / transformers@git.
pub fn install_runtime() -> Result<PathBuf, CohereError> {
    let (host, prefix) = find_host_python().ok_or(CohereError::PythonNotFound)?;
    let venv = venv_dir();
    std::fs::create_dir_all(venv.parent().unwrap_or(Path::new(".")))?;

    if !venv_python().is_file() {
        tracing::info!("Création venv Cohere: {}", venv.display());
        let mut cmd = Command::new(&host);
        cmd.args(&prefix).args(["-m", "venv"]).arg(&venv);
        let (ok, _out, err) = run_capture(cmd)?;
        if !ok {
            return Err(CohereError::Runtime(format!(
                "échec python -m venv: {}",
                err.trim()
            )));
        }
    }

    let pip = venv_pip();
    if !pip.is_file() {
        return Err(CohereError::Runtime(format!(
            "pip introuvable dans {}",
            venv.display()
        )));
    }

    // Upgrade pip first
    {
        let mut cmd = Command::new(&pip);
        cmd.args(["install", "--upgrade", "pip", "wheel", "setuptools"]);
        let (ok, _out, err) = run_capture(cmd)?;
        if !ok {
            tracing::warn!("pip upgrade: {}", err.trim());
        }
    }

    // Core deps (torch from PyPI; transformers from git for Cohere ASR v2)
    let packages = [
        "torch",
        "soundfile",
        "huggingface_hub",
        "transformers[torch,audio] @ git+https://github.com/huggingface/transformers",
    ];
    for pkg in packages {
        tracing::info!("pip install {pkg}");
        let mut cmd = Command::new(&pip);
        cmd.args(["install", "--upgrade", pkg]);
        let (ok, out, err) = run_capture(cmd)?;
        if !ok {
            return Err(CohereError::Runtime(format!(
                "pip install {pkg} a échoué:\n{}\n{}",
                out.trim(),
                err.trim()
            )));
        }
    }

    let worker = ensure_worker_script()?;
    let mut check = Command::new(venv_python());
    check.arg(&worker).arg("--install-check");
    let (ok, out, err) = run_capture(check)?;
    if !ok {
        return Err(CohereError::Runtime(format!(
            "install-check échoué: {} {}",
            out.trim(),
            err.trim()
        )));
    }
    tracing::info!("Cohere runtime OK: {}", venv_python().display());
    Ok(venv_python())
}

pub fn ensure_model(kind: CohereModelKind) -> Result<PathBuf, CohereError> {
    let dest = model_local_dir(kind);
    if model_is_ready(kind) {
        return Ok(dest);
    }
    if !runtime_ready() {
        // Need hub client at least — install runtime if missing
        install_runtime()?;
    }
    let py = venv_python();
    if !py.is_file() {
        return Err(CohereError::Runtime(
            "python venv manquant après install".into(),
        ));
    }
    let worker = ensure_worker_script()?;
    std::fs::create_dir_all(&dest)?;
    tracing::info!(
        "Téléchargement {} → {}",
        kind.repo_id(),
        dest.display()
    );
    let mut cmd = Command::new(&py);
    cmd.arg(&worker)
        .arg("--download-only")
        .arg("--repo-id")
        .arg(kind.repo_id())
        .arg("--model-dir")
        .arg(&dest);
    let (ok, out, err) = run_capture(cmd)?;
    if !ok {
        return Err(CohereError::Model(format!(
            "téléchargement {}:\n{}\n{}",
            kind.repo_id(),
            out.trim(),
            err.trim()
        )));
    }
    if !model_is_ready(kind) {
        return Err(CohereError::Model(format!(
            "modèle incomplet après téléchargement: {}",
            dest.display()
        )));
    }
    Ok(dest)
}

pub fn resolve_model_dir(kind: CohereModelKind) -> Result<PathBuf, CohereError> {
    if model_is_ready(kind) {
        Ok(model_local_dir(kind))
    } else {
        ensure_model(kind)
    }
}

/// Transcribe `input` audio; write `{output_without_ext}.{format}`.
pub fn transcribe(
    input: &Path,
    output_without_ext: &Path,
    format: &str,
    language: &str,
    kind: CohereModelKind,
    transcript_mode: TranscriptMode,
) -> Result<PathBuf, CohereError> {
    if !runtime_ready() {
        return Err(CohereError::Runtime(
            "installez le runtime dans Dépendances → Cohere runtime".into(),
        ));
    }
    let model_dir = resolve_model_dir(kind)?;
    let py = venv_python();
    let worker = ensure_worker_script()?;
    if let Some(parent) = output_without_ext.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let fmt = match format.trim().to_ascii_lowercase().as_str() {
        "srt" => "srt",
        "vtt" => "vtt",
        "json" => "json",
        _ => "txt",
    };

    tracing::info!(
        "Cohere: {} → {} ({}, {})",
        input.display(),
        fmt,
        kind.as_str(),
        transcript_mode.as_str()
    );

    let mut cmd = Command::new(&py);
    cmd.arg(&worker)
        .arg("--input")
        .arg(input)
        .arg("--output-base")
        .arg(output_without_ext)
        .arg("--format")
        .arg(fmt)
        .arg("--language")
        .arg(language)
        .arg("--model-dir")
        .arg(&model_dir)
        .arg("--transcript-mode")
        .arg(transcript_mode.as_str());

    let (ok, out, err) = run_capture(cmd)?;
    if !ok {
        return Err(CohereError::Failed(format!(
            "{}\n{}",
            err.trim(),
            out.trim()
        )));
    }

    let result = output_without_ext.with_extension(fmt);
    if result.is_file() {
        return Ok(result);
    }
    // Parse "OK path" from stdout
    for line in out.lines().rev() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("OK ") {
            let p = PathBuf::from(rest.trim());
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    Err(CohereError::Failed(format!(
        "fichier de sortie manquant: {} (stdout: {})",
        result.display(),
        out.trim()
    )))
}
