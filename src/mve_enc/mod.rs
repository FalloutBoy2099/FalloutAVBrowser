//! Encodeur MVE (Interplay, profil 0x11 en 8 bits), port de `MveTools` (MediaTools) : un fichier au format lu par le lecteur de
//! Fallout 2 CE (`movie_lib.cc`) — en-tête de 14 octets par chunk, une surface, opcodes audio avec masque de piste, opcode de
//! cadence (04) et d'envoi du tampon (07) avec la plage de palette, minuteur à 16 bits, son environ une seconde en avance.
//!
//! Sans perte : chaque image est codée exactement (copies, mouvements, motifs de blocs) ; une image trop grosse pour un chunk
//! (64 Kio) est écrite sur plusieurs chunks, comme dans les films d'origine. La palette est unique pour toute la vidéo et
//! n'utilise que les entrées 1 à 254 (les jeux gardent la première et la dernière).

use crate::audio::Pcm;
use crate::mve::DPCM_TABLE;
use crate::video::{Video, VideoDecoder};
use anyhow::{Result, anyhow, bail};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

mod audio;
mod block;
mod encode;
mod palette;
mod patterns;
mod stream;

pub use encode::{encode_frames, encode_to_file};
pub use stream::{FrameSource, RgbaFrames};

const MAX_PAYLOAD: usize = 65535;
const VIDEO_HEADER: usize = 14;
const CHUNK_OVERHEAD: usize = 40;
const MAX_TIMER_RATE: i64 = 65535;
const MAX_AUDIO_BYTES: usize = 60_000;
const MAX_AUDIO_LEAD: i64 = 50;
const SHOWN_START: u16 = 1;
const SHOWN_COUNT: u16 = 254;
pub const AUDIO_RATE: u32 = 22050;

/// Profil de compression. « Haute qualité » code sans perte (comme MediaTools sans taille cible) ;
/// « Ancien » ne cherche aucun mouvement (plus rapide, fichiers plus gros).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub enum Profile {
    /// `Default` : ancien nom, lu dans les réglages déjà enregistrés.
    #[default]
    #[serde(alias = "Default")]
    HighQuality,
    Old,
}

impl Profile {
    pub const ALL: [Profile; 2] = [Profile::HighQuality, Profile::Old];

    pub fn label_key(self) -> &'static str {
        match self {
            Profile::HighQuality => "c.mve_prof_hq",
            Profile::Old => "c.mve_prof_old",
        }
    }
}

/// Objectif de taille : la tolérance de couleur des copies approximatives est relevée jusqu'à ce que le fichier tienne.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Goal {
    #[default]
    None,
    SizeMiB(f64),
    RateKiBs(f64),
}

#[derive(Clone, Default)]
pub struct Options {
    pub profile: Profile,
    /// Tramage Floyd-Steinberg quand l'image doit être quantifiée (plus de couleurs que la palette).
    pub dither: bool,
    /// Taille de sortie (0 = celle de la source ; si une seule est donnée, l'autre suit les proportions).
    pub width: usize,
    pub height: usize,
    /// Conserver les proportions de la source (bandes noires) au lieu d'étirer l'image.
    pub letterbox: bool,
    /// Images par seconde (0 = celles de la source).
    pub fps: f64,
    /// Plage d'images de la source, numérotées à partir de 1 (`last` = 0 : jusqu'à la fin).
    pub first: usize,
    pub last: usize,
    pub goal: Goal,
    pub no_audio: bool,
    /// Son à utiliser à la place de celui de la vidéo.
    pub audio: Option<Pcm>,
}

