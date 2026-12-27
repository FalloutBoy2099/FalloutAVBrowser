//! Empreinte SHA-256 d'un contenu, en hexadécimal minuscule.

use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

pub fn sha256_hex(data: &[u8]) -> String {
    sha256_hex_progress(data, |_| {})
}

/// Comme [`sha256_hex`], en signalant la part déjà traitée (0.0 à 1.0) : un fichier de plusieurs Go prend plusieurs secondes.
pub fn sha256_hex_progress(data: &[u8], mut progress: impl FnMut(f32)) -> String {
    let mut h = Sha256::new();
    for (i, chunk) in data.chunks(16 << 20).enumerate() {
        h.update(chunk);
        progress(((i as u64 + 1) * (16 << 20)).min(data.len() as u64) as f32 / data.len().max(1) as f32);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Calcule le SHA-256 d'un fichier en lecture séquentielle (sans charger tout le fichier en mémoire) et renvoie `(hex, taille)`.
pub fn sha256_file_progress(path: &Path, mut progress: impl FnMut(f32)) -> std::io::Result<(String, u64)> {
    let mut f = std::fs::File::open(path)?;
    let total = f.metadata()?.len();
    let mut h = Sha256::new();
    let mut buf = vec![0u8; (total as usize).clamp(4096, 8 << 20)];
    let mut done = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done += n as u64;
        progress((done as f32 / total.max(1) as f32).min(1.0));
    }
    let hex = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((hex, done))
}
