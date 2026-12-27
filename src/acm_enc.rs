//! Encodeur ACM (Interplay), port de `AcmEncoder` de MediaTools : transformée en sous-bandes (niveau 7, blocs de 2048
//! échantillons), un pas de quantification par bloc, chaque colonne de coefficients stockée avec le « filler » le moins coûteux.

use anyhow::{Result, bail};

const MAX_STEP: i32 = 65535;
const MAX_INDEX: i32 = 32767;
const BLOCK_SAMPLES: usize = 2048;
const TAIL_COLUMNS: usize = 4;
pub const LEVEL: u32 = 7;
pub const TARGET_SNR_DB: f64 = 30.0;
const MAX_ROWS: usize = 4095;

/// Écrivain de bits « petit-boutiste » (flux continu, blocs non alignés).
struct BitWriter {
    bytes: Vec<u8>,
    data: u64,
    count: u32,
}

impl BitWriter {
    fn new() -> Self {
        BitWriter { bytes: Vec::new(), data: 0, count: 0 }
    }

    fn put(&mut self, value: i32, bits: u32) {
        let mask = (1u64 << bits) - 1;
        self.data |= (value as u32 as u64 & mask) << self.count;
        self.count += bits;
        while self.count >= 8 {
            self.bytes.push(self.data as u8);
            self.data >>= 8;
            self.count -= 8;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.bytes.push(self.data as u8);
        }
        self.bytes
    }
}

// --------------------------------------------------------------------------- fillers

const SMALL_FILLERS: [(i32, i32); 11] = [(17, 1), (18, 1), (19, 1), (20, 2), (21, 2), (22, 2), (23, 3), (24, 3), (26, 4), (27, 4), (29, 5)];

/// Écrit (valeur, bits) ; `put` reçoit chaque champ.
fn write_filler(filler: i32, v: &[i32], put: &mut dyn FnMut(i32, u32)) {
    fn map1(x: i32, put: &mut dyn FnMut(i32, u32)) {
        put(if x > 0 { 1 } else { 0 }, 1);
    }
    fn map2_near(x: i32, put: &mut dyn FnMut(i32, u32)) {
        put(if x < 0 { x + 2 } else { x + 1 }, 2);
    }
    fn map3(x: i32, put: &mut dyn FnMut(i32, u32)) {
        put(if x < 0 { x + 4 } else { x + 3 }, 3);
    }
    fn map1_or_2_far(x: i32, put: &mut dyn FnMut(i32, u32)) {
        if x.abs() == 1 {
            put(0, 1);
            map1(x, put);
        } else {
            put(1, 1);
            put(if x < 0 { x + 3 } else { x }, 2);
        }
    }
    fn zero_run(v: &[i32], put: &mut dyn FnMut(i32, u32), payload: fn(i32, &mut dyn FnMut(i32, u32))) {
        let mut i = 0;
        while i < v.len() {
            if v[i] != 0 {
                put(1, 1);
                put(1, 1);
                payload(v[i], put);
            } else if i + 1 < v.len() && v[i + 1] == 0 {
                put(0, 1);
                i += 1;
            } else {
                put(1, 1);
                put(0, 1);
            }
            i += 1;
        }
    }
    fn escaped(v: &[i32], put: &mut dyn FnMut(i32, u32), payload: fn(i32, &mut dyn FnMut(i32, u32))) {
        for &x in v {
            if x == 0 {
                put(0, 1);
            } else {
                put(1, 1);
                payload(x, put);
            }
        }
    }
    fn packed(v: &[i32], put: &mut dyn FnMut(i32, u32), per: usize, offset: i32, bits: u32, radix: i32) {
        let mut i = 0;
        while i < v.len() {
            let (mut sym, mut w) = (0, 1);
            for j in 0..per {
                let x = v.get(i + j).copied().unwrap_or(0);
                sym += (x + offset) * w;
                w *= radix;
            }
            put(sym, bits);
            i += per;
        }
    }
    match filler {
        0 => {}
        3..=16 => {
            let middle = 1 << (filler - 1);
            for &x in v {
                put(x + middle, filler as u32);
            }
        }
        17 => zero_run(v, put, map1),
        20 => zero_run(v, put, map2_near),
        23 => zero_run(v, put, map1_or_2_far),
        26 => zero_run(v, put, map3),
        18 => escaped(v, put, map1),
        21 => escaped(v, put, map2_near),
        24 => escaped(v, put, map1_or_2_far),
        27 => escaped(v, put, map3),
        19 => packed(v, put, 3, 1, 5, 3),
        22 => packed(v, put, 3, 2, 7, 5),
        29 => packed(v, put, 2, 5, 7, 11),
        _ => unreachable!(),
    }
}

