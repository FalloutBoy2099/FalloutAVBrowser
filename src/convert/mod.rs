//! Conversion du fichier affiché : audio (WAV 8 / 16 bits, flottant 32 bits, PCM brut) avec fréquence, canaux, normalisation et
//! découpe ; image courante ou séquence d'images (PNG) d'une vidéo ; copie du fichier d'origine (extraction d'une archive).
//!
//! Ce module porte les types (cibles, réglages, source, tâche) ; `ui` dessine la fenêtre ([`ConvertUi`]), `run` fait le travail
//! d'un fichier (dans un thread) et `batch` celui d'une liste de fichiers.

use crate::audio::Pcm;
use crate::dialog;
use crate::ffmpeg;
use crate::i18n::{self, tr};
use crate::video::{Video, VideoDecoder};
use anyhow::{Result, anyhow, bail};
use eframe::egui;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

mod batch;
mod run;
mod ui;

pub use batch::{BatchJob, run_batch};
pub use run::run;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Target {
    Wav16,
    Wav8,
    WavF32,
    Raw16,
    /// MP3 / OGG / FLAC et vidéo : encodés par ffmpeg.
    Mp3,
    Ogg,
    Flac,
    /// ACM (Fallout) : stéréo (musique), mono ou « fausse stéréo » (voix : en-tête à 2 canaux, son mono).
    AcmStereo,
    AcmMono,
    AcmFake,
    Video,
    /// Vidéo MVE (Fallout), encodée par `mve_enc`.
    Mve,
    FramePng,
    Sequence,
    Original,
}

impl Target {
    pub fn label_key(self) -> &'static str {
        match self {
            Target::Wav16 => "c.t_wav16",
            Target::Wav8 => "c.t_wav8",
            Target::WavF32 => "c.t_wavf32",
            Target::Raw16 => "c.t_raw16",
            Target::Mp3 => "@MP3",
            Target::Ogg => "@OGG Vorbis",
            Target::Flac => "@FLAC",
            Target::AcmStereo => "c.t_acm_stereo",
            Target::AcmMono => "c.t_acm_mono",
            Target::AcmFake => "c.t_acm_fake",
            Target::Mve => "c.t_mve",
            Target::Video => "c.t_video",
            Target::FramePng => "c.t_frame",
            Target::Sequence => "c.t_sequence",
            Target::Original => "c.t_original",
        }
    }

    pub fn is_audio(self) -> bool {
        matches!(self, Target::Wav16 | Target::Wav8 | Target::WavF32 | Target::Raw16 | Target::Mp3 | Target::Ogg | Target::Flac | Target::AcmStereo | Target::AcmMono | Target::AcmFake)
    }

    pub fn is_acm(self) -> bool {
        matches!(self, Target::AcmStereo | Target::AcmMono | Target::AcmFake)
    }

    pub fn needs_ffmpeg(self) -> bool {
        matches!(self, Target::Mp3 | Target::Ogg | Target::Flac | Target::Video)
    }

    fn ext(self, s: &ConvSettings, original: &str) -> String {
        match self {
            Target::Mp3 => "mp3".to_string(),
            Target::Ogg => "ogg".to_string(),
            Target::Flac => "flac".to_string(),
            Target::AcmStereo | Target::AcmMono | Target::AcmFake => "acm".to_string(),
            Target::Mve => "mve".to_string(),
            Target::Video => s.container.ext().to_string(),
            Target::Wav16 | Target::Wav8 | Target::WavF32 => "wav".to_string(),
            Target::Raw16 => "raw".to_string(),
            Target::FramePng | Target::Sequence => "png".to_string(),
            Target::Original => original.to_string(),
        }
    }
}

/// Conteneur de la vidéo convertie.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Container {
    Mp4,
    Mkv,
    Webm,
    Avi,
    Mov,
}

impl Container {
    pub const ALL: [Container; 5] = [Container::Mp4, Container::Mkv, Container::Webm, Container::Avi, Container::Mov];

