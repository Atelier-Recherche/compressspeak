//! Catalogue HuggingFace TinyASR + règle de version INTEGRATION.md.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MODELS_JSON_URL: &str =
    "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models.json";

pub const HELPER_CODES: &[&str] = &["tinylid", "tinypar", "silero-vad"];

const CACHE_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    pub languages: Vec<String>,
    pub model: String,
    pub version: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheMeta {
    fetched_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub url: String,
    pub version: u32,
}

pub fn normalize_code(code: &str) -> String {
    code.trim().replace('_', "-").to_ascii_lowercase()
}

pub fn codes_equal(a: &str, b: &str) -> bool {
    normalize_code(a) == normalize_code(b)
}

pub fn is_helper(code: &str) -> bool {
    HELPER_CODES.iter().any(|h| codes_equal(h, code))
}

pub fn base_language(code: &str) -> String {
    let n = normalize_code(code);
    n.split('-').next().unwrap_or(&n).to_string()
}

/// Pour chaque code, l’entrée de plus haute `version` ≤ `lib_version`.
/// À version égale, la première entrée du fichier gagne.
pub fn resolve(entries: &[ModelEntry], lib_version: u32) -> HashMap<String, ModelEntry> {
    let mut best: HashMap<String, ModelEntry> = HashMap::new();
    for e in entries {
        if e.version > lib_version {
            continue;
        }
        for code in &e.languages {
            let key = normalize_code(code);
            match best.get(&key) {
                Some(prev) if e.version <= prev.version => {}
                _ => {
                    best.insert(key, e.clone());
                }
            }
        }
    }
    best
}

pub fn lookup<'a>(
    resolved: &'a HashMap<String, ModelEntry>,
    code: &str,
) -> Option<&'a ModelEntry> {
    resolved.get(&normalize_code(code))
}

pub fn speech_codes(resolved: &HashMap<String, ModelEntry>) -> Vec<String> {
    let mut codes: Vec<String> = resolved
        .keys()
        .filter(|c| !is_helper(c))
        .cloned()
        .collect();
    codes.sort();
    codes
}

pub fn has_speech_models(resolved: &HashMap<String, ModelEntry>) -> bool {
    resolved.keys().any(|c| !is_helper(c))
}

pub fn models_dir() -> PathBuf {
    crate::data_root().join("models").join("tinyasr")
}

pub fn catalog_path() -> PathBuf {
    models_dir().join("models.json")
}

fn catalog_meta_path() -> PathBuf {
    models_dir().join("models.json.meta")
}

pub fn unpacked_name(url: &str) -> String {
    let name = url.rsplit('/').next().unwrap_or("model");
    name.strip_suffix(".gz").unwrap_or(name).to_string()
}

pub fn file_path_for_url(url: &str) -> PathBuf {
    models_dir().join(unpacked_name(url))
}

pub fn meta_path_for(file: &Path) -> PathBuf {
    let name = file
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("model");
    file.with_file_name(format!("{name}.meta.json"))
}

pub fn read_file_meta(file: &Path) -> Option<FileMeta> {
    let raw = std::fs::read_to_string(meta_path_for(file)).ok()?;
    serde_json::from_str(&raw).ok()
}

