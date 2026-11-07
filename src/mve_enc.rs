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

// Opcodes de blocs (nibbles de la carte de décodage).
const COPY_PREV: u8 = 0x0;
const COPY_PREV2: u8 = 0x1;
const MOTION_PREV2: u8 = 0x2;
const MOTION_CUR: u8 = 0x3;
const MOTION_SMALL: u8 = 0x4;
const MOTION_PREV: u8 = 0x5;
const TWO_COLOR: u8 = 0x7;
const TWO_COLOR_SPLIT: u8 = 0x8;
const FOUR_COLOR: u8 = 0x9;
const FOUR_COLOR_SPLIT: u8 = 0xA;
const RAW: u8 = 0xB;
const SIXTEEN: u8 = 0xC;
const FOUR_QUADS: u8 = 0xD;
const SOLID: u8 = 0xE;
const DITHER: u8 = 0xF;

// --------------------------------------------------------------------------- palette

type Rgb = [u8; 3];

/// Choisit au plus `max` couleurs (découpe médiane sur un histogramme à 6 bits par canal).
fn median_cut(hist: &[u64], max: usize) -> Vec<Rgb> {
    #[derive(Clone, Copy)]
    struct C([i32; 3], u64);
    let mut all: Vec<C> = Vec::new();
    for (i, &n) in hist.iter().enumerate() {
        if n != 0 {
            let ex = |l: usize| (l << 2) as i32;
            all.push(C([ex(i >> 12), ex((i >> 6) & 63), ex(i & 63)], n));
        }
    }
    let mut boxes: Vec<Vec<C>> = vec![all];
    let weight = |b: &Vec<C>| b.iter().map(|c| c.1).sum::<u64>();
    while boxes.len() < max {
        let mut best = None;
        let mut bw = 0;
        for (i, b) in boxes.iter().enumerate() {
            let w = weight(b);
            if b.len() > 1 && w > bw {
                best = Some(i);
                bw = w;
            }
        }
        let Some(i) = best else { break };
        let b = &mut boxes[i];
        let mut widest = 0;
        let (mut lo, mut hi) = ([255; 3], [0; 3]);
        for c in b.iter() {
            for ch in 0..3 {
                lo[ch] = lo[ch].min(c.0[ch]);
                hi[ch] = hi[ch].max(c.0[ch]);
            }
        }
        for ch in 1..3 {
            if hi[ch] - lo[ch] > hi[widest] - lo[widest] {
                widest = ch;
            }
        }
        b.sort_by_key(|c| c.0[widest]);
        let half = bw / 2;
        let (mut run, mut cut) = (0, 0);
        while cut < b.len() - 1 {
            run += b[cut].1;
            if run >= half {
                break;
            }
            cut += 1;
        }
        let upper = b.split_off(cut + 1);
        boxes.push(upper);
    }
    boxes
        .iter()
        .map(|b| {
            let t: f64 = b.iter().map(|c| c.1 as f64).sum();
            if t == 0.0 {
                return [0, 0, 0];
            }
            let avg = |ch: usize| (b.iter().map(|c| c.0[ch] as f64 * c.1 as f64).sum::<f64>() / t).round() as u8;
            [avg(0), avg(1), avg(2)]
        })
        .collect()
}

/// Palette de 256 entrées : couleurs réelles sur 1..=254 (exactes si la vidéo en compte au plus 254 à 6 bits par canal,
/// précision de la palette MVE), 0 noir et 255 blanc.
fn build_palette(samples: &[Vec<u8>]) -> Vec<Rgb> {
    let mut hist = vec![0u64; 1 << 18];
    for f in samples {
        for p in f.chunks_exact(4) {
            hist[((p[0] as usize >> 2) << 12) | ((p[1] as usize >> 2) << 6) | (p[2] as usize >> 2)] += 1;
        }
    }
    let colors = median_cut(&hist, 254);
    let mut pal = vec![[0u8; 3]; 256];
    pal[255] = [255, 255, 255];
    for i in 1..=254 {
        pal[i] = colors.get(i - 1).or(colors.last()).copied().unwrap_or([0, 0, 0]);
    }
    // Les couleurs du MVE sont sur 6 bits : on les arrondit comme le lecteur les restituera.
    for c in &mut pal {
        for v in c.iter_mut() {
            *v = (*v >> 2) << 2;
        }
    }
    pal
}

const CACHE_BITS: u32 = 18;

struct Matcher {
    pal: Vec<Rgb>,
    keys: Vec<i32>,
    vals: Vec<u8>,
}

impl Matcher {
    fn new(pal: Vec<Rgb>) -> Self {
        Matcher { pal, keys: vec![-1; 1 << CACHE_BITS], vals: vec![0; 1 << CACHE_BITS] }
    }

    fn find(&mut self, r: u8, g: u8, b: u8) -> u8 {
        let key = ((r as i32) << 16) | ((g as i32) << 8) | b as i32;
        let slot = ((key as u32).wrapping_mul(2654435761) >> (32 - CACHE_BITS)) as usize;
        if self.keys[slot] == key {
            return self.vals[slot];
        }
        let (mut best, mut bd) = (1usize, i32::MAX);
        for i in 1..=254 {
            let c = self.pal[i];
            let (dr, dg, db) = (c[0] as i32 - r as i32, c[1] as i32 - g as i32, c[2] as i32 - b as i32);
            let d = dr * dr + dg * dg + db * db;
            if d < bd {
                bd = d;
                best = i;
                if d == 0 {
                    break;
                }
            }
        }
        self.keys[slot] = key;
        self.vals[slot] = best as u8;
        best as u8
    }
}

// --------------------------------------------------------------------------- motifs de blocs

type Pat = fn(&[u8], usize, usize, usize) -> Option<(u8, Vec<u8>)>;

#[inline]
fn px(f: &[u8], w: usize, x: usize, y: usize) -> u8 {
    f[y * w + x]
}

fn ensure_greater(c: &mut [u8], a: usize, b: usize) {
    if c[a] < c[b] {
        c.swap(a, b);
    } else if c[a] == c[b] {
        if c[a] > 0 {
            c[b] = c[a] - 1;
        } else {
            c[a] = 1;
        }
    }
}

fn find_index(colors: &[u8], v: u8) -> u64 {
    colors.iter().position(|&c| c == v).unwrap_or(0) as u64
}

/// Couleurs d'une zone dans l'ordre d'apparition, complétées par la dernière jusqu'à `max` ; `None` s'il y en a plus.
fn collect(f: &[u8], w: usize, bx: usize, by: usize, cw: usize, ch: usize, max: usize) -> Option<Vec<u8>> {
    let mut found: Vec<u8> = Vec::with_capacity(4);
    for y in 0..ch {
        for x in 0..cw {
            let v = px(f, w, bx + x, by + y);
            if found.contains(&v) {
                continue;
            }
            if found.len() == max {
                return None;
            }
            found.push(v);
        }
    }
    let last = *found.last()?;
    found.resize(max, last);
    Some(found)
}

fn at_most_colors(f: &[u8], w: usize, bx: usize, by: usize, max: usize) -> bool {
    let mut found = [0u8; 4];
    let mut n = 0;
    for y in 0..8 {
        for x in 0..8 {
            let v = px(f, w, bx + x, by + y);
            if found[..n].contains(&v) {
                continue;
            }
            if n == max {
                return false;
            }
            found[n] = v;
            n += 1;
        }
    }
    true
}

