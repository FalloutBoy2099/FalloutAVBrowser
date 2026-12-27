//! Opérations sur le fichier affiché : copie, déplacement et renommage.

use crate::dat;
use anyhow::{Result, anyhow, bail};
use std::path::{Path, PathBuf};

/// Caractères interdits dans un nom de fichier (ceux de Windows ; `/` l'est partout).
const FORBIDDEN: &[char] = &['\\', '/', ':', '*', '?', '"', '<', '>', '|'];

/// Noms de périphériques réservés sous Windows.
fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "COM5" | "COM6" | "COM7" | "COM8" | "COM9" | "LPT1" | "LPT2" | "LPT3" | "LPT4" | "LPT5" | "LPT6" | "LPT7" | "LPT8" | "LPT9")
}

/// Un nom de fichier est utilisable : non vide, sans séparateur ni caractère interdit ou de contrôle, sans point ni espace final.
pub fn validate_name(name: &str) -> Result<()> {
    let n = name.trim();
    if n.is_empty() || n == "." || n == ".." {
        bail!("nom de fichier vide");
    }
    if n.chars().any(|c| FORBIDDEN.contains(&c) || c.is_control()) {
        bail!("le nom contient un caractère interdit ({})", FORBIDDEN.iter().collect::<String>());
    }
    if n.ends_with('.') || name.ends_with(' ') {
        bail!("le nom ne peut pas finir par un point ou un espace");
    }
    if is_windows_reserved(n) {
        bail!("nom réservé par le système ({n})");
    }
    Ok(())
}

/// Chemin libre dans `dir` pour `name` : `name` lui-même, sinon `nom (2).ext`, `nom (3).ext`…
pub fn free_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..).map(|n| dir.join(format!("{stem} ({n}){ext}"))).find(|p| !p.exists()).unwrap()
}

fn file_name(path: &Path) -> Result<String> {
    path.file_name().map(|n| n.to_string_lossy().to_string()).ok_or_else(|| anyhow!("{} : nom de fichier invalide", path.display()))
}

/// Copie un fichier du disque ou d'une archive `.DAT` dans `dir` sans rien écraser (un nom pris reçoit « (2) »).
/// Renvoie le chemin créé.
pub fn copy_to(src: &Path, dir: &Path) -> Result<PathBuf> {
    if !dir.is_dir() {
        bail!("{} : dossier introuvable", dir.display());
    }
    let dest = free_path(dir, &file_name(src)?);
    if dat::is_virtual(src) {
        std::fs::write(&dest, dat::read_any(src)?).map_err(|e| anyhow!("{} : {e}", dest.display()))?;
        return Ok(dest);
    }
    std::fs::copy(src, &dest).map_err(|e| anyhow!("{} : {e}", dest.display()))?;
    Ok(dest)
}

/// Déplace un fichier du disque dans `dir` (renommage direct quand possible, sinon copie puis suppression d'un disque à
/// l'autre). Les fichiers d'une archive ne peuvent pas être déplacés.
pub fn move_to(src: &Path, dir: &Path) -> Result<PathBuf> {
    if dat::is_virtual(src) {
        bail!("un fichier d'une archive ne peut pas être déplacé");
    }
    if !dir.is_dir() {
        bail!("{} : dossier introuvable", dir.display());
    }
    if matches!((dir.canonicalize().ok(), src.parent().and_then(|p| p.canonicalize().ok())), (Some(a), Some(b)) if a == b) {
        bail!("le fichier est déjà dans ce dossier");
    }
    let dest = free_path(dir, &file_name(src)?);
    if std::fs::rename(src, &dest).is_ok() {
        return Ok(dest);
    }
    std::fs::copy(src, &dest).map_err(|e| anyhow!("{} : {e}", dest.display()))?;
    std::fs::remove_file(src).map_err(|e| anyhow!("{} : {e}", src.display()))?;
    Ok(dest)
}

/// Renomme un fichier du disque dans son dossier (`new_name` avec son extension). Refuse un nom déjà pris, sauf s'il ne
/// change que la casse du même fichier.
pub fn rename(src: &Path, new_name: &str) -> Result<PathBuf> {
    if dat::is_virtual(src) {
        bail!("un fichier d'une archive ne peut pas être renommé");
    }
    let new_name = new_name.trim();
    validate_name(new_name)?;
    let dest = src.with_file_name(new_name);
    let same_file = matches!((dest.canonicalize().ok(), src.canonicalize().ok()), (Some(a), Some(b)) if a == b);
    if dest != src && dest.exists() && !same_file {
        bail!("un fichier nommé « {new_name} » existe déjà");
    }
    std::fs::rename(src, &dest).map_err(|e| anyhow!("{} : {e}", dest.display()))?;
    Ok(dest)
}