/// Filler le moins coûteux pour cette colonne.
fn choose_filler(v: &[i32]) -> i32 {
    let (mut min, mut max) = (0, 0);
    for &x in v {
        min = min.min(x);
        max = max.max(x);
    }
    if min == 0 && max == 0 {
        return 0;
    }
    let mut width = 3;
    while width < 16 && (max > (1 << (width - 1)) - 1 || min < -(1 << (width - 1))) {
        width += 1;
    }
    let (mut best, mut best_bits) = (width, width as usize * v.len());
    let largest = max.max(-min);
    for (code, limit) in SMALL_FILLERS {
        if largest > limit {
            continue;
        }
        let mut bits = 0usize;
        write_filler(code, v, &mut |_, n| bits += n as usize);
        if bits < best_bits {
            best = code;
            best_bits = bits;
        }
    }
    best
}

// --------------------------------------------------------------------------- transformée

fn synthesize(data: &mut [f64], level: u32) {
    let columns = 1usize << level;
    for stage in 0..level as usize {
        let stride = columns >> (stage + 1);
        for i in 0..stride {
            let (mut pl, mut ph) = (0.0, 0.0);
            let mut pos = i;
            while pos + stride < data.len() {
                let (low, high) = (data[pos], data[pos + stride]);
                data[pos] = low + pl + 2.0 * ph;
                data[pos + stride] = 2.0 * low - high - ph;
                pl = low;
                ph = high;
                pos += 2 * stride;
            }
        }
    }
}

fn analyze_stage(data: &mut [f64], stride: usize) {
    let s2 = 2f64.sqrt();
    let l1 = 3.0 + 2.0 * s2;
    let l2 = 3.0 - 2.0 * s2;
    let norm = (1.0 + (1.0 + s2).powi(2)).sqrt();
    let (u0, u1) = (1.0 / norm, (1.0 + s2) / norm);
    let (v0, v1) = (-(1.0 + s2) / norm, 1.0 / norm);
    let pairs = data.len() / (2 * stride);
    let mut low = vec![0.0; pairs];
    let mut high = vec![0.0; pairs];
    for i in 0..stride {
        let mut prev_b = 0.0;
        for j in 0..pairs {
            let pos = i + 2 * j * stride;
            let (even, odd) = (data[pos], data[pos + stride]);
            let (w0, w1) = (even, 2.0 * even - odd);
            let wa = u0 * w0 + u1 * w1;
            let wb = v0 * w0 + v1 * w1;
            prev_b = wb - l2 * prev_b;
            high[j] = prev_b;
            low[j] = wa;
        }
        let mut next = 0.0;
        for j in (0..pairs).rev() {
            let wa = low[j];
            low[j] = next;
            next = (wa - next) / l1;
        }
        for j in 0..pairs {
            let pos = i + 2 * j * stride;
            let (a, b) = (low[j], high[j]);
            data[pos] = a * u0 + b * v0;
            data[pos + stride] = a * u1 + b * v1;
        }
    }
}

fn analyze(data: &mut [f64], level: u32) {
    let columns = 1usize << level;
    for stage in (0..level as usize).rev() {
        analyze_stage(data, columns >> (stage + 1));
    }
}

fn noise_gain_cached() -> f64 {
    static GAIN: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *GAIN.get_or_init(|| noise_gain(LEVEL))
}

fn noise_gain(level: u32) -> f64 {
    let columns = 1usize << level;
    let rows = 8;
    let mut total = 0.0;
    for column in 0..columns {
        let mut impulse = vec![0.0; rows * columns];
        impulse[3 * columns + column] = 1.0;
        synthesize(&mut impulse, level);
        total += impulse.iter().map(|s| s * s).sum::<f64>();
    }
    total / columns as f64 / 4f64.powi(level as i32)
}

// --------------------------------------------------------------------------- encodage

fn header(bits: &mut BitWriter, total: usize, rate: u32, channels: u16, level: u32, rows: usize) {
    bits.put(0x032897, 24);
    bits.put(1, 8);
    bits.put((total & 0xFFFF) as i32, 16);
    bits.put(((total >> 16) & 0xFFFF) as i32, 16);
    bits.put(channels as i32, 16);
    bits.put(rate.min(65535) as i32, 16);
    bits.put(level as i32, 4);
    bits.put(rows as i32, 12);
}

