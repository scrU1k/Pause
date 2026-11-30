// icons.rs — crisp painter-drawn vector icons for the Pause GUI.
// Pure vector shapes render cleanly at any DPI without relying on system emoji fonts.

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    PauseLogo,
    Lock,
    Camera,
    Desktop,
    Sliders,
    Shield,
    Play,
    Trash,
    Refresh,
    Folder,
    Check,
    Info,
    Warning,
    Error,
}

/// Allocate a square icon slot and paint the requested vector icon centered inside it.
pub fn paint_icon(ui: &mut egui::Ui, kind: IconKind, size: f32, color: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    paint_icon_in_rect(ui.painter(), rect, kind, color);
}

pub fn paint_icon_in_rect(painter: &egui::Painter, rect: Rect, kind: IconKind, color: Color32) {
    let s = rect.width().min(rect.height());
    let c = rect.center();
    let sw = (s * 0.11).clamp(1.2, 2.2);
    let stroke = Stroke::new(sw, color);

    match kind {
        IconKind::PauseLogo => {
            let bg = Rect::from_center_size(c, Vec2::splat(s));
            painter.rect_filled(bg, CornerRadius::same((s * 0.24) as u8), Color32::from_rgb(20, 44, 46));
            painter.rect_stroke(
                bg,
                CornerRadius::same((s * 0.24) as u8),
                Stroke::new(1.2, color),
                StrokeKind::Inside,
            );
            let bar_w = s * 0.16;
            let bar_h = s * 0.50;
            let offset = s * 0.16;
            let r_rad = CornerRadius::same((bar_w * 0.35).max(1.0) as u8);
            painter.rect_filled(
                Rect::from_center_size(Pos2::new(c.x - offset, c.y), Vec2::new(bar_w, bar_h)),
                r_rad,
                color,
            );
            painter.rect_filled(
                Rect::from_center_size(Pos2::new(c.x + offset, c.y), Vec2::new(bar_w, bar_h)),
                r_rad,
                color,
            );
        }

        IconKind::Lock => {
            let body = Rect::from_min_max(
                Pos2::new(c.x - s * 0.28, c.y - s * 0.04),
                Pos2::new(c.x + s * 0.28, c.y + s * 0.36),
            );
            painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Inside);

            // Shackle U-arch
            let arch_w = s * 0.18;
            let top_y = c.y - s * 0.34;
            let bot_y = c.y - s * 0.04;
            painter.line_segment(
                [Pos2::new(c.x - arch_w, bot_y), Pos2::new(c.x - arch_w, top_y + arch_w * 0.6)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + arch_w, bot_y), Pos2::new(c.x + arch_w, top_y + arch_w * 0.6)],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - arch_w, top_y + arch_w * 0.6),
                    Pos2::new(c.x - arch_w * 0.4, top_y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - arch_w * 0.4, top_y),
                    Pos2::new(c.x + arch_w * 0.4, top_y),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + arch_w * 0.4, top_y),
                    Pos2::new(c.x + arch_w, top_y + arch_w * 0.6),
                ],
                stroke,
            );
            painter.circle_filled(Pos2::new(c.x, c.y + s * 0.16), sw * 0.8, color);
        }

        IconKind::Camera => {
            let body = Rect::from_min_max(
                Pos2::new(c.x - s * 0.38, c.y - s * 0.20),
                Pos2::new(c.x + s * 0.38, c.y + s * 0.32),
            );
            painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Inside);
            // Top prism bump
            let bump = Rect::from_min_max(
                Pos2::new(c.x - s * 0.16, c.y - s * 0.34),
                Pos2::new(c.x + s * 0.16, c.y - s * 0.20),
            );
            painter.rect_stroke(bump, CornerRadius::same(1), stroke, StrokeKind::Inside);
            // Lens circle
            painter.circle_stroke(Pos2::new(c.x, c.y + s * 0.06), s * 0.14, stroke);
        }

        IconKind::Desktop => {
            let screen = Rect::from_min_max(
                Pos2::new(c.x - s * 0.38, c.y - s * 0.30),
                Pos2::new(c.x + s * 0.38, c.y + s * 0.18),
            );
            painter.rect_stroke(screen, CornerRadius::same(2), stroke, StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(c.x, c.y + s * 0.18), Pos2::new(c.x, c.y + s * 0.32)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - s * 0.20, c.y + s * 0.32), Pos2::new(c.x + s * 0.20, c.y + s * 0.32)],
                stroke,
            );
        }

        IconKind::Sliders => {
            let rows = [(-0.24, -0.10), (0.0, 0.14), (0.24, -0.06)];
            for (dy, kx) in rows {
                let y = c.y + s * dy;
                painter.line_segment(
                    [Pos2::new(c.x - s * 0.34, y), Pos2::new(c.x + s * 0.34, y)],
                    stroke,
                );
                painter.circle_filled(Pos2::new(c.x + s * kx, y), s * 0.09, color);
            }
        }

        IconKind::Shield => {
            let pts = vec![
                Pos2::new(c.x, c.y - s * 0.38),
                Pos2::new(c.x + s * 0.32, c.y - s * 0.24),
                Pos2::new(c.x + s * 0.26, c.y + s * 0.10),
                Pos2::new(c.x, c.y + s * 0.38),
                Pos2::new(c.x - s * 0.26, c.y + s * 0.10),
                Pos2::new(c.x - s * 0.32, c.y - s * 0.24),
            ];
            painter.add(egui::Shape::closed_line(pts, stroke));
            // Small inner check
            painter.line_segment(
                [Pos2::new(c.x - s * 0.12, c.y + s * 0.02), Pos2::new(c.x - s * 0.02, c.y + s * 0.12)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - s * 0.02, c.y + s * 0.12), Pos2::new(c.x + s * 0.15, c.y - s * 0.10)],
                stroke,
            );
        }

        IconKind::Play => {
            let pts = vec![
                Pos2::new(c.x - s * 0.22, c.y - s * 0.28),
                Pos2::new(c.x + s * 0.30, c.y),
                Pos2::new(c.x - s * 0.22, c.y + s * 0.28),
            ];
            painter.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }

        IconKind::Trash => {
            // Lid
            painter.line_segment(
                [Pos2::new(c.x - s * 0.30, c.y - s * 0.22), Pos2::new(c.x + s * 0.30, c.y - s * 0.22)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - s * 0.12, c.y - s * 0.34), Pos2::new(c.x + s * 0.12, c.y - s * 0.34)],
                stroke,
            );
            // Bin body
            let body = Rect::from_min_max(
                Pos2::new(c.x - s * 0.22, c.y - s * 0.20),
                Pos2::new(c.x + s * 0.22, c.y + s * 0.34),
            );
            painter.rect_stroke(body, CornerRadius::same(1), stroke, StrokeKind::Inside);
            painter.line_segment(
                [Pos2::new(c.x - s * 0.07, c.y - s * 0.06), Pos2::new(c.x - s * 0.07, c.y + s * 0.20)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + s * 0.07, c.y - s * 0.06), Pos2::new(c.x + s * 0.07, c.y + s * 0.20)],
                stroke,
            );
        }

        IconKind::Refresh => {
            let r = s * 0.28;
            let segments = 16;
            let start_angle = 0.35_f32;
            let end_angle = std::f32::consts::TAU - 0.55;
            let mut pts = Vec::with_capacity(segments + 1);
            for i in 0..=segments {
                let t = i as f32 / segments as f32;
                let a = start_angle + t * (end_angle - start_angle);
                pts.push(Pos2::new(c.x + r * a.cos(), c.y + r * a.sin()));
            }
            painter.add(egui::Shape::line(pts, stroke));
            // Arrow head near start_angle
            let tip = Pos2::new(c.x + r * end_angle.cos(), c.y + r * end_angle.sin());
            painter.line_segment([tip, Pos2::new(tip.x - s * 0.18, tip.y - s * 0.02)], stroke);
            painter.line_segment([tip, Pos2::new(tip.x + s * 0.02, tip.y - s * 0.18)], stroke);
        }

        IconKind::Folder => {
            let pts = vec![
                Pos2::new(c.x - s * 0.36, c.y - s * 0.26),
                Pos2::new(c.x - s * 0.08, c.y - s * 0.26),
                Pos2::new(c.x + s * 0.02, c.y - s * 0.14),
                Pos2::new(c.x + s * 0.36, c.y - s * 0.14),
                Pos2::new(c.x + s * 0.36, c.y + s * 0.28),
                Pos2::new(c.x - s * 0.36, c.y + s * 0.28),
            ];
            painter.add(egui::Shape::closed_line(pts, stroke));
        }

        IconKind::Check => {
            painter.circle_stroke(c, s * 0.36, stroke);
            painter.line_segment(
                [Pos2::new(c.x - s * 0.16, c.y), Pos2::new(c.x - s * 0.03, c.y + s * 0.13)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - s * 0.03, c.y + s * 0.13), Pos2::new(c.x + s * 0.18, c.y - s * 0.12)],
                stroke,
            );
        }

        IconKind::Info => {
            painter.circle_stroke(c, s * 0.36, stroke);
            painter.circle_filled(Pos2::new(c.x, c.y - s * 0.14), sw * 0.75, color);
            painter.line_segment(
                [Pos2::new(c.x, c.y - s * 0.02), Pos2::new(c.x, c.y + s * 0.18)],
                stroke,
            );
        }

        IconKind::Warning => {
            let pts = vec![
                Pos2::new(c.x, c.y - s * 0.34),
                Pos2::new(c.x + s * 0.36, c.y + s * 0.30),
                Pos2::new(c.x - s * 0.36, c.y + s * 0.30),
            ];
            painter.add(egui::Shape::closed_line(pts, stroke));
            painter.line_segment(
                [Pos2::new(c.x, c.y - s * 0.10), Pos2::new(c.x, c.y + s * 0.09)],
                stroke,
            );
            painter.circle_filled(Pos2::new(c.x, c.y + s * 0.19), sw * 0.7, color);
        }

        IconKind::Error => {
            painter.circle_stroke(c, s * 0.36, stroke);
            let d = s * 0.14;
            painter.line_segment([Pos2::new(c.x - d, c.y - d), Pos2::new(c.x + d, c.y + d)], stroke);
            painter.line_segment([Pos2::new(c.x + d, c.y - d), Pos2::new(c.x - d, c.y + d)], stroke);
        }
    }
}
