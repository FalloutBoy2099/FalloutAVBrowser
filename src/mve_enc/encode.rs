//! Point d'entrée : plage d'images, dimensions, palette, son, objectif de taille et passages d'écriture.

use super::*;
use super::{audio::*, palette::*, stream::*};

/// Convertit `video` (avec son `pcm`) en MVE dans `dest`. Le fichier partiel est supprimé en cas d'échec ou d'annulation.
pub fn encode_to_file(video: &Video, pcm: Option<&Pcm>, dest: &Path, opts: Options, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<()> {
    encode_frames(&mut Reader::new(video), pcm, dest, opts, done, total, cancel)
}

/// Comme [`encode_to_file`], pour n'importe quelle source d'images.
pub fn encode_frames(src: &mut dyn FrameSource, pcm: Option<&Pcm>, dest: &Path, opts: Options, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<()> {
    let r = encode_inner(src, pcm, dest, opts, done, total, cancel);
    if r.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    r
}

pub(super) fn check(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("{}", crate::i18n::tr("c.cancelled"));
    }
    Ok(())
}

/// Image RGBA de la taille de sortie (pour l'échantillonnage de la palette).
pub(super) fn to_rgba_like(rgba: &[u8], sw: usize, sh: usize, w: usize, h: usize, letterbox: bool) -> Vec<u8> {
    to_px24(rgba, sw, sh, w, h, letterbox).iter().flat_map(|&c| [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255]).collect()
}

pub(super) fn encode_inner(src: &mut dyn FrameSource, pcm: Option<&Pcm>, dest: &Path, opts: Options, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<()> {
    let n_src = src.count();
    if n_src == 0 {
        bail!("vidéo vide");
    }
    let (sw, sh) = (src.width(), src.height());
    if sw == 0 || sh == 0 {
        bail!("dimensions vidéo invalides ({sw}x{sh})");
    }
    let first = opts.first.max(1) - 1;
    let last = if opts.last == 0 { n_src - 1 } else { (opts.last - 1).min(n_src - 1) };
    if first > last {
        bail!("plage d'images vide");
    }
    let count_src = last - first + 1;
    let src_fps = if src.fps().is_finite() && src.fps() > 0.0 { src.fps() } else { 15.0 };
    let out_fps = if opts.fps.is_finite() && opts.fps > 0.0 { opts.fps.clamp(1.0, 60.0) } else { src_fps.clamp(1.0, 60.0) };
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
    // Avec un objectif de taille : lecture, conversion, 5 + 7 essais, écriture finale.
    let passes = if goal_bytes.is_some() { 15 } else { 2 };
    total.store(n_out * passes, Ordering::Relaxed);
    done.store(0, Ordering::Relaxed);

    // Passe 1 : 32 images réparties choisissent la palette commune.
    let wanted: Vec<usize> = (0..32.min(n_out)).map(|k| k * n_out / 32.min(n_out)).collect();
    let mut samples = Vec::new();
    src.rewind();
    for j in 0..n_out {
        check(cancel)?;
        if wanted.contains(&j) {
            samples.push(to_rgba_like(src.rgba(src_of(j)), sw, sh, w, h, opts.letterbox));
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
        if src_ch > 2 { a.chunks_exact(src_ch).flat_map(|c| [c[0], c[1]]).collect() } else { a }
    });

    let stream = Stream { w, h, fps: out_fps, frames: n_out, init_pal: &pal, audio: audio.as_deref(), ach, allow_motion: opts.profile != Profile::Old };

    if let Some(target) = goal_bytes {
        // Images indexées gardées en mémoire (une seule conversion couleur → palette).
        let mut state = PalState::new(pal.clone());
        src.rewind();
        let mut stored: Vec<Indexed> = Vec::with_capacity(n_out);
        for j in 0..n_out {
            check(cancel)?;
            let px = to_px24(src.rgba(src_of(j)), sw, sh, w, h, opts.letterbox);
            stored.push(state.map(&px, w, opts.dither));
            done.store(n_out + j + 1, Ordering::Relaxed);
        }
        // Taille obtenue pour chaque tolérance, essais menés en parallèle (les images indexées sont partagées en lecture).
        let sizes = |tols: &[i32]| -> Result<Vec<u64>> {
            std::thread::scope(|sc| {
                let handles: Vec<_> = tols
                    .iter()
                    .map(|&tol| {
                        let (stored, stream) = (&stored, &stream);
                        sc.spawn(move || -> Result<u64> {
                            let mut c = Counter(0);
                            write_stream(&mut c, stream, tol, &mut |j| Ok(stored[j].clone()), &mut |_| {
                                check(cancel)?;
                                done.fetch_add(1, Ordering::Relaxed);
                                Ok(())
                            })?;
                            Ok(c.0)
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow!("erreur interne")))).collect()
            })
        };
        let max_tol = 32;
        // Tour 1 : cinq tolérances réparties ; tour 2 : toutes celles de l'intervalle où la taille passe sous l'objectif.
        let coarse = [0, 8, 16, 24, 32];
        let first = sizes(&coarse)?;
        let tol = match first.iter().position(|&n| n <= target) {
            Some(0) => 0,
            None => max_tol,
            Some(i) => {
                let (lo, hi) = (coarse[i - 1], coarse[i]);
                let fine: Vec<i32> = (lo + 1..hi).collect();
                let second = sizes(&fine)?;
                fine.iter().zip(&second).find(|(_, n)| **n <= target).map_or(hi, |(t, _)| *t)
            }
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
    src.rewind();
    write_stream(
        &mut out,
        &stream,
        0,
        &mut |j| {
            let px = to_px24(src.rgba(src_of(j)), sw, sh, w, h, opts.letterbox);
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

