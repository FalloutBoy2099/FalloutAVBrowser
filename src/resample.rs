//! Rééchantillonnage avec filtre passe-bas (sinc fenêtré, Blackman) : en réduisant la fréquence, les sons au-dessus de la
//! nouvelle fréquence de Nyquist sont retirés au lieu de se replier dans le signal (ce que fait une interpolation linéaire).

use std::f64::consts::PI;

/// Nombre de passages par zéro du sinc de chaque côté (pour la fréquence de coupure) : plus il est grand, plus la coupure est franche.
const LOBES: f64 = 16.0;
/// Positions fractionnaires distinctes du noyau (précision de 1/512 d'échantillon).
const PHASES: usize = 512;
/// Fréquence de coupure, en part de la fréquence de Nyquist de sortie (une marge pour la bande de transition).
const CUTOFF: f64 = 0.97;

fn blackman(t: f64) -> f64 {
    if t.abs() >= 1.0 { 0.0 } else { 0.42 + 0.5 * (PI * t).cos() + 0.08 * (2.0 * PI * t).cos() }
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 { 1.0 } else { (PI * x).sin() / (PI * x) }
}

/// Rééchantillonne un canal de `from` Hz vers `to` Hz.
pub fn resample_channel(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if x.is_empty() || from == 0 || to == 0 {
        return x.to_vec();
    }
    if from == to {
        return x.to_vec();
    }
    let n_out = ((x.len() as f64 * to as f64 / from as f64).round() as usize).max(1);
    let step = from as f64 / to as f64;
    // Réduction : le filtre s'élargit (en échantillons d'entrée) pour couper à la nouvelle fréquence de Nyquist.
    let scale = (to as f64 / from as f64).min(1.0) * CUTOFF;
    let half = LOBES / scale;
    let taps = half.ceil() as usize;
    let width = 2 * taps;
    // Noyau pour chaque position fractionnaire, normalisé (gain 1 en continu).
    let mut table = vec![0f32; (PHASES + 1) * width];
    for p in 0..=PHASES {
        let frac = p as f64 / PHASES as f64;
        let row = &mut table[p * width..(p + 1) * width];
        let mut sum = 0.0;
        let mut w64 = vec![0.0f64; width];
        for (k, w) in w64.iter_mut().enumerate() {
            // Distance de l'échantillon d'entrée (index - taps + 1 + k) à la position de sortie (frac après l'échantillon de base).
            let d = (k as f64 - taps as f64 + 1.0) - frac;
            *w = scale * sinc(scale * d) * blackman(d / half);
            sum += *w;
        }
        for (r, w) in row.iter_mut().zip(&w64) {
            *r = (w / sum) as f32;
        }
    }
    let len = x.len() as isize;
    let mut out = Vec::with_capacity(n_out);
    for i in 0..n_out {
        let pos = i as f64 * step;
        let base = pos.floor() as isize;
        let phase = (((pos - base as f64) * PHASES as f64).round() as usize).min(PHASES);
        let row = &table[phase * width..(phase + 1) * width];
        let start = base - taps as isize + 1;
        let mut acc = 0.0f32;
        if start >= 0 && start + width as isize <= len {
            for (k, w) in row.iter().enumerate() {
                acc += w * x[start as usize + k];
            }
        } else {
            // Bords : le signal est prolongé par son dernier / premier échantillon.
            for (k, w) in row.iter().enumerate() {
                let idx = (start + k as isize).clamp(0, len - 1) as usize;
                acc += w * x[idx];
            }
        }
        out.push(acc);
    }
    out
}

/// Rééchantillonne des échantillons 16 bits entrelacés (`channels` canaux).
pub fn resample_i16(samples: &[i16], channels: usize, from: u32, to: u32) -> Vec<i16> {
    let ch = channels.max(1);
    if from == to || from == 0 || to == 0 || samples.is_empty() {
        return samples.to_vec();
    }
    let planes: Vec<Vec<f32>> = (0..ch).map(|c| samples.iter().skip(c).step_by(ch).map(|&v| v as f32).collect()).collect();
    let done: Vec<Vec<f32>> = planes.iter().map(|p| resample_channel(p, from, to)).collect();
    let n = done[0].len();
    let mut out = Vec::with_capacity(n * ch);
    for i in 0..n {
        for plane in &done {
            out.push(plane[i].round().clamp(-32768.0, 32767.0) as i16);
        }
    }
    out
}