fn solid_color(f: &[u8], w: usize, bx: usize, by: usize) -> Option<u8> {
    let c = px(f, w, bx, by);
    for y in 0..8 {
        if f[(by + y) * w + bx..(by + y) * w + bx + 8].iter().any(|&v| v != c) {
            return None;
        }
    }
    Some(c)
}

fn two_colors(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, u8)> {
    let c0 = px(f, w, bx, by);
    let mut c1 = c0;
    for y in 0..8 {
        for x in 0..8 {
            let v = px(f, w, bx + x, by + y);
            if v != c0 && v != c1 {
                if c1 == c0 {
                    c1 = v;
                } else {
                    return None;
                }
            }
        }
    }
    (c0 != c1).then_some((c0, c1))
}

fn p_solid(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    solid_color(f, w, bx, by).map(|c| (SOLID, vec![c]))
}

fn p_four_blocks(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    let mut colors = Vec::with_capacity(4);
    for band in 0..2 {
        let y0 = by + band * 4;
        for half in 0..2 {
            let x0 = bx + half * 4;
            let c = px(f, w, x0, y0);
            for y in 0..4 {
                for x in 0..4 {
                    if px(f, w, x0 + x, y0 + y) != c {
                        return None;
                    }
                }
            }
            colors.push(c);
        }
    }
    Some((FOUR_QUADS, colors))
}

fn p_dither(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    let (c0, c1) = (px(f, w, bx, by), px(f, w, bx + 1, by));
    if c0 == c1 {
        return None;
    }
    for y in 0..8 {
        for x in 0..8 {
            if px(f, w, bx + x, by + y) != if (x ^ y) & 1 == 0 { c0 } else { c1 } {
                return None;
            }
        }
    }
    Some((DITHER, vec![c0, c1]))
}

fn p_two_color(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    let (mut c0, mut c1) = two_colors(f, w, bx, by)?;
    if c0 > c1 {
        std::mem::swap(&mut c0, &mut c1);
    }
    let mut d = vec![c0, c1];
    for y in 0..8 {
        let mut flags = 0u8;
        for x in 0..8 {
            if px(f, w, bx + x, by + y) == c1 {
                flags |= 1 << x;
            }
        }
        d.push(flags);
    }
    Some((TWO_COLOR, d))
}

fn p_two_color_scaled(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    let (a, b) = two_colors(f, w, bx, by)?;
    let (high, low) = (a.max(b), a.min(b));
    let mut flags = 0u16;
    for cy in 0..4 {
        for cx in 0..4 {
            let (x, y) = (bx + cx * 2, by + cy * 2);
            let c = px(f, w, x, y);
            if px(f, w, x + 1, y) != c || px(f, w, x, y + 1) != c || px(f, w, x + 1, y + 1) != c {
                return None;
            }
            if c == low {
                flags |= 1 << (cy * 4 + cx);
            }
        }
    }
    let mut d = vec![high, low];
    d.extend(flags.to_le_bytes());
    Some((TWO_COLOR, d))
}

fn collect_half(f: &[u8], w: usize, bx: usize, by: usize, vertical: bool, half: usize, max: usize) -> Option<Vec<u8>> {
    let (hw, hh) = if vertical { (4, 8) } else { (8, 4) };
    let (hx, hy) = if vertical { (bx + half * 4, by) } else { (bx, by + half * 4) };
    collect(f, w, hx, hy, hw, hh, max)
}

fn half_xy(bx: usize, by: usize, vertical: bool, half: usize, i: usize) -> (usize, usize) {
    if vertical { (bx + half * 4 + i % 4, by + i / 4) } else { (bx + i % 8, by + half * 4 + i / 8) }
}

fn four_halves(f: &[u8], w: usize, bx: usize, by: usize, vertical: bool) -> Option<(u8, Vec<u8>)> {
    let mut tables: Vec<Vec<u8>> = Vec::new();
    for half in 0..2 {
        let mut t = collect_half(f, w, bx, by, vertical, half, 4)?;
        t.sort_unstable();
        tables.push(t);
    }
    ensure_greater(&mut tables[0], 0, 1);
    if !vertical {
        ensure_greater(&mut tables[1], 0, 1);
    }
    let mut d = Vec::new();
    for half in 0..2 {
        d.extend(&tables[half]);
        let mut flags = 0u64;
        for i in 0..32 {
            let (x, y) = half_xy(bx, by, vertical, half, i);
            flags |= find_index(&tables[half], px(f, w, x, y)) << (2 * i);
        }
        d.extend(flags.to_le_bytes());
    }
    Some((FOUR_COLOR_SPLIT, d))
}

fn p_four_halves(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    four_halves(f, w, bx, by, true).or_else(|| four_halves(f, w, bx, by, false))
}

fn two_halves(f: &[u8], w: usize, bx: usize, by: usize, vertical: bool) -> Option<(u8, Vec<u8>)> {
    let mut hc: Vec<Vec<u8>> = Vec::new();
    for half in 0..2 {
        hc.push(collect_half(f, w, bx, by, vertical, half, 2)?);
    }
    ensure_greater(&mut hc[0], 0, 1);
    if !vertical {
        ensure_greater(&mut hc[1], 0, 1);
    } else if hc[1][0] > hc[1][1] {
        hc[1].swap(0, 1);
    }
    let mut d = Vec::new();
    for half in 0..2 {
        d.push(hc[half][0]);
        d.push(hc[half][1]);
        let mut flags = 0u32;
        for i in (0..32).rev() {
            flags <<= 1;
            let (x, y) = half_xy(bx, by, vertical, half, i);
            if px(f, w, x, y) == hc[half][1] {
                flags |= 1;
            }
        }
        d.extend(flags.to_le_bytes());
    }
    Some((TWO_COLOR_SPLIT, d))
}

fn p_two_split(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    if let Some(r) = two_halves(f, w, bx, by, true) {
        return Some(r);
    }
    if let Some(r) = two_halves(f, w, bx, by, false) {
        return Some(r);
    }
    let mut quads: Vec<Vec<u8>> = Vec::new();
    for q in 0..4 {
        let (qx, qy) = (bx + q / 2 * 4, by + q % 2 * 4);
        let mut c = collect(f, w, qx, qy, 4, 4, 2)?;
        if c[0] > c[1] {
            c.swap(0, 1);
        }
        quads.push(c);
    }
    let mut d = Vec::new();
    for q in 0..4 {
        let (qx, qy) = (bx + q / 2 * 4, by + q % 2 * 4);
        d.push(quads[q][0]);
        d.push(quads[q][1]);
        let mut flags = 0u16;
        for y in (0..4).rev() {
            for x in (0..4).rev() {
                flags <<= 1;
                if px(f, w, qx + x, qy + y) == quads[q][1] {
                    flags |= 1;
                }
            }
        }
        d.extend(flags.to_le_bytes());
    }
    Some((TWO_COLOR_SPLIT, d))
}

fn p_sixteen(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    let mut d = Vec::with_capacity(16);
    for y in (0..8).step_by(2) {
        for x in (0..8).step_by(2) {
            let c = px(f, w, bx + x, by + y);
            if px(f, w, bx + x + 1, by + y) != c || px(f, w, bx + x, by + y + 1) != c || px(f, w, bx + x + 1, by + y + 1) != c {
                return None;
            }
            d.push(c);
        }
    }
    Some((SIXTEEN, d))
}

