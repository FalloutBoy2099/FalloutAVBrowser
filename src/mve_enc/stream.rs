//! Écriture du flux MVE : opcodes, chunks, en-tête d'image, compteur de taille, lecture séquentielle de la source.

use super::*;
use super::{audio::*, block::*, palette::*};

// --------------------------------------------------------------------------- écriture

pub(super) fn opcode(t: u8, ver: u8, payload: &[u8]) -> Result<Vec<u8>> {
    if payload.len() > MAX_PAYLOAD {
        bail!("opcode MVE 0x{t:02X} trop grand ({} octets)", payload.len());
    }
    let mut o = Vec::with_capacity(payload.len() + 4);
    o.extend((payload.len() as u16).to_le_bytes());
    o.push(t);
    o.push(ver);
    o.extend(payload);
    Ok(o)
}

pub(super) fn chunk<W: Write>(w: &mut W, kind: u16, payload: &[u8]) -> Result<()> {
    if payload.len() > MAX_PAYLOAD {
        bail!("chunk MVE 0x{kind:04X} trop grand ({} octets)", payload.len());
    }
    w.write_all(&(payload.len() as u16).to_le_bytes())?;
    w.write_all(&kind.to_le_bytes())?;
    w.write_all(payload)?;
    Ok(())
}

pub(super) fn palette_opcode(pal: &[Rgb]) -> Result<Vec<u8>> {
    let mut pp = Vec::new();
    pp.extend(0u16.to_le_bytes());
    pp.extend(256u16.to_le_bytes());
    for c in pal {
        pp.extend([c[0] >> 2, c[1] >> 2, c[2] >> 2]);
    }
    opcode(0x0C, 0, &pp)
}

pub(super) fn send_buffer(apply: bool) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend((if apply { SHOWN_START } else { 0 }).to_le_bytes());
    p.extend((if apply { SHOWN_COUNT } else { 0 }).to_le_bytes());
    p.extend(0u16.to_le_bytes());
    p
}

pub(super) struct FrameCtx {
    pub(super) number: u16,
    pub(super) bx: usize,
    pub(super) by: usize,
    pub(super) apply_palette: bool,
    pub(super) timer: Option<Vec<u8>>,
    pub(super) palette: Option<Vec<u8>>,
    pub(super) audio: Option<Vec<u8>>,
}

pub(super) fn frame_chunk<W: Write>(w: &mut W, c: &FrameCtx, map: &[u8], video: &mut [u8], first: bool, last: bool) -> Result<()> {
    video[0..2].copy_from_slice(&c.number.to_le_bytes());
    video[2..4].copy_from_slice(&c.number.wrapping_sub(1).to_le_bytes());
    video[4..8].fill(0);
    video[8..10].copy_from_slice(&(c.bx as u16).to_le_bytes());
    video[10..12].copy_from_slice(&(c.by as u16).to_le_bytes());
    video[12..14].copy_from_slice(&(first as u16).to_le_bytes());
    let mut p = Vec::new();
    if first && let Some(t) = &c.timer {
        p.extend(t);
    }
    if first && let Some(pal) = &c.palette {
        p.extend(pal);
    }
    p.extend(opcode(0x0F, 0, map)?);
    if last && let Some(a) = &c.audio {
        p.extend(a);
    }
    p.extend(opcode(0x11, 3, video)?);
    if last {
        p.extend(opcode(0x04, 0, &[])?);
        p.extend(opcode(0x07, 1, &send_buffer(c.apply_palette))?);
    }
    p.extend(opcode(0x01, 0, &[])?);
    chunk(w, 3, &p)
}

pub(super) fn timer_payload(fps: f64) -> Vec<u8> {
    let micros = ((1_000_000.0 / fps).round() as i64).max(1);
    let sub = ((micros + MAX_TIMER_RATE - 1) / MAX_TIMER_RATE).clamp(1, 65535);
    let rate = ((micros as f64 / sub as f64).round() as i64).clamp(1, MAX_TIMER_RATE);
    let mut p = Vec::new();
    p.extend((rate as u32).to_le_bytes());
    p.extend((sub as u16).to_le_bytes());
    p
}

/// Écrivain qui ne garde rien et compte les octets (mesure de la taille d'un encodage).
pub(super) struct Counter(pub(super) u64);

impl Write for Counter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0 += b.len() as u64;
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Image indexée avec la palette qu'elle introduit, si elle en change.
pub(super) type Indexed = (Vec<u8>, Option<Vec<Rgb>>);