    pub fn ext(self) -> &'static str {
        match self {
            Container::Mp4 => "mp4",
            Container::Mkv => "mkv",
            Container::Webm => "webm",
            Container::Avi => "avi",
            Container::Mov => "mov",
        }
    }

    pub fn label(self) -> String {
        self.ext().to_uppercase()
    }

    /// Codecs vidéo que ce conteneur accepte.
    pub fn allows(self, c: VCodec) -> bool {
        match self {
            Container::Mp4 | Container::Mkv => true,
            Container::Webm => c == VCodec::Av1,
            Container::Avi | Container::Mov => c != VCodec::Av1,
        }
    }

    /// Codecs audio possibles dans ce conteneur, par ordre de préférence.
    fn audio_codecs(self) -> &'static [&'static str] {
        match self {
            Container::Webm => &["libopus", "libvorbis"],
            Container::Avi => &["libmp3lame", "ac3"],
            _ => &["aac"],
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum VCodec {
    X264,
    X265,
    Av1,
}

impl VCodec {
    pub const ALL: [VCodec; 3] = [VCodec::X264, VCodec::X265, VCodec::Av1];

    pub fn label(self) -> &'static str {
        match self {
            VCodec::X264 => "x264",
            VCodec::X265 => "x265",
            VCodec::Av1 => "AV1",
        }
    }

    /// Encodeurs ffmpeg possibles, par ordre de préférence.
    fn encoders(self) -> &'static [&'static str] {
        match self {
            VCodec::X264 => &["libx264"],
            VCodec::X265 => &["libx265"],
            VCodec::Av1 => &["libsvtav1", "libaom-av1"],
        }
    }

    /// Valeur de `-crf` pour la qualité demandée.
    fn crf(self, q: Quality) -> u32 {
        let table = match self {
            VCodec::X264 => [18, 23, 28],
            VCodec::X265 => [22, 28, 32],
            VCodec::Av1 => [24, 32, 40],
        };
        table[q as usize]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Quality {
    High,
    Medium,
    Low,
}

impl Quality {
    const ALL: [Quality; 3] = [Quality::High, Quality::Medium, Quality::Low];

    fn label_key(self) -> &'static str {
        match self {
            Quality::High => "c.q_high",
            Quality::Medium => "c.q_medium",
            Quality::Low => "c.q_low",
        }
    }
}

/// Réglages mémorisés d'une session à l'autre.
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ConvSettings {
    pub target: Target,
    /// 0 : fréquence d'origine.
    pub rate: u32,
    /// 0 : canaux d'origine, sinon 1 (mono) ou 2 (stéréo).
    pub channels: u8,
    pub normalize: bool,
    pub out_dir: Option<PathBuf>,
    pub last_out_dir: Option<PathBuf>,
    /// ffmpeg choisi à la main (quand il n'est ni à côté de l'exécutable ni dans le PATH).
    pub ffmpeg: Option<PathBuf>,
    /// Débit du MP3 / OGG, en kb/s.
    pub kbps: u32,
    pub container: Container,
    pub codec: VCodec,
    pub quality: Quality,
    /// Profil de compression et tramage de l'export MVE.
    pub mve_profile: crate::mve_enc::Profile,
    pub mve_dither: bool,
    /// Taille de sortie MVE (0 = source) et conservation des proportions.
    pub mve_width: u32,
    pub mve_height: u32,
    pub mve_letterbox: bool,
    /// Images par seconde du MVE (0 = source).
    pub mve_fps: f32,
    pub mve_goal: GoalKind,
    /// Taille cible (Mo) ou débit cible (Ko/s) selon `mve_goal`.
    pub mve_goal_value: f32,
    pub mve_no_audio: bool,
    /// ACM : rapport signal/bruit visé (dB) et mode sans perte.
    pub acm_snr: f32,
    pub acm_lossless: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum GoalKind {
    #[default]
    None,
    Size,
    Rate,
}

impl Default for ConvSettings {
    fn default() -> Self {
        ConvSettings { target: Target::Wav16, rate: 0, channels: 0, normalize: false, out_dir: None, last_out_dir: None, ffmpeg: None, kbps: 192, container: Container::Mp4, codec: VCodec::X264, quality: Quality::Medium, mve_profile: Default::default(), mve_dither: false, mve_width: 0, mve_height: 0, mve_letterbox: true, mve_fps: 0.0, mve_goal: GoalKind::None, mve_goal_value: 20.0, mve_no_audio: false, acm_snr: 30.0, acm_lossless: false }
    }
}

/// Ce qui est converti : le fichier affiché.
#[derive(Clone)]
pub struct Source {
    pub path: PathBuf,
    pub pcm: Option<Pcm>,
    pub video: Option<Arc<Video>>,
    /// Image affichée de la vidéo.
    pub frame: usize,
    /// Conversion de plusieurs fichiers : `pcm` et `video` ne sont alors que des indications.
    pub batch: Option<BatchInfo>,
}

#[derive(Clone, Copy)]
pub struct BatchInfo {
    pub count: usize,
    pub audio: bool,
    pub video: bool,
}

impl Source {
    fn stem(&self) -> String {
        self.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "converti".into())
    }

    fn ext(&self) -> String {
        self.path.extension().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
    }

    /// Dossier du fichier (pour une archive : le dossier de l'archive).
    fn dir(&self) -> Option<PathBuf> {
        crate::dat::real_parent(&self.path)
    }

    pub fn has_audio(&self) -> bool {
        self.pcm.is_some() || self.batch.is_some_and(|b| b.audio)
    }

    pub fn has_video(&self) -> bool {
        self.video.is_some() || self.batch.is_some_and(|b| b.video)
    }

    /// Cibles proposées pour ce fichier.
    pub fn targets(&self) -> Vec<Target> {
        let mut v = Vec::new();
        if self.has_audio() {
            v.extend([Target::Wav16, Target::Wav8, Target::WavF32, Target::Raw16, Target::Mp3, Target::Ogg, Target::Flac, Target::AcmStereo, Target::AcmMono, Target::AcmFake]);
        }
        if self.has_video() {
            v.extend([Target::Video, Target::Mve]);
            if self.batch.is_none() {
                v.extend([Target::FramePng, Target::Sequence]);
            }
        }
        v.push(Target::Original);
        v
    }
}

pub struct ConvertUi {
    pub open: bool,
    pub s: ConvSettings,
    pub name: String,
    pub start: f32,
    pub end: f32,
    pub frame_first: usize,
    pub frame_last: usize,
    pub frame_step: usize,
    pub error: Option<String>,
    pub running: bool,
    /// Fichiers d'une conversion par lot (la fenêtre porte alors sur tous).
    pub batch: Option<(Vec<PathBuf>, BatchInfo)>,
    /// Son d'un autre fichier pour l'export MVE.
    pub mve_audio: Option<PathBuf>,
    pub run_start: Option<std::time::Instant>,
    /// ffmpeg trouvé (absent : les conversions qui en ont besoin sont refusées) et ses encodeurs, lus à la demande.
    pub ffmpeg: Option<PathBuf>,
    encoders: Option<HashSet<String>>,
}

pub enum Action {
    None,
    Close,
    Start,
}

/// Tâche prête à être exécutée dans un thread.
pub struct Job {
    pub source: Source,
    pub s: ConvSettings,
    pub out_dir: PathBuf,
    pub name: String,
    pub start: f32,
    pub end: f32,
    pub frame_first: usize,
    pub frame_last: usize,
    pub frame_step: usize,
    /// Son externe pour l'export MVE.
    pub ext_audio: Option<PathBuf>,
}

impl GoalKind {
    fn label_key(self) -> &'static str {
        match self {
            GoalKind::None => "c.mve_goal_none",
            GoalKind::Size => "c.mve_goal_size",
            GoalKind::Rate => "c.mve_goal_rate",
        }
    }
}