fn p_four_scaled(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    // 2x2
    if let Some(mut colors) = collect(f, w, bx, by, 8, 8, 4) {
        let ok = (0..8).step_by(2).all(|y| {
            (0..8).step_by(2).all(|x| {
                let c = px(f, w, bx + x, by + y);
                px(f, w, bx + x + 1, by + y) == c && px(f, w, bx + x, by + y + 1) == c && px(f, w, bx + x + 1, by + y + 1) == c
            })
        });
        if ok {
            colors.sort_unstable();
            ensure_greater(&mut colors, 2, 3);
            let mut flags = 0u32;
            for y in [6, 4, 2, 0] {
                for x in [6, 4, 2, 0] {
                    flags <<= 2;
                    flags |= find_index(&colors, px(f, w, bx + x, by + y)) as u32;
                }
            }
            let mut d = colors.clone();
            d.extend(flags.to_le_bytes());
            return Some((FOUR_COLOR, d));
        }
    }
    // paires horizontales
    if let Some(mut colors) = collect(f, w, bx, by, 8, 8, 4) {
        let ok = (0..8).all(|y| (0..8).step_by(2).all(|x| px(f, w, bx + x, by + y) == px(f, w, bx + x + 1, by + y)));
        if ok {
            colors.sort_unstable();
            ensure_greater(&mut colors, 0, 1);
            if colors[2] > colors[3] {
                colors.swap(2, 3);
            }
            let mut flags = 0u64;
            for y in (0..8).rev() {
                for x in [6, 4, 2, 0] {
                    flags <<= 2;
                    flags |= find_index(&colors, px(f, w, bx + x, by + y));
                }
            }
            let mut d = colors.clone();
            d.extend(flags.to_le_bytes());
            return Some((FOUR_COLOR, d));
        }
    }
    // paires verticales
    let mut colors = collect(f, w, bx, by, 8, 8, 4)?;
    if !(0..8).step_by(2).all(|y| (0..8).all(|x| px(f, w, bx + x, by + y) == px(f, w, bx + x, by + y + 1))) {
        return None;
    }
    colors.sort_unstable();
    ensure_greater(&mut colors, 0, 1);
    ensure_greater(&mut colors, 2, 3);
    let mut flags = 0u64;
    for y in [6, 4, 2, 0] {
        for x in (0..8).rev() {
            flags <<= 2;
            flags |= find_index(&colors, px(f, w, bx + x, by + y));
        }
    }
    let mut d = colors.clone();
    d.extend(flags.to_le_bytes());
    Some((FOUR_COLOR, d))
}

fn p_four_color(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    let mut colors = collect(f, w, bx, by, 8, 8, 4)?;
    colors.sort_unstable();
    let mut d = colors.clone();
    for y in 0..8 {
        let mut flags = 0u16;
        for x in (0..8).rev() {
            flags <<= 2;
            flags |= find_index(&colors, px(f, w, bx + x, by + y)) as u16;
        }
        d.extend(flags.to_le_bytes());
    }
    Some((FOUR_COLOR, d))
}

fn p_four_split(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    let mut quads: Vec<Vec<u8>> = Vec::new();
    for q in 0..4 {
        let (qx, qy) = (bx + q / 2 * 4, by + q % 2 * 4);
        let mut c = collect(f, w, qx, qy, 4, 4, 4)?;
        c.sort_unstable();
        quads.push(c);
    }
    let mut d = Vec::new();
    for q in 0..4 {
        let (qx, qy) = (bx + q / 2 * 4, by + q % 2 * 4);
        d.extend(&quads[q]);
        let mut flags = 0u32;
        for y in (0..4).rev() {
            for x in (0..4).rev() {
                flags <<= 2;
                flags |= find_index(&quads[q], px(f, w, qx + x, qy + y)) as u32;
            }
        }
        d.extend(flags.to_le_bytes());
    }
    Some((FOUR_COLOR_SPLIT, d))
}

const FEW_COLOR_PATTERNS: [Pat; 7] = [p_solid, p_four_blocks, p_dither, p_two_color, p_two_color_scaled, p_four_scaled, p_four_color];
const PART_PATTERNS: [Pat; 4] = [p_two_split, p_sixteen, p_four_split, p_four_halves];

/// Écrit le bloc avec le plus petit des motifs qui le décrivent, sinon ses 64 pixels bruts.
fn encode_content(f: &[u8], w: usize, bx: usize, by: usize, ops: &mut Vec<u8>, out: &mut Vec<u8>) {
    let mut best: Option<(u8, Vec<u8>)> = None;
    let mut best_size = 64;
    let few = at_most_colors(f, w, bx, by, 4);
    let list: Vec<Pat> = if few { FEW_COLOR_PATTERNS.iter().chain(PART_PATTERNS.iter()).copied().collect() } else { PART_PATTERNS.to_vec() };
    for p in list {
        if let Some((op, data)) = p(f, w, bx, by)
            && data.len() < best_size
        {
            best_size = data.len();
            best = Some((op, data));
        }
    }
    match best {
        Some((op, data)) => {
            ops.push(op);
            out.extend(data);
        }
        None => {
            ops.push(RAW);
            for y in 0..8 {
                out.extend_from_slice(&f[(by + y) * w + bx..(by + y) * w + bx + 8]);
            }
        }
    }
}

// --------------------------------------------------------------------------- mouvements

fn blocks_equal(a: &[u8], ax: usize, ay: usize, b: &[u8], bx: usize, by: usize, w: usize) -> bool {
    (0..8).all(|y| a[(ay + y) * w + ax..(ay + y) * w + ax + 8] == b[(by + y) * w + bx..(by + y) * w + bx + 8])
}

/// Le déplacement d'un octet (256 possibilités) : (code, dx, dy) vus depuis le bloc à écrire.
fn move_table(from_picture: bool) -> Vec<(u8, i32, i32)> {
    (0..256)
        .map(|code: i32| {
            let (x, y) = if code < 56 { (8 + code % 7, code / 7) } else { (-14 + (code - 56) % 29, 8 + (code - 56) / 29) };
            if from_picture { (code as u8, -x, -y) } else { (code as u8, x, y) }
        })
        .collect()
}

/// Cherche dans l'image précédente (à ±32 pixels) une copie exacte du bloc ; le premier trouvé dans l'ordre historique :
/// petits déplacements (-8..7) par lignes, puis les grands. Renvoie (dx, dy, petit).
fn find_prev_motion(f: &[u8], prev: &[u8], w: usize, h: usize, bx: usize, by: usize) -> Option<(i32, i32, bool)> {
    const REACH: i32 = 32;
    let min_x = (bx as i32 - REACH).max(0);
    let max_x = (w as i32 - 8).min(bx as i32 + REACH - 1);
    let min_y = (by as i32 - REACH).max(0);
    let max_y = (h as i32 - 8).min(by as i32 + REACH - 1);
    if min_x > max_x || min_y > max_y {
        return None;
    }
    let first = f[by * w + bx];
    let test = |dx: i32, dy: i32| -> bool {
        let (sx, sy) = (bx as i32 + dx, by as i32 + dy);
        if sx < min_x || sx > max_x || sy < min_y || sy > max_y || (dx == 0 && dy == 0) {
            return false;
        }
        let (sx, sy) = (sx as usize, sy as usize);
        prev[sy * w + sx] == first && blocks_equal(f, bx, by, prev, sx, sy, w)
    };
    for dy in -8..8 {
        for dx in -8..8 {
            if test(dx, dy) {
                return Some((dx, dy, true));
            }
        }
    }
    for dy in -REACH..REACH {
        for dx in -REACH..REACH {
            if (-8..8).contains(&dx) && (-8..8).contains(&dy) {
                continue;
            }
            if test(dx, dy) {
                return Some((dx, dy, false));
            }
        }
    }
    None
}

