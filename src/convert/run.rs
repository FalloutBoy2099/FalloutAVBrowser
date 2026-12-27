//! Conversion d'un fichier : audio (WAV, ACM, ffmpeg), vidéo (ffmpeg, MVE), images, copie de l'original.

use super::*;

pub(super) fn mve_options(job: &Job) -> Result<crate::mve_enc::Options> {
    use crate::mve_enc::Goal;
    let s = &job.s;
    let audio = match &job.ext_audio {
        Some(p) if !s.mve_no_audio => Some(crate::media::load(p, crate::media::ChannelMode::Auto)?.pcm.ok_or_else(|| anyhow!("{} : pas d'audio", p.display()))?),
        _ => None,
    };
    Ok(crate::mve_enc::Options {
        profile: s.mve_profile,
        dither: s.mve_dither,
        width: s.mve_width as usize,
        height: s.mve_height as usize,
        letterbox: s.mve_letterbox,
        fps: s.mve_fps as f64,
        first: job.frame_first,
        last: job.frame_last,
        goal: match s.mve_goal {
            GoalKind::None => Goal::None,
            GoalKind::Size => Goal::SizeMiB(s.mve_goal_value as f64),
            GoalKind::Rate => Goal::RateKiBs(s.mve_goal_value as f64),
        },
        no_audio: s.mve_no_audio,
        audio,
    })
}

/// Réglages pour un ACM : les canaux sont imposés par le format choisi (stéréo = 2, mono et fausse stéréo = 1).
pub(super) fn acm_forced_for(s: &ConvSettings, t: Target) -> ConvSettings {
    let mut s = s.clone();
    s.channels = if t == Target::AcmStereo { 2 } else { 1 };
    s
}

pub(super) fn acm_forced(s: &ConvSettings) -> ConvSettings {
    if s.target.is_acm() { acm_forced_for(s, s.target) } else { s.clone() }
}

/// Paramètres effectifs d'une conversion audio : (échantillons de départ / fin ignorés, canaux, fréquence, nombre de trames).
pub(super) fn audio_plan(p: &Pcm, s: &ConvSettings, start: f32, end: f32) -> ((usize, usize), u16, u32, usize) {
    let total = p.frames();
    let a = ((start.max(0.0) as f64 * p.rate as f64) as usize).min(total);
    let b = if end > 0.0 { ((end as f64 * p.rate as f64) as usize).clamp(a, total) } else { total };
    let ch = if s.channels == 0 { p.channels } else { s.channels as u16 };
    let rate = if s.rate == 0 { p.rate } else { s.rate };
    let n_out = ((b - a) as f64 * rate as f64 / p.rate.max(1) as f64).round() as usize;
    ((a, b), ch, rate, n_out)
}

/// Audio converti : (échantillons entrelacés, canaux, fréquence).
pub(super) fn process_audio(p: &Pcm, s: &ConvSettings, start: f32, end: f32) -> (Vec<i16>, u16, u32) {
    let ((a, b), ch_out, rate_out, _) = audio_plan(p, s, start, end);
    let ch_in = p.channels.max(1) as usize;
    // Canaux : moyenne vers le mono, duplication vers la stéréo, sinon copie des deux premiers.
    let mut frames: Vec<[f32; 2]> = Vec::with_capacity(b - a);
    for f in a..b {
        let l = p.samples[f * ch_in] as f32;
        let r = if ch_in > 1 { p.samples[f * ch_in + 1] as f32 } else { l };
        frames.push(if ch_out == 1 { let m = (l + r) * 0.5; [m, m] } else { [l, r] });
    }
    // Rééchantillonnage avec filtre passe-bas (pas de repliement vers les graves en réduisant la fréquence).
    if rate_out != p.rate && !frames.is_empty() {
        let left = crate::resample::resample_channel(&frames.iter().map(|f| f[0]).collect::<Vec<_>>(), p.rate, rate_out);
        frames = if ch_out == 1 {
            left.into_iter().map(|m| [m, m]).collect()
        } else {
            let right = crate::resample::resample_channel(&frames.iter().map(|f| f[1]).collect::<Vec<_>>(), p.rate, rate_out);
            left.into_iter().zip(right).map(|(l, r)| [l, r]).collect()
        };
    }
    // Normalisation : crête à -1 dB.
    if s.normalize {
        let peak = frames.iter().flat_map(|f| f.iter()).fold(0f32, |m, v| m.max(v.abs()));
        if peak > 0.0 {
            let g = 32767.0 * 0.891 / peak;
            for f in &mut frames {
                f[0] *= g;
                f[1] *= g;
            }
        }
    }
    let mut out = Vec::with_capacity(frames.len() * ch_out as usize);
    for f in &frames {
        out.push(f[0].round().clamp(-32768.0, 32767.0) as i16);
        if ch_out > 1 {
            out.push(f[1].round().clamp(-32768.0, 32767.0) as i16);
        }
    }
    (out, ch_out, rate_out)
}

