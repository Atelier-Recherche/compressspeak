//! Téléchargement gzip → fichier temporaire → rename, avec métadonnées lien/version.

use crate::catalog::{
    file_path_for_url, models_dir, read_file_meta, write_file_meta, FileMeta, ModelEntry,
};
use flate2::read::GzDecoder;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum DownloadError {
    #[error("{0}")]
    Msg(String),
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
}

fn fetch_to_file(url: &str, dest: &Path) -> Result<(), DownloadError> {
    let resp = ureq::get(url)
        .header("User-Agent", "CompressSpeak")
        .call()
        .map_err(|e| DownloadError::Msg(e.to_string()))?;
    let mut reader = resp.into_body().into_reader();
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = std::fs::File::create(dest)?;
    let mut buf = [0u8; 256 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
    }
    file.flush()?;
    Ok(())
}

fn gunzip_file_or_copy(src: &Path, dest: &Path) -> Result<(), DownloadError> {
    let mut input = std::fs::File::open(src)?;
    let mut magic = [0u8; 2];
    let n = input.read(&mut magic)?;
    drop(input);
    let mut input = std::fs::File::open(src)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut output = std::fs::File::create(dest)?;
    if n == 2 && magic[0] == 0x1f && magic[1] == 0x8b {
        let mut dec = GzDecoder::new(input);
        std::io::copy(&mut dec, &mut output)
            .map_err(|e| DownloadError::Msg(format!("gzip: {e}")))?;
    } else {
        std::io::copy(&mut input, &mut output)?;
    }
    output.flush()?;
    Ok(())
}

fn file_usable(path: &Path, entry: &ModelEntry, lib_version: u32) -> bool {
    if !path.is_file() {
        return false;
    }
    let Some(meta) = read_file_meta(path) else {
        return false;
    };
    if meta.version > lib_version {
        return false;
    }
    meta.url == entry.model && meta.version == entry.version
}

/// Garantit le fichier dépaqueté pour `entry`. Garde l’ancien tant que le nouveau n’est pas prêt.
pub fn ensure_entry(entry: &ModelEntry, lib_version: u32) -> Result<PathBuf, DownloadError> {
    std::fs::create_dir_all(models_dir())?;
    let dest = file_path_for_url(&entry.model);
    if file_usable(&dest, entry, lib_version) {
        return Ok(dest);
    }
    if dest.is_file() {
        if let Some(meta) = read_file_meta(&dest) {
            if meta.version > lib_version {
                tracing::warn!(
                    "TinyASR: {} version {} > lib {lib_version}, retéléchargement",
                    dest.display(),
                    meta.version
                );
            }
        }
    }

    tracing::info!("TinyASR: téléchargement {}", entry.model);
    let packed_path = dest.with_extension("dl");
    let staging = dest.with_extension("new");
    fetch_to_file(&entry.model, &packed_path)?;
    gunzip_file_or_copy(&packed_path, &staging)?;
    let _ = std::fs::remove_file(&packed_path);
    let unpacked_len = std::fs::metadata(&staging)?.len();
    if unpacked_len == 0 {
        let _ = std::fs::remove_file(&staging);
        return Err(DownloadError::Msg(format!(
            "fichier vide après décompression: {}",
            entry.model
        )));
    }

    // Nouveau fichier prêt : bascule atomique.
    if dest.exists() {
        let _ = std::fs::remove_file(&dest);
    }
    std::fs::rename(&staging, &dest)?;
    write_file_meta(
        &dest,
        &FileMeta {
            url: entry.model.clone(),
            version: entry.version,
        },
    )?;
    Ok(dest)
}

pub fn invalidate_file(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(crate::catalog::meta_path_for(path));
}