struct Enc {
    w: usize,
    h: usize,
    moves_pic: Vec<(u8, i32, i32)>,
    moves_old: Vec<(u8, i32, i32)>,
    allow_motion: bool,
    /// Écart de couleur (par canal) accepté pour copier un bloc d'une image précédente ; palette de l'image en cours.
    tol: i32,
    pal: Vec<Rgb>,
}

impl Enc {
    fn new(w: usize, h: usize) -> Enc {
        Enc { w, h, moves_pic: move_table(true), moves_old: move_table(false), allow_motion: true, tol: 0, pal: vec![[0; 3]; 256] }
    }

    fn move_in_page(&self, f: &[u8], source: &[u8], moves: &[(u8, i32, i32)], op: u8, bx: usize, by: usize, ops: &mut Vec<u8>, out: &mut Vec<u8>) -> bool {
        for &(code, dx, dy) in moves {
            let (sx, sy) = (bx as i32 + dx, by as i32 + dy);
            if sx < 0 || sy < 0 || sx > self.w as i32 - 8 || sy > self.h as i32 - 8 {
                continue;
            }
            if blocks_equal(f, bx, by, source, sx as usize, sy as usize, self.w) {
                ops.push(op);
                out.push(code);
                return true;
            }
        }
        false
    }

    /// Copie le bloc de `reference` s'il en est proche (à `tol` près par canal) : `f` est alors modifié.
    fn copy_similar(&self, f: &mut [u8], reference: &[u8], bx: usize, by: usize) -> bool {
        let w = self.w;
        let close = |a: u8, b: u8| {
            let (x, y) = (self.pal[a as usize], self.pal[b as usize]);
            (0..3).all(|c| (x[c] as i32 - y[c] as i32).abs() <= self.tol)
        };
        for y in 0..8 {
            for x in 0..8 {
                let o = (by + y) * w + bx + x;
                if f[o] != reference[o] && !close(f[o], reference[o]) {
                    return false;
                }
            }
        }
        for y in 0..8 {
            let o = (by + y) * w + bx;
            f[o..o + 8].copy_from_slice(&reference[o..o + 8]);
        }
        true
    }

    fn encode_block(&self, f: &mut [u8], prev: Option<&[u8]>, prev2: Option<&[u8]>, bx: usize, by: usize, ops: &mut Vec<u8>, out: &mut Vec<u8>) {
        let w = self.w;
        if let Some(p) = prev
            && blocks_equal(f, bx, by, p, bx, by, w)
        {
            ops.push(COPY_PREV);
            return;
        }
        if let Some(p) = prev2
            && blocks_equal(f, bx, by, p, bx, by, w)
        {
            ops.push(COPY_PREV2);
            return;
        }
        if let Some((op, d)) = p_solid(f, w, bx, by) {
            ops.push(op);
            out.extend(d);
            return;
        }
        if self.allow_motion {
            // Mouvements : du plus économe (1 octet) au plus coûteux (2 octets).
            let mut long = None;
            if let Some(p) = prev
                && let Some((dx, dy, small)) = find_prev_motion(f, p, w, self.h, bx, by)
            {
                if small {
                    ops.push(MOTION_SMALL);
                    out.push(((dx + 8) | ((dy + 8) << 4)) as u8);
                    return;
                }
                long = Some((dx, dy));
            }
            if self.move_in_page(f, f, &self.moves_pic, MOTION_CUR, bx, by, ops, out) {
                return;
            }
            if let Some(p2) = prev2
                && self.move_in_page(f, p2, &self.moves_old, MOTION_PREV2, bx, by, ops, out)
            {
                return;
            }
            if let Some((dx, dy)) = long {
                ops.push(MOTION_PREV);
                out.push(dx as i8 as u8);
                out.push(dy as i8 as u8);
                return;
            }
        }
        // Copies approximatives, seulement quand aucune copie exacte n'existe.
        if self.tol > 0 {
            if let Some(p) = prev
                && self.copy_similar(f, p, bx, by)
            {
                ops.push(COPY_PREV);
                return;
            }
            if let Some(p2) = prev2
                && self.copy_similar(f, p2, bx, by)
            {
                ops.push(COPY_PREV2);
                return;
            }
        }
        encode_content(f, w, bx, by, ops, out);
    }

    /// Image entière dans un seul chunk : (carte de décodage, données vidéo avec 14 octets de préambule).
    fn encode_frame(&self, f: &mut [u8], prev: Option<&[u8]>, prev2: Option<&[u8]>) -> (Vec<u8>, Vec<u8>) {
        let mut ops = Vec::new();
        let mut out = vec![0u8; VIDEO_HEADER];
        for by in (0..self.h).step_by(8) {
            for bx in (0..self.w).step_by(8) {
                self.encode_block(f, prev, prev2, bx, by, &mut ops, &mut out);
            }
        }
        (pack_nibbles(&ops), out)
    }

    /// Image trop grosse : plusieurs chunks, chacun réécrit les blocs que son budget permet ; les autres gardent la page
    /// (opcode « copie de l'image d'avant la dernière »).
    fn encode_chunks(&self, f: &mut [u8], prev: Option<&[u8]>, prev2: Option<&[u8]>, budget: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let count = self.w / 8 * (self.h / 8);
        let mut ops = vec![COPY_PREV2; count];
        let mut chunks = Vec::new();
        let mut data = vec![0u8; VIDEO_HEADER];
        let (mut in_chunk, mut index) = (0, 0);
        for by in (0..self.h).step_by(8) {
            for bx in (0..self.w).step_by(8) {
                let (mut bo, mut bd) = (Vec::new(), Vec::new());
                self.encode_block(f, prev, prev2, bx, by, &mut bo, &mut bd);
                if in_chunk > 0 && data.len() - VIDEO_HEADER + bd.len() > budget {
                    chunks.push((pack_nibbles(&ops), std::mem::replace(&mut data, vec![0u8; VIDEO_HEADER])));
                    ops.fill(COPY_PREV2);
                    in_chunk = 0;
                }
                ops[index] = bo[0];
                index += 1;
                data.extend(bd);
                in_chunk += 1;
            }
        }
        chunks.push((pack_nibbles(&ops), data));
        chunks
    }
}

fn pack_nibbles(ops: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; ops.len().div_ceil(2)];
    for (i, &o) in ops.iter().enumerate() {
        if i & 1 == 0 {
            r[i / 2] |= o & 0x0F;
        } else {
            r[i / 2] |= o << 4;
        }
    }
    r
}

// --------------------------------------------------------------------------- audio

fn closest_delta(delta: i32) -> u8 {
    let (mut best, mut bd) = (0usize, i32::MAX);
    for (i, &t) in DPCM_TABLE.iter().enumerate() {
        let d = (delta - t as i32).abs();
        if d < bd {
            bd = d;
            best = i;
            if d == 0 {
                break;
            }
        }
    }
    best as u8
}

