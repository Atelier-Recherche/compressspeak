//! TinyASR embarqué : catalogue, téléchargement autonome, transcription fichiers.

mod catalog;
mod download;
mod export;
mod langs;

use catalog::{
    cleanup_unresolved, ensure_catalog, has_speech_models, is_helper, lookup, models_dir,
    resolve, speech_codes, FileMeta,
};
use cs_ffmpeg::{build_mono_wav_command, resolve_ffmpeg, run_command};
use download::{ensure_entry, invalidate_file};
use export::{render, TimedWord};
use langs::{display_name, language_rows, row_label, variant_label, LanguageRow};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use thiserror::Error;

pub use catalog::{base_language, normalize_code};
pub use langs::{display_name as lang_display_name, LanguageRow as TinyAsrLanguageRow};

#[derive(Debug, Error)]
pub enum TinyAsrError {
    #[error("{0}")]
    Msg(String),
    #[error("FFmpeg: {0}")]
    Ffmpeg(String),
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Default)]
pub struct TinyAsrRequest {
    pub language: String,
    pub app_language: String,
    pub variants: HashMap<String, String>,
    pub last_lang: String,
    pub format: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct RuntimeState {
    #[serde(default)]
    last_lang: String,
}

struct LoadedEngine {
    asr_path: PathBuf,
    models: tinyasr::Models,
}

fn engine_cache() -> &'static Mutex<Option<LoadedEngine>> {
    static CACHE: OnceLock<Mutex<Option<LoadedEngine>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

fn lid_cache() -> &'static Mutex<Option<tinyasr::lid::Model>> {
    static CACHE: OnceLock<Mutex<Option<tinyasr::lid::Model>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

pub fn data_root() -> PathBuf {
    directories::ProjectDirs::from("com", "CompressSpeak", "Compress Speak")
        .map(|d| d.data_local_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn state_path() -> PathBuf {
    models_dir().join("state.json")
}

fn load_state() -> RuntimeState {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(state: &RuntimeState) {
    let _ = std::fs::create_dir_all(models_dir());
    if let Ok(raw) = serde_json::to_string_pretty(state) {
        let _ = std::fs::write(state_path(), raw);
    }
}

pub fn last_detected_language() -> String {
    load_state().last_lang
}

fn system_language_bases() -> Vec<String> {
    let mut out = Vec::new();
    for key in ["LANG", "LC_ALL", "LC_MESSAGES", "LANGUAGE"] {
        if let Ok(v) = std::env::var(key) {
            for part in v.split([':', ',', ';']) {
                let code = part.split(['.', '@']).next().unwrap_or(part);
                if !code.is_empty() && code != "C" && code != "POSIX" {
                    out.push(code.replace('_', "-"));
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(v) = std::env::var("USERLANGUAGE") {
            out.push(v);
        }
    }
    out
}

fn normalize_user_lang(language: &str) -> String {
    let t = language.trim();
    match t.to_ascii_lowercase().as_str() {
        "french" => "fr".into(),
        "english" => "en".into(),
        "german" => "de".into(),
        "spanish" => "es".into(),
        "italian" => "it".into(),
        "portuguese" => "pt".into(),
        "dutch" => "nl".into(),
        "polish" => "pl".into(),
        "greek" => "el".into(),
        "arabic" => "ar".into(),
        "chinese" => "zh".into(),
        "japanese" => "ja".into(),
        "korean" => "ko".into(),
        "vietnamese" => "vi".into(),
        other => other.to_string(),
    }
}

fn selected_code_for_base(
    base: &str,
    variants: &HashMap<String, String>,
    rows: &[LanguageRow],
) -> Option<String> {
    if let Some(saved) = variants.get(base) {
        return Some(saved.clone());
    }
    rows.iter()
        .find(|r| r.base == base)
        .map(|r| r.default_code.clone())
}

fn resolve_explicit_code(
    language: &str,
    variants: &HashMap<String, String>,
    rows: &[LanguageRow],
    resolved: &HashMap<String, catalog::ModelEntry>,
) -> Result<String, TinyAsrError> {
    let lang = normalize_user_lang(language);
    if lookup(resolved, &lang).is_some() {
        // Si l’utilisateur a sauvé une variante pour cette base, la préférer
        // seulement quand il a passé le code de base (fr, uz) et pas un code exact.
        let base = catalog::base_language(&lang);
        if catalog::normalize_code(&lang) == base {
            if let Some(code) = selected_code_for_base(&base, variants, rows) {
                return Ok(code);
            }
        }
        return Ok(lang);
    }
    let base = catalog::base_language(&lang);
    selected_code_for_base(&base, variants, rows)
        .filter(|c| lookup(resolved, c).is_some())
        .ok_or_else(|| TinyAsrError::Msg(format!("langue TinyASR inconnue: {language}")))
}

fn downloaded_speech_bases(resolved: &HashMap<String, catalog::ModelEntry>) -> Vec<String> {
    let mut bases = Vec::new();
    for code in speech_codes(resolved) {
        if let Some(entry) = lookup(resolved, &code) {
            let path = catalog::file_path_for_url(&entry.model);
            if path.is_file() {
                let b = catalog::base_language(&code);
                if !bases.iter().any(|x| x == &b) {
                    bases.push(b);
                }
            }
        }
    }
    bases
}

/// Candidats tinylid pour un fichier : un code par langue de base.
fn auto_candidates(
    req: &TinyAsrRequest,
    resolved: &HashMap<String, catalog::ModelEntry>,
    rows: &[LanguageRow],
) -> Vec<String> {
    let mut bases: Vec<String> = Vec::new();
    let push_base = |bases: &mut Vec<String>, raw: &str| {
        let b = catalog::base_language(&normalize_user_lang(raw));
        if b.is_empty() || b == "auto" {
            return;
        }
        if rows.iter().any(|r| r.base == b) && !bases.iter().any(|x| x == &b) {
            bases.push(b);
        }
    };

    let last = if !req.last_lang.is_empty() {
        req.last_lang.clone()
    } else {
        last_detected_language()
    };
    push_base(&mut bases, &last);
    push_base(&mut bases, &req.app_language);
    for s in system_language_bases() {
        push_base(&mut bases, &s);
    }
    for b in downloaded_speech_bases(resolved) {
        push_base(&mut bases, &b);
    }

    let mut codes = Vec::new();
    for base in bases {
        if base == "ku" {
            codes.push("ku".into());
            continue;
        }
        if let Some(code) = selected_code_for_base(&base, &req.variants, rows) {
            codes.push(code);
        }
    }
    codes
}

fn helper_entry<'a>(
    resolved: &'a HashMap<String, catalog::ModelEntry>,
    code: &str,
) -> Result<&'a catalog::ModelEntry, TinyAsrError> {
    lookup(resolved, code).ok_or_else(|| {
        TinyAsrError::Msg(format!("modèle auxiliaire TinyASR absent du catalogue: {code}"))
    })
}

fn ensure_helpers(
    resolved: &HashMap<String, catalog::ModelEntry>,
) -> Result<(PathBuf, PathBuf, PathBuf), TinyAsrError> {
    let lib = tinyasr::version();
    let vad = ensure_entry(helper_entry(resolved, "silero-vad")?, lib)
        .map_err(|e| TinyAsrError::Msg(e.to_string()))?;
    let lid = ensure_entry(helper_entry(resolved, "tinylid")?, lib)
        .map_err(|e| TinyAsrError::Msg(e.to_string()))?;
    let para = ensure_entry(helper_entry(resolved, "tinypar")?, lib)
        .map_err(|e| TinyAsrError::Msg(e.to_string()))?;
    Ok((vad, lid, para))
}

fn ensure_speech_model(
    resolved: &HashMap<String, catalog::ModelEntry>,
    lang: &str,
) -> Result<PathBuf, TinyAsrError> {
    let entry = lookup(resolved, lang).ok_or_else(|| {
        TinyAsrError::Msg(format!("aucun modèle TinyASR pour la langue {lang}"))
    })?;
    if is_helper(lang) {
        return Err(TinyAsrError::Msg("code helper, pas une langue".into()));
    }
    ensure_entry(entry, tinyasr::version()).map_err(|e| TinyAsrError::Msg(e.to_string()))
}

fn thread_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .max(1)
}

fn load_models(
    asr_path: &Path,
    vad_path: &Path,
    para_path: &Path,
) -> Result<tinyasr::Models, TinyAsrError> {
    let mut models = tinyasr::Models::load_file(asr_path, vad_path).map_err(|e| {
        TinyAsrError::Msg(format!("chargement TinyASR: {e}"))
    })?;
    if para_path.is_file() {
        if let Err(e) = models.set_para_file(Some(para_path)) {
            tracing::warn!("TinyASR tinypar: {e}");
        }
    }
    models.set_threads(thread_count());
    Ok(models)
}

fn get_or_load_engine(
    asr_path: &Path,
    vad_path: &Path,
    para_path: &Path,
) -> Result<(), TinyAsrError> {
    let mut cache = engine_cache().lock();
    if cache
        .as_ref()
        .is_some_and(|e| e.asr_path == asr_path)
    {
        return Ok(());
    }
    match load_models(asr_path, vad_path, para_path) {
        Ok(models) => {
            *cache = Some(LoadedEngine {
                asr_path: asr_path.to_path_buf(),
                models,
            });
            Ok(())
        }
        Err(e) => {
            invalidate_file(asr_path);
            Err(e)
        }
    }
}

fn with_engine<R>(
    asr_path: &Path,
    vad_path: &Path,
    para_path: &Path,
    f: impl FnOnce(&tinyasr::Models) -> Result<R, TinyAsrError>,
) -> Result<R, TinyAsrError> {
    get_or_load_engine(asr_path, vad_path, para_path)?;
    let cache = engine_cache().lock();
    let engine = cache
        .as_ref()
        .ok_or_else(|| TinyAsrError::Msg("moteur TinyASR non chargé".into()))?;
    f(&engine.models)
}

fn ensure_lid(lid_path: &Path, vad_path: &Path) -> Result<(), TinyAsrError> {
    let mut cache = lid_cache().lock();
    if cache.is_some() {
        return Ok(());
    }
    let bytes = std::fs::read(lid_path)?;
    let vad = std::fs::read(vad_path)?;
    let mut lid = tinyasr::lid::Model::from_bytes(&bytes)
        .map_err(|e| TinyAsrError::Msg(format!("tinylid: {e}")))?;
    lid.set_vad(&vad)
        .map_err(|e| TinyAsrError::Msg(format!("tinylid vad: {e}")))?;
    lid.set_threads(thread_count());
    *cache = Some(lid);
    Ok(())
}

fn detect_language(pcm: &[f32], candidates: &[String]) -> Option<(String, f32)> {
    let cache = lid_cache().lock();
    let lid = cache.as_ref()?;
    let refs: Vec<&str> = candidates.iter().map(|s| s.as_str()).collect();
    lid.detect(pcm, &refs)
}

fn read_wav_mono_f32(path: &Path) -> Result<Vec<f32>, TinyAsrError> {
    let mut reader =
        hound::WavReader::open(path).map_err(|e| TinyAsrError::Msg(format!("wav: {e}")))?;
    let spec = reader.spec();
    if spec.sample_rate != 16_000 {
        return Err(TinyAsrError::Msg(format!(
            "échantillon {} Hz, 16000 attendu",
            spec.sample_rate
        )));
    }
    let ch = spec.channels as usize;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().map(|s| s.unwrap_or(0.0)).collect(),
        hound::SampleFormat::Int => {
            let bits = spec.bits_per_sample.min(31).max(1);
            let max = (1i64 << (bits - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.unwrap_or(0) as f32 / max)
                .collect()
        }
    };
    if ch <= 1 {
        return Ok(samples);
    }
    Ok(samples
        .chunks(ch)
        .map(|f| f.iter().sum::<f32>() / ch as f32)
        .collect())
}

fn decode_to_pcm(input: &Path, data_dir: Option<&Path>) -> Result<Vec<f32>, TinyAsrError> {
    let ffmpeg = resolve_ffmpeg(data_dir).map_err(|e| TinyAsrError::Ffmpeg(e.to_string()))?;
    let tmp = tempfile::tempdir()?;
    let wav = tmp.path().join("audio_16k.wav");
    let cmd = build_mono_wav_command(&ffmpeg, input, &wav, 16_000);
    run_command(&cmd).map_err(|e| TinyAsrError::Ffmpeg(e.to_string()))?;
    read_wav_mono_f32(&wav)
}

fn transcribe_pcm(models: &tinyasr::Models, pcm: &[f32], lang: &str) -> Result<Vec<TimedWord>, TinyAsrError> {
    let mut tr = tinyasr::Transcription::new(models, lang, tinyasr::DEFAULT_BEAM)
        .map_err(TinyAsrError::Msg)?;
    const CHUNK: usize = 16_000;
    for piece in pcm.chunks(CHUNK) {
        tr.push(piece);
    }
    tr.finish();
    let mut words = Vec::new();
    for piece in tr {
        for w in piece {
            words.push(TimedWord {
                text: w.text,
                start: w.start,
                end: w.end,
                join: w.join,
            });
        }
    }
    Ok(words)
}

fn choose_language(
    req: &TinyAsrRequest,
    pcm: &[f32],
    resolved: &HashMap<String, catalog::ModelEntry>,
    rows: &[LanguageRow],
) -> Result<(String, bool), TinyAsrError> {
    let lang = normalize_user_lang(&req.language);
    if lang.is_empty() || lang == "auto" {
        let candidates = auto_candidates(req, resolved, rows);
        if candidates.is_empty() {
            let fallback = if !req.app_language.is_empty() {
                catalog::base_language(&req.app_language)
            } else {
                "fr".into()
            };
            let code = selected_code_for_base(&fallback, &req.variants, rows)
                .unwrap_or(fallback);
            return Ok((code, false));
        }
        if candidates.len() == 1 {
            return Ok((candidates[0].clone(), false));
        }
        let fallback = {
            let last = if !req.last_lang.is_empty() {
                req.last_lang.clone()
            } else {
                last_detected_language()
            };
            if !last.is_empty() {
                last
            } else {
                candidates[0].clone()
            }
        };
        match detect_language(pcm, &candidates) {
            Some((detected, p)) if p >= 0.4 => {
                let sure = p >= 0.6;
                Ok((detected, sure))
            }
            Some((detected, p)) => {
                tracing::info!("TinyASR tinylid peu sûr ({detected} p={p:.2}), fallback {fallback}");
                Ok((fallback, false))
            }
            None => Ok((fallback, false)),
        }
    } else {
        let code = resolve_explicit_code(&lang, &req.variants, rows, resolved)?;
        Ok((code, true))
    }
}

/// Télécharge helpers + modèle de `lang` (ou fallback `fr`).
pub fn ensure_models_for(lang: &str, variants: &HashMap<String, String>) -> Result<(), TinyAsrError> {
    let entries = ensure_catalog().map_err(TinyAsrError::Msg)?;
    let resolved = resolve(&entries, tinyasr::version());
    if !has_speech_models(&resolved) {
        return Err(TinyAsrError::Msg(
            "aucun modèle de parole TinyASR compatible".into(),
        ));
    }
    cleanup_unresolved(&resolved);
    let _ = ensure_helpers(&resolved)?;
    let rows = language_rows(&resolved, &entries, "fr", &[]);
    let code = if lang.is_empty() || lang == "auto" {
        "fr".into()
    } else {
        resolve_explicit_code(lang, variants, &rows, &resolved)?
    };
    let _ = ensure_speech_model(&resolved, &code)?;
    Ok(())
}

pub fn models_ready_for(lang: &str, variants: &HashMap<String, String>) -> bool {
    let entries = match catalog::load_cached_catalog() {
        Some(e) => e,
        None => match ensure_catalog() {
            Ok(e) => e,
            Err(_) => return false,
        },
    };
    let resolved = resolve(&entries, tinyasr::version());
    if !has_speech_models(&resolved) {
        return false;
    }
    let vad_ok = lookup(&resolved, "silero-vad")
        .map(|e| catalog::file_path_for_url(&e.model).is_file())
        .unwrap_or(false);
    let lid_ok = lookup(&resolved, "tinylid")
        .map(|e| catalog::file_path_for_url(&e.model).is_file())
        .unwrap_or(false);
    if !(vad_ok && lid_ok) {
        return false;
    }
    if lang.is_empty() || lang == "auto" {
        return downloaded_speech_bases(&resolved).len() > 0
            || lookup(&resolved, "fr")
                .map(|e| catalog::file_path_for_url(&e.model).is_file())
                .unwrap_or(false);
    }
    let rows = language_rows(&resolved, &entries, "fr", &[]);
    let Ok(code) = resolve_explicit_code(lang, variants, &rows, &resolved) else {
        return false;
    };
    lookup(&resolved, &code)
        .map(|e| {
            let p = catalog::file_path_for_url(&e.model);
            p.is_file()
                && catalog::read_file_meta(&p)
                    .map(|m: FileMeta| m.version <= tinyasr::version())
                    .unwrap_or(true)
        })
        .unwrap_or(false)
}

pub fn is_available() -> bool {
    match catalog::load_cached_catalog() {
        Some(entries) => has_speech_models(&resolve(&entries, tinyasr::version())),
        None => true, // catalogue téléchargeable à la première transcription
    }
}

pub fn detection_status(lang: &str, variants: &HashMap<String, String>) -> String {
    let ver = tinyasr::version();
    if models_ready_for(lang, variants) {
        format!("TinyASR v{ver} — modèles prêts ({})", models_dir().display())
    } else {
        format!(
            "TinyASR v{ver} — modèles téléchargés à la transcription ({})",
            models_dir().display()
        )
    }
}

pub fn list_languages(app_lang: &str, ui_lang: &str) -> Vec<(String, String, Vec<(String, String)>)> {
    let entries = match ensure_catalog() {
        Ok(e) => e,
        Err(_) => catalog::load_cached_catalog().unwrap_or_default(),
    };
    if entries.is_empty() {
        return Vec::new();
    }
    let resolved = resolve(&entries, tinyasr::version());
    let sys = system_language_bases();
    language_rows(&resolved, &entries, app_lang, &sys)
        .into_iter()
        .map(|row| {
            let variants = row
                .codes
                .iter()
                .map(|c| (c.clone(), variant_label(c, ui_lang)))
                .collect();
            let selected = row.default_code.clone();
            let label = row_label(&row, &selected, ui_lang);
            (row.base, label, variants)
        })
        .collect()
}

pub fn language_label(code: &str, ui_lang: &str) -> String {
    let base = catalog::base_language(code);
    let name = display_name(&base, ui_lang);
    let v = variant_label(code, ui_lang);
    if v.is_empty() {
        name
    } else {
        format!("{name} ({v})")
    }
}

pub fn unload() {
    *engine_cache().lock() = None;
    *lid_cache().lock() = None;
}

pub fn transcribe(
    input: &Path,
    output_without_ext: &Path,
    req: &TinyAsrRequest,
    data_dir: Option<&Path>,
) -> Result<PathBuf, TinyAsrError> {
    let entries = ensure_catalog().map_err(TinyAsrError::Msg)?;
    let resolved = resolve(&entries, tinyasr::version());
    if !has_speech_models(&resolved) {
        return Err(TinyAsrError::Msg(
            "aucun modèle de parole TinyASR compatible avec cette version".into(),
        ));
    }
    cleanup_unresolved(&resolved);

    let (vad_path, lid_path, para_path) = ensure_helpers(&resolved)?;
    ensure_lid(&lid_path, &vad_path)?;

    let pcm = decode_to_pcm(input, data_dir)?;
    let rows = language_rows(
        &resolved,
        &entries,
        &req.app_language,
        &system_language_bases(),
    );
    let (mut lang, save_lang) = choose_language(req, &pcm, &resolved, &rows)?;

    // tinylid peut renvoyer un code exact (ku-Sorani) ou une variante.
    if lookup(&resolved, &lang).is_none() {
        let base = catalog::base_language(&lang);
        lang = selected_code_for_base(&base, &req.variants, &rows).unwrap_or(lang);
    }

    let mut asr_path = match ensure_speech_model(&resolved, &lang) {
        Ok(p) => p,
        Err(e) => return Err(e),
    };

    if let Err(e) = get_or_load_engine(&asr_path, &vad_path, &para_path) {
        tracing::warn!("TinyASR load échoué ({e}), retéléchargement");
        invalidate_file(&asr_path);
        asr_path = ensure_speech_model(&resolved, &lang)?;
        get_or_load_engine(&asr_path, &vad_path, &para_path)?;
    }

    tracing::info!("TinyASR: langue {lang} → {}", input.display());
    let words = with_engine(&asr_path, &vad_path, &para_path, |models| {
        transcribe_pcm(models, &pcm, &lang)
    })?;

    if save_lang {
        let mut st = load_state();
        st.last_lang = lang.clone();
        save_state(&st);
    }

    let fmt = if req.format.is_empty() {
        "txt"
    } else {
        req.format.as_str()
    };
    let body = render(fmt, &words);
    let out = output_without_ext.with_extension(fmt);
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, body)?;
    Ok(out)
}

#[cfg(test)]
mod live_tests {
    use super::*;

    #[test]
    #[ignore]
    fn transcribe_noise_json() {
        let wav = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test_noise.wav");
        if !wav.is_file() {
            return;
        }
        let out_dir = std::env::temp_dir().join("cs-tinyasr-live");
        let _ = std::fs::create_dir_all(&out_dir);
        let vendor = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../vendor");
        let req = TinyAsrRequest {
            language: "fr".into(),
            app_language: "fr".into(),
            variants: HashMap::new(),
            last_lang: String::new(),
            format: "json".into(),
        };
        let out = transcribe(&wav, &out_dir.join("noise"), &req, Some(&vendor))
            .expect("transcription TinyASR");
        let body = std::fs::read_to_string(&out).expect("json");
        assert!(body.starts_with('['), "{body}");

        let speech = out_dir.join("fr_speech.wav");
        if speech.is_file() {
            let out = transcribe(&speech, &out_dir.join("fr_speech"), &req, Some(&vendor))
                .expect("transcription parole");
            let body = std::fs::read_to_string(&out).expect("json parole");
            assert!(body.contains("\"start\""), "{body}");
            assert!(body.contains("\"stop\""), "{body}");
            assert!(body.contains("\"text\""), "{body}");
            let lower = body.to_lowercase();
            assert!(
                lower.contains("bonjour") || lower.contains("test") || lower.contains("transcription"),
                "{body}"
            );
        }
        unload();
    }
}
