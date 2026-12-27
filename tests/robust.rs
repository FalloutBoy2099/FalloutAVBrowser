//! Robustesse : les lecteurs reçoivent des fichiers tronqués ou corrompus et ne doivent ni paniquer, ni boucler, ni exploser en mémoire.
//!
//! Les fichiers d'origine viennent des jeux (non redistribuables) : indiquez-les dans la variable `FAV_SAMPLES`
//! (chemins séparés par `;`). Sans elle, le test ne fait rien.
//!
//!     FAV_SAMPLES="C:\a.acm;C:\b.mve;C:\c.bik" cargo test --release --test robust -- --nocapture

use fallout_av_browser::{acm, bink, dat, mp3, mve, wav};
use std::path::PathBuf;
use std::sync::mpsc::channel;
use std::time::Duration;

/// Générateur pseudo-aléatoire déterministe (xorshift).
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn mutate(src: &[u8], rng: &mut Rng, case: usize) -> Vec<u8> {
    let mut d = src.to_vec();
    match case % 4 {
        // Tronqué.
        0 => d.truncate(rng.below(d.len())),
        // Quelques octets modifiés n'importe où.
        1 => {
            for _ in 0..1 + rng.below(8) {
                let i = rng.below(d.len());
                d[i] = rng.next() as u8;
            }
        }
        // Octets modifiés dans l'en-tête (tailles, nombres d'éléments).
        2 => {
            let head = d.len().min(256);
            for _ in 0..1 + rng.below(4) {
                let i = rng.below(head);
                d[i] = rng.next() as u8;
            }
        }
        // Un mot de 32 bits de l'en-tête remplacé par une valeur extrême.
        _ => {
            let head = d.len().min(256);
            if head >= 8 {
                let i = rng.below(head - 4);
                let v = [0u32, 1, 0x7FFF_FFFF, 0xFFFF_FFFF, 0x8000_0000, 0xFFFF][rng.below(6)];
                d[i..i + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
    }
    d
}

/// Exécute `f` dans un thread : renvoie `Err` en cas de panique, de blocage (> `secs`) ou d'abandon.
fn guarded(secs: u64, f: impl FnOnce() + Send + 'static) -> Result<(), String> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(r.map_err(|e| e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_else(|| "panique".into())));
    });
    match rx.recv_timeout(Duration::from_secs(secs)) {
        Ok(Ok(())) => Ok(()),
        Ok(Err(msg)) => Err(format!("panique : {msg}")),
        Err(_) => Err(format!("aucune réponse après {secs} s")),
    }
}

fn decode_mve(d: Vec<u8>) {
    if let Ok(m) = mve::Mve::parse(d) {
        // Une taille d'image absurde ne doit pas provoquer d'allocation géante.
        if m.width * m.height > 64 << 20 {
            return;
        }
        let mut dec = mve::MveDecoder::new(&m);
        let mut n = 0;
        while dec.step(&m) && n < 400 {
            let _ = dec.rgba();
            n += 1;
        }
    }
}

fn decode_bink(d: Vec<u8>) {
    if let Ok(b) = bink::Bink::parse(d) {
        if b.width * b.height > 64 << 20 {
            return;
        }
        let mut dec = bink::BinkDecoder::new(&b);
        let mut n = 0;
        while dec.step(&b) && n < 150 {
            let _ = dec.rgba();
            n += 1;
        }
    }
}

fn decode_fmv(d: Vec<u8>) {
    if let Ok(f) = fallout_av_browser::fmv::Fmv::parse(d) {
        let mut dec = fallout_av_browser::fmv::FmvDecoder::new(&f);
        let mut n = 0;
        while dec.step(&f) && n < 150 {
            let _ = dec.rgba();
            n += 1;
        }
    }
}

fn open_dat(d: Vec<u8>, tag: String) {
    let p = std::env::temp_dir().join(format!("fav_robust_{tag}.dat"));
    std::fs::write(&p, &d).unwrap();
    if let Ok(a) = dat::Dat::open(&p) {
        for i in 0..a.entries.len().min(40) {
            let _ = a.read(i);
        }
    }
    let _ = std::fs::remove_file(&p);
}

#[test]
fn robust() {
    let Ok(list) = std::env::var("FAV_SAMPLES") else {
        eprintln!("FAV_SAMPLES non défini : test ignoré");
        return;
    };
    let cases: usize = std::env::var("FAV_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    let mut failures: Vec<String> = Vec::new();
    for sample in list.split(';').filter(|s| !s.is_empty()) {
        let path = PathBuf::from(sample);
        let Ok(src) = std::fs::read(&path) else {
            eprintln!("illisible : {sample}");
            continue;
        };
        let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ src.len() as u64);
        let mut bad = 0;
        for case in 0..cases {
            let d = mutate(&src, &mut rng, case);
            let tag = format!("{}_{case}", std::process::id());
            let r = match ext.as_str() {
                "acm" => guarded(20, move || drop(acm::decode(&d, false))),
                "mve" => guarded(20, move || decode_mve(d)),
                "bik" => guarded(30, move || decode_bink(d)),
                "fmv" => guarded(30, move || decode_fmv(d)),
                "wav" => guarded(20, move || drop(wav::decode(&d))),
                "mp3" => guarded(20, move || drop(mp3::decode(&d))),
                _ => guarded(30, move || open_dat(d, tag)),
            };
            if let Err(e) = r {
                bad += 1;
                if bad <= 3 {
                    failures.push(format!("{} (cas {case}) : {e}", path.file_name().unwrap().to_string_lossy()));
                }
            }
        }
        eprintln!("{} : {cases} cas, {bad} échec(s)", path.file_name().unwrap().to_string_lossy());
    }
    for f in &failures {
        eprintln!("ÉCHEC {f}");
    }
    assert!(failures.is_empty(), "{} échec(s)", failures.len());
}

#[test]
fn audit_regressions() {
    // PNG 0x0 ne doit pas paniquer.
    let _ = fallout_av_browser::png::encode_rgba(0, 0, &[]);
    // Noms réservés Windows refusés par validate_name.
    assert!(fallout_av_browser::fileops::validate_name("CON").is_err());
    assert!(fallout_av_browser::fileops::validate_name("nul.wav").is_err());
    assert!(fallout_av_browser::fileops::validate_name("COM1.txt").is_err());
    assert!(fallout_av_browser::fileops::validate_name("normal.wav").is_ok());
    // WAV WAVE_FORMAT_EXTENSIBLE avec sous-format IEEE float (3).
    let mut w = Vec::new();
    w.extend_from_slice(b"RIFF");
    w.extend_from_slice(&64u32.to_le_bytes());
    w.extend_from_slice(b"WAVEfmt ");
    w.extend_from_slice(&40u32.to_le_bytes());
    w.extend_from_slice(&0xFFFEu16.to_le_bytes()); // WAVE_FORMAT_EXTENSIBLE
    w.extend_from_slice(&1u16.to_le_bytes()); // mono
    w.extend_from_slice(&22050u32.to_le_bytes());
    w.extend_from_slice(&(22050u32 * 4).to_le_bytes());
    w.extend_from_slice(&4u16.to_le_bytes());
    w.extend_from_slice(&32u16.to_le_bytes());
    w.extend_from_slice(&22u16.to_le_bytes()); // cbSize
    w.extend_from_slice(&32u16.to_le_bytes()); // validBits
    w.extend_from_slice(&0u32.to_le_bytes()); // channelMask
    w.extend_from_slice(&3u16.to_le_bytes()); // SubFormat = IEEE_FLOAT
    w.extend_from_slice(&[0u8; 14]);
    w.extend_from_slice(b"data");
    w.extend_from_slice(&4u32.to_le_bytes());
    w.extend_from_slice(&0.5f32.to_le_bytes());
    let dec = wav::decode(&w).unwrap();
    assert_eq!(dec.samples.len(), 1);
    assert!((dec.samples[0] - 16383).abs() <= 2, "got {}", dec.samples[0]);

    // WAV 8/16/32f aller-retour.
    let pcm = vec![0i16, 10000, -10000, 32000];
    assert_eq!(wav::decode(&wav::encode(&pcm, 2, 22050)).unwrap().samples, pcm);
    assert_eq!(wav::decode(&wav::encode_u8(&pcm, 2, 22050)).unwrap().samples.len(), 4);
    assert_eq!(wav::decode(&wav::encode_f32(&pcm, 2, 22050)).unwrap().samples.len(), 4);

    // fileops : copy_to / rename / move_to sans toucher à un .pal voisin.
    let d1 = std::env::temp_dir().join(format!("fav_fops_{}_1", std::process::id()));
    let d2 = std::env::temp_dir().join(format!("fav_fops_{}_2", std::process::id()));
    let _ = std::fs::remove_dir_all(&d1);
    let _ = std::fs::remove_dir_all(&d2);
    std::fs::create_dir_all(&d1).unwrap();
    std::fs::create_dir_all(&d2).unwrap();
    let src = d1.join("clip.mve");
    let pal = d1.join("clip.pal");
    std::fs::write(&src, b"mve").unwrap();
    std::fs::write(&pal, b"pal").unwrap();
    let copied = fallout_av_browser::fileops::copy_to(&src, &d2).unwrap();
    assert!(copied.is_file() && !d2.join("clip.pal").exists());
    let renamed = fallout_av_browser::fileops::rename(&src, "clip2.mve").unwrap();
    assert!(renamed.is_file() && pal.is_file());
    let moved = fallout_av_browser::fileops::move_to(&renamed, &d2).unwrap();
    assert!(moved.is_file() && !renamed.exists() && pal.is_file());
    let _ = std::fs::remove_dir_all(&d1);
    let _ = std::fs::remove_dir_all(&d2);

    // CLI --help et option inconnue.
    assert_eq!(fallout_av_browser::cli::run(&["--help".into()]), 0);
    assert_eq!(fallout_av_browser::cli::run(&["--unknown".into()]), 1);
    // Entrée .desktop Linux.
    let desktop = fallout_av_browser::assoc::desktop_entry(std::path::Path::new("/usr/bin/fallout_av_browser"));
    assert!(desktop.contains("Name=FalloutAVBrowser"));
}