/// Limite connue : la transformée de l'ACM suppose un signal nul avant le début ; un son qui démarre brutalement à pleine
/// amplitude est reproduit avec un rapport signal/bruit d'environ 10 dB pendant ses ~1500 premiers échantillons (la fin, elle, est
/// prolongée par un fondu). Les enregistrements d'origine démarrent en douceur.
/// Encode des échantillons 16 bits entrelacés en `channels` canaux (1 ou 2). `header_channels` : canaux déclarés dans
/// l'en-tête ; la « fausse stéréo » des voix de Fallout déclare 2 canaux pour un son qui est en réalité mono.
pub fn encode(samples: &[i16], rate: u32, channels: u16, header_channels: u16, snr_db: f64, lossless: bool, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    if samples.is_empty() {
        bail!("aucun échantillon");
    }
    if !(4096..=65535).contains(&rate) {
        bail!("fréquence ACM hors limites ({rate} Hz ; 4096 à 65535 Hz)");
    }
    if lossless {
        return encode_linear(samples, rate, header_channels, cancel);
    }
    let level = LEVEL;
    let columns = 1usize << level;
    let rows = (BLOCK_SAMPLES >> level).max(1);
    let block_size = rows * columns;
    let tail = TAIL_COLUMNS * columns;
    let block_count = (samples.len() + tail).div_ceil(block_size);
    let scale = columns as f64;
    let ch = channels.max(1) as usize;

    let mut coef = vec![0.0f64; block_count * block_size];
    for (n, &s) in samples.iter().enumerate() {
        coef[n] = s as f64 * scale;
    }
    for k in 0..tail {
        let n = samples.len() + k;
        let last = samples[n.saturating_sub(((k / ch) + 1) * ch).min(samples.len() - 1)] as f64 * scale;
        coef[n] = last * 0.5 * (1.0 + (std::f64::consts::PI * (k + 1) as f64 / (tail + 1) as f64).cos());
    }
    analyze(&mut coef, level);

    let gain = noise_gain_cached();
    let noise_ratio = 10f64.powf(-snr_db / 10.0);
    let largest_index = ((1i32 << 15) - 1).min(MAX_INDEX) as f64;

    let mut bits = BitWriter::new();
    header(&mut bits, samples.len(), rate, header_channels, level, rows);
    let mut indices = vec![0i32; block_size];
    let mut column = vec![0i32; rows];
    for block in 0..block_count {
        if cancel() {
            bail!("annulé");
        }
        let offset = block * block_size;
        let real = block_size.min(samples.len().saturating_sub(offset));
        let energy: f64 = samples[offset.min(samples.len())..offset.min(samples.len()) + real].iter().map(|&s| s as f64 * s as f64).sum();
        let noise_var = if real == 0 { 0.0 } else { energy / real as f64 * noise_ratio };
        let peak = coef[offset..offset + block_size].iter().fold(0.0f64, |m, v| m.max(v.abs()));
        let mut step = (12.0 * noise_var / gain).sqrt().round().max(1.0);
        step = step.max((peak / largest_index).ceil()).min(MAX_STEP as f64);
        let (mut min_i, mut max_i) = (0i32, 0i32);
        for i in 0..block_size {
            let c = coef[offset + i];
            let mag = (c.abs() / step).round().min(MAX_INDEX as f64) as i32;
            let idx = if c < 0.0 { -mag } else { mag };
            indices[i] = idx;
            min_i = min_i.min(idx);
            max_i = max_i.max(idx);
        }
        let mut power = 0;
        while power < 15 && (max_i > (1 << power) - 1 || min_i < -(1 << power)) {
            power += 1;
        }
        bits.put(power, 4);
        bits.put(step as i32, 16);
        for col in 0..columns {
            for row in 0..rows {
                column[row] = indices[row * columns + col];
            }
            let f = choose_filler(&column);
            bits.put(f, 5);
            write_filler(f, &column, &mut |v, n| bits.put(v, n));
        }
    }
    Ok(bits.finish())
}

/// Sans perte (niveau 0) : chaque bloc n'utilise que les bits dont il a besoin.
fn encode_linear(samples: &[i16], rate: u32, header_channels: u16, cancel: &dyn Fn() -> bool) -> Result<Vec<u8>> {
    let block_count = samples.len().div_ceil(MAX_ROWS);
    let rows = samples.len().div_ceil(block_count);
    let mut bits = BitWriter::new();
    header(&mut bits, samples.len(), rate, header_channels, 0, rows);
    for block in 0..block_count {
        if cancel() {
            bail!("annulé");
        }
        let offset = block * rows;
        let count = rows.min(samples.len() - offset);
        let part = &samples[offset..offset + count];
        let (min, max) = part.iter().fold((0i32, 0i32), |(lo, hi), &v| (lo.min(v as i32), hi.max(v as i32)));
        if min == 0 && max == 0 {
            bits.put(0, 4);
            bits.put(1, 16);
            bits.put(0, 5);
            continue;
        }
        let mut width = 3;
        while width < 16 && (max > (1 << (width - 1)) - 1 || min < -(1 << (width - 1))) {
            width += 1;
        }
        let middle = 1i32 << (width - 1);
        bits.put(width - 1, 4);
        bits.put(1, 16);
        bits.put(width, 5);
        for &v in part {
            bits.put((v as i32).clamp(-middle, middle - 1) + middle, width as u32);
        }
        for _ in count..rows {
            bits.put(middle, width as u32);
        }
    }
    Ok(bits.finish())
}
