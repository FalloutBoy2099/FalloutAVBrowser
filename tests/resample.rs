use fallout_av_browser::resample::{resample_channel, resample_i16};
use std::f64::consts::PI;

fn tone(freq: f64, rate: f64, n: usize) -> Vec<f32> {
    (0..n).map(|i| (10000.0 * (2.0 * PI * freq * i as f64 / rate).sin()) as f32).collect()
}

fn rms(x: &[f32]) -> f64 {
    let m = &x[200..x.len() - 200];
    (m.iter().map(|v| (*v as f64).powi(2)).sum::<f64>() / m.len() as f64).sqrt()
}

#[test]
fn tone_below_new_nyquist_is_kept() {
    let x = tone(5000.0, 44100.0, 44100);
    let y = resample_channel(&x, 44100, 22050);
    assert_eq!(y.len(), 22050);
    let ratio = rms(&y) / rms(&x);
    assert!((0.95..1.05).contains(&ratio), "ratio {ratio}");
}

#[test]
fn tone_above_new_nyquist_is_removed_not_folded() {
    // 15 kHz > 11,025 kHz : une interpolation linéaire le replie à 7 kHz avec une forte amplitude.
    let x = tone(15000.0, 44100.0, 44100);
    let y = resample_channel(&x, 44100, 22050);
    let ratio = rms(&y) / rms(&x);
    assert!(ratio < 0.02, "ratio {ratio}");
}

#[test]
fn constant_level_is_preserved_and_upsampling_keeps_the_tone() {
    let c = resample_channel(&vec![1000.0; 5000], 22050, 44100);
    assert_eq!(c.len(), 10000);
    assert!(c[200..9800].iter().all(|v| (v - 1000.0).abs() < 1.0));
    let y = resample_channel(&tone(1000.0, 22050.0, 22050), 22050, 44100);
    let ratio = rms(&y) / rms(&tone(1000.0, 44100.0, 44100));
    assert!((0.97..1.03).contains(&ratio), "ratio {ratio}");
}

#[test]
fn interleaved_channels_stay_separate() {
    let l = tone(1000.0, 44100.0, 8000);
    let inter: Vec<i16> = l.iter().flat_map(|&v| [v as i16, 0]).collect();
    let y = resample_i16(&inter, 2, 44100, 22050);
    assert_eq!(y.len(), 8000);
    assert!(y.iter().skip(1).step_by(2).all(|&v| v == 0));
    assert!(y.iter().step_by(2).any(|&v| v.abs() > 5000));
}

#[test]
fn same_rate_is_a_copy() {
    let x: Vec<i16> = (0..100).collect();
    assert_eq!(resample_i16(&x, 1, 22050, 22050), x);
}

#[test]
fn unaligned_stereo_and_extreme_ratio_do_not_panic_or_oom() {
    let odd = vec![100i16, -100, 200];
    let y = resample_i16(&odd, 2, 44100, 22050);
    assert_eq!(y.len() % 2, 0);
    let tiny = resample_channel(&[1000.0; 16], 768_000, 1);
    assert!(!tiny.is_empty());
}
