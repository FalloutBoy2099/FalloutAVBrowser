//! Types de fichiers reconnus par le navigateur.

use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Audio ACM (Fallout 1/2, Interplay).
    Acm,
    /// Vidéo Interplay MVE.
    Mve,
    /// Vidéo Bink (Arcanum).
    Bik,
    /// Vidéo Atomsky FMV1 (Fallout Yesterday).
    Fmv,
    /// MP3 (sons d'Arcanum et musiques de mods).
    Mp3,
    /// WAV PCM (Arcanum et sons extraits).
    Wav,
}

pub fn kind_of(p: &Path) -> Option<Kind> {
    let ext = p.extension()?.to_str()?;
    if ext.eq_ignore_ascii_case("acm") {
        Some(Kind::Acm)
    } else if ext.eq_ignore_ascii_case("mve") {
        Some(Kind::Mve)
    } else if ext.eq_ignore_ascii_case("wav") {
        Some(Kind::Wav)
    } else if ext.eq_ignore_ascii_case("mp3") {
        Some(Kind::Mp3)
    } else if ext.eq_ignore_ascii_case("bik") {
        Some(Kind::Bik)
    } else if ext.eq_ignore_ascii_case("fmv") {
        Some(Kind::Fmv)
    } else {
        None
    }
}

impl Kind {
    pub fn is_video(self) -> bool {
        matches!(self, Kind::Mve | Kind::Bik | Kind::Fmv)
    }
}

/// Fichier à lister selon les options d'affichage (audio, vidéo).
pub fn is_shown(p: &Path, audio: bool, video: bool) -> bool {
    kind_of(p).is_some_and(|k| if k.is_video() { video } else { audio })
}

pub fn is_supported(p: &Path) -> bool {
    kind_of(p).is_some()
}
