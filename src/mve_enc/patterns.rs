//! Motifs de blocs 8x8 : chaque encodeur écrit son opcode et ses données seulement si le bloc lui convient.

// Opcodes de blocs (nibbles de la carte de décodage).
pub(super) const COPY_PREV: u8 = 0x0;
pub(super) const COPY_PREV2: u8 = 0x1;
pub(super) const MOTION_PREV2: u8 = 0x2;
pub(super) const MOTION_CUR: u8 = 0x3;
pub(super) const MOTION_SMALL: u8 = 0x4;
pub(super) const MOTION_PREV: u8 = 0x5;
pub(super) const TWO_COLOR: u8 = 0x7;
pub(super) const TWO_COLOR_SPLIT: u8 = 0x8;
pub(super) const FOUR_COLOR: u8 = 0x9;
pub(super) const FOUR_COLOR_SPLIT: u8 = 0xA;
pub(super) const RAW: u8 = 0xB;
pub(super) const SIXTEEN: u8 = 0xC;
pub(super) const FOUR_QUADS: u8 = 0xD;
pub(super) const SOLID: u8 = 0xE;
pub(super) const DITHER: u8 = 0xF;

// --------------------------------------------------------------------------- motifs de blocs

pub(super) type Pat = fn(&[u8], usize, usize, usize) -> Option<(u8, Vec<u8>)>;

#[inline]
pub(super) fn px(f: &[u8], w: usize, x: usize, y: usize) -> u8 {
    f[y * w + x]
}

pub(super) fn ensure_greater(c: &mut [u8], a: usize, b: usize) {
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

pub(super) fn find_index(colors: &[u8], v: u8) -> u64 {
    colors.iter().position(|&c| c == v).unwrap_or(0) as u64
}

/// Couleurs d'une zone dans l'ordre d'apparition, complétées par la dernière jusqu'à `max` ; `None` s'il y en a plus.
pub(super) fn collect(f: &[u8], w: usize, bx: usize, by: usize, cw: usize, ch: usize, max: usize) -> Option<Vec<u8>> {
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

pub(super) fn at_most_colors(f: &[u8], w: usize, bx: usize, by: usize, max: usize) -> bool {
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

pub(super) fn solid_color(f: &[u8], w: usize, bx: usize, by: usize) -> Option<u8> {
    let c = px(f, w, bx, by);
    for y in 0..8 {
        if f[(by + y) * w + bx..(by + y) * w + bx + 8].iter().any(|&v| v != c) {
            return None;
        }
    }
    Some(c)
}

pub(super) fn two_colors(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, u8)> {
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

pub(super) fn p_solid(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    solid_color(f, w, bx, by).map(|c| (SOLID, vec![c]))
}

pub(super) fn p_four_blocks(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_dither(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_two_color(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_two_color_scaled(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn collect_half(f: &[u8], w: usize, bx: usize, by: usize, vertical: bool, half: usize, max: usize) -> Option<Vec<u8>> {
    let (hw, hh) = if vertical { (4, 8) } else { (8, 4) };
    let (hx, hy) = if vertical { (bx + half * 4, by) } else { (bx, by + half * 4) };
    collect(f, w, hx, hy, hw, hh, max)
}

pub(super) fn half_xy(bx: usize, by: usize, vertical: bool, half: usize, i: usize) -> (usize, usize) {
    if vertical { (bx + half * 4 + i % 4, by + i / 4) } else { (bx + i % 8, by + half * 4 + i / 8) }
}

pub(super) fn four_halves(f: &[u8], w: usize, bx: usize, by: usize, vertical: bool) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_four_halves(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
    four_halves(f, w, bx, by, true).or_else(|| four_halves(f, w, bx, by, false))
}

pub(super) fn two_halves(f: &[u8], w: usize, bx: usize, by: usize, vertical: bool) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_two_split(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_sixteen(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_four_scaled(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_four_color(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) fn p_four_split(f: &[u8], w: usize, bx: usize, by: usize) -> Option<(u8, Vec<u8>)> {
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

pub(super) const FEW_COLOR_PATTERNS: [Pat; 7] = [p_solid, p_four_blocks, p_dither, p_two_color, p_two_color_scaled, p_four_scaled, p_four_color];
pub(super) const PART_PATTERNS: [Pat; 4] = [p_two_split, p_sixteen, p_four_split, p_four_halves];

/// Écrit le bloc avec le plus petit des motifs qui le décrivent, sinon ses 64 pixels bruts.
pub(super) fn encode_content(f: &[u8], w: usize, bx: usize, by: usize, ops: &mut Vec<u8>, out: &mut Vec<u8>) {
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

