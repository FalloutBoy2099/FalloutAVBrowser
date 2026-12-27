//! Zone centrale : image de la vidéo, ou forme d'onde de l'audio.

use super::*;
use crate::audio::Pcm;

/// Ce que l'utilisateur a demandé sur la zone centrale pendant cette image ; appliqué une fois le dessin terminé.
#[derive(Default)]
struct CanvasEvents {
    /// Facteur de zoom demandé (molette), 1.0 = aucun.
    zoom: Option<f32>,
    /// Double-clic : passer de « ajusté » à 100 %.
    actual_size: bool,
    /// Clic simple sur la vidéo : lecture / pause.
    toggle_play: bool,
    /// Position demandée (secondes) en cliquant sur la forme d'onde.
    seek_to: Option<f64>,
}

impl App {
    pub(crate) fn canvas(&mut self, ui: &mut Ui) {
        let rect = ui.available_rect_before_wrap();
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        ui.painter().rect_filled(rect, 0.0, ui.visuals().extreme_bg_color);
        if let Some(e) = &self.error {
            let mut job = egui::text::LayoutJob::simple(e.clone(), FontId::proportional(15.0), ui.visuals().error_fg_color, (rect.width() - 40.0).max(100.0));
            job.halign = egui::Align::Center;
            let galley = ui.painter().layout_job(job);
            let pos = rect.center() - galley.rect.center().to_vec2();
            ui.painter_at(rect).galley(pos, galley, ui.visuals().error_fg_color);
            return;
        }
        if self.loading {
            self.draw_loading(ui, rect);
            return;
        }
        if self.loaded.is_none() {
            // Texte centré, à la ligne quand la zone est trop étroite.
            let mut job = egui::text::LayoutJob::simple(tr("av.hint"), FontId::proportional(16.0), ui.visuals().weak_text_color(), (rect.width() - 40.0).max(100.0));
            job.halign = egui::Align::Center;
            let galley = ui.painter().layout_job(job);
            // Avec un alignement centré, le rectangle du texte est déjà centré sur son point d'ancrage.
            let pos = rect.center() - galley.rect.center().to_vec2();
            ui.painter().galley(pos, galley, ui.visuals().weak_text_color());
            return;
        }
        if self.settings.canvas_menu {
            resp.context_menu(|ui| {
                if ui.add(egui::Button::new(tr("av.export")).shortcut_text("Ctrl+E")).clicked() {
                    self.open_convert();
                    ui.close();
                }
            });
        }
        if self.is_video() && self.tex.is_none() {
            // Première image pas encore décodée : fond noir plutôt que la forme d'onde de la piste audio.
            ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
            return;
        }
        let events = if self.is_video() { self.draw_video(ui, rect, &resp) } else { self.draw_waveform(ui, rect, &resp) };
        if let Some(f) = events.zoom {
            self.zoom_by(f);
        }
        if events.actual_size {
            self.zoom_actual();
        }
        if events.toggle_play {
            self.toggle_play();
        }
        if let Some(t) = events.seek_to {
            self.seek(t);
        }
    }

    /// Chargement en cours : message, pourcentage et barre de progression (les gros fichiers prennent plusieurs secondes).
    fn draw_loading(&self, ui: &mut Ui, rect: Rect) {
        let pct = self.load_progress.load(std::sync::atomic::Ordering::Relaxed).min(100);
        let weak = ui.visuals().weak_text_color();
        let center = rect.center();
        ui.painter().text(center - Vec2::new(0.0, 22.0), Align2::CENTER_CENTER, format!("{} {pct} %", tr("av.loading")), FontId::proportional(16.0), weak);
        let bar = Rect::from_center_size(center + Vec2::new(0.0, 6.0), Vec2::new(rect.width().min(320.0) * 0.8, 6.0));
        ui.painter().rect_filled(bar, 3.0, ui.visuals().widgets.inactive.bg_fill);
        let done = Rect::from_min_size(bar.min, Vec2::new(bar.width() * pct as f32 / 100.0, bar.height()));
        ui.painter().rect_filled(done, 3.0, ui.visuals().selection.bg_fill);
    }