/// Exécute la conversion. `progress` : (faits, total) ; `cancel` : interruption demandée. Renvoie les fichiers écrits.
pub fn run(job: Job, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<Vec<PathBuf>> {
    let ext = job.s.target.ext(&job.s, &job.source.ext());
    let mut written = Vec::new();
    match job.s.target {
        Target::Mp3 | Target::Ogg | Target::Flac => {
            written.push(encode_audio(&job, &ext, done, total, cancel)?);
        }
        Target::Video => {
            written.push(encode_video(&job, &ext, done, total, cancel)?);
        }
        Target::Mve => {
            let v = job.source.video.clone().ok_or_else(|| anyhow!("pas de vidéo"))?;
            let dest = crate::fileops::free_path(&job.out_dir, &format!("{}.{ext}", job.name));
            crate::mve_enc::encode_to_file(&v, job.source.pcm.as_ref(), &dest, mve_options(&job)?, done, total, cancel)?;
            written.push(dest);
        }
        t if t.is_acm() => {
            let p = job.source.pcm.as_ref().ok_or_else(|| anyhow!("pas d'audio"))?;
            total.store(1, Ordering::Relaxed);
            let (samples, ch, rate) = process_audio(p, &acm_forced_for(&job.s, t), job.start, job.end);
            if samples.is_empty() {
                bail!("{}", tr("c.empty"));
            }
            let header = if t == Target::AcmFake { 2 } else { ch };
            let bytes = crate::acm_enc::encode(&samples, rate, ch, header, job.s.acm_snr.clamp(18.0, 48.0) as f64, job.s.acm_lossless, &|| cancel.load(Ordering::Relaxed))?;
            written.push(write_unique(&job.out_dir, &format!("{}.{ext}", job.name), &bytes)?);
            done.store(1, Ordering::Relaxed);
        }
        t if t.is_audio() => {
            let p = job.source.pcm.as_ref().ok_or_else(|| anyhow!("pas d'audio"))?;
            total.store(1, Ordering::Relaxed);
            let (samples, ch, rate) = process_audio(p, &job.s, job.start, job.end);
            if samples.is_empty() {
                bail!("{}", tr("c.empty"));
            }
            let bytes = match t {
                Target::Wav16 => crate::wav::encode(&samples, ch, rate),
                Target::Wav8 => crate::wav::encode_u8(&samples, ch, rate),
                Target::WavF32 => crate::wav::encode_f32(&samples, ch, rate),
                _ => samples.iter().flat_map(|s| s.to_le_bytes()).collect(),
            };
            written.push(write_unique(&job.out_dir, &format!("{}.{ext}", job.name), &bytes)?);
            done.store(1, Ordering::Relaxed);
        }
        Target::Original => {
            total.store(1, Ordering::Relaxed);
            let data = crate::dat::read_any(&job.source.path)?;
            written.push(write_unique(&job.out_dir, &format!("{}.{ext}", job.name), &data)?);
            done.store(1, Ordering::Relaxed);
        }
        Target::FramePng | Target::Sequence => {
            let v = job.source.video.clone().ok_or_else(|| anyhow!("pas de vidéo"))?;
            let n = v.frame_count();
            if n == 0 {
                bail!("{}", tr("c.empty"));
            }
            let (first, last) = if job.s.target == Target::FramePng {
                (job.source.frame.min(n.saturating_sub(1)), job.source.frame.min(n.saturating_sub(1)))
            } else {
                let last = if job.frame_last == 0 { n.saturating_sub(1) } else { (job.frame_last - 1).min(n.saturating_sub(1)) };
                (job.frame_first.saturating_sub(1).min(last), last)
            };
            let step = if job.s.target == Target::FramePng { 1 } else { job.frame_step.max(1) };
            let count = (last - first) / step + 1;
            total.store(count, Ordering::Relaxed);
            let dir = if job.s.target == Target::Sequence {
                let d = crate::fileops::free_path(&job.out_dir, &format!("{}_images", job.name));
                std::fs::create_dir_all(&d)?;
                d
            } else {
                job.out_dir.clone()
            };
            let mut dec = VideoDecoder::new(&v);
            dec.seek_to(v.key_before(first));
            let mut idx = first;
            let mut k = 0usize;
            while idx <= last {
                if cancel.load(Ordering::Relaxed) {
                    bail!("{}", tr("c.cancelled"));
                }
                let mut eof = false;
                while dec.position() <= idx {
                    if !dec.step(&v) {
                        eof = true;
                        break;
                    }
                }
                if eof && dec.position() <= idx {
                    break;
                }
                let png = crate::png::encode_rgba(v.width() as u32, v.height() as u32, &dec.rgba());
                let file = format!("{}_{:05}.png", job.name, idx + 1);
                written.push(write_unique(&dir, &file, &png)?);
                k += 1;
                done.store(k, Ordering::Relaxed);
                idx += step;
            }
        }
        _ => unreachable!(),
    }
    Ok(written)
}

/// Écrit `data` dans `dir` sans rien écraser (un nom pris reçoit « (2) »).
pub(super) fn write_unique(dir: &Path, name: &str, data: &[u8]) -> Result<PathBuf> {
    let dest = crate::fileops::free_path(dir, name);
    std::fs::write(&dest, data).map_err(|e| anyhow!("{} : {e}", dest.display()))?;
    Ok(dest)
}

/// Fichier temporaire supprimé quand il sort de la portée.
pub(super) struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Fichier de sortie à supprimer si la conversion échoue ou est annulée.
pub(super) struct Partial(Option<PathBuf>);

impl Partial {
    pub(super) fn keep(mut self) -> PathBuf {
        self.0.take().unwrap_or_default()
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub(super) fn strs(a: &mut Vec<String>, xs: &[&str]) {
    a.extend(xs.iter().map(|x| x.to_string()));
}

/// Audio MP3 / OGG / FLAC : les échantillons traités sont envoyés à ffmpeg.
pub(super) fn encode_audio(job: &Job, ext: &str, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<PathBuf> {
    let exe = ffmpeg::find(job.s.ffmpeg.as_deref()).ok_or_else(ffmpeg::missing)?;
    let p = job.source.pcm.as_ref().ok_or_else(|| anyhow!("pas d'audio"))?;
    total.store(1, Ordering::Relaxed);
    let (samples, ch, rate) = process_audio(p, &job.s, job.start, job.end);
    if samples.is_empty() {
        bail!("{}", tr("c.empty"));
    }
    let enc = ffmpeg::encoders(&exe);
    let kbps = format!("{}k", job.s.kbps);
    let mut codec: Vec<String> = Vec::new();
    match job.s.target {
        Target::Mp3 => strs(&mut codec, &["-c:a", ffmpeg::pick(&enc, &["libmp3lame"])?, "-b:a", &kbps]),
        Target::Ogg => {
            let c = ffmpeg::pick(&enc, &["libvorbis", "vorbis"])?;
            // Vorbis : qualité (VBR) plutôt que débit imposé, que l'encodeur refuse aux basses fréquences.
            let q = match job.s.kbps {
                0..=64 => "0",
                65..=96 => "2",
                97..=128 => "4",
                129..=160 => "5",
                161..=192 => "6",
                193..=256 => "8",
                _ => "9",
            };
            strs(&mut codec, &["-c:a", c, "-q:a", q]);
            if c == "vorbis" {
                strs(&mut codec, &["-strict", "-2"]);
            }
        }
        _ => strs(&mut codec, &["-c:a", "flac"]),
    }
    let dest = crate::fileops::free_path(&job.out_dir, &format!("{}.{ext}", job.name));
    let mut args: Vec<String> = Vec::new();
    strs(&mut args, &["-hide_banner", "-loglevel", "error", "-y", "-f", "s16le", "-ar", &rate.to_string(), "-ac", &ch.to_string(), "-i", "pipe:0"]);
    args.extend(codec);
    args.push(dest.to_string_lossy().to_string());
    let partial = Partial(Some(dest));
    let mut proc = ffmpeg::spawn(&exe, &args)?;
    let mut buf = Vec::with_capacity(65536);
    for chunk in samples.chunks(32768) {
        if cancel.load(Ordering::Relaxed) {
            proc.abort();
            bail!("{}", tr("c.cancelled"));
        }
        buf.clear();
        for &s in chunk {
            buf.extend_from_slice(&s.to_le_bytes());
        }
        if proc.write(&buf).is_err() {
            // ffmpeg s'est arrêté : son message d'erreur explique pourquoi.
            proc.finish()?;
            bail!("ffmpeg");
        }
    }
    proc.finish()?;
    done.store(1, Ordering::Relaxed);
    Ok(partial.keep())
}

/// Vidéo : les images décodées sont envoyées à ffmpeg (avec l'audio, écrit dans un WAV temporaire).
pub(super) fn encode_video(job: &Job, ext: &str, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<PathBuf> {
    let exe = ffmpeg::find(job.s.ffmpeg.as_deref()).ok_or_else(ffmpeg::missing)?;
    let v = job.source.video.clone().ok_or_else(|| anyhow!("pas de vidéo"))?;
    let enc = ffmpeg::encoders(&exe);
    let (cont, codec, q) = (job.s.container, job.s.codec, job.s.quality);
    if !cont.allows(codec) {
        bail!("{} / {}", cont.label(), codec.label());
    }
    let n = v.frame_count();
    total.store(n, Ordering::Relaxed);

    // Audio : tout le fichier, tel quel.
    let wav = match job.source.pcm.as_ref().filter(|p| p.frames() > 0) {
        Some(p) => {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir().join(format!("favb_{}_{nanos}.wav", std::process::id()));
            std::fs::write(&path, crate::wav::encode(&p.samples, p.channels, p.rate))?;
            Some(TempFile(path))
        }
        None => None,
    };

    let mut args: Vec<String> = Vec::new();
    strs(&mut args, &["-hide_banner", "-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba"]);
    strs(&mut args, &["-s", &format!("{}x{}", v.width(), v.height()), "-framerate", &v.fps().to_string(), "-i", "pipe:0"]);
    if let Some(w) = &wav {
        strs(&mut args, &["-i", &w.0.to_string_lossy()]);
    }
    strs(&mut args, &["-map", "0:v:0"]);
    if wav.is_some() {
        strs(&mut args, &["-map", "1:a:0"]);
    }
    // Dimensions paires et chrominance 4:2:0 : lisible partout.
    strs(&mut args, &["-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2,format=yuv420p"]);
    let crf = codec.crf(q).to_string();
    let venc = ffmpeg::pick(&enc, codec.encoders())?;
    strs(&mut args, &["-c:v", venc, "-crf", &crf]);
    match venc {
        "libx264" => strs(&mut args, &["-preset", "medium"]),
        "libx265" => strs(&mut args, &["-preset", "medium", "-x265-params", "log-level=error"]),
        "libsvtav1" => strs(&mut args, &["-preset", "8"]),
        _ => strs(&mut args, &["-b:v", "0", "-cpu-used", "6"]),
    }
    if codec == VCodec::X265 && matches!(cont, Container::Mp4 | Container::Mov) {
        strs(&mut args, &["-tag:v", "hvc1"]);
    }
    if wav.is_some() {
        let aenc = ffmpeg::pick(&enc, cont.audio_codecs())?;
        strs(&mut args, &["-c:a", aenc, "-b:a", "192k"]);
    }
    if matches!(cont, Container::Mp4 | Container::Mov) {
        strs(&mut args, &["-movflags", "+faststart"]);
    }
    let dest = crate::fileops::free_path(&job.out_dir, &format!("{}.{ext}", job.name));
    args.push(dest.to_string_lossy().to_string());
    let partial = Partial(Some(dest));

    let mut proc = ffmpeg::spawn(&exe, &args)?;
    let mut dec = VideoDecoder::new(&v);
    dec.seek_to(0);
    for k in 0..n {
        if cancel.load(Ordering::Relaxed) {
            proc.abort();
            bail!("{}", tr("c.cancelled"));
        }
        if !dec.step(&v) {
            break;
        }
        if proc.write(&dec.rgba()).is_err() {
            proc.finish()?;
            bail!("ffmpeg");
        }
        done.store(k + 1, Ordering::Relaxed);
    }
    proc.finish()?;
    Ok(partial.keep())
}