/// Ce qui est commun à tous les passages d'écriture.
pub(super) struct Stream<'a> {
    pub(super) w: usize,
    pub(super) h: usize,
    pub(super) fps: f64,
    pub(super) frames: usize,
    pub(super) init_pal: &'a [Rgb],
    pub(super) audio: Option<&'a [i16]>,
    pub(super) ach: usize,
    pub(super) allow_motion: bool,
}

/// Écrit tout le flux MVE. `next(j)` donne l'image `j` ; `step` est appelé après chaque image.
pub(super) fn write_stream<W: Write>(out: &mut W, st: &Stream, tol: i32, next: &mut dyn FnMut(usize) -> Result<Indexed>, step: &mut dyn FnMut(usize) -> Result<()>) -> Result<()> {
    let (w, h, fps) = (st.w, st.h, st.fps);
    out.write_all(b"Interplay MVE File\x1a\0")?;
    out.write_all(&[0x1A, 0x00, 0x00, 0x01, 0x33, 0x11])?;

    // Initialisation vidéo.
    let mut p = Vec::new();
    let mut mode = Vec::new();
    mode.extend((w as u16).to_le_bytes());
    mode.extend((h as u16).to_le_bytes());
    mode.extend(0x0101u16.to_le_bytes());
    p.extend(opcode(0x0A, 0, &mode)?);
    let mut bufs = Vec::new();
    for v in [w / 8, h / 8, 1, 0] {
        bufs.extend((v as u16).to_le_bytes());
    }
    p.extend(opcode(0x05, 2, &bufs)?);
    p.extend(palette_opcode(st.init_pal)?);
    p.extend(opcode(0x01, 0, &[])?);
    chunk(out, 2, &p)?;

    let mut framer = None;
    if let Some(a) = st.audio {
        let mut ap = Vec::new();
        let flags: u16 = (if st.ach == 2 { 1 } else { 0 }) | 2 | 4;
        ap.extend(0u16.to_le_bytes());
        ap.extend(flags.to_le_bytes());
        ap.extend((AUDIO_RATE as u16).to_le_bytes());
        ap.extend((AUDIO_RATE * st.ach as u32 * 2).to_le_bytes());
        let mut c = opcode(0x03, 1, &ap)?;
        c.extend(opcode(0x01, 0, &[])?);
        chunk(out, 0, &c)?;
        let mut f = AudioFramer { samples: a, channels: st.ach, rate: AUDIO_RATE, fps, offset: 0, index: 0, seq: 0 };
        // Les lecteurs jouent le son depuis un tampon d'environ une seconde rempli en avance sur l'image.
        let lead = ((fps.ceil() as i64) - 1).clamp(1, MAX_AUDIO_LEAD);
        for _ in 0..lead {
            if let Some(op) = f.next() {
                let mut c = op;
                c.extend(opcode(0x01, 0, &[])?);
                chunk(out, 1, &c)?;
            }
        }
        framer = Some(f);
    }

    let mut enc = Enc::new(w, h);
    enc.allow_motion = st.allow_motion;
    enc.tol = tol;
    enc.pal = st.init_pal.to_vec();
    let (mut prev, mut prev2): (Option<Vec<u8>>, Option<Vec<u8>>) = (None, None);
    for i in 0..st.frames {
        let (mut frame, new_pal) = next(i)?;
        if let Some(p) = &new_pal {
            enc.pal = p.clone();
        }
        let ctx = FrameCtx {
            number: ((i + 1) & 0xFFFF) as u16,
            bx: w / 8,
            by: h / 8,
            apply_palette: i == 0 || new_pal.is_some(),
            timer: if i == 0 { Some(opcode(0x02, 0, &timer_payload(fps))?) } else { None },
            palette: new_pal.as_ref().map(|p| palette_opcode(p)).transpose()?,
            audio: framer.as_mut().and_then(|f| f.next()),
        };
        let identical = |f: &[u8], pr: &Option<Vec<u8>>| pr.as_deref() == Some(f);
        let mut skip = identical(&frame, &prev);
        let mut encoded = None;
        if !skip {
            let (map, data) = enc.encode_frame(&mut frame, prev.as_deref(), prev2.as_deref());
            // Avec tolérance, des copies approximatives peuvent rendre l'image identique à la précédente.
            if tol > 0 && identical(&frame, &prev) {
                skip = true;
            } else {
                encoded = Some((map, data));
            }
        }
        if skip {
            // Image identique à la précédente : pas de données vidéo (comme les films d'origine), seulement le son et l'envoi du tampon.
            let mut p = Vec::new();
            if let Some(pal) = &ctx.palette {
                p.extend(pal);
            }
            if let Some(a) = &ctx.audio {
                p.extend(a);
            }
            p.extend(opcode(0x04, 0, &[])?);
            p.extend(opcode(0x07, 1, &send_buffer(ctx.apply_palette))?);
            p.extend(opcode(0x01, 0, &[])?);
            chunk(out, 3, &p)?;
        } else if let Some((map, mut data)) = encoded {
            let overhead = CHUNK_OVERHEAD + ctx.timer.as_ref().map_or(0, |t| t.len()) + ctx.palette.as_ref().map_or(0, |t| t.len()) + ctx.audio.as_ref().map_or(0, |a| a.len());
            if map.len() <= MAX_PAYLOAD && data.len() <= MAX_PAYLOAD && overhead + map.len() + data.len() <= MAX_PAYLOAD {
                frame_chunk(out, &ctx, &map, &mut data, true, true)?;
            } else {
                let budget = (MAX_PAYLOAD as i64 - overhead as i64 - (w / 8 * (h / 8)).div_ceil(2) as i64).max(0) as usize;
                if budget < 64 {
                    bail!("image trop grande pour le format MVE");
                }
                // Le tampon de travail contient déjà d'éventuelles copies approximatives : ce sont ces pixels que le lecteur
                // affichera, et les blocs les réencodent à l'identique (ils sont maintenant exacts).
                let chunks = enc.encode_chunks(&mut frame, prev.as_deref(), prev2.as_deref(), budget);
                let last = chunks.len() - 1;
                for (k, (m, mut d)) in chunks.into_iter().enumerate() {
                    frame_chunk(out, &ctx, &m, &mut d, k == 0, k == last)?;
                }
            }
            prev2 = prev.take();
            prev = Some(frame);
        }
        step(i)?;
    }

    // Le son qui reste après la dernière image : chaque tranche avec un opcode de cadence et un envoi du tampon.
    if let Some(f) = framer.as_mut() {
        while let Some(op) = f.next() {
            let mut c = op;
            c.extend(opcode(0x04, 0, &[])?);
            c.extend(opcode(0x07, 1, &send_buffer(false))?);
            c.extend(opcode(0x01, 0, &[])?);
            chunk(out, 3, &c)?;
        }
    }
    chunk(out, 4, &[])?;
    chunk(out, 5, &opcode(0x00, 0, &[])?)?;
    out.flush()?;
    Ok(())
}

