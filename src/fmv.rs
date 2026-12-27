//! Vidéos Atomsky `FMV1` (`*.fmv`, *Fallout Yesterday*) : conteneur à GOPs compressés (Zlib / Zstd),
//! codecs vidéo 0 (RGB24/RGBA32 + dirty rects), 2 (INDEXED8 + dirty rects) et 4 (INDEXED8 tuilé + filtre ligne 0..=3),
//! et audio embarqué (FLAC ou PCM16 LE).
//!
//! Sur disque, les GOPs sont lus à la demande (`File` + `Seek`) sans charger tout le fichier en mémoire.

#![forbid(unsafe_code)]

use anyhow::{Result, anyhow, bail};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;

/// Taille maximale autorisée pour le tampon d'image ou un GOP décompressé (256 Mio).
const MAX_BUF: usize = 256 << 20;

pub struct FmvAudio {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

#[derive(Clone, Copy, Debug)]
struct GopEntry {
    first_frame: usize,
    file_offset: u64,
}

enum FmvSource {
    Mem(Vec<u8>),
    File(Mutex<std::fs::File>, u64),
}

impl FmvSource {
    fn len(&self) -> u64 {
        match self {
            FmvSource::Mem(v) => v.len() as u64,
            FmvSource::File(_, len) => *len,
        }
    }

    fn read_into(&self, offset: u64, len: usize, out: &mut Vec<u8>) -> Result<()> {
        let end = offset.checked_add(len as u64).ok_or_else(|| anyhow!("fichier FMV tronqué"))?;
        if end > self.len() {
            bail!("fichier FMV tronqué");
        }
        out.clear();
        out.try_reserve(len).map_err(|_| anyhow!("mémoire insuffisante"))?;
        match self {
            FmvSource::Mem(v) => {
                let start = usize::try_from(offset).map_err(|_| anyhow!("offset FMV hors limites"))?;
                let stop = start.checked_add(len).ok_or_else(|| anyhow!("fichier FMV tronqué"))?;
                out.extend_from_slice(v.get(start..stop).ok_or_else(|| anyhow!("fichier FMV tronqué"))?);
            }
            FmvSource::File(m, _) => {
                let mut f = m.lock().unwrap_or_else(|e| e.into_inner());
                f.seek(SeekFrom::Start(offset))?;
                out.resize(len, 0);
                f.read_exact(out)?;
            }
        }
        Ok(())
    }