/// Charge utile d'un opcode audio : séquence, masque de piste (1), taille décompressée, premier échantillon de chaque canal,
/// puis un indice de delta par échantillon.
fn dpcm_encode(samples: &[i16], channels: usize, seq: u16) -> Vec<u8> {
    let aligned = samples.len() - samples.len() % channels;
    if aligned == 0 {
        return Vec::new();
    }
    let mut o = Vec::with_capacity(aligned + 16);
    o.extend(seq.to_le_bytes());
    o.extend(1u16.to_le_bytes());
    o.extend(((aligned * 2) as u16).to_le_bytes());
    let mut pred = vec![0i32; channels];
    for c in 0..channels {
        pred[c] = samples[c] as i32;
        o.extend((samples[c]).to_le_bytes());
    }
    for i in channels..aligned {
        let c = i % channels;
        let idx = closest_delta(samples[i] as i32 - pred[c]);
        pred[c] = (pred[c] + DPCM_TABLE[idx as usize] as i32).clamp(-32768, 32767);
        o.push(idx);
    }
    o
}

struct AudioFramer<'a> {
    samples: &'a [i16],
    channels: usize,
    rate: u32,
    fps: f64,
    offset: usize,
    index: u64,
    seq: u16,
}

impl AudioFramer<'_> {
    /// Opcode audio de la prochaine tranche de son (une par image), ou `None` quand tout est écrit.
    fn next(&mut self) -> Option<Vec<u8>> {
        let block = self.channels * 2;
        while self.offset < self.samples.len() {
            let target = ((self.index + 1) as f64 * self.rate as f64 / self.fps).round() as usize;
            self.index += 1;
            let target_off = (target * self.channels).min(self.samples.len());
            let max_vals = MAX_AUDIO_BYTES / block * block / 2;
            let size = target_off.saturating_sub(self.offset).min(max_vals);
            if size == 0 {
                continue;
            }
            let payload = dpcm_encode(&self.samples[self.offset..self.offset + size], self.channels, self.seq);
            self.offset += size;
            if payload.is_empty() {
                continue;
            }
            self.seq = self.seq.wrapping_add(1);
            return opcode(0x08, 0, &payload).ok();
        }
        None
    }
}

// --------------------------------------------------------------------------- écriture

fn opcode(t: u8, ver: u8, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD {
        bail!("opcode MVE 0x{t:02X} trop grand ({} octets)", payload.len());
    }
    let mut o = Vec::with_capacity(payload.len() + 4);
    o.extend((payload.len() as u16).to_le_bytes());
    o.push(t);
    o.push(ver);
    o.extend(payload);
    Ok(o)
}

fn chunk<W: Write>(w: &mut W, kind: u16, payload: &[u8]) -> Result<()> {
    if payload.len() > MAX_PAYLOAD {
        bail!("chunk MVE 0x{kind:04X} trop grand ({} octets)", payload.len());
    }
    w.write_all(&(payload.len() as u16).to_le_bytes())?;
    w.write_all(&kind.to_le_bytes())?;
    w.write_all(payload)?;
    Ok(())
}

fn palette_opcode(pal: &[Rgb]) -> Result<Vec<u8>> {
    let mut pp = Vec::new();
    pp.extend(0u16.to_le_bytes());
    pp.extend(256u16.to_le_bytes());
    for c in pal {
        pp.extend([c[0] >> 2, c[1] >> 2, c[2] >> 2]);
    }
    opcode(0x0C, 0, &pp)
}

fn send_buffer(apply: bool) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend((if apply { SHOWN_START } else { 0 }).to_le_bytes());
    p.extend((if apply { SHOWN_COUNT } else { 0 }).to_le_bytes());
    p.extend(0u16.to_le_bytes());
    p
}

struct FrameCtx {
    number: u16,
    bx: usize,
    by: usize,
    apply_palette: bool,
    timer: Option<Vec<u8>>,
    palette: Option<Vec<u8>>,
    audio: Option<Vec<u8>>,
}

fn frame_chunk<W: Write>(w: &mut W, c: &FrameCtx, map: &[u8], video: &mut [u8], first: bool, last: bool) -> Result<()> {
    video[0..2].copy_from_slice(&c.number.to_le_bytes());
    video[2..4].copy_from_slice(&c.number.wrapping_sub(1).to_le_bytes());
    video[4..8].fill(0);
    video[8..10].copy_from_slice(&(c.bx as u16).to_le_bytes());
    video[10..12].copy_from_slice(&(c.by as u16).to_le_bytes());
    video[12..14].copy_from_slice(&(first as u16).to_le_bytes());
    let mut p = Vec::new();
    if first && let Some(t) = &c.timer {
        p.extend(t);
    }
    if first && let Some(pal) = &c.palette {
        p.extend(pal);
    }
    p.extend(opcode(0x0F, 0, map)?);
    if last && let Some(a) = &c.audio {
        p.extend(a);
    }
    p.extend(opcode(0x11, 3, video)?);
    if last {
        p.extend(opcode(0x04, 0, &[])?);
        p.extend(opcode(0x07, 1, &send_buffer(c.apply_palette))?);
    }
    p.extend(opcode(0x01, 0, &[])?);
    chunk(w, 3, &p)
}

fn timer_payload(fps: f64) -> Vec<u8> {
    let micros = ((1_000_000.0 / fps).round() as i64).max(1);
    let sub = ((micros + MAX_TIMER_RATE - 1) / MAX_TIMER_RATE).clamp(1, 65535);
    let rate = ((micros as f64 / sub as f64).round() as i64).clamp(1, MAX_TIMER_RATE);
    let mut p = Vec::new();
    p.extend((rate as u32).to_le_bytes());
    p.extend((sub as u16).to_le_bytes());
    p
}

/// Rééchantillonne (linéaire) vers `rate`.
fn resample(p: &Pcm, rate: u32) -> Vec<i16> {
    if p.rate == rate || p.rate == 0 {
        return p.samples.to_vec();
    }
    let ch = p.channels.max(1) as usize;
    let frames = p.frames();
    let n = (frames as f64 * rate as f64 / p.rate as f64).round() as usize;
    let step = p.rate as f64 / rate as f64;
    let mut out = Vec::with_capacity(n * ch);
    for i in 0..n {
        let pos = i as f64 * step;
        let j = (pos as usize).min(frames.saturating_sub(1));
        let k = (j + 1).min(frames.saturating_sub(1));
        let t = pos - j as f64;
        for c in 0..ch {
            let (a, b) = (p.samples[j * ch + c] as f64, p.samples[k * ch + c] as f64);
            out.push((a + (b - a) * t).round() as i16);
        }
    }
    out
}

/// Image redimensionnée (plus proche voisin) en couleurs 0xRRGGBB ; avec `letterbox`, la source garde ses proportions
/// (bandes noires).
fn to_px24(rgba: &[u8], sw: usize, sh: usize, dw: usize, dh: usize, letterbox: bool) -> Vec<u32> {
    let mut out = vec![0u32; dw * dh];
    let (iw, ih) = if letterbox {
        let k = (dw as f64 / sw as f64).min(dh as f64 / sh as f64);
        (((sw as f64 * k).round() as usize).clamp(1, dw), ((sh as f64 * k).round() as usize).clamp(1, dh))
    } else {
        (dw, dh)
    };
    let (ox, oy) = ((dw - iw) / 2, (dh - ih) / 2);
    for y in oy..oy + ih {
        let sy = ((y - oy) * sh / ih).min(sh - 1);
        for x in ox..ox + iw {
            let sx = ((x - ox) * sw / iw).min(sw - 1);
            let p = &rgba[(sy * sw + sx) * 4..];
            out[y * dw + x] = ((p[0] as u32) << 16) | ((p[1] as u32) << 8) | p[2] as u32;
        }
    }
    out
}

