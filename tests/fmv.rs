//! Tests du décodeur vidéo Atomsky FMV1 (*.fmv).

mod common;

use common::temp;
use fallout_av_browser::fmv::{Fmv, FmvDecoder, unfilter_scanlines};
use fallout_av_browser::media::{self, ChannelMode};
use fallout_av_browser::video::VideoDecoder;
use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;

struct Builder {
    w: u16,
    h: u16,
    fps_num: u32,
    fps_den: u32,
    video_codec: u8,
    pixel_format: u8,
    audio_codec: u8,
    audio_channels: u8,
    audio_rate: u32,
    audio_data: Vec<u8>,
    palette: Vec<u8>,
    block_size: u8,
    compression: u8,
    gops: Vec<Vec<(bool, Vec<u8>)>>,
}

impl Builder {
    fn new(w: u16, h: u16, video_codec: u8) -> Self {
        let palette = if video_codec == 2 || video_codec == 4 {
            (0..=255u8).flat_map(|i| [i, i.wrapping_mul(3), 255 - i]).collect()
        } else {
            Vec::new()
        };
        Self {
            w,
            h,
            fps_num: 15,
            fps_den: 1,
            video_codec,
            pixel_format: 0,
            audio_codec: 0,
            audio_channels: 0,
            audio_rate: 0,
            audio_data: Vec::new(),
            palette,
            block_size: 8,
            compression: 0,
            gops: Vec::new(),
        }
    }

