//! Aides communes aux tests : signaux synthétiques, images, fichiers temporaires.
#![allow(dead_code)]

use std::path::PathBuf;

/// Générateur pseudo-aléatoire déterministe.
pub struct Lcg(pub u64);

impl Lcg {
    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) as u32
    }
}

/// Chemin temporaire unique pour ce test.
pub fn temp(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("favb_test_{}_{}", std::process::id(), name))
}

/// Une couleur dont les canaux tiennent sur 6 bits (la précision d'une palette MVE).
pub fn col(i: u32) -> [u8; 3] {
    [(((i * 5) % 64) as u8) << 2, (((i * 11 + 7) % 64) as u8) << 2, (((i * 17 + 3) % 64) as u8) << 2]
}

pub fn put(frame: &mut [u8], w: usize, x: usize, y: usize, c: [u8; 3]) {
    let o = (y * w + x) * 4;
    frame[o..o + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
}

/// Signal de test : deux sinusoïdes et un peu de bruit, avec une montée progressive de 2048 échantillons au début : la
/// transformée de l'ACM ne reproduit pas fidèlement un signal qui démarre brutalement à pleine amplitude (environ 70 ms au départ).
pub fn signal(n: usize, rate: f64, f1: f64, f2: f64) -> Vec<i16> {
    let mut r = Lcg(7);
    (0..n)
        .map(|i| {
            let t = i as f64 / rate;
            let v = 2500.0 * (2.0 * std::f64::consts::PI * f1 * t).sin() + 1500.0 * (2.0 * std::f64::consts::PI * f2 * t).sin() + (r.next() % 400) as f64 - 200.0;
            let fade = (i as f64 / 2048.0).min(1.0);
            (v * fade) as i16
        })
        .collect()
}

/// Rapport signal/bruit en dB entre deux signaux de même durée.
pub fn snr_db(a: &[i16], b: &[i16]) -> f64 {
    let n = a.len().min(b.len());
    let (mut num, mut den) = (0.0f64, 0.0f64);
    for i in 0..n {
        let (x, y) = (a[i] as f64, b[i] as f64);
        num += (x - y) * (x - y);
        den += x * x;
    }
    10.0 * (den / num.max(1.0)).log10()
}