fn key24(c: u32) -> usize {
    ((((c >> 16) & 255) as usize >> 2) << 12) | ((((c >> 8) & 255) as usize >> 2) << 6) | ((c & 255) as usize >> 2)
}

const NONE: u16 = 0xFFFF;
const MAX_FRAME_COLORS: usize = 288;

/// Palette en cours. Une image de 254 couleurs au plus (à 6 bits par canal) reçoit exactement les siennes : les entrées
/// encore utiles gardent leur numéro (les copies entre images restent valables), les autres sont réaffectées. Une image
/// plus riche passe par la palette commune de la vidéo (quantification).
struct PalState {
    global_pal: Vec<Rgb>,
    pal: Vec<Rgb>,
    global: bool,
    slot_of: Vec<u16>,
    slot_key: Vec<u32>,
    matcher: Matcher,
    stamp: Vec<u32>,
    gen_id: u32,
}

impl PalState {
    fn new(global_pal: Vec<Rgb>) -> Self {
        PalState { pal: global_pal.clone(), matcher: Matcher::new(global_pal.clone()), global_pal, global: true, slot_of: vec![NONE; 1 << 18], slot_key: vec![u32::MAX; 256], stamp: vec![0; 1 << 18], gen_id: 0 }
    }

    /// Image indexée et, si la palette a changé, la nouvelle palette.
    fn map(&mut self, px: &[u32], w: usize, dither: bool) -> (Vec<u8>, Option<Vec<Rgb>>) {
        self.gen_id += 1;
        // Couleurs de l'image (à 6 bits) avec leur nombre ; au-delà de 288, la palette commune prend le relais.
        let mut colors: Vec<(u32, u64)> = Vec::new();
        let mut index_of: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
        let mut too_many = false;
        for &c in px {
            let k = key24(c) as u32;
            match index_of.get(&k) {
                Some(&i) => colors[i].1 += 1,
                None => {
                    if colors.len() == MAX_FRAME_COLORS {
                        too_many = true;
                        break;
                    }
                    index_of.insert(k, colors.len());
                    colors.push((k, 1));
                }
            }
        }
        let mut changed = false;
        if !too_many {
            // Un peu plus de 254 couleurs : on fond les plus proches (la perte est invisible).
            let mut redirect: Vec<(u32, u32)> = Vec::new();
            let dist = |a: u32, b: u32| -> i64 {
                let ch = |k: u32| [(k >> 12) as i64, ((k >> 6) & 63) as i64, (k & 63) as i64];
                ch(a).iter().zip(ch(b)).map(|(x, y)| (x - y) * (x - y)).sum()
            };
            while colors.len() > 254 {
                let (mut bi, mut bj, mut bd) = (0, 1, i64::MAX);
                for i in 0..colors.len() {
                    for j in i + 1..colors.len() {
                        let d = dist(colors[i].0, colors[j].0);
                        if d < bd {
                            (bi, bj, bd) = (i, j, d);
                        }
                    }
                }
                let (drop_i, keep_i) = if colors[bi].1 <= colors[bj].1 { (bi, bj) } else { (bj, bi) };
                redirect.push((colors[drop_i].0, colors[keep_i].0));
                colors.swap_remove(drop_i);
            }
            for &(k, _) in &colors {
                self.stamp[k as usize] = self.gen_id;
            }
            if self.global {
                self.global = false;
                self.slot_of.fill(NONE);
                self.slot_key.fill(u32::MAX);
                changed = true;
            }
            let missing: Vec<u32> = colors.iter().map(|c| c.0).filter(|&k| self.slot_of[k as usize] == NONE).collect();
            if !missing.is_empty() {
                changed = true;
                let free: Vec<usize> = (1..=254).filter(|&i| self.slot_key[i] == u32::MAX || self.stamp[self.slot_key[i] as usize] != self.gen_id).collect();
                for (&k, slot) in missing.iter().zip(free) {
                    let old = self.slot_key[slot];
                    if old != u32::MAX {
                        self.slot_of[old as usize] = NONE;
                    }
                    self.slot_key[slot] = k;
                    self.slot_of[k as usize] = slot as u16;
                    self.pal[slot] = [((k >> 12) as u8) << 2, (((k >> 6) & 63) as u8) << 2, ((k & 63) as u8) << 2];
                }
            }
            // Couleurs fondues : l'entrée de la couleur qui les remplace (en suivant la chaîne).
            let mut merged = std::collections::HashMap::new();
            for &(from, mut to) in redirect.iter().rev() {
                while self.slot_of[to as usize] == NONE {
                    match redirect.iter().find(|r| r.0 == to) {
                        Some(r) => to = r.1,
                        None => break,
                    }
                }
                merged.insert(from, self.slot_of[to as usize]);
            }
            let out = px
                .iter()
                .map(|&c| {
                    let k = key24(c);
                    let s = self.slot_of[k];
                    (if s != NONE { s } else { merged.get(&(k as u32)).copied().unwrap_or(1) }) as u8
                })
                .collect();
            return (out, changed.then(|| self.pal.clone()));
        }
        if !self.global {
            self.global = true;
            self.pal = self.global_pal.clone();
            self.matcher = Matcher::new(self.pal.clone());
            changed = true;
        }
        if dither {
            let h = px.len() / w;
            let mut ch: Vec<f32> = px.iter().flat_map(|&c| [(c >> 16) as u8 as f32, (c >> 8) as u8 as f32, c as u8 as f32]).collect();
            let mut out = vec![0u8; px.len()];
            for y in 0..h {
                for x in 0..w {
                    let o = y * w + x;
                    let q = |v: f32| v.round().clamp(0.0, 255.0) as u8;
                    let idx = self.matcher.find(q(ch[o * 3]), q(ch[o * 3 + 1]), q(ch[o * 3 + 2]));
                    out[o] = idx;
                    let pal = self.pal[idx as usize];
                    let err = [ch[o * 3] - pal[0] as f32, ch[o * 3 + 1] - pal[1] as f32, ch[o * 3 + 2] - pal[2] as f32];
                    for (dx, dy, f) in [(1i32, 0i32, 7.0 / 16.0), (-1, 1, 3.0 / 16.0), (0, 1, 5.0 / 16.0), (1, 1, 1.0 / 16.0)] {
                        let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                        if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                            continue;
                        }
                        let n = (ny as usize * w + nx as usize) * 3;
                        for k in 0..3 {
                            ch[n + k] += err[k] * f;
                        }
                    }
                }
            }
            return (out, changed.then(|| self.pal.clone()));
        }
        let out = px.iter().map(|&c| self.matcher.find((c >> 16) as u8, (c >> 8) as u8, c as u8)).collect();
        (out, changed.then(|| self.pal.clone()))
    }
}

/// Écrivain qui ne garde rien et compte les octets (mesure de la taille d'un encodage).
struct Counter(u64);

impl Write for Counter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Image indexée avec la palette qu'elle introduit, si elle en change.
type Indexed = (Vec<u8>, Option<Vec<Rgb>>);

/// Ce qui est commun à tous les passages d'écriture.
struct Stream<'a> {
    w: usize,
    h: usize,
    fps: f64,
    frames: usize,
    init_pal: &'a [Rgb],
    audio: Option<&'a [i16]>,
    ach: usize,
    allow_motion: bool,
}

