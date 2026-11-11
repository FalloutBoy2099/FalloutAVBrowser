//! Conversion par lot.

mod common;

use common::{signal, temp};
use fallout_av_browser::acm_enc;
use fallout_av_browser::convert::{BatchJob, ConvSettings, Target, run_batch};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize};

fn make_dir(name: &str) -> PathBuf {
    let d = temp(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn acm_file(dir: &std::path::Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    let bytes = acm_enc::encode(&signal(8000, 22050.0, 440.0, 900.0), 22050, 1, 1, 30.0, false, &|| false).unwrap();
    std::fs::write(&p, bytes).unwrap();
    p
}

fn job(paths: Vec<PathBuf>, target: Target, out_dir: Option<PathBuf>) -> BatchJob {
    BatchJob { paths, s: ConvSettings { target, ..Default::default() }, out_dir, video_tab: false, ext_audio: None }
}

fn run(j: BatchJob, cancel: bool) -> anyhow::Result<Vec<PathBuf>> {
    run_batch(j, &AtomicUsize::new(0), &AtomicUsize::new(0), &AtomicBool::new(cancel))
}

#[test]
fn each_file_is_converted_next_to_its_original() {
    let dir = make_dir("batch_ok");
    let (a, b) = (acm_file(&dir, "a.acm"), acm_file(&dir, "b.acm"));
    let written = run(job(vec![a, b], Target::Wav16, None), false).unwrap();
    assert_eq!(written.len(), 2);
    assert!(dir.join("a.wav").is_file() && dir.join("b.wav").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn common_output_folder_is_used() {
    let dir = make_dir("batch_src");
    let out = make_dir("batch_out");
    let a = acm_file(&dir, "a.acm");
    run(job(vec![a], Target::Wav16, Some(out.clone())), false).unwrap();
    assert!(out.join("a.wav").is_file() && !dir.join("a.wav").exists());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn files_that_do_not_fit_are_skipped_and_errors_do_not_stop_the_others() {
    let dir = make_dir("batch_mixed");
    let (a, b) = (acm_file(&dir, "a.acm"), acm_file(&dir, "b.acm"));
    // Une vidéo n'a rien à tirer d'un fichier audio : ignoré sans erreur.
    assert!(run(job(vec![a.clone()], Target::Mve, None), false).unwrap().is_empty());
    // Un fichier illisible : erreur à la fin, mais les autres sont écrits.
    let bad = dir.join("bad.acm");
    std::fs::write(&bad, b"pas un acm").unwrap();
    let err = run(job(vec![a, bad, b], Target::Wav16, None), false).unwrap_err().to_string();
    assert!(err.contains("bad.acm"), "{err}");
    assert!(dir.join("a.wav").is_file() && dir.join("b.wav").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancellation_stops_the_batch() {
    let dir = make_dir("batch_cancel");
    let a = acm_file(&dir, "a.acm");
    assert!(run(job(vec![a], Target::Wav16, None), true).is_err());
    assert!(!dir.join("a.wav").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