pub fn write_file_meta(file: &Path, meta: &FileMeta) -> std::io::Result<()> {
    let raw = serde_json::to_string_pretty(meta).unwrap_or_else(|_| "{}".into());
    std::fs::write(meta_path_for(file), raw)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn cache_is_fresh() -> bool {
    let Ok(raw) = std::fs::read_to_string(catalog_meta_path()) else {
        return false;
    };
    let Ok(meta) = serde_json::from_str::<CacheMeta>(&raw) else {
        return false;
    };
    now_unix().saturating_sub(meta.fetched_unix) < CACHE_MAX_AGE.as_secs()
}

fn write_cache_stamp() {
    let meta = CacheMeta {
        fetched_unix: now_unix(),
    };
    if let Ok(raw) = serde_json::to_string(&meta) {
        let _ = std::fs::write(catalog_meta_path(), raw);
    }
}

pub fn load_cached_catalog() -> Option<Vec<ModelEntry>> {
    let raw = std::fs::read_to_string(catalog_path()).ok()?;
    serde_json::from_str(&raw).ok()
}

fn fetch_catalog() -> Result<Vec<ModelEntry>, String> {
    let resp = ureq::get(MODELS_JSON_URL)
        .header("User-Agent", "CompressSpeak")
        .call()
        .map_err(|e| e.to_string())?;
    let body = resp
        .into_body()
        .read_to_string()
        .map_err(|e| e.to_string())?;
    let entries: Vec<ModelEntry> =
        serde_json::from_str(&body).map_err(|e| format!("models.json: {e}"))?;
    std::fs::create_dir_all(models_dir()).map_err(|e| e.to_string())?;
    std::fs::write(catalog_path(), body).map_err(|e| e.to_string())?;
    write_cache_stamp();
    Ok(entries)
}

/// Cache local ; refetch si absent ou plus vieux qu’un jour.
pub fn ensure_catalog() -> Result<Vec<ModelEntry>, String> {
    let cached = load_cached_catalog();
    if cached.is_some() && cache_is_fresh() {
        return Ok(cached.unwrap());
    }
    match fetch_catalog() {
        Ok(entries) => Ok(entries),
        Err(e) => {
            if let Some(c) = cached {
                tracing::warn!("TinyASR: refetch catalogue échoué ({e}), cache conservé");
                Ok(c)
            } else {
                Err(format!("catalogue TinyASR: {e}"))
            }
        }
    }
}

pub fn cleanup_unresolved(resolved: &HashMap<String, ModelEntry>) {
    let dir = models_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let keep: std::collections::HashSet<String> = resolved
        .values()
        .map(|e| unpacked_name(&e.model))
        .collect();
    for ent in rd.flatten() {
        let p = ent.path();
        if !p.is_file() {
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == "models.json"
            || name == "models.json.meta"
            || name == "state.json"
            || name.ends_with(".meta.json")
            || name.ends_with(".tmp")
        {
            continue;
        }
        if !keep.contains(name) {
            let _ = std::fs::remove_file(&p);
            let _ = std::fs::remove_file(meta_path_for(&p));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(langs: &[&str], url: &str, version: u32) -> ModelEntry {
        ModelEntry {
            languages: langs.iter().map(|s| s.to_string()).collect(),
            model: url.into(),
            version,
        }
    }

    #[test]
    fn resolve_picks_highest_compatible_version() {
        let entries = vec![
            entry(&["en", "ru", "uk"], "v10", 10),
            entry(&["uk"], "v11-uk", 11),
            entry(&["en"], "v12-too-new", 12),
        ];
        let r10 = resolve(&entries, 10);
        assert_eq!(r10.get("en").unwrap().model, "v10");
        assert_eq!(r10.get("ru").unwrap().model, "v10");
        assert_eq!(r10.get("uk").unwrap().model, "v10");

        let r11 = resolve(&entries, 11);
        assert_eq!(r11.get("en").unwrap().model, "v10");
        assert_eq!(r11.get("ru").unwrap().model, "v10");
        assert_eq!(r11.get("uk").unwrap().model, "v11-uk");
        assert!(r11.get("en").unwrap().version <= 11);
    }

    #[test]
    fn resolve_ignores_newer_than_lib() {
        let entries = vec![entry(&["fr"], "future", 99)];
        let r = resolve(&entries, 10);
        assert!(r.is_empty());
    }

    #[test]
    fn resolve_same_version_first_entry_wins() {
        let entries = vec![
            entry(&["fr"], "first", 10),
            entry(&["fr"], "second", 10),
        ];
        let r = resolve(&entries, 10);
        assert_eq!(r.get("fr").unwrap().model, "first");
    }

    #[test]
    fn resolve_normalizes_underscore_and_case() {
        let entries = vec![entry(&["sr-Latn"], "sr", 10)];
        let r = resolve(&entries, 10);
        assert_eq!(lookup(&r, "sr_latn").unwrap().model, "sr");
        assert_eq!(lookup(&r, "SR-LATN").unwrap().model, "sr");
    }

    #[test]
    fn helpers_are_not_speech() {
        let entries = vec![
            entry(&["tinylid"], "lid", 10),
            entry(&["fr", "de"], "frde", 10),
        ];
        let r = resolve(&entries, 10);
        assert!(has_speech_models(&r));
        assert_eq!(speech_codes(&r), vec!["de".to_string(), "fr".to_string()]);
        assert!(is_helper("silero-vad"));
        assert_eq!(base_language("uz-Cyrl"), "uz");
    }
}