/// Écrit tout le flux MVE. `next(j)` donne l'image `j` ; `step` est appelé après chaque image.
fn write_stream<W: Write>(out: &mut W, st: &Stream, tol: i32, next: &mut dyn FnMut(usize) -> Result<Indexed>, step: &mut dyn FnMut(usize) -> Result<()>) -> Result<()> {
    let (w, h, fps) = (st.w, st.h, st.fps);
    out.write_all(b"Interplay MVE File\x1a\0")?;
    out.write_all(&[0x1A, 0x00, 0x00, 0x01, 0x33, 0x11])?;

    // Initialisation vidéo.
    let mut p = Vec::new();
    let mut mode = Vec::new();
    mode.extend((w as u16).to_le_bytes());
    mode.extend((h as u16).to_le_bytes());
    mode.extend(0x0101u16.to_le_bytes());
    p.extend(opcode(0x0A, 0, &mode)?);
    let mut bufs = Vec::new();
    for v in [w / 8, h / 8, 1, 0] {
        bufs.extend((v as u16).to_le_bytes());
    }
    p.extend(opcode(0x05, 2, &bufs)?);
    p.extend(palette_opcode(st.init_pal)?);
    p.extend(opcode(0x01, 0, &[])?);
    chunk(out, 2, &p)?;

    let mut framer = None;
    if let Some(a) = st.audio {
        let mut ap = Vec::new();
        let flags: u16 = (if st.ach == 2 { 1 } else { 0 }) | 2 | 4;
        ap.extend(0u16.to_le_bytes());
        ap.extend(flags.to_le_bytes());
        ap.extend((AUDIO_RATE as u16).to_le_bytes());
        ap.extend((AUDIO_RATE * st.ach as u32 * 2).to_le_bytes());
        let mut c = opcode(0x03, 1, &ap)?;
        c.extend(opcode(0x01, 0, &[])?);
        chunk(out, 0, &c)?;
        let mut f = AudioFramer { samples: a, channels: st.ach, rate: AUDIO_RATE, fps, offset: 0, index: 0, seq: 0 };
        // Les lecteurs jouent le son depuis un tampon d'environ une seconde rempli en avance sur l'image.
        let lead = ((fps.ceil() as i64) - 1).clamp(1, MAX_AUDIO_LEAD);
        for _ in 0..lead {
            if let Some(op) = f.next() {
                let mut c = op;
                c.extend(opcode(0x01, 0, &[])?);
                chunk(out, 1, &c)?;
            }
        }
        framer = Some(f);
    }

    let mut enc = Enc::new(w, h);
    enc.allow_motion = st.allow_motion;
    enc.tol = tol;
    enc.pal = st.init_pal.to_vec();
    let (mut prev, mut prev2): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    for i in 0..st.frames {
        let (mut frame, new_pal) = next(i)?;
        if let Some(p) = &new_pal {
            enc.pal = p.clone();
        }
        let ctx = FrameCtx {
            number: ((i + 1) & 0xFFFF) as u16,
            bx: w / 8,
            by: h / 8,
            apply_palette: i == 0 || new_pal.is_some(),
            timer: if i == 0 { Some(opcode(0x02, 0, &timer_payload(fps))?) } else { None },
            palette: new_pal.as_ref().map(|p| palette_opcode(p)).transpose()?,
            audio: framer.as_mut().and_then(|f| f.next()),
        };
        let identical = |f: &[u8], pr: &Option<Vec<u8>>| pr.as_deref() == Some(f);
        let mut skip = identical(&frame, &prev);
        let mut encoded = None;
        if !skip {
            let (map, data) = enc.encode_frame(&mut frame, prev.as_deref(), prev2.as_deref());
            // Avec tolérance, des copies approximatives peuvent rendre l'image identique à la précédente.
            if tol > 0 && identical(&frame, &prev) {
                skip = true;
            } else {
                encoded = Some((map, data));
            }
        }
        if skip {
            // Image identique à la précédente : pas de données vidéo (comme les films d'origine), seulement le son et l'envoi du tampon.
            let mut p = Vec::new();
            if let Some(pal) = &ctx.palette {
                p.extend(pal);
            }
            if let Some(a) = &ctx.audio {
                p.extend(a);
            }
            p.extend(opcode(0x04, 0, &[])?);
            p.extend(opcode(0x07, 1, &send_buffer(ctx.apply_palette))?);
            p.extend(opcode(0x01, 0, &[])?);
            chunk(out, 3, &p)?;
        } else if let Some((map, mut data)) = encoded {
            let overhead = CHUNK_OVERHEAD + ctx.timer.as_ref().map_or(0, |t| t.len()) + ctx.palette.as_ref().map_or(0, |t| t.len()) + ctx.audio.as_ref().map_or(0, |a| a.len());
            if map.len() <= MAX_PAYLOAD && data.len() <= MAX_PAYLOAD && overhead + map.len() + data.len() <= MAX_PAYLOAD {
                frame_chunk(out, &ctx, &map, &mut data, true, true)?;
            } else {
                let budget = (MAX_PAYLOAD as i64 - overhead as i64 - ((w / 8 * (h / 8) + 1) / 2) as i64).max(0) as usize;
                if budget < 64 {
                    bail!("image trop grande pour le format MVE");
                }
                // Le tampon de travail contient déjà d'éventuelles copies approximatives : ce sont ces pixels que le lecteur
                // affichera, et les blocs les réencodent à l'identique (ils sont maintenant exacts).
                let chunks = enc.encode_chunks(&mut frame, prev.as_deref(), prev2.as_deref(), budget);
                let last = chunks.len() - 1;
                for (k, (m, mut d)) in chunks.into_iter().enumerate() {
                    frame_chunk(out, &ctx, &m, &mut d, k == 0, k == last)?;
                }
            }
            prev2 = prev.take();
            prev = Some(frame);
        }
        step(i)?;
    }

    // Le son qui reste après la dernière image : chaque tranche avec un opcode de cadence et un envoi du tampon.
    if let Some(f) = framer.as_mut() {
        while let Some(op) = f.next() {
            let mut c = op;
            c.extend(opcode(0x04, 0, &[])?);
            c.extend(opcode(0x07, 1, &send_buffer(false))?);
            c.extend(opcode(0x01, 0, &[])?);
            chunk(out, 3, &c)?;
        }
    }
    chunk(out, 4, &[])?;
    chunk(out, 5, &opcode(0x00, 0, &[])?)?;
    out.flush()?;
    Ok(())
}

/// Lecteur séquentiel des images de la source (les indices demandés ne décroissent pas).
struct Reader<'a> {
    video: &'a Video,
    dec: VideoDecoder,
    cur: Option<(usize, Vec<u8>)>,
}

impl<'a> Reader<'a> {
    fn new(video: &'a Video) -> Self {
        let mut dec = VideoDecoder::new(video);
        dec.seek_to(0);
        Reader { video, dec, cur: None }
    }

    fn get(&mut self, s: usize) -> &[u8] {
        if self.cur.as_ref().is_none_or(|c| c.0 != s) {
            while self.dec.position() <= s {
                if !self.dec.step(self.video) {
                    break;
                }
            }
            self.cur = Some((s, self.dec.rgba()));
        }
        &self.cur.as_ref().unwrap().1
    }
}

/// Convertit `video` (avec son `pcm`) en MVE dans `dest`. Le fichier partiel est supprimé en cas d'échec ou d'annulation.
pub fn encode_to_file(video: &Video, pcm: Option<&Pcm>, dest: &Path, opts: Options, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<()> {
    let r = encode_inner(video, pcm, dest, opts, done, total, cancel);
    if r.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    r
}

fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("{}", crate::i18n::tr("c.cancelled"));
    }
    Ok(())
}

