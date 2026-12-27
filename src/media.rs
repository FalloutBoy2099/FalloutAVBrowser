//! Chargement d'un fichier multimédia (ACM, MVE, WAV) depuis le disque ou une archive .DAT.

use crate::audio::Pcm;
use crate::model::{Kind, kind_of};
use crate::bink::Bink;
use crate::fmv::Fmv;
use crate::mve::Mve;
use crate::video::Video;
use anyhow::{Result, anyhow};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Interprétation du nombre de canaux d'un son.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum ChannelMode {
    /// Dossier `music` ou signal nettement stéréo : stéréo ; sinon mono (les en-têtes ACM de Fallout ne sont pas fiables).
    #[default]
    Auto,
    Mono,
    Stereo,
}

pub struct Loaded {
    pub kind: Kind,
    pub pcm: Option<Pcm>,
    pub video: Option<Arc<Video>>,
    /// Paires (libellé, valeur) pour le panneau d'informations.
    pub info: Vec<(&'static str, String)>,
    pub warning: Option<String>,
    pub size: usize,
    /// SHA-256 du fichier tel qu'il est stocké (aussi pour un fichier d'archive).
    pub sha256: String,
}

fn in_music_dir(p: &Path) -> bool {
    p.components().any(|c| c.as_os_str().to_string_lossy().eq_ignore_ascii_case("music"))
}

/// Vrai si le flux 16 bits est nettement du stéréo entrelacé : chaque canal est lisse, alors que deux échantillons
/// consécutifs (gauche puis droite) diffèrent beaucoup. En mono, c'est l'inverse.
fn looks_stereo(s: &[i16]) -> bool {
    let s = &s[..s.len().min(400_000)];
    if s.len() < 4000 {
        return false;
    }
    let sum = |lag: usize| -> f64 { s.iter().zip(&s[lag..]).map(|(a, b)| (*a as i32 - *b as i32).unsigned_abs() as f64).sum() };
    let (d1, d2) = (sum(1), sum(2));
    d2 > 0.0 && d2 < d1 * 0.7
}

/// Avancement du chargement en pourcentage (0 à 100), lisible depuis l'interface pendant que [`load_with_progress`] travaille.
pub type Progress = Arc<AtomicU32>;

/// Lit un fichier par blocs en reportant l'avancement dans la tranche `0..=span` du pourcentage.
fn read_file(path: &Path, progress: &Progress, span: u32) -> Result<Vec<u8>> {
    let err = |e: std::io::Error| anyhow!("{}: {e}", path.display());
    let mut f = std::fs::File::open(path).map_err(err)?;
    let total_u64 = f.metadata().map_err(err)?.len();
    let total = usize::try_from(total_u64).map_err(|_| anyhow!("{}: fichier trop volumineux", path.display()))?;
    let mut data = Vec::new();
    data.try_reserve_exact(total).map_err(|_| anyhow!("{}: mémoire insuffisante ({total} octets)", path.display()))?;
    let mut chunk = vec![0u8; total.clamp(4096, 8 << 20)];
    loop {
        let n = f.read(&mut chunk).map_err(err)?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&chunk[..n]);
        progress.store((data.len() as u64 * span as u64 / total.max(1) as u64) as u32, Ordering::Relaxed);
    }
    Ok(data)
}

pub fn load(path: &Path, mode: ChannelMode) -> Result<Loaded> {
    load_with_progress(path, mode, &Progress::default())
}

