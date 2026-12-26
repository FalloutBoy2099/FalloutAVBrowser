//! Son : rééchantillonnage, DPCM Interplay et découpe en tranches d'une image.

use super::*;
use super::stream::opcode;

// --------------------------------------------------------------------------- audio

pub(super) fn closest_delta(delta: i32) -> u8 {
    static SORTED: std::sync::OnceLock<Vec<(i32, u8)>> = std::sync::OnceLock::new();
    let tab = SORTED.get_or_init(|| {
        let mut v: Vec<(i32, u8)> = DPCM_TABLE.iter().enumerate().map(|(i, &t)| (t as i32, i as u8)).collect();
        v.sort_by_key(|&(t, i)| (t, i));
        v
    });
    let pos = tab.partition_point(|&(t, _)| t < delta);
    match (pos.checked_sub(1).and_then(|i| tab.get(i)), tab.get(pos)) {
        (Some(&(t0, i0)), Some(&(t1, i1))) => {
            if (delta - t0).abs() <= (t1 - delta).abs() {
                i0
            } else {
                i1
            }
        }
        (Some(&(_, i0)), None) => i0,
        (None, Some(&(_, i1))) => i1,
        (None, None) => 0,
    }
}

/// Charge utile d'un opcode audio : séquence, masque de piste (1), taille décompressée, premier échantillon de chaque canal,
/// puis un indice de delta par échantillon.
pub(super) fn dpcm_encode(samples: &[i16], channels: usize, seq: u16) -> Vec<u8> {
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

pub(super) struct AudioFramer<'a> {
    pub(super) samples: &'a [i16],
    pub(super) channels: usize,
    pub(super) rate: u32,
    pub(super) fps: f64,
    pub(super) offset: usize,
    pub(super) index: u64,
    pub(super) seq: u16,
}

impl AudioFramer<'_> {
    /// Opcode audio de la prochaine tranche de son (une par image), ou `None` quand tout est écrit.
    pub(super) fn next(&mut self) -> Option<Vec<u8>> {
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
/// Rééchantillonne vers `rate` (avec filtre passe-bas : voir `crate::resample`).
pub(super) fn resample(p: &Pcm, rate: u32) -> Vec<i16> {
    crate::resample::resample_i16(&p.samples, p.channels.max(1) as usize, p.rate, rate)
}
