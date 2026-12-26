//! Encodeur MVE : aller-retour avec le décodeur du projet sur des images synthétiques.

mod common;

use common::{Lcg, col, put, signal, temp};
use fallout_av_browser::audio::Pcm;
use fallout_av_browser::media::{self, ChannelMode};
use fallout_av_browser::mve_enc::{Goal, Options, Profile, RgbaFrames, encode_frames};
use fallout_av_browser::video::VideoDecoder;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};

struct Decoded {
    w: usize,
    h: usize,
    fps: f64,
    frames: Vec<Vec<u8>>,
    pcm_secs: Option<f64>,
    size: u64,
}

fn run(name: &str, frames: Vec<Vec<u8>>, w: usize, h: usize, fps: f64, pcm: Option<&Pcm>, opts: Options) -> Decoded {
    let path = temp(&format!("{name}.mve"));
    let (d, t, c) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicBool::new(false));
    let mut src = RgbaFrames { width: w, height: h, fps, frames };
    encode_frames(&mut src, pcm, &path, opts, &d, &t, &c).unwrap();
    let size = std::fs::metadata(&path).unwrap().len();
    let l = media::load(&path, ChannelMode::Auto).unwrap();
    let v = l.video.clone().expect("vidéo relue");
    let mut dec = VideoDecoder::new(&v);
    dec.seek_to(0);
    let mut out = Vec::new();
    while dec.step(&v) {
        out.push(dec.rgba());
    }
    let r = Decoded { w: v.width(), h: v.height(), fps: v.fps(), frames: out, pcm_secs: l.pcm.as_ref().map(|p| p.duration()), size };
    let _ = std::fs::remove_file(&path);
    r
}

/// Même image à la précision d'une palette MVE (6 bits par canal) ?
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).all(|(x, y)| (0..3).all(|k| x[k] >> 2 == y[k] >> 2))
}

fn max_diff(a: &[u8], b: &[u8]) -> i32 {
    a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).flat_map(|(x, y)| (0..3).map(move |k| (x[k] as i32 - y[k] as i32).abs())).max().unwrap_or(0)
}

/// Fond dégradé de 100 couleurs et carré qui se déplace.
fn square_frames(w: usize, h: usize, n: usize) -> Vec<Vec<u8>> {
    (0..n)
        .map(|t| {
            let mut f = vec![255u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    put(&mut f, w, x, y, col(((x / 4 + y / 4 * 3) % 100) as u32));
                }
            }
            for y in 10..26 {
                for x in (t * 4).min(w - 16)..(t * 4).min(w - 16) + 16 {
                    put(&mut f, w, x, y, col(150));
                }
            }
            f
        })
        .collect()
}

#[test]
fn small_video_is_lossless_including_identical_frames() {
    let mut frames = square_frames(64, 48, 12);
    frames[5] = frames[4].clone();
    frames[6] = frames[4].clone();
    let r = run("small", frames.clone(), 64, 48, 15.0, None, Options::default());
    assert_eq!((r.w, r.h), (64, 48));
    assert_eq!(r.frames.len(), 12);
    for (i, f) in frames.iter().enumerate() {
        assert!(same(f, &r.frames[i]), "image {i}");
    }
}

#[test]
fn frames_too_big_for_one_chunk_are_split_and_stay_exact() {
    // 200 couleurs au hasard sur 640x480 : bien plus de 64 Kio par image.
    let mut rnd = Lcg(1);
    let frames: Vec<Vec<u8>> = (0..3)
        .map(|_| {
            let mut f = vec![255u8; 640 * 480 * 4];
            for y in 0..480 {
                for x in 0..640 {
                    put(&mut f, 640, x, y, col(rnd.next() % 200));
                }
            }
            f
        })
        .collect();
    let r = run("big", frames.clone(), 640, 480, 15.0, None, Options::default());
    assert!(r.size > 3 * 200_000, "taille {}", r.size);
    assert_eq!(r.frames.len(), 3);
    for (i, f) in frames.iter().enumerate() {
        assert!(same(f, &r.frames[i]), "image {i}");
    }
}

#[test]
fn palette_changes_between_frames_are_kept() {
    // Chaque image a ses propres couleurs (fondu) : une palette par image.
    let (w, h) = (64, 64);
    let frames: Vec<Vec<u8>> = (0..10u32)
        .map(|t| {
            let mut f = vec![255u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    put(&mut f, w, x, y, col((x / 8 + y / 8 * 8) as u32 + t * 40));
                }
            }
            f
        })
        .collect();
    let r = run("fade", frames.clone(), w, h, 10.0, None, Options::default());
    for (i, f) in frames.iter().enumerate() {
        assert!(same(f, &r.frames[i]), "image {i}");
    }
}