    /// Image de la vidéo, ajustée à la zone (ou zoomée / déplacée à la main).
    fn draw_video(&mut self, ui: &mut Ui, rect: Rect, resp: &egui::Response) -> CanvasEvents {
        let mut ev = CanvasEvents::default();
        let (Some(tex), Some(video)) = (self.tex.clone(), self.loaded.as_ref().and_then(|l| l.video.clone())) else { return ev };
        ui.painter().rect_filled(rect, 0.0, Color32::BLACK);
        let (w, h) = (video.width() as f32, video.height() as f32);
        if w <= 0.0 || h <= 0.0 {
            return ev;
        }
        let fit_scale = (rect.width() / w).min(rect.height() / h).max(0.01);
        // Molette : zoom ; glisser : déplacement ; double-clic : ajuster / 100 % ; clic : lecture / pause.
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                ev.zoom = Some(if scroll > 0.0 { 1.1 } else { 1.0 / 1.1 });
            }
        }
        if resp.double_clicked() {
            // Le premier clic du double-clic a déjà basculé la lecture : on rétablit son état.
            ev.toggle_play = true;
            if self.fit {
                ev.actual_size = true;
            } else {
                self.fit = true;
                self.pan = Vec2::ZERO;
            }
        } else if resp.clicked() {
            ev.toggle_play = true;
        }
        if resp.dragged() && !self.fit {
            self.pan += resp.drag_delta();
        }
        let scale = if self.fit { fit_scale } else { self.zoom };
        self.cur_scale = scale;
        let offset = if self.fit { Vec2::ZERO } else { self.pan };
        let image_rect = Rect::from_center_size(rect.center() + offset, vec2(w * scale, h * scale));
        ui.painter_at(rect).image(tex.id(), image_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
        ev
    }

    /// Forme d'onde d'un fichier audio : la partie jouée est pleine, le reste atténué ; un clic ou un glisser déplace la lecture.
    fn draw_waveform(&self, ui: &mut Ui, rect: Rect, resp: &egui::Response) -> CanvasEvents {
        let mut ev = CanvasEvents::default();
        if self.peaks.is_empty() {
            return ev;
        }
        let dur = self.duration();
        let wave = Rect::from_min_max(pos2(rect.left() + 24.0, rect.top() + 56.0), pos2(rect.right() - 24.0, rect.bottom() - 24.0));
        if wave.width() <= 1.0 || wave.height() <= 1.0 {
            return ev;
        }
        let mid = wave.center().y;
        let n = self.peaks.len();
        let cols = n.min(wave.width().ceil() as usize).max(1);
        let [wr, wg, wb] = self.settings.wave_color;
        let col = Color32::from_rgb(wr, wg, wb);
        let played = if dur > 0.0 { (self.vt / dur).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let thick = (wave.width() / cols as f32).max(1.0);
        for i in 0..cols {
            let a = i * n / cols;
            let b = ((i + 1) * n / cols).max(a + 1).min(n);
            let (mut lo, mut hi) = (1.0f32, -1.0f32);
            for &(l, h) in &self.peaks[a..b] {
                lo = lo.min(l);
                hi = hi.max(h);
            }
            let x = wave.left() + wave.width() * (i as f32 + 0.5) / cols as f32;
            let c = if (i as f32 / cols as f32) < played { col } else { col.gamma_multiply(0.45) };
            let (y0, y1) = (mid - hi.min(1.0) * wave.height() * 0.5, mid - lo.max(-1.0) * wave.height() * 0.5);
            ui.painter().line_segment([pos2(x, y0), pos2(x, y1.max(y0 + 1.0))], Stroke::new(thick, c));
        }
        // Trait de lecture : sa propre couleur.
        let [lr, lg, lb] = self.settings.line_color;
        let px = wave.left() + wave.width() * played;
        ui.painter().line_segment([pos2(px, wave.top()), pos2(px, wave.bottom())], Stroke::new(1.5, Color32::from_rgb(lr, lg, lb)));
        if (resp.clicked() || resp.dragged())
            && let Some(p) = resp.interact_pointer_pos()
        {
            ev.seek_to = Some(((p.x - wave.left()) / wave.width()).clamp(0.0, 1.0) as f64 * dur);
        }
        if let Some(name) = self.wanted.as_ref().and_then(|p| p.file_name()) {
            ui.painter().text(pos2(rect.left() + 24.0, rect.top() + 16.0), Align2::LEFT_TOP, name.to_string_lossy(), FontId::proportional(17.0), ui.visuals().strong_text_color());
        }
        ev
    }
}

/// Enveloppe (min, max) de la forme d'onde, canaux moyennés.
pub(crate) fn peaks(p: &Pcm, n: usize) -> Vec<(f32, f32)> {
    let ch = p.channels.max(1) as usize;
    let frames = p.frames();
    if frames == 0 {
        return Vec::new();
    }
    (0..n)
        .map(|b| {
            let (a, z) = (b * frames / n, ((b + 1) * frames / n).max(b * frames / n + 1).min(frames));
            let (mut lo, mut hi) = (0f32, 0f32);
            let step = ((z - a) / 64).max(1);
            let mut f = a;
            while f < z {
                let v = (0..ch).map(|c| p.samples[f * ch + c] as f32).sum::<f32>() / ch as f32 / 32768.0;
                lo = lo.min(v);
                hi = hi.max(v);
                f += step;
            }
            (lo, hi)
        })
        .collect()
}