/// Image RGBA de la taille de sortie (pour l'échantillonnage de la palette).
fn to_rgba_like(rgba: &[u8], sw: usize, sh: usize, w: usize, h: usize, letterbox: bool) -> Vec<u8> {
    to_px24(rgba, sw, sh, w, h, letterbox).iter().flat_map(|&c| [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255]).collect()
}

fn encode_inner(video: &Video, pcm: Option<&Pcm>, dest: &Path, opts: Options, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<()> {
    let n_src = video.frame_count();
    if n_src == 0 {
        bail!("vidéo vide");
    }
    let (sw, sh) = (video.width(), video.height());
    let first = opts.first.max(1) - 1;
    let last = if opts.last == 0 { n_src - 1 } else { (opts.last - 1).min(n_src - 1) };
    if first > last {
        bail!("plage d'images vide");
    }
    let count_src = last - first + 1;
    let src_fps = video.fps();
    let out_fps = if opts.fps > 0.0 { opts.fps.clamp(1.0, 60.0) } else { src_fps };
    let n_out = if (out_fps - src_fps).abs() < 1e-6 { count_src } else { ((count_src as f64 * out_fps / src_fps).round() as usize).max(1) };
    // Image source de chaque image de sortie.
    let src_of = |j: usize| (first + (j as f64 * src_fps / out_fps) as usize).min(last);

    // Dimensions de sortie : multiples de 8 ; si une seule est donnée, l'autre suit les proportions.
    let (dw, dh) = match (opts.width, opts.height) {
        (0, 0) => (sw, sh),
        (a, 0) => (a, (sh * a / sw).max(8)),
        (0, b) => ((sw * b / sh).max(8), b),
        (a, b) => (a, b),
    };
    let (w, h) = ((dw & !7).clamp(8, 4096), (dh & !7).clamp(8, 4096));

    let goal_bytes = match opts.goal {
        Goal::None => None,
        Goal::SizeMiB(m) => Some((m * 1_048_576.0) as u64),
        Goal::RateKiBs(r) => Some((r * 1024.0 * n_out as f64 / out_fps) as u64),
    };
    // Une cible de taille demande plusieurs essais : les images indexées sont gardées en mémoire.
    if goal_bytes.is_some() && n_out as u64 * (w * h) as u64 > 1_500_000_000 {
        bail!("{}", crate::i18n::tr("c.mve_goal_big"));
    }
    let passes = if goal_bytes.is_some() { 10 } else { 2 };
    total.store(n_out * passes, Ordering::Relaxed);
    done.store(0, Ordering::Relaxed);

    // Passe 1 : 32 images réparties choisissent la palette commune.
    let wanted: Vec<usize> = (0..32.min(n_out)).map(|k| k * n_out / 32.min(n_out)).collect();
    let mut samples = Vec::new();
    let mut reader = Reader::new(video);
    for j in 0..n_out {
        check(cancel)?;
        if wanted.contains(&j) {
            samples.push(to_rgba_like(reader.get(src_of(j)), sw, sh, w, h, opts.letterbox));
        }
        done.store(j + 1, Ordering::Relaxed);
    }
    let pal = build_palette(&samples);
    drop(samples);

    // Audio : la plage choisie (ou le son externe), 22050 Hz, mono ou stéréo, DPCM.
    let audio_src: Option<Pcm> = if opts.no_audio {
        None
    } else if let Some(a) = opts.audio.clone() {
        Some(a)
    } else {
        pcm.filter(|p| p.frames() > 0).map(|p| {
            let ch = p.channels.max(1) as usize;
            // Toute la piste, sauf si une plage d'images est choisie.
            let (a, b) = if first == 0 && last + 1 >= n_src {
                (0, p.frames())
            } else {
                ((((first as f64 / src_fps) * p.rate as f64) as usize).min(p.frames()), ((((last + 1) as f64 / src_fps) * p.rate as f64) as usize).min(p.frames()))
            };
            Pcm { samples: std::sync::Arc::new(p.samples[a * ch..b.max(a) * ch].to_vec()), channels: p.channels, rate: p.rate }
        })
    };
    let audio_src = audio_src.filter(|p| p.frames() > 0);
    let ach = audio_src.as_ref().map_or(1, |p| p.channels.clamp(1, 2) as usize);
    let audio: Option<Vec<i16>> = audio_src.as_ref().map(|p| {
        let a = resample(p, AUDIO_RATE);
        let src_ch = p.channels.max(1) as usize;
        // Plus de deux canaux : on garde les deux premiers.
        if src_ch > 2 { a.chunks(src_ch).flat_map(|c| [c[0], c[1]]).collect() } else { a }
    });

    let stream = Stream { w, h, fps: out_fps, frames: n_out, init_pal: &pal, audio: audio.as_deref(), ach, allow_motion: opts.profile != Profile::Old };

    if let Some(target) = goal_bytes {
        // Images indexées gardées en mémoire (une seule conversion couleur → palette).
        let mut state = PalState::new(pal.clone());
        let mut reader = Reader::new(video);
        let mut stored: Vec<Indexed> = Vec::with_capacity(n_out);
        for j in 0..n_out {
            check(cancel)?;
            let px = to_px24(reader.get(src_of(j)), sw, sh, w, h, opts.letterbox);
            stored.push(state.map(&px, w, opts.dither));
            done.store(n_out + j + 1, Ordering::Relaxed);
        }
        let base = n_out * 2;
        let mut pass = 0usize;
        let mut measure = |tol: i32| -> Result<u64> {
            let mut c = Counter(0);
            let off = base + pass * n_out;
            pass += 1;
            write_stream(&mut c, &stream, tol, &mut |j| Ok(stored[j].clone()), &mut |j| {
                check(cancel)?;
                done.store((off + j + 1).min(n_out * passes), Ordering::Relaxed);
                Ok(())
            })?;
            Ok(c.0)
        };
        let max_tol = 32;
        let tol = if measure(0)? <= target {
            0
        } else if measure(max_tol)? > target {
            max_tol
        } else {
            let (mut lo, mut hi) = (0, max_tol);
            while hi - lo > 1 {
                let mid = (lo + hi) / 2;
                if measure(mid)? <= target {
                    hi = mid
                } else {
                    lo = mid
                }
            }
            hi
        };
        let file = std::fs::File::create(dest).map_err(|e| anyhow!("{} : {e}", dest.display()))?;
        let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
        write_stream(&mut out, &stream, tol, &mut |j| Ok(stored[j].clone()), &mut |_| check(cancel))?;
        done.store(n_out * passes, Ordering::Relaxed);
        return Ok(());
    }

    // Sans cible : un seul passage, les images sont converties au fil de l'eau.
    let file = std::fs::File::create(dest).map_err(|e| anyhow!("{} : {e}", dest.display()))?;
    let mut out = std::io::BufWriter::with_capacity(1 << 20, file);
    let mut state = PalState::new(pal.clone());
    let mut reader = Reader::new(video);
    write_stream(
        &mut out,
        &stream,
        0,
        &mut |j| {
            let px = to_px24(reader.get(src_of(j)), sw, sh, w, h, opts.letterbox);
            Ok(state.map(&px, w, opts.dither))
        },
        &mut |j| {
            check(cancel)?;
            done.store(n_out + j + 1, Ordering::Relaxed);
            Ok(())
        },
    )?;
    Ok(())
}
