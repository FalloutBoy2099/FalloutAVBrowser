//! Fenêtre « Convertir » : choix du format et des options, estimation, progression.

use super::*;
use super::batch::batch_source;
use super::run::{acm_forced, audio_plan};

impl ConvertUi {
    pub fn new(s: ConvSettings) -> ConvertUi {
        let ffmpeg = ffmpeg::find(s.ffmpeg.as_deref());
        ConvertUi { open: false, s, name: String::new(), start: 0.0, end: 0.0, frame_first: 0, frame_last: 0, frame_step: 1, error: None, running: false, batch: None, mve_audio: None, run_start: None, ffmpeg, encoders: None }
    }

    /// Fait choisir l'exécutable ffmpeg.
    pub fn pick_ffmpeg(&mut self) {
        let mut d = rfd::FileDialog::new();
        if cfg!(windows) {
            d = d.add_filter("ffmpeg", &["exe"]);
        }
        if let Some(p) = d.pick_file() {
            self.s.ffmpeg = Some(p);
            self.ffmpeg = ffmpeg::find(self.s.ffmpeg.as_deref());
            self.encoders = None;
        }
    }

    /// Cet ffmpeg possède-t-il l'un de ces encodeurs ?
    fn has_encoder(&mut self, names: &[&str]) -> bool {
        let Some(exe) = self.ffmpeg.clone() else { return false };
        let enc = self.encoders.get_or_insert_with(|| ffmpeg::encoders(&exe));
        names.iter().any(|n| enc.contains(*n))
    }

    pub fn open_for(&mut self, src: &Source) {
        self.open = true;
        self.error = None;
        self.name = src.stem();
        self.start = 0.0;
        self.end = 0.0;
        self.frame_first = 0;
        self.frame_last = 0;
        self.frame_step = 1;
        self.batch = None;
        self.mve_audio = None;
        let new_ffmpeg = ffmpeg::find(self.s.ffmpeg.as_deref());
        if new_ffmpeg != self.ffmpeg {
            self.ffmpeg = new_ffmpeg;
            self.encoders = None;
        }
        if !src.targets().contains(&self.s.target) {
            self.s.target = if src.has_video() { Target::Video } else { src.targets()[0] };
        }
    }

    /// Ouvre la fenêtre pour convertir plusieurs fichiers d'un coup.
    pub fn open_batch(&mut self, paths: Vec<PathBuf>) {
        let video = paths.iter().any(|p| crate::model::kind_of(p).is_some_and(|k| k.is_video()));
        let info = BatchInfo { count: paths.len(), audio: true, video };
        let src = batch_source(&paths, info);
        self.open_for(&src);
        self.batch = Some((paths, info));
        self.start = 0.0;
        self.end = 0.0;
    }

    pub fn batch_source(&self) -> Option<Source> {
        self.batch.as_ref().map(|(p, i)| batch_source(p, *i))
    }

    /// Tâche par lot, prête à être exécutée dans un thread.
    pub fn batch_job(&self) -> Option<BatchJob> {
        let (paths, info) = self.batch.clone()?;
        Some(BatchJob {
            paths,
            s: self.s.clone(),
            out_dir: self.s.out_dir.clone().filter(|p| p.is_dir()),
            video_tab: !self.s.target.is_audio() && info.video,
            ext_audio: self.mve_audio.clone(),
        })
    }

    pub fn out_dir(&self, src: &Source) -> Option<PathBuf> {
        self.s.out_dir.clone().filter(|p| p.is_dir()).or_else(|| src.dir())
    }

    pub fn job(&self, src: &Source) -> Option<Job> {
        Some(Job {
            source: src.clone(),
            s: self.s.clone(),
            out_dir: self.out_dir(src)?,
            name: self.name.trim().to_string(),
            start: self.start,
            end: self.end,
            frame_first: self.frame_first,
            frame_last: self.frame_last,
            frame_step: self.frame_step.max(1),
            ext_audio: self.mve_audio.clone(),
        })
    }