/// Source d'images pour l'encodeur : une vidéo décodée, ou des images RGBA en mémoire (essais).
pub trait FrameSource {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn count(&self) -> usize;
    fn fps(&self) -> f64;
    /// RGBA de l'image `i` ; entre deux `rewind`, les indices demandés ne décroissent pas.
    fn rgba(&mut self, i: usize) -> &[u8];
    /// Revient au début (un nouveau passage sur les images).
    fn rewind(&mut self);
}

/// Images RGBA en mémoire.
pub struct RgbaFrames {
    pub width: usize,
    pub height: usize,
    pub fps: f64,
    pub frames: Vec<Vec<u8>>,
}

impl FrameSource for RgbaFrames {
    fn width(&self) -> usize {
        self.width
    }

    fn height(&self) -> usize {
        self.height
    }

    fn count(&self) -> usize {
        self.frames.len()
    }

    fn fps(&self) -> f64 {
        self.fps
    }

    fn rgba(&mut self, i: usize) -> &[u8] {
        if self.frames.is_empty() { &[] } else { &self.frames[i.min(self.frames.len() - 1)] }
    }

    fn rewind(&mut self) {}
}

/// Lecteur séquentiel des images d'une vidéo (les indices demandés ne décroissent pas).
pub(super) struct Reader<'a> {
    pub(super) video: &'a Video,
    pub(super) dec: VideoDecoder,
    pub(super) cur: Option<(usize, Vec<u8>)>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(video: &'a Video) -> Self {
        let mut dec = VideoDecoder::new(video);
        dec.seek_to(0);
        Reader { video, dec, cur: None }
    }
}

impl FrameSource for Reader<'_> {
    fn width(&self) -> usize {
        self.video.width()
    }

    fn height(&self) -> usize {
        self.video.height()
    }

    fn count(&self) -> usize {
        self.video.frame_count()
    }

    fn fps(&self) -> f64 {
        self.video.fps()
    }

    fn rgba(&mut self, s: usize) -> &[u8] {
        if self.cur.as_ref().is_none_or(|c| c.0 != s) {
            while self.dec.position() <= s {
                if !self.dec.step(self.video) {
                    break;
                }
            }
            self.cur = Some((s, self.dec.rgba()));
        }
        &self.cur.as_ref().unwrap().1
    }

    fn rewind(&mut self) {
        self.dec.seek_to(0);
        self.cur = None;
    }
}