    fn read_vec(&self, offset: u64, len: usize) -> Result<Vec<u8>> {
        let mut v = Vec::new();
        self.read_into(offset, len, &mut v)?;
        Ok(v)
    }
}

pub struct Fmv {
    source: FmvSource,
    pub width: usize,
    pub height: usize,
    pub fps_num: u32,
    pub fps_den: u32,
    frame_count: usize,
    pub video_codec: u8,
    pub pixel_format: u8,
    pub compression: u8,
    pub block_size: usize,
    src_bpp: usize,
    palette: Vec<u8>,
    gops: Vec<GopEntry>,
    pub audio: Option<FmvAudio>,
    pub warning: Option<String>,
}

fn u16le(d: &[u8], o: usize) -> Result<u16> {
    let b = d.get(o..o + 2).ok_or_else(|| anyhow!("fichier FMV tronqué"))?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn u32le(d: &[u8], o: usize) -> Result<u32> {
    let b = d.get(o..o + 4).ok_or_else(|| anyhow!("fichier FMV tronqué"))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn u64le(d: &[u8], o: usize) -> Result<u64> {
    let b = d.get(o..o + 8).ok_or_else(|| anyhow!("fichier FMV tronqué"))?;
    Ok(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

impl Fmv {
    pub fn is_fmv(d: &[u8]) -> bool {
        d.len() >= 48 && &d[0..4] == b"FMV1"
    }

    /// Ouvre un fichier `.fmv` sur disque en lecture à la demande (sans charger les GOPs en mémoire).
    pub fn open_file(path: &Path) -> Result<Fmv> {
        let f = std::fs::File::open(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
        let len = f.metadata().map_err(|e| anyhow!("{}: {e}", path.display()))?.len();
        Self::parse_source(FmvSource::File(Mutex::new(f), len))
    }

    /// Analyse un fichier `.fmv` déjà en mémoire (archives `.DAT` / tests).
    pub fn parse(data: Vec<u8>) -> Result<Fmv> {
        Self::parse_source(FmvSource::Mem(data))
    }

    fn parse_source(source: FmvSource) -> Result<Fmv> {
        let file_len = source.len();
        if file_len < 48 {
            bail!("pas un fichier FMV1");
        }
        let hdr = source.read_vec(0, 48)?;
        if !Self::is_fmv(&hdr) {
            bail!("pas un fichier FMV1");
        }
        let width = u16le(&hdr, 0x04)? as usize;
        let height = u16le(&hdr, 0x06)? as usize;
        let fps_num = u32le(&hdr, 0x08)?;
        let fps_den = u32le(&hdr, 0x0C)?;
        let frame_count = u32le(&hdr, 0x10)? as usize;
        let video_codec = hdr[0x14];
        let pixel_format = hdr[0x15];
        let audio_codec = hdr[0x16];
        let audio_channels = if hdr[0x17] == 0 { 2 } else { hdr[0x17] as u16 };
        let audio_rate = match u32le(&hdr, 0x18)? {
            0 => 22_050,
            r => r,
        };
        let audio_data_size = u32le(&hdr, 0x1C)? as u64;
        let gop_index_offset = u64le(&hdr, 0x20)?;
        let palette_size = u32le(&hdr, 0x28)?;
        let block_size = if hdr[0x2C] == 0 { 16 } else { hdr[0x2C] as usize };
        let compression = hdr[0x2D];

        if width == 0 || width > 16_384 || height == 0 || height > 16_384 {
            bail!("dimensions vidéo FMV invalides ({width}x{height})");
        }
        if fps_num == 0 || fps_den == 0 {
            bail!("fréquence d'images FMV invalide ({fps_num}/{fps_den})");
        }
        if compression > 1 {
            bail!("compression FMV non prise en charge ({compression})");
        }
        let (effective_palette_size, src_bpp) = match video_codec {
            0 => {
                if pixel_format > 1 {
                    bail!("format de pixel FMV invalide ({pixel_format})");
                }
                (0usize, if pixel_format == 1 { 4 } else { 3 })
            }
            2 | 4 => {
                if pixel_format != 0 || palette_size != 768 {
                    bail!("palette FMV invalide (format={pixel_format}, taille={palette_size})");
                }
                (768usize, 1usize)
            }
            c => bail!("codec vidéo FMV non pris en charge ({c})"),
        };

        let rgba_bytes = width.checked_mul(height).and_then(|n| n.checked_mul(4)).ok_or_else(|| anyhow!("dimensions FMV trop grandes"))?;
        if rgba_bytes > MAX_BUF {
            bail!("dimensions vidéo FMV trop grandes ({width}x{height})");
        }
        let audio_offset = 48u64 + effective_palette_size as u64;
        let audio_end = audio_offset.checked_add(audio_data_size).ok_or_else(|| anyhow!("taille audio FMV invalide"))?;
        if audio_end > file_len {
            bail!("bloc audio FMV tronqué");
        }
        if gop_index_offset < audio_end || gop_index_offset > file_len.saturating_sub(12) {
            bail!("offset d'index GOP FMV invalide");
        }
        let index_len_u64 = file_len - gop_index_offset;
        let index_len = usize::try_from(index_len_u64).map_err(|_| anyhow!("table d'index GOP trop grande"))?;
        let gop_count = index_len / 12;
        if gop_count == 0 || gop_count > frame_count.max(1) {
            bail!("table d'index GOP FMV invalide ({gop_count} entrées)");
        }
        let index_bytes = source.read_vec(gop_index_offset, gop_count * 12)?;
        let mut gops: Vec<GopEntry> = Vec::with_capacity(gop_count);
        for i in 0..gop_count {
            let first_frame = u32le(&index_bytes, i * 12)? as usize;
            let file_offset = u64le(&index_bytes, i * 12 + 4)?;
            if i == 0 {
                if first_frame != 0 {
                    bail!("le premier GOP FMV doit commencer à l'image 0");
                }
            } else if first_frame <= gops[i - 1].first_frame {
                bail!("index GOP FMV non croissant");
            }
            if frame_count > 0 && first_frame >= frame_count {
                bail!("index GOP FMV hors limites");
            }
            if file_offset.checked_add(8).is_none_or(|e| e > file_len) {
                bail!("offset GOP FMV hors du fichier");
            }
            gops.push(GopEntry { first_frame, file_offset });
        }

        let palette = if effective_palette_size > 0 { source.read_vec(48, effective_palette_size)? } else { Vec::new() };
        let mut warning = None;
        let audio = if audio_codec == 0 || audio_data_size == 0 {
            None
        } else {
            let a_len = usize::try_from(audio_data_size).map_err(|_| anyhow!("bloc audio FMV trop volumineux"))?;
            let raw_audio = source.read_vec(audio_offset, a_len)?;
            match audio_codec {
                1 => match crate::mp3::decode_flac_owned(raw_audio) {
                    Ok(a) => Some(FmvAudio { rate: a.rate, channels: a.channels, samples: a.samples }),
                    Err(e) => {
                        warning = Some(format!("audio FLAC : {e}"));
                        None
                    }
                },
                2 => {
                    if audio_rate > 768_000 {
                        warning = Some(format!("audio ignoré : fréquence invalide ({audio_rate} Hz)"));
                        None
                    } else {
                        let mut samples: Vec<i16> = raw_audio.as_chunks::<2>().0.iter().take(crate::audio::MAX_SAMPLES).map(|&c| i16::from_le_bytes(c)).collect();
                        let ch = audio_channels.max(1) as usize;
                        samples.truncate(samples.len() - samples.len() % ch);
                        if samples.is_empty() { None } else { Some(FmvAudio { rate: audio_rate, channels: audio_channels, samples }) }
                    }
                }
                c => {
                    warning = Some(format!("codec audio FMV non pris en charge ({c})"));
                    None
                }
            }
        };

        Ok(Fmv {
            source,
            width,
            height,
            fps_num,
            fps_den,
            frame_count,
            video_codec,
            pixel_format,
            compression,
            block_size,
            src_bpp,
            palette,
            gops,
            audio,
            warning,
        })
    }

    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    pub fn fps(&self) -> f64 {
        self.fps_num as f64 / self.fps_den as f64
    }

    /// Première image du GOP qui contient `target` (recherche dichotomique O(log N)).
    pub fn key_before(&self, target: usize) -> usize {
        let idx = self.gop_for(target);
        self.gops[idx].first_frame
    }

    fn gop_for(&self, target: usize) -> usize {
        self.gops.partition_point(|g| g.first_frame <= target).saturating_sub(1)
    }

    pub fn format_label(&self) -> String {
        let codec = match (self.video_codec, self.pixel_format) {
            (0, 0) => "RGB24",
            (0, _) => "RGBA32",
            (2, _) => "INDEXED8",
            (4, _) => "INDEXED8 tuilé",
            _ => "?",
        };
        let comp = if self.compression == 1 { "Zstd" } else { "Zlib" };
        format!("Atomsky FMV1 ({codec}, {comp})")
    }

    fn decompress_gop(&self, gop_idx: usize, packed: &mut Vec<u8>, out: &mut Vec<u8>) -> Result<Vec<(bool, usize, usize)>> {
        let g = self.gops[gop_idx];
        let hdr = self.source.read_vec(g.file_offset, 8)?;
        let uncomp_size = u32le(&hdr, 0)? as usize;
        let comp_size = u32le(&hdr, 4)? as usize;
        if uncomp_size > MAX_BUF {
            bail!("GOP FMV trop volumineux ({uncomp_size} octets)");
        }
        self.source.read_into(g.file_offset + 8, comp_size, packed)?;

        out.clear();
        out.try_reserve(uncomp_size).map_err(|_| anyhow!("mémoire insuffisante pour le GOP FMV"))?;
        let limit = uncomp_size as u64 + 1;
        if self.compression == 0 {
            let mut dec = flate2::read::ZlibDecoder::new(packed.as_slice()).take(limit);
            dec.read_to_end(out).map_err(|e| anyhow!("zlib FMV : {e}"))?;
        } else {
            let mut dec = ruzstd::StreamingDecoder::new(packed.as_slice()).map_err(|e| anyhow!("zstd FMV : {e}"))?.take(limit);
            dec.read_to_end(out).map_err(|e| anyhow!("zstd FMV : {e}"))?;
        }
        if out.len() != uncomp_size {
            bail!("taille décompressée du GOP FMV incorrecte ({} != {uncomp_size})", out.len());
        }

        let mut frames = Vec::new();
        let mut pos = 0usize;
        while pos + 5 <= out.len() {
            let is_delta = out[pos] != 0;
            let sz = u32::from_le_bytes([out[pos + 1], out[pos + 2], out[pos + 3], out[pos + 4]]) as usize;
            let fstart = pos + 5;
            let fend = fstart.checked_add(sz).ok_or_else(|| anyhow!("trame FMV tronquée"))?;
            if fend > out.len() {
                bail!("trame FMV tronquée");
            }
            frames.push((is_delta, fstart, fend));
            pos = fend;
        }
        Ok(frames)
    }
}

/// Décode les lignes filtrées (4 modes : 0 = None, 1 = Sub, 2 = Up, 3 = Paeth).
pub fn unfilter_scanlines(src: &[u8], width: usize, height: usize, dst: &mut [u8]) -> Result<()> {
    let row_in = width.checked_add(1).ok_or_else(|| anyhow!("largeur FMV invalide"))?;
    let need_src = row_in.checked_mul(height).ok_or_else(|| anyhow!("trame FMV tronquée"))?;
    let need_dst = width.checked_mul(height).ok_or_else(|| anyhow!("trame FMV tronquée"))?;
    if src.len() < need_src || dst.len() < need_dst {
        bail!("trame FMV tronquée");
    }
    for y in 0..height {
        let src_row = &src[y * row_in..(y + 1) * row_in];
        let filter = src_row[0];
        let s = &src_row[1..];
        let dst_off = y * width;
        match filter {
            0 => dst[dst_off..dst_off + width].copy_from_slice(s),
            1 => {
                let mut left = 0u8;
                for x in 0..width {
                    left = left.wrapping_add(s[x]);
                    dst[dst_off + x] = left;
                }
            }
            2 => {
                if y == 0 {
                    dst[dst_off..dst_off + width].copy_from_slice(s);
                } else {
                    let prev_off = (y - 1) * width;
                    for x in 0..width {
                        dst[dst_off + x] = dst[prev_off + x].wrapping_add(s[x]);
                    }
                }
            }
            3 => {
                if y == 0 {
                    let mut left = 0u8;
                    for x in 0..width {
                        left = left.wrapping_add(s[x]);
                        dst[dst_off + x] = left;
                    }
                } else {
                    let prev_off = (y - 1) * width;
                    let mut left = 0u8;
                    let mut up_left = 0u8;
                    for x in 0..width {
                        let up = dst[prev_off + x];
                        let v = paeth(left, up, up_left).wrapping_add(s[x]);
                        dst[dst_off + x] = v;
                        left = v;
                        up_left = up;
                    }
                }
            }
            _ => bail!("filtre de ligne FMV invalide ({filter})"),
        }
    }
    Ok(())
}

#[inline]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (a, b, c) = (a as i32, b as i32, c as i32);
    let p = a + b - c;
    let pa = (a - p).abs();
    let pb = (b - p).abs();
    let pc = (c - p).abs();
    if pa <= pb && pa <= pc {
        a as u8
    } else if pb <= pc {
        b as u8
    } else {
        c as u8
    }
}

pub struct FmvDecoder {
    width: usize,
    height: usize,
    src_bpp: usize,
    video_codec: u8,
    pixel_format: u8,
    block_size: usize,
    palette: Vec<u8>,
    pos: usize,
    raw_frame: Vec<u8>,
    block_scratch: Vec<u8>,
    cached_gop: Option<usize>,
    packed_buf: Vec<u8>,
    gop_buf: Vec<u8>,
    gop_frames: Vec<(bool, usize, usize)>,
}

impl FmvDecoder {
    pub fn new(f: &Fmv) -> FmvDecoder {
        let raw_len = f.width * f.height * f.src_bpp;
        let scratch_len = if f.video_codec == 4 { f.block_size * f.block_size } else { 0 };
        FmvDecoder {
            width: f.width,
            height: f.height,
            src_bpp: f.src_bpp,
            video_codec: f.video_codec,
            pixel_format: f.pixel_format,
            block_size: f.block_size,
            palette: f.palette.clone(),
            pos: 0,
            raw_frame: vec![0u8; raw_len],
            block_scratch: vec![0u8; scratch_len],
            cached_gop: None,
            packed_buf: Vec::new(),
            gop_buf: Vec::new(),
            gop_frames: Vec::new(),
        }
    }

    /// Index de la prochaine image à décoder.
    pub fn position(&self) -> usize {
        self.pos
    }

    /// Repart de l'image clé `frame`.
    pub fn seek_to(&mut self, frame: usize) {
        self.raw_frame.fill(0);
        self.pos = frame;
    }

    /// Décode l'image suivante ; `false` à la fin ou en cas d'erreur de flux.
    pub fn step(&mut self, f: &Fmv) -> bool {
        if self.pos >= f.frame_count {
            return false;
        }
        let gop_idx = f.gop_for(self.pos);
        if self.cached_gop != Some(gop_idx) {
            self.cached_gop = None;
            self.gop_frames.clear();
            match f.decompress_gop(gop_idx, &mut self.packed_buf, &mut self.gop_buf) {
                Ok(frames) => {
                    self.gop_frames = frames;
                    self.cached_gop = Some(gop_idx);
                }
                Err(_) => return false,
            }
        }
        let local_idx = self.pos - f.gops[gop_idx].first_frame;
        let Some(&(is_delta, start, end)) = self.gop_frames.get(local_idx) else {
            return false;
        };
        if self.decode_frame(is_delta, start, end).is_err() {
            return false;
        }
        self.pos += 1;
        true
    }

    fn decode_frame(&mut self, is_delta: bool, start: usize, end: usize) -> Result<()> {
        let payload = &self.gop_buf[start..end];
        let (w, h, bpp) = (self.width, self.height, self.src_bpp);
        if !is_delta {
            if self.video_codec != 4 {
                if payload.len() != self.raw_frame.len() {
                    bail!("image clé FMV de taille incorrecte");
                }
                self.raw_frame.copy_from_slice(payload);
            } else {
                let Some((&mode, body)) = payload.split_first() else {
                    bail!("image clé FMV vide");
                };
                match mode {
                    0 => {
                        if body.len() != w * h {
                            bail!("image clé FMV brute de taille incorrecte");
                        }
                        self.raw_frame.copy_from_slice(body);
                    }
                    1 => {
                        if body.len() != (w + 1) * h {
                            bail!("image clé FMV filtrée de taille incorrecte");
                        }
                        unfilter_scanlines(body, w, h, &mut self.raw_frame)?;
                    }
                    _ => bail!("mode d'image clé FMV inconnu ({mode})"),
                }
            }
            return Ok(());
        }

        // Trame delta
        if self.video_codec != 4 {
            let rect_count = u16le(payload, 0)? as usize;
            let mut p = 2usize;
            let stride = w * bpp;
            for _ in 0..rect_count {
                let rx = u16le(payload, p)? as usize;
                let ry = u16le(payload, p + 2)? as usize;
                let rw = u16le(payload, p + 4)? as usize;
                let rh = u16le(payload, p + 6)? as usize;
                p += 8;
                if rx.checked_add(rw).is_none_or(|e| e > w) || ry.checked_add(rh).is_none_or(|e| e > h) {
                    bail!("rectangle delta FMV hors limites");
                }
                let row_bytes = rw * bpp;
                let rect_bytes = rh.checked_mul(row_bytes).ok_or_else(|| anyhow!("rectangle delta FMV invalide"))?;
                let next_p = p.checked_add(rect_bytes).ok_or_else(|| anyhow!("trame delta FMV tronquée"))?;
                if next_p > payload.len() {
                    bail!("trame delta FMV tronquée");
                }
                for row in 0..rh {
                    let src_off = p + row * row_bytes;
                    let dst_off = (ry + row) * stride + rx * bpp;
                    self.raw_frame[dst_off..dst_off + row_bytes].copy_from_slice(&payload[src_off..src_off + row_bytes]);
                }
                p = next_p;
            }
        } else {
            let bs = self.block_size;
            let cols = w.div_ceil(bs);
            let rows = h.div_ceil(bs);
            let mask_bytes = (cols * rows).div_ceil(8);
            let mut p = 1usize.checked_add(mask_bytes).ok_or_else(|| anyhow!("masque delta FMV invalide"))?;
            if p > payload.len() {
                bail!("trame delta tuilée FMV tronquée");
            }
            let filtered = payload[0] != 0;
            let mask = &payload[1..p];
            for by in 0..rows {
                for bx in 0..cols {
                    let bit = by * cols + bx;
                    if (mask[bit >> 3] & (1u8 << (bit & 7))) == 0 {
                        continue;
                    }
                    let x0 = bx * bs;
                    let y0 = by * bs;
                    let bw = bs.min(w - x0);
                    let bh = bs.min(h - y0);
                    if !filtered {
                        let need = bw * bh;
                        let next_p = p.checked_add(need).ok_or_else(|| anyhow!("tuile FMV tronquée"))?;
                        if next_p > payload.len() {
                            bail!("tuile FMV tronquée");
                        }
                        for row in 0..bh {
                            let src_off = p + row * bw;
                            let dst_off = (y0 + row) * w + x0;
                            self.raw_frame[dst_off..dst_off + bw].copy_from_slice(&payload[src_off..src_off + bw]);
                        }
                        p = next_p;
                    } else {
                        let need = (bw + 1) * bh;
                        let next_p = p.checked_add(need).ok_or_else(|| anyhow!("tuile filtrée FMV tronquée"))?;
                        if next_p > payload.len() {
                            bail!("tuile filtrée FMV tronquée");
                        }
                        unfilter_scanlines(&payload[p..next_p], bw, bh, &mut self.block_scratch)?;
                        for row in 0..bh {
                            let src_off = row * bw;
                            let dst_off = (y0 + row) * w + x0;
                            self.raw_frame[dst_off..dst_off + bw].copy_from_slice(&self.block_scratch[src_off..src_off + bw]);
                        }
                        p = next_p;
                    }
                }
            }
        }
        Ok(())
    }

    /// Image courante en RGBA8 (`alpha = 255` forcé, même en `pixel_format == 1`).
    pub fn rgba(&self) -> Vec<u8> {
        let pixels = self.width * self.height;
        let mut out = Vec::with_capacity(pixels * 4);
        match (self.video_codec, self.pixel_format) {
            (0, 0) => {
                for c in self.raw_frame.as_chunks::<3>().0 {
                    out.extend_from_slice(&[c[0], c[1], c[2], 255]);
                }
            }
            (0, _) => {
                for c in self.raw_frame.as_chunks::<4>().0 {
                    out.extend_from_slice(&[c[0], c[1], c[2], 255]);
                }
            }
            _ => {
                for &idx in &self.raw_frame {
                    let o = idx as usize * 3;
                    out.extend_from_slice(&[self.palette[o], self.palette[o + 1], self.palette[o + 2], 255]);
                }
            }
        }
        out
    }
}