    fn build(&self) -> Vec<u8> {
        let frame_count: u32 = self.gops.iter().map(|g| g.len() as u32).sum();
        let mut out = Vec::new();
        out.extend_from_slice(b"FMV1");
        out.extend_from_slice(&self.w.to_le_bytes());
        out.extend_from_slice(&self.h.to_le_bytes());
        out.extend_from_slice(&self.fps_num.to_le_bytes());
        out.extend_from_slice(&self.fps_den.to_le_bytes());
        out.extend_from_slice(&frame_count.to_le_bytes());
        out.push(self.video_codec);
        out.push(self.pixel_format);
        out.push(self.audio_codec);
        out.push(self.audio_channels);
        out.extend_from_slice(&self.audio_rate.to_le_bytes());
        out.extend_from_slice(&(self.audio_data.len() as u32).to_le_bytes());
        let gop_index_pos = out.len();
        out.extend_from_slice(&0u64.to_le_bytes()); // gop_index_offset placeholder
        out.extend_from_slice(&(self.palette.len() as u32).to_le_bytes());
        out.push(self.block_size);
        out.push(self.compression);
        out.extend_from_slice(&[0u8; 2]);
        assert_eq!(out.len(), 48);

        out.extend_from_slice(&self.palette);
        out.extend_from_slice(&self.audio_data);

        let mut index: Vec<(u32, u64)> = Vec::new();
        let mut first = 0u32;
        for gop in &self.gops {
            let offset = out.len() as u64;
            index.push((first, offset));
            first += gop.len() as u32;

            let mut raw = Vec::new();
            for (is_delta, payload) in gop {
                raw.push(u8::from(*is_delta));
                raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
                raw.extend_from_slice(payload);
            }
            let packed = if self.compression == 0 {
                let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
                z.write_all(&raw).unwrap();
                z.finish().unwrap()
            } else {
                panic!("test builder only compresses Zlib");
            };
            out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
            out.extend_from_slice(&(packed.len() as u32).to_le_bytes());
            out.extend_from_slice(&packed);
        }

        let gop_index_offset = out.len() as u64;
        out[gop_index_pos..gop_index_pos + 8].copy_from_slice(&gop_index_offset.to_le_bytes());
        for (ff, off) in index {
            out.extend_from_slice(&ff.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
        }
        out
    }
}

fn filter_scanlines(src: &[u8], w: usize, h: usize, modes: &[u8]) -> Vec<u8> {
    let paeth = |a: u8, b: u8, c: u8| -> u8 {
        let (a, b, c) = (a as i32, b as i32, c as i32);
        let p = a + b - c;
        let (pa, pb, pc) = ((a - p).abs(), (b - p).abs(), (c - p).abs());
        if pa <= pb && pa <= pc {
            a as u8
        } else if pb <= pc {
            b as u8
        } else {
            c as u8
        }
    };
    let mut out = Vec::with_capacity((w + 1) * h);
    for y in 0..h {
        let m = modes[y % modes.len()];
        out.push(m);
        for x in 0..w {
            let cur = src[y * w + x];
            let left = if x > 0 { src[y * w + x - 1] } else { 0 };
            let up = if y > 0 { src[(y - 1) * w + x] } else { 0 };
            let up_left = if x > 0 && y > 0 { src[(y - 1) * w + x - 1] } else { 0 };
            let pred = match m {
                0 => 0,
                1 => left,
                2 => up,
                3 => paeth(left, up, up_left),
                _ => unreachable!(),
            };
            out.push(cur.wrapping_sub(pred));
        }
    }
    out
}

#[test]
fn header_validation_rejects_malformed_files() {
    assert!(Fmv::parse(vec![0u8; 10]).is_err());
    let mut b = Builder::new(4, 4, 0);
    b.gops.push(vec![(false, vec![0u8; 4 * 4 * 3])]);
    let valid = b.build();
    assert!(Fmv::parse(valid.clone()).is_ok());

    // Mauvais magic
    let mut d = valid.clone();
    d[0] = b'X';
    assert!(Fmv::parse(d).is_err());

    // Largeur nulle
    let mut d = valid.clone();
    d[4] = 0;
    d[5] = 0;
    assert!(Fmv::parse(d).is_err());

    // fps_den nul
    let mut d = valid.clone();
    d[0x0C..0x10].fill(0);
    assert!(Fmv::parse(d).is_err());

    // Compression invalide
    let mut d = valid.clone();
    d[0x2D] = 2;
    assert!(Fmv::parse(d).is_err());

    // Codec vidéo inconnu
    let mut d = valid.clone();
    d[0x14] = 3;
    assert!(Fmv::parse(d).is_err());

    // Premier GOP != 0
    let mut d = valid.clone();
    let idx_off = u64::from_le_bytes(d[0x20..0x28].try_into().unwrap()) as usize;
    d[idx_off..idx_off + 4].copy_from_slice(&1u32.to_le_bytes());
    assert!(Fmv::parse(d).is_err());
}

#[test]
fn unfilter_modes_0_to_3_and_reject_4() {
    let (w, h) = (7, 5);
    let orig: Vec<u8> = (0..(w * h) as u8).map(|i| i.wrapping_mul(37).wrapping_add(11)).collect();
    let filtered = filter_scanlines(&orig, w, h, &[0, 1, 2, 3]);
    let mut dst = vec![0u8; w * h];
    unfilter_scanlines(&filtered, w, h, &mut dst).unwrap();
    assert_eq!(dst, orig);

    let mut bad = filtered;
    bad[0] = 4;
    assert!(unfilter_scanlines(&bad, w, h, &mut dst).is_err());
}

#[test]
fn codec0_rgba32_forces_alpha_255_and_applies_dirty_rects() {
    let mut b = Builder::new(4, 4, 0);
    b.pixel_format = 1; // RGBA32
    // Keyframe avec alpha = 10 (doit être forcé à 255)
    let kf = [10, 20, 30, 10].repeat(16);
    // Delta : 1 rectangle (x=1, y=1, w=2, h=2)
    let mut delta = Vec::new();
    delta.extend_from_slice(&1u16.to_le_bytes());
    for v in [1u16, 1, 2, 2] {
        delta.extend_from_slice(&v.to_le_bytes());
    }
    delta.extend_from_slice(&[200, 100, 50, 0].repeat(4));
    b.gops.push(vec![(false, kf), (true, delta)]);

    let fmv = Fmv::parse(b.build()).unwrap();
    let mut dec = FmvDecoder::new(&fmv);
    assert!(dec.step(&fmv));
    let f0 = dec.rgba();
    assert_eq!(&f0[0..4], &[10, 20, 30, 255]);
    assert!(dec.step(&fmv));
    let f1 = dec.rgba();
    assert_eq!(&f1[0..4], &[10, 20, 30, 255]);
    assert_eq!(&f1[(4 + 1) * 4..(4 + 1) * 4 + 4], &[200, 100, 50, 255]);
    assert_eq!(&f1[(2 * 4 + 2) * 4..(2 * 4 + 2) * 4 + 4], &[200, 100, 50, 255]);
    assert!(!dec.step(&fmv));
}

#[test]
fn codec4_tiled_non_multiple_dims_raw_filtered_and_delta() {
    let (w, h, bs) = (20usize, 18usize, 8usize);
    let mut b = Builder::new(w as u16, h as u16, 4);
    b.block_size = bs as u8;

    let img0: Vec<u8> = (0..w * h).map(|i| ((i * 7 + 3) % 256) as u8).collect();
    let mut kf = vec![1u8]; // mode 1 = filtré
    kf.extend_from_slice(&filter_scanlines(&img0, w, h, &[0, 1, 2, 3]));

    // Delta filtré modifiant uniquement le bloc bas-droite (bx=2, by=2 => x=16..20, y=16..18 : 4x2)
    let mut img1 = img0.clone();
    let mut tile = Vec::new();
    for ty in 0..2 {
        for tx in 0..4 {
            let v = 220u8 + (ty * 4 + tx) as u8;
            img1[(16 + ty) * w + (16 + tx)] = v;
            tile.push(v);
        }
    }
    let cols = w.div_ceil(bs); // 3
    let rows = h.div_ceil(bs); // 3
    let bit = 2 * cols + 2; // 8
    let mut mask = vec![0u8; (cols * rows).div_ceil(8)];
    mask[bit >> 3] |= 1 << (bit & 7);
    let mut delta = vec![1u8]; // filtered = true
    delta.extend_from_slice(&mask);
    delta.extend_from_slice(&filter_scanlines(&tile, 4, 2, &[3, 1]));

    b.gops.push(vec![(false, kf), (true, delta)]);
    let fmv = Fmv::parse(b.build()).unwrap();
    let mut dec = FmvDecoder::new(&fmv);
    assert!(dec.step(&fmv));
    let r0 = dec.rgba();
    for i in 0..w * h {
        let idx = img0[i] as usize;
        assert_eq!(&r0[i * 4..i * 4 + 4], &[idx as u8, (idx as u8).wrapping_mul(3), 255 - idx as u8, 255]);
    }
    assert!(dec.step(&fmv));
    let r1 = dec.rgba();
    for i in 0..w * h {
        let idx = img1[i] as usize;
        assert_eq!(&r1[i * 4..i * 4 + 4], &[idx as u8, (idx as u8).wrapping_mul(3), 255 - idx as u8, 255]);
    }
}

#[test]
fn multi_gop_seek_and_pcm16_audio_via_media_load() {
    let mut b = Builder::new(4, 4, 2);
    b.audio_codec = 2; // PCM16 LE
    b.audio_channels = 0; // défaut 2
    b.audio_rate = 0; // défaut 22050
    for s in [1000i16, -1000, 2000, -2000] {
        b.audio_data.extend_from_slice(&s.to_le_bytes());
    }
    // 3 GOPs de 4 images chacun (12 images)
    for g in 0..3u8 {
        let mut gop = Vec::new();
        for f in 0..4u8 {
            let color = g * 10 + f + 1;
            if f == 0 {
                gop.push((false, vec![color; 16]));
            } else {
                let mut d = Vec::new();
                d.extend_from_slice(&1u16.to_le_bytes());
                for v in [0u16, 0, 1, 1] {
                    d.extend_from_slice(&v.to_le_bytes());
                }
                d.push(color);
                gop.push((true, d));
            }
        }
        b.gops.push(gop);
    }

    let path = temp("test_fmv_multi_gop.fmv");
    std::fs::write(&path, b.build()).unwrap();
    let loaded = media::load(&path, ChannelMode::Auto).unwrap();
    let _ = std::fs::remove_file(&path);

    let pcm = loaded.pcm.expect("audio PCM16");
    assert_eq!(pcm.channels, 2);
    assert_eq!(pcm.rate, 22_050);
    assert_eq!(&*pcm.samples, &[1000, -1000, 2000, -2000]);

    let v = loaded.video.expect("vidéo FMV");
    assert_eq!(v.frame_count(), 12);
    assert_eq!(v.key_before(0), 0);
    assert_eq!(v.key_before(3), 0);
    assert_eq!(v.key_before(9), 8);

    let mut dec = VideoDecoder::new(&v);
    // Saut avant 0 -> 9
    dec.seek_to(v.key_before(9));
    while dec.position() <= 9 && dec.step(&v) {}
    assert_eq!(dec.rgba()[0], 2 * 10 + 1 + 1); // GOP 2, frame 1 => color 22

    // Saut arrière 9 -> 2
    dec.seek_to(v.key_before(2));
    while dec.position() <= 2 && dec.step(&v) {}
    assert_eq!(dec.rgba()[0], 2 + 1); // GOP 0, frame 2 => color 3

    // Avancée intra-GOP 2 -> 3
    assert!(dec.step(&v));
    assert_eq!(dec.rgba()[0], 3 + 1); // GOP 0, frame 3 => color 4
}

#[test]
fn corrupted_flac_audio_is_tolerated_with_warning() {
    let mut b = Builder::new(4, 4, 0);
    b.audio_codec = 1; // FLAC
    b.audio_data = b"not a valid flac stream".to_vec();
    b.gops.push(vec![(false, vec![42u8; 4 * 4 * 3])]);
    let fmv = Fmv::parse(b.build()).unwrap();
    assert!(fmv.audio.is_none());
    assert!(fmv.warning.is_some());
    let mut dec = FmvDecoder::new(&fmv);
    assert!(dec.step(&fmv));
    assert_eq!(&dec.rgba()[0..4], &[42, 42, 42, 255]);
}

#[test]
fn failed_gop_decompression_does_not_leave_stale_cache_or_panic() {
    let mut b = Builder::new(4, 4, 0);
    b.gops.push(vec![(false, vec![10u8; 4 * 4 * 3])]);
    b.gops.push(vec![(false, vec![20u8; 4 * 4 * 3])]);
    let mut bytes = b.build();
    // Corrompt le payload compressé du GOP 1.
    let idx_off = u64::from_le_bytes(bytes[0x20..0x28].try_into().unwrap()) as usize;
    let gop1_off = u64::from_le_bytes(bytes[idx_off + 16..idx_off + 24].try_into().unwrap()) as usize;
    bytes[gop1_off + 8] ^= 0xFF;

    let fmv = Fmv::parse(bytes).unwrap();
    let mut dec = FmvDecoder::new(&fmv);
    assert!(dec.step(&fmv)); // GOP 0 OK
    assert!(!dec.step(&fmv)); // GOP 1 échoue
    // Retour au GOP 0 : ne doit pas paniquer sur un cache obsolète.
    dec.seek_to(0);
    assert!(dec.step(&fmv));
    assert_eq!(&dec.rgba()[0..4], &[10, 10, 10, 255]);
}

#[test]
fn codec4_unfiltered_mode0_and_streaming_open_file() {
    let (w, h, bs) = (10usize, 10usize, 8usize);
    let mut b = Builder::new(w as u16, h as u16, 4);
    b.block_size = bs as u8;
    let img0: Vec<u8> = (0..w * h).map(|i| (i % 256) as u8).collect();
    let mut kf = vec![0u8]; // mode 0 = brut
    kf.extend_from_slice(&img0);
    let mut delta = vec![0u8, 0b0001u8]; // filtered = false, bloc (0,0) actif (8x8)
    delta.extend_from_slice(&[99u8; 64]);
    b.gops.push(vec![(false, kf), (true, delta)]);

    let path = temp("test_fmv_stream.fmv");
    std::fs::write(&path, b.build()).unwrap();
    let fmv = Fmv::open_file(&path).unwrap();
    let mut dec = FmvDecoder::new(&fmv);
    assert!(dec.step(&fmv));
    assert_eq!(dec.rgba()[0], 0);
    assert!(dec.step(&fmv));
    assert_eq!(dec.rgba()[0], 99);
    drop(fmv);
    let _ = std::fs::remove_file(&path);
}