    /// Taille ou nombre de fichiers estimés de la sortie.
    fn estimate(&self, src: &Source) -> String {
        if src.batch.is_some() {
            return String::new();
        }
        match self.s.target {
            t if t.is_audio() => {
                let Some(p) = &src.pcm else { return String::new() };
                let (_, ch, rate, frames) = audio_plan(p, &acm_forced(&self.s), self.start, self.end);
                let secs = frames as f64 / rate.max(1) as f64;
                let bytes = match t {
                    Target::Mp3 | Target::Ogg => (secs * self.s.kbps as f64 * 125.0) as usize,
                    Target::Flac => frames * ch as usize,
                    Target::AcmStereo | Target::AcmMono | Target::AcmFake => frames * ch as usize / 2,
                    Target::Wav8 => frames * ch as usize + 44,
                    Target::WavF32 => frames * ch as usize * 4 + 44,
                    Target::Raw16 => frames * ch as usize * 2,
                    _ => frames * ch as usize * 2 + 44,
                };
                let approx = if matches!(t, Target::Mp3 | Target::Ogg | Target::Flac) || t.is_acm() { "≈ " } else { "" };
                format!("{} Hz · {} · {:.1} s · {approx}{}", rate, if ch == 1 { tr("av.mono") } else { tr("av.stereo") }, secs, human_size(bytes))
            }
            Target::FramePng => {
                let n = if src.video.as_ref().is_some_and(|v| v.frame_count() > 0) { "1" } else { "0" };
                i18n::trf("c.est_files", &[("n", n.to_string())])
            }
            Target::Sequence => {
                let n = src.video.as_ref().map_or(0, |v| v.frame_count());
                let count = if n == 0 {
                    0
                } else {
                    let (a, b) = self.frame_range(n);
                    if b >= a { (b - a) / self.frame_step.max(1) + 1 } else { 0 }
                };
                i18n::trf("c.est_files", &[("n", count.to_string())])
            }
            _ => String::new(),
        }
    }

    fn frame_range(&self, n: usize) -> (usize, usize) {
        let last = if self.frame_last == 0 { n.saturating_sub(1) } else { (self.frame_last - 1).min(n.saturating_sub(1)) };
        (self.frame_first.saturating_sub(1).min(last), last)
    }