#[test]
fn true_color_is_quantized_close_to_the_source_with_or_without_dithering() {
    let (w, h) = (64, 64);
    let frames: Vec<Vec<u8>> = (0..4)
        .map(|t| {
            let mut f = vec![255u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    put(&mut f, w, x, y, [(x * 4 + t) as u8, (y * 4) as u8, ((x + y) * 2) as u8]);
                }
            }
            f
        })
        .collect();
    for dither in [false, true] {
        let r = run("tc", frames.clone(), w, h, 10.0, None, Options { dither, ..Default::default() });
        assert_eq!(r.frames.len(), 4);
        let d = max_diff(&frames[1], &r.frames[1]);
        assert!(d <= 70, "écart {d} (tramage {dither})");
    }
}

#[test]
fn size_frame_rate_and_range_options() {
    let frames = square_frames(64, 48, 12);
    // Largeur seule : la hauteur suit les proportions.
    let r = run("size", frames.clone(), 64, 48, 12.0, None, Options { width: 32, ..Default::default() });
    assert_eq!((r.w, r.h), (32, 24));
    // Moitié moins d'images par seconde : moitié moins d'images.
    let r = run("fps", frames.clone(), 64, 48, 12.0, None, Options { fps: 6.0, ..Default::default() });
    assert_eq!(r.frames.len(), 6);
    assert!((r.fps - 6.0).abs() < 0.1, "fps {}", r.fps);
    // Plage d'images 3 à 8 (numérotées à partir de 1).
    let r = run("range", frames.clone(), 64, 48, 12.0, None, Options { first: 3, last: 8, ..Default::default() });
    assert_eq!(r.frames.len(), 6);
    assert!(same(&frames[2], &r.frames[0]));
    // Cadre carré avec bandes noires : la source garde ses proportions au centre.
    let r = run("box", frames.clone(), 64, 48, 12.0, None, Options { width: 64, height: 64, letterbox: true, ..Default::default() });
    assert_eq!((r.w, r.h), (64, 64));
    assert_eq!(&r.frames[0][..3], &[0, 0, 0]);
}

#[test]
fn sound_is_written_and_can_be_dropped() {
    let frames = square_frames(64, 48, 30);
    let pcm = Pcm { samples: Arc::new(signal(22050 * 2, 22050.0, 440.0, 880.0)), channels: 1, rate: 22050 };
    let r = run("snd", frames.clone(), 64, 48, 15.0, Some(&pcm), Options::default());
    let secs = r.pcm_secs.expect("son relu");
    assert!((secs - 2.0).abs() < 0.3, "durée {secs}");
    let r = run("nosnd", frames, 64, 48, 15.0, Some(&pcm), Options { no_audio: true, ..Default::default() });
    assert!(r.pcm_secs.is_none());
}

#[test]
fn old_profile_is_bigger_when_content_moves() {
    // Une texture qui défile de 8 pixels par image : la recherche de mouvement la retrouve.
    let (w, h) = (128, 96);
    let mut rnd = Lcg(3);
    let row: Vec<u32> = (0..w * 4).map(|_| rnd.next() % 200).collect();
    let frames: Vec<Vec<u8>> = (0..10)
        .map(|t| {
            let mut f = vec![255u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    put(&mut f, w, x, y, col(row[(x + t * 8 + y * 13) % row.len()]));
                }
            }
            f
        })
        .collect();
    let modern = run("mot", frames.clone(), w, h, 15.0, None, Options::default());
    let old = run("old", frames.clone(), w, h, 15.0, None, Options { profile: Profile::Old, ..Default::default() });
    assert!(old.size as f64 > modern.size as f64 * 1.3, "ancien {} / récent {}", old.size, modern.size);
    for (i, f) in frames.iter().enumerate() {
        assert!(same(f, &old.frames[i]) && same(f, &modern.frames[i]), "image {i}");
    }
}

#[test]
fn size_goal_shrinks_the_file_with_approximate_copies() {
    // Dégradé fixe + bruit de ±3 niveaux qui change à chaque image : sans perte, chaque image est différente.
    let (w, h) = (128, 96);
    let mut rnd = Lcg(5);
    let frames: Vec<Vec<u8>> = (0..16)
        .map(|_| {
            let mut f = vec![255u8; w * h * 4];
            for y in 0..h {
                for x in 0..w {
                    let n = (rnd.next() % 7) as i32 - 3;
                    let v = |b: i32| (b + n).clamp(0, 255) as u8;
                    put(&mut f, w, x, y, [v(x as i32 * 2), v(y as i32 * 2), v(128)]);
                }
            }
            f
        })
        .collect();
    let lossless = run("lossless", frames.clone(), w, h, 15.0, None, Options::default());
    let goal = lossless.size as f64 * 0.6 / 1_048_576.0;
    let small = run("goal", frames, w, h, 15.0, None, Options { goal: Goal::SizeMiB(goal), ..Default::default() });
    assert!(small.size < lossless.size, "{} / {}", small.size, lossless.size);
    assert!(small.size as f64 <= goal * 1_048_576.0, "objectif {goal} Mo, obtenu {} octets", small.size);
}
