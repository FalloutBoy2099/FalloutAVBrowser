//! Conversion de plusieurs fichiers avec les mêmes réglages.

use super::*;

pub(super) fn batch_source(paths: &[PathBuf], info: BatchInfo) -> Source {
    let pcm = info.audio.then(|| Pcm { samples: Arc::new(vec![0, 0]), channels: 2, rate: 22050 });
    Source { path: paths.first().cloned().unwrap_or_default(), pcm, video: None, frame: 0, batch: Some(info) }
}

/// Conversion de plusieurs fichiers avec les mêmes réglages.
pub struct BatchJob {
    pub paths: Vec<PathBuf>,
    pub s: ConvSettings,
    /// Dossier de sortie commun ; sinon, chaque fichier est converti à côté de l'original.
    pub out_dir: Option<PathBuf>,
    pub video_tab: bool,
    pub ext_audio: Option<PathBuf>,
}

/// Convertit chaque fichier à son tour ; un fichier qui ne convient pas (pas d'audio, pas de vidéo) est ignoré, une erreur
/// n'arrête pas les autres. `done` / `total` comptent les fichiers.
pub fn run_batch(b: BatchJob, done: &AtomicUsize, total: &AtomicUsize, cancel: &AtomicBool) -> Result<Vec<PathBuf>> {
    total.store(b.paths.len(), Ordering::Relaxed);
    let mut written = Vec::new();
    let (mut failed, mut first_error) = (0usize, String::new());
    for (i, path) in b.paths.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            bail!("{}", tr("c.cancelled"));
        }
        let r = (|| -> Result<Option<Vec<PathBuf>>> {
            let l = crate::media::load(path, crate::media::ChannelMode::Auto)?;
            let t = b.s.target;
            if (t.is_audio() && l.pcm.is_none()) || (matches!(t, Target::Video | Target::Mve) && l.video.is_none()) {
                return Ok(None);
            }
            let Some(out_dir) = b.out_dir.clone().or_else(|| crate::dat::real_parent(path)) else { return Ok(None) };
            let name = path.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "converti".into());
            let source = Source { path: path.clone(), pcm: l.pcm, video: l.video, frame: 0, batch: None };
            let job = Job { source, s: b.s.clone(), out_dir, name, start: 0.0, end: 0.0, frame_first: 0, frame_last: 0, frame_step: 1, ext_audio: b.ext_audio.clone() };
            run(job, &AtomicUsize::new(0), &AtomicUsize::new(0), cancel).map(Some)
        })();
        match r {
            Ok(Some(files)) => written.extend(files),
            Ok(None) => {}
            Err(e) => {
                if cancel.load(Ordering::Relaxed) {
                    bail!("{}", tr("c.cancelled"));
                }
                failed += 1;
                if first_error.is_empty() {
                    first_error = format!("{} : {e}", path.display());
                }
            }
        }
        done.store(i + 1, Ordering::Relaxed);
    }
    if failed > 0 {
        bail!("{}", i18n::trf("c.batch_failed", &[("ok", written.len().to_string()), ("n", failed.to_string()), ("err", first_error)]));
    }
    Ok(written)
}
