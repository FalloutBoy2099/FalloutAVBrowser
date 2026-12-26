//! Encodage d'un bloc : copies, mouvements, copies approximatives, motifs ; image entière et image sur plusieurs chunks.

use super::*;
use super::{palette::Rgb, patterns::*};

// --------------------------------------------------------------------------- mouvements

pub(super) fn blocks_equal(a: &[u8], ax: usize, ay: usize, b: &[u8], bx: usize, by: usize, w: usize) -> bool {
    (0..8).all(|y| a[(ay + y) * w + ax..(ay + y) * w + ax + 8] == b[(by + y) * w + bx..(by + y) * w + bx + 8])
}

/// Le déplacement d'un octet (256 possibilités) : (code, dx, dy) vus depuis le bloc à écrire.
pub(super) fn move_table(from_picture: bool) -> Vec<(u8, i32, i32)> {
    (0..256)
        .map(|code: i32| {
            let (x, y) = if code < 56 { (8 + code % 7, code / 7) } else { (-14 + (code - 56) % 29, 8 + (code - 56) / 29) };
            if from_picture { (code as u8, -x, -y) } else { (code as u8, x, y) }
        })
        .collect()
}

/// Cherche dans l'image précédente (à ±32 pixels) une copie exacte du bloc ; le premier trouvé dans l'ordre historique :
/// petits déplacements (-8..7) par lignes, puis les grands. Renvoie (dx, dy, petit).
pub(super) fn find_prev_motion(f: &[u8], prev: &[u8], w: usize, h: usize, bx: usize, by: usize) -> Option<(i32, i32, bool)> {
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

pub(super) struct Enc {
    pub(super) w: usize,
    pub(super) h: usize,
    pub(super) moves_pic: Vec<(u8, i32, i32)>,
    pub(super) moves_old: Vec<(u8, i32, i32)>,
    pub(super) allow_motion: bool,
    /// Écart de couleur (par canal) accepté pour copier un bloc d'une image précédente ; palette de l'image en cours.
    pub(super) tol: i32,
    pub(super) pal: Vec<Rgb>,
}

impl Enc {
    pub(super) fn new(w: usize, h: usize) -> Enc {
        Enc { w, h, moves_pic: move_table(true), moves_old: move_table(false), allow_motion: true, tol: 0, pal: vec![[0; 3]; 256] }
    }

    pub(super) fn move_in_page(&self, f: &[u8], source: &[u8], moves: &[(u8, i32, i32)], op: u8, bx: usize, by: usize, ops: &mut Vec<u8>, out: &mut Vec<u8>) -> bool {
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
    pub(super) fn copy_similar(&self, f: &mut [u8], reference: &[u8], bx: usize, by: usize) -> bool {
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

    pub(super) fn encode_block(&self, f: &mut [u8], prev: Option<&[u8]>, prev2: Option<&[u8]>, bx: usize, by: usize, ops: &mut Vec<u8>, out: &mut Vec<u8>) {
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
    pub(super) fn encode_frame(&self, f: &mut [u8], prev: Option<&[u8]>, prev2: Option<&[u8]>) -> (Vec<u8>, Vec<u8>) {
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
    pub(super) fn encode_chunks(&self, f: &mut [u8], prev: Option<&[u8]>, prev2: Option<&[u8]>, budget: usize) -> Vec<(Vec<u8>, Vec<u8>)> {
        let count = self.w / 8 * (self.h / 8);
        let mut ops = vec![COPY_PREV2; count];
        let mut chunks = Vec::new();
        let mut data = vec![0u8; VIDEO_HEADER];
        let (mut in_chunk, mut index) = (0, 0);
        let (mut bo, mut bd) = (Vec::with_capacity(1), Vec::with_capacity(64));
        for by in (0..self.h).step_by(8) {
            for bx in (0..self.w).step_by(8) {
                bo.clear();
                bd.clear();
                self.encode_block(f, prev, prev2, bx, by, &mut bo, &mut bd);
                if in_chunk > 0 && data.len() - VIDEO_HEADER + bd.len() > budget {
                    chunks.push((pack_nibbles(&ops), std::mem::replace(&mut data, vec![0u8; VIDEO_HEADER])));
                    ops.fill(COPY_PREV2);
                    in_chunk = 0;
                }
                ops[index] = bo[0];
                index += 1;
                data.extend_from_slice(&bd);
                in_chunk += 1;
            }
        }
        chunks.push((pack_nibbles(&ops), data));
        chunks
    }
}

pub(super) fn pack_nibbles(ops: &[u8]) -> Vec<u8> {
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