/// Comme [`load`] ; `progress` reçoit l'avancement : lecture 0-50 %, empreinte 50-85 %, analyse 85-100 %.
pub fn load_with_progress(path: &Path, mode: ChannelMode, progress: &Progress) -> Result<Loaded> {
    let kind = kind_of(path).ok_or_else(|| anyhow!("format non pris en charge"))?;
    if kind == Kind::Fmv && crate::dat::split(path).is_none() {
        // FMV sur disque : lecture à la demande (évite de charger des fichiers de plusieurs Go en RAM).
        let (sha256, size_u64) = crate::hash::sha256_file_progress(path, |f| progress.store((f * 70.0) as u32, Ordering::Relaxed)).map_err(|e| anyhow!("{}: {e}", path.display()))?;
        progress.store(75, Ordering::Relaxed);
        let mut f = Fmv::open_file(path)?;
        let info = vec![("format", f.format_label())];
        let pcm = f.audio.take().map(|a| Pcm { samples: Arc::new(a.samples), channels: a.channels, rate: a.rate });
        let warning = f.warning.clone();
        progress.store(100, Ordering::Relaxed);
        return Ok(Loaded { kind, pcm, video: Some(Arc::new(Video::Fmv(f))), info, warning, size: size_u64 as usize, sha256 });
    }
    let data = if crate::dat::split(path).is_some() { crate::dat::read_any(path)? } else { read_file(path, progress, 50)? };
    let size = data.len();
    let sha256 = crate::hash::sha256_hex_progress(&data, |f| progress.store(50 + (f * 35.0) as u32, Ordering::Relaxed));
    progress.store(85, Ordering::Relaxed);
    let mut info = vec![];
    match kind {
        Kind::Acm => {
            let a = crate::acm::decode(&data, false)?;
            let mut channels = a.channels;
            let mut samples = a.samples;
            let want = match mode {
                ChannelMode::Mono => 1,
                ChannelMode::Stereo => 2,
                // Les en-têtes ACM de Fallout ne sont pas fiables : musiques stéréo, sons et voix mono, sauf signal nettement stéréo.
                ChannelMode::Auto if in_music_dir(path) || looks_stereo(&samples) => 2,
                ChannelMode::Auto => 1,
            };
            if want != channels {
                channels = want;
                if channels > 1 {
                    let n = samples.len() - samples.len() % channels as usize;
                    samples.truncate(n);
                }
            }
            info.push(("format", "ACM".to_string()));
            info.push(("header_channels", a.header_channels.to_string()));
            let pcm = Pcm { samples: Arc::new(samples), channels, rate: a.rate };
            Ok(Loaded { kind, pcm: Some(pcm), video: None, info, warning: a.warning, size, sha256 })
        }
        Kind::Wav => {
            let w = crate::wav::decode(&data)?;
            info.push(("format", "WAV PCM".to_string()));
            Ok(Loaded { kind, pcm: Some(Pcm { samples: Arc::new(w.samples), channels: w.channels, rate: w.rate }), video: None, info, warning: None, size, sha256 })
        }
        Kind::Mp3 => {
            let m = crate::mp3::decode_owned(data)?;
            info.push(("format", "MP3".to_string()));
            Ok(Loaded { kind, pcm: Some(Pcm { samples: Arc::new(m.samples), channels: m.channels, rate: m.rate }), video: None, info, warning: None, size, sha256 })
        }
        Kind::Mve => {
            let mut m = Mve::parse(data)?;
            info.push(("format", "Interplay MVE".to_string()));
            let pcm = m.audio.take().map(|a| Pcm { samples: Arc::new(a.samples), channels: a.channels, rate: a.rate });
            let warning = m.warning.clone();
            Ok(Loaded { kind, pcm, video: Some(Arc::new(Video::Mve(m))), info, warning, size, sha256 })
        }
        Kind::Bik => {
            let mut b = Bink::parse(data)?;
            info.push(("format", format!("Bink 1 (rév. {})", b.revision() as char)));
            let pcm = b.audio.take().map(|a| Pcm { samples: Arc::new(a.samples), channels: a.channels, rate: a.rate });
            let warning = b.warning.clone();
            Ok(Loaded { kind, pcm, video: Some(Arc::new(Video::Bink(b))), info, warning, size, sha256 })
        }
        Kind::Fmv => {
            let mut f = Fmv::parse(data)?;
            info.push(("format", f.format_label()));
            let pcm = f.audio.take().map(|a| Pcm { samples: Arc::new(a.samples), channels: a.channels, rate: a.rate });
            let warning = f.warning.clone();
            Ok(Loaded { kind, pcm, video: Some(Arc::new(Video::Fmv(f))), info, warning, size, sha256 })
        }
    }
}
