//! Écriture PNG minimale (RGBA 8 bits, sans filtre) : export d'image et vérifications en ligne de commande.

use flate2::{Compression, write::ZlibEncoder};
use std::io::Write;

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

pub fn encode_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let row_bytes = (w as usize).saturating_mul(4);
    let mut raw = Vec::with_capacity(row_bytes.saturating_add(1).saturating_mul(h as usize));
    if row_bytes > 0 {
        let mut written = 0usize;
        for row in rgba.chunks_exact(row_bytes).take(h as usize) {
            raw.push(0);
            raw.extend_from_slice(row);
            written += 1;
        }
        for _ in written..h as usize {
            raw.push(0);
            raw.resize(raw.len() + row_bytes, 0);
        }
    }
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    z.write_all(&raw).unwrap();
    let z = z.finish().unwrap();
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}
