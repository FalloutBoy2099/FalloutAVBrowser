//! Palette (quantification par découpe médiane, palette par image) et conversion des images en couleurs indexées.

// --------------------------------------------------------------------------- palette

pub(super) type Rgb = [u8; 3];

/// Choisit au plus `max` couleurs (découpe médiane sur un histogramme à 6 bits par canal).
pub(super) fn median_cut(hist: &[u64], max: usize) -> Vec<Rgb> {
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
pub(super) fn build_palette(samples: &[Vec<u8>]) -> Vec<Rgb> {
    let mut hist = vec![0u64; 1 << 18];
    for f in samples {
        for p in f.as_chunks::<4>().0 {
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

pub(super) const CACHE_BITS: u32 = 18;

pub(super) struct Matcher {
    pub(super) pal: Vec<Rgb>,
    pub(super) keys: Vec<i32>,
    pub(super) vals: Vec<u8>,
}

impl Matcher {
    pub(super) fn new(pal: Vec<Rgb>) -> Self {
        Matcher { pal, keys: vec![-1; 1 << CACHE_BITS], vals: vec![0; 1 << CACHE_BITS] }
    }

    pub(super) fn find(&mut self, r: u8, g: u8, b: u8) -> u8 {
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

/// Image redimensionnée (plus proche voisin) en couleurs 0xRRGGBB ; avec `letterbox`, la source garde ses proportions
/// (bandes noires).
pub(super) fn to_px24(rgba: &[u8], sw: usize, sh: usize, dw: usize, dh: usize, letterbox: bool) -> Vec<u32> {
    let mut out = vec![0u32; dw * dh];
    if sw == 0 || sh == 0 || rgba.len() < sw.saturating_mul(sh).saturating_mul(4) {
        return out;
    }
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

pub(super) fn key24(c: u32) -> usize {
    ((((c >> 16) & 255) as usize >> 2) << 12) | ((((c >> 8) & 255) as usize >> 2) << 6) | ((c & 255) as usize >> 2)
}

pub(super) const NONE: u16 = 0xFFFF;
pub(super) const MAX_FRAME_COLORS: usize = 288;

/// Palette en cours. Une image de 254 couleurs au plus (à 6 bits par canal) reçoit exactement les siennes : les entrées
/// encore utiles gardent leur numéro (les copies entre images restent valables), les autres sont réaffectées. Une image
/// plus riche passe par la palette commune de la vidéo (quantification).
pub(super) struct PalState {
    pub(super) global_pal: Vec<Rgb>,
    pub(super) pal: Vec<Rgb>,
    pub(super) global: bool,
    pub(super) slot_of: Vec<u16>,
    pub(super) slot_key: Vec<u32>,
    pub(super) matcher: Matcher,
    pub(super) stamp: Vec<u32>,
    pub(super) gen_id: u32,
}

impl PalState {
    pub(super) fn new(global_pal: Vec<Rgb>) -> Self {
        PalState { pal: global_pal.clone(), matcher: Matcher::new(global_pal.clone()), global_pal, global: true, slot_of: vec![NONE; 1 << 18], slot_key: vec![u32::MAX; 256], stamp: vec![0; 1 << 18], gen_id: 0 }
    }

    /// Image indexée et, si la palette a changé, la nouvelle palette.
    pub(super) fn map(&mut self, px: &[u32], w: usize, dither: bool) -> (Vec<u8>, Option<Vec<Rgb>>) {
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