    /// Dessine la fenêtre ; `progress` : (images ou étapes faites, total) pendant une conversion.
    pub fn ui(&mut self, ctx: &egui::Context, src: &Source, progress: Option<(usize, usize)>) -> Action {
        if !self.open {
            return Action::None;
        }
        let (mut start, mut close) = (false, false);
        let modal = egui::Modal::new(egui::Id::new("convert_modal")).frame(dialog::frame(ctx)).show(ctx, |ui| {
            ui.set_width(520.0);
            dialog::setup(ui);
            let title = match src.batch {
                Some(b) => i18n::trf("c.batch_title", &[("n", b.count.to_string())]),
                None => tr("av.export"),
            };
            if dialog::title(ui, &title) && !self.running {
                close = true;
            }
            if src.batch.is_none() {
                ui.label(egui::RichText::new(src.path.display().to_string()).weak());
            }
            ui.add_space(6.0);
            ui.add_enabled_ui(!self.running, |ui| {
                // Fichier vidéo : on choisit d'abord entre convertir la vidéo ou son audio.
                let both = src.has_video() && src.has_audio();
                let audio_tab = self.s.target.is_audio();
                if both {
                    ui.horizontal(|ui| {
                        if ui.selectable_label(!audio_tab, tr("c.kind_video")).clicked() && audio_tab {
                            self.s.target = Target::Video;
                        }
                        if ui.selectable_label(audio_tab, tr("c.kind_audio")).clicked() && !audio_tab {
                            self.s.target = Target::Wav16;
                        }
                    });
                    ui.add_space(4.0);
                }
                if self.s.target.needs_ffmpeg() && self.ffmpeg.is_none() {
                    ui.horizontal(|ui| {
                        ui.colored_label(egui::Color32::from_rgb(230, 160, 60), tr("c.ffmpeg_missing"));
                        if ui.button(tr("c.ffmpeg_choose")).clicked() {
                            self.pick_ffmpeg();
                        }
                    });
                    ui.add_space(4.0);
                }
                egui::Grid::new("conv_grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(tr("c.format"));
                    egui::ComboBox::from_id_salt("conv_target").selected_text(tr(self.s.target.label_key())).width(300.0).show_ui(ui, |ui| {
                        for t in src.targets().into_iter().filter(|t| !both || t.is_audio() == audio_tab) {
                            ui.selectable_value(&mut self.s.target, t, tr(t.label_key()));
                        }
                    });
                    ui.end_row();
                    if self.s.target == Target::Video {
                        ui.label(tr("c.container"));
                        egui::ComboBox::from_id_salt("conv_container").selected_text(self.s.container.label()).show_ui(ui, |ui| {
                            for c in Container::ALL {
                                ui.selectable_value(&mut self.s.container, c, c.label());
                            }
                        });
                        ui.end_row();
                        // Codecs proposés : acceptés par le conteneur et présents dans cet ffmpeg.
                        let avail: Vec<(VCodec, bool)> = VCodec::ALL.iter().map(|&c| (c, self.s.container.allows(c) && self.has_encoder(c.encoders()))).collect();
                        if !avail.iter().any(|&(c, ok)| c == self.s.codec && ok)
                            && let Some(c) = avail.iter().find(|(_, ok)| *ok).map(|&(c, _)| c).or_else(|| VCodec::ALL.iter().copied().find(|&c| self.s.container.allows(c)))
                        {
                            self.s.codec = c;
                        }
                        ui.label(tr("c.codec"));
                        egui::ComboBox::from_id_salt("conv_codec").selected_text(self.s.codec.label()).show_ui(ui, |ui| {
                            for (c, ok) in avail {
                                if ui.add_enabled(ok, egui::Button::selectable(self.s.codec == c, c.label())).clicked() {
                                    self.s.codec = c;
                                }
                            }
                        });
                        ui.end_row();
                        ui.label(tr("c.quality"));
                        egui::ComboBox::from_id_salt("conv_quality").selected_text(tr(self.s.quality.label_key())).show_ui(ui, |ui| {
                            for q in Quality::ALL {
                                ui.selectable_value(&mut self.s.quality, q, tr(q.label_key()));
                            }
                        });
                        ui.end_row();
                    }
                    if self.s.target == Target::Mve {
                        ui.label(tr("c.mve_profile"));
                        egui::ComboBox::from_id_salt("conv_mve_profile").selected_text(tr(self.s.mve_profile.label_key())).show_ui(ui, |ui| {
                            for p in crate::mve_enc::Profile::ALL {
                                ui.selectable_value(&mut self.s.mve_profile, p, tr(p.label_key()));
                            }
                        });
                        ui.end_row();
                        ui.label("");
                        ui.checkbox(&mut self.s.mve_dither, tr("c.mve_dither"));
                        ui.end_row();
                        ui.label(tr("c.mve_size"));
                        ui.horizontal(|ui| {
                            ui.add(egui::DragValue::new(&mut self.s.mve_width).range(0..=4096).speed(8).custom_formatter(|v, _| if v == 0.0 { tr("c.source") } else { format!("{v}") }));
                            ui.label("×");
                            ui.add(egui::DragValue::new(&mut self.s.mve_height).range(0..=4096).speed(8).custom_formatter(|v, _| if v == 0.0 { tr("c.source") } else { format!("{v}") }));
                            ui.checkbox(&mut self.s.mve_letterbox, tr("c.mve_letterbox"));
                        });
                        ui.end_row();
                        ui.label(tr("c.mve_fps"));
                        ui.add(egui::DragValue::new(&mut self.s.mve_fps).range(0.0..=60.0).speed(0.1).fixed_decimals(1).custom_formatter(|v, _| if v == 0.0 { tr("c.source") } else { format!("{v:.1}") }));
                        ui.end_row();
                        ui.label(tr("c.mve_goal"));
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("conv_mve_goal").selected_text(tr(self.s.mve_goal.label_key())).show_ui(ui, |ui| {
                                for g in [GoalKind::None, GoalKind::Size, GoalKind::Rate] {
                                    ui.selectable_value(&mut self.s.mve_goal, g, tr(g.label_key()));
                                }
                            });
                            if self.s.mve_goal != GoalKind::None {
                                let suffix = if self.s.mve_goal == GoalKind::Size { " Mo" } else { " Ko/s" };
                                ui.add(egui::DragValue::new(&mut self.s.mve_goal_value).range(0.1..=100000.0).speed(0.5).suffix(suffix));
                            }
                        });
                        ui.end_row();
                        ui.label(tr("c.mve_audio"));
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.s.mve_no_audio, tr("c.mve_no_audio"));
                            if !self.s.mve_no_audio {
                                if ui.button(tr("c.mve_audio_pick")).clicked()
                                    && let Some(p) = rfd::FileDialog::new().add_filter("audio", &["wav", "acm", "mp3", "WAV", "ACM", "MP3"]).pick_file()
                                {
                                    self.mve_audio = Some(p);
                                }
                                if let Some(p) = self.mve_audio.clone() {
                                    ui.label(p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
                                    if ui.small_button("×").clicked() {
                                        self.mve_audio = None;
                                    }
                                }
                            }
                        });
                        ui.end_row();
                        if self.batch.is_none() {
                            let n = src.video.as_ref().map_or(0, |v| v.frame_count());
                            ui.label(tr("c.frames"));
                            ui.horizontal(|ui| {
                                ui.label(tr("c.from"));
                                ui.add(egui::DragValue::new(&mut self.frame_first).range(0..=n));
                                ui.label(tr("c.to"));
                                ui.add(egui::DragValue::new(&mut self.frame_last).range(0..=n));
                                ui.label(egui::RichText::new(format!("/ {n}")).weak());
                            });
                            ui.end_row();
                        }
                    }
                    if self.s.target.is_acm() {
                        ui.label(tr("c.acm_quality"));
                        ui.horizontal(|ui| {
                            ui.add_enabled(!self.s.acm_lossless, egui::DragValue::new(&mut self.s.acm_snr).range(18.0..=48.0).speed(0.2).fixed_decimals(0).suffix(" dB"));
                            ui.checkbox(&mut self.s.acm_lossless, tr("c.acm_lossless"));
                        });
                        ui.end_row();
                    }
                    if matches!(self.s.target, Target::Mp3 | Target::Ogg) {
                        ui.label(tr("c.bitrate"));
                        egui::ComboBox::from_id_salt("conv_kbps").selected_text(format!("{} kb/s", self.s.kbps)).show_ui(ui, |ui| {
                            for k in [64u32, 96, 128, 160, 192, 256, 320] {
                                ui.selectable_value(&mut self.s.kbps, k, format!("{k} kb/s"));
                            }
                        });
                        ui.end_row();
                    }
                    if self.s.target.is_audio() {
                        let (rate_src, ch_src) = src.pcm.as_ref().filter(|_| src.batch.is_none()).map_or((0, 0), |p| (p.rate, p.channels));
                        let rate_src_label = if rate_src > 0 { format!("{} ({rate_src} Hz)", tr("c.source")) } else { tr("c.source") };
                        let ch_src_label = if ch_src > 0 { format!("{} ({ch_src})", tr("c.source")) } else { tr("c.source") };
                        ui.label(tr("av.rate"));
                        egui::ComboBox::from_id_salt("conv_rate")
                            .selected_text(if self.s.rate == 0 { rate_src_label.clone() } else { format!("{} Hz", self.s.rate) })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut self.s.rate, 0, rate_src_label);
                                for r in [8000u32, 11025, 16000, 22050, 32000, 44100, 48000] {
                                    ui.selectable_value(&mut self.s.rate, r, format!("{r} Hz"));
                                }
                            });
                        ui.end_row();
                        if !self.s.target.is_acm() {
                            ui.label(tr("av.channels"));
                            egui::ComboBox::from_id_salt("conv_channels")
                                .selected_text(match self.s.channels {
                                    1 => tr("av.mono"),
                                    2 => tr("av.stereo"),
                                    _ => ch_src_label.clone(),
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.s.channels, 0, ch_src_label);
                                    ui.selectable_value(&mut self.s.channels, 1, tr("av.mono"));
                                    ui.selectable_value(&mut self.s.channels, 2, tr("av.stereo"));
                                });
                            ui.end_row();
                        }
                        if self.batch.is_none() {
                        ui.label(tr("c.range"));
                        ui.horizontal(|ui| {
                            ui.label(tr("c.from"));
                            ui.add(egui::DragValue::new(&mut self.start).range(0.0..=36000.0).speed(0.1).fixed_decimals(1).suffix(" s"));
                            ui.label(tr("c.to"));
                            ui.add(egui::DragValue::new(&mut self.end).range(0.0..=36000.0).speed(0.1).fixed_decimals(1).suffix(" s"));
                            ui.label(egui::RichText::new(tr("c.end_hint")).weak());
                        });
                        ui.end_row();
                        }
                        ui.label("");
                        ui.checkbox(&mut self.s.normalize, tr("c.normalize"));
                        ui.end_row();
                    }
                    if self.s.target == Target::Sequence {
                        let n = src.video.as_ref().map_or(0, |v| v.frame_count());
                        ui.label(tr("c.frames"));
                        ui.horizontal(|ui| {
                            ui.label(tr("c.from"));
                            ui.add(egui::DragValue::new(&mut self.frame_first).range(0..=n));
                            ui.label(tr("c.to"));
                            ui.add(egui::DragValue::new(&mut self.frame_last).range(0..=n));
                            ui.label(tr("c.every"));
                            ui.add(egui::DragValue::new(&mut self.frame_step).range(1..=1000));
                            ui.label(egui::RichText::new(format!("/ {n}")).weak());
                        });
                        ui.end_row();
                    }
                    let est = self.estimate(src);
                    if !est.is_empty() {
                        ui.label(tr("c.estimate"));
                        ui.label(est);
                        ui.end_row();
                    }
                    if self.batch.is_none() {
                        ui.label(tr("c.name"));
                        ui.horizontal(|ui| {
                            ui.add(egui::TextEdit::singleline(&mut self.name).desired_width(280.0));
                            let ext = self.s.target.ext(&self.s, &src.ext());
                            ui.label(if self.s.target == Target::Sequence { "_00001.png".to_string() } else { format!(".{ext}") });
                        });
                        ui.end_row();
                    }
                    ui.label(tr("c.out_dir"));
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            if ui.button(tr("c.choose")).clicked() {
                                let mut d = rfd::FileDialog::new();
                                if let Some(cur) = self.out_dir(src) {
                                    d = d.set_directory(cur);
                                }
                                if let Some(p) = d.pick_folder() {
                                    self.s.out_dir = Some(p);
                                }
                            }
                            if ui.button(tr("c.out_source")).clicked() {
                                self.s.out_dir = if self.batch.is_some() { None } else { src.dir() };
                            }
                            let last = self.s.last_out_dir.clone();
                            if ui.add_enabled(last.is_some(), egui::Button::new(tr("c.out_last"))).clicked() {
                                self.s.out_dir = last;
                            }
                        });
                        match (self.s.out_dir.clone().filter(|p| p.is_dir()), self.batch.is_some()) {
                            (None, true) => {
                                ui.label(egui::RichText::new(tr("c.out_each")).weak());
                            }
                            _ => {
                                if let Some(p) = self.out_dir(src) {
                                    ui.label(p.display().to_string());
                                }
                            }
                        }
                    });
                    ui.end_row();
                });
            });
            if let Some(e) = &self.error {
                ui.add_space(4.0);
                ui.colored_label(egui::Color32::from_rgb(230, 110, 100), e);
            }
            if let (true, Some((done, total))) = (self.running, progress) {
                let mut text = format!("{done} / {total}");
                if let Some(t0) = self.run_start {
                    let el = t0.elapsed().as_secs_f64();
                    if done > 0 && total > done && el > 2.0 {
                        let left = (el * (total - done) as f64 / done as f64) as u64;
                        text += &format!(" · {}", i18n::trf("c.eta", &[("t", format!("{}:{:02}", left / 60, left % 60))]));
                    }
                }
                ui.add(egui::ProgressBar::new(if total == 0 { 0.0 } else { done as f32 / total as f32 }).text(text));
            }
            ui.separator();
            ui.horizontal(|ui| {
                let can = !self.running && (!self.s.target.needs_ffmpeg() || self.ffmpeg.is_some()) && (self.batch.is_some() || (self.out_dir(src).is_some() && !self.name.trim().is_empty() && dialog_name_ok(&self.name)));
                if dialog::button_enabled(ui, can, tr("c.start")).clicked() {
                    start = true;
                }
                // Pendant la conversion, « Annuler » l'interrompt.
                if dialog::button(ui, tr("c.cancel")).clicked() {
                    close = true;
                }
                if self.running {
                    ui.spinner();
                }
            });
        });
        if modal.should_close() && !self.running {
            close = true;
        }
        if close {
            return Action::Close;
        }
        if start { Action::Start } else { Action::None }
    }
}

fn dialog_name_ok(name: &str) -> bool {
    crate::fileops::validate_name(name).is_ok()
}

fn human_size(b: usize) -> String {
    if b >= 1 << 20 { format!("{:.1} Mo", b as f64 / (1 << 20) as f64) } else { format!("{} Ko", b.div_ceil(1024)) }
}
