//! Ultra-lightweight software renderer (`tiny-skia` + `ab_glyph`) for the Floating Pill Widget.
//! Renders a crisp anti-aliased rounded pill directly into a premultiplied RGBA/BGRA buffer
//! ONLY when peripheral battery or DPI changes (~0.5 MB RAM, 0% CPU/GPU idle).

use std::time::{SystemTime, UNIX_EPOCH};

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use rusty_engine_core::models::{
    BatteryAlertConfig, PeripheralsConfig, PillOrientation, PillWidgetConfig, PixelIconType,
};
use rusty_engine_core::peripherals::{DeviceStatus, PeripheralKind, PeripheralState};
use rusty_engine_core::rendering::{PixelCanvas, PixelFont5x7, PixelIcons};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct PillSegment {
    pub id: String,
    pub kind: PeripheralKind,
    pub alias: Option<String>,
    pub battery_text: String,
    pub dpi_text: Option<String>,
    pub is_charging: bool,
    pub is_low_battery: bool,
    pub is_asleep: bool,
    pub is_dpi_highlighted: bool,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct RenderedPill {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA8888 pixels ready for Win32 `UpdateLayeredWindow` (`AC_SRC_ALPHA`).
    pub bgra_premul: Vec<u8>,
    /// Straight RGBA8888 pixels for live preview inside the egui editor.
    pub rgba: Vec<u8>,
    pub segments: Vec<PillSegment>,
}

/// Status colors dark enough to read on the light pill and bright enough on the dark one.
struct PillPalette {
    text: [u8; 3],
    low_battery: [u8; 3],
    charging: [u8; 3],
    dpi_highlight: [u8; 3],
}

impl PillPalette {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                text: [238, 242, 248],
                low_battery: [255, 78, 78],
                charging: [78, 214, 140],
                dpi_highlight: [255, 130, 55],
            }
        } else {
            Self {
                text: [26, 30, 38],
                low_battery: [190, 32, 32],
                charging: [20, 122, 64],
                dpi_highlight: [190, 70, 0],
            }
        }
    }
}

pub struct PillRenderer {
    font: Option<FontVec>,
}

impl PillRenderer {
    pub fn new() -> Self {
        let font_candidates = [
            r"C:\Windows\Fonts\seguisb.ttf",
            r"C:\Windows\Fonts\segoeui.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ];
        let font = font_candidates
            .iter()
            .find_map(|p| std::fs::read(p).ok())
            .and_then(|bytes| FontVec::try_from_vec(bytes).ok());
        Self { font }
    }

    pub fn build_segments(
        peripherals: &[PeripheralState],
        pill_cfg: &PillWidgetConfig,
        periph_cfg: &PeripheralsConfig,
        battery_alert: &BatteryAlertConfig,
    ) -> Vec<PillSegment> {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        let mut visible: Vec<&PeripheralState> = peripherals
            .iter()
            .filter(|p| !periph_cfg.hidden_devices.iter().any(|h| h == &p.id))
            .filter(|p| !(pill_cfg.hide_offline && p.status == DeviceStatus::Offline))
            .collect();

        // Apply custom user ordering if configured, otherwise Mice -> Headsets -> Keyboards -> Controllers -> Other
        visible.sort_by_key(|p| {
            let explicit = pill_cfg
                .device_order
                .iter()
                .position(|id| id == &p.id)
                .unwrap_or(usize::MAX);
            let kind_order = match p.kind {
                PeripheralKind::Mouse => 0,
                PeripheralKind::Headset => 1,
                PeripheralKind::Earbuds => 2,
                PeripheralKind::Keyboard => 3,
                PeripheralKind::Controller => 4,
                PeripheralKind::Other => 5,
            };
            (explicit, kind_order, p.id.clone())
        });

        // Count duplicates per kind so 2 mice / 2 headsets automatically show short aliases
        let mut kind_counts = std::collections::HashMap::<PeripheralKind, usize>::new();
        for p in &visible {
            *kind_counts.entry(p.kind).or_insert(0) += 1;
        }

        visible
            .into_iter()
            .map(|p| {
                let pct = p.effective_battery_percent();
                let is_charging = p.is_charging();
                let is_asleep = p.status == DeviceStatus::Asleep;
                let threshold = battery_alert.threshold_for(&p.id);
                let is_low =
                    battery_alert.enabled && pct.is_some_and(|v| v <= threshold && !is_charging);

                let battery_text = if let Some(bat) = &p.battery
                    && bat.parts.len() >= 2
                {
                    bat.parts
                        .iter()
                        .take(2)
                        .map(|part| format!("{}{}%", part.label, part.percent))
                        .collect::<Vec<_>>()
                        .join(" ")
                } else if let Some(v) = pct {
                    format!("{v}%")
                } else if p.status == DeviceStatus::Offline {
                    "OFF".to_string()
                } else {
                    "--".to_string()
                };

                let (dpi_text, is_dpi_highlighted) = if pill_cfg.show_dpi
                    && let Some(dpi) = &p.dpi
                {
                    let mut text = format!("{} DPI", dpi.dpi_x);
                    if pill_cfg.show_polling_rate
                        && let Some(hz) = dpi.polling_rate_hz
                    {
                        if hz >= 1000 {
                            text.push_str(&format!(" · {}K", hz / 1000));
                        } else {
                            text.push_str(&format!(" · {hz}Hz"));
                        }
                    }
                    let highlighted = pill_cfg.flash_on_dpi_change
                        && dpi.changed_at_ms > 0
                        && now_ms.saturating_sub(dpi.changed_at_ms) <= 1500;
                    (Some(text), highlighted)
                } else {
                    (None, false)
                };

                let alias = if kind_counts.get(&p.kind).copied().unwrap_or(0) > 1 {
                    periph_cfg
                        .device_aliases
                        .get(&p.id)
                        .filter(|s| !s.trim().is_empty())
                        .cloned()
                        .or_else(|| Some(p.kind.short_label().to_string()))
                } else {
                    periph_cfg
                        .device_aliases
                        .get(&p.id)
                        .filter(|s| !s.trim().is_empty())
                        .cloned()
                };

                PillSegment {
                    id: p.id.clone(),
                    kind: p.kind,
                    alias,
                    battery_text,
                    dpi_text,
                    is_charging,
                    is_low_battery: is_low,
                    is_asleep,
                    is_dpi_highlighted,
                }
            })
            .collect()
    }

    pub fn render(
        &self,
        peripherals: &[PeripheralState],
        pill_cfg: &PillWidgetConfig,
        periph_cfg: &PeripheralsConfig,
        battery_alert: &BatteryAlertConfig,
        dpi_scale: f32,
    ) -> RenderedPill {
        let segments = Self::build_segments(peripherals, pill_cfg, periph_cfg, battery_alert);
        let scale = (pill_cfg.scale * dpi_scale).clamp(0.75, 3.0);
        let font_px = 13.5 * scale;
        let pad_x = (12.0 * scale).round();
        let pad_y = (7.0 * scale).round();
        let icon_sz = (14.0 * scale).round();
        let gap = (6.0 * scale).round();
        let seg_gap = (12.0 * scale).round();

        let dark = crate::theme::is_dark(pill_cfg.theme);
        let palette = PillPalette::new(dark);
        let alpha_u8 = (pill_cfg.opacity.clamp(0.35, 1.0) * 255.0).round() as u8;

        // Compute segment widths
        let mut seg_metrics: Vec<(f32, String)> = Vec::new();
        for seg in &segments {
            let mut label = String::new();
            if let Some(a) = &seg.alias
                && !a.trim().is_empty()
            {
                label.push_str(a.trim());
                label.push(' ');
            }
            if seg.is_charging {
                label.push('+');
            }
            label.push_str(&seg.battery_text);
            if let Some(dpi) = &seg.dpi_text {
                label.push_str("  ");
                label.push_str(dpi);
            }
            let text_w = self.measure_text(&label, font_px);
            seg_metrics.push((icon_sz + gap + text_w, label));
        }

        let (width_f, height_f) = if segments.is_empty() {
            let empty_text = "RustyEngine";
            let tw = self.measure_text(empty_text, font_px);
            (pad_x * 2.0 + tw, pad_y * 2.0 + icon_sz + 4.0 * scale)
        } else if pill_cfg.orientation == PillOrientation::Horizontal {
            let total_w: f32 = seg_metrics.iter().map(|(w, _)| *w).sum::<f32>()
                + seg_gap * (segments.len().saturating_sub(1) as f32)
                + pad_x * 2.0;
            let h = pad_y * 2.0 + icon_sz.max(font_px) + 4.0 * scale;
            (total_w, h)
        } else {
            let max_w = seg_metrics
                .iter()
                .map(|(w, _)| *w)
                .fold(60.0 * scale, f32::max);
            let row_h = icon_sz.max(font_px) + 8.0 * scale;
            (
                max_w + pad_x * 2.0,
                pad_y * 2.0 + row_h * segments.len() as f32,
            )
        };

        let width = (width_f.ceil() as u32).clamp(64, 1400);
        let height = (height_f.ceil() as u32).clamp(26, 800);
        let mut pixmap = Pixmap::new(width, height).expect("valid pill dimensions");

        // Rounded capsule background
        let radius = if pill_cfg.orientation == PillOrientation::Horizontal {
            (height as f32 / 2.0).min(18.0 * scale)
        } else {
            12.0 * scale
        };

        let bg_color = if dark {
            Color::from_rgba8(18, 22, 30, alpha_u8)
        } else {
            Color::from_rgba8(244, 246, 250, alpha_u8)
        };
        let border_color = if dark {
            Color::from_rgba8(255, 90, 31, ((alpha_u8 as f32) * 0.65) as u8)
        } else {
            Color::from_rgba8(190, 198, 210, alpha_u8)
        };

        if let Some(path) =
            rounded_rect_path(0.5, 0.5, width as f32 - 1.0, height as f32 - 1.0, radius)
        {
            let mut fill = Paint::default();
            fill.set_color(bg_color);
            fill.anti_alias = true;
            pixmap.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);

            let mut stroke_paint = Paint::default();
            stroke_paint.set_color(border_color);
            stroke_paint.anti_alias = true;
            let stroke = Stroke {
                width: 1.2 * scale.min(1.5),
                ..Default::default()
            };
            pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
        }

        if segments.is_empty() {
            let fg = if dark {
                [180, 190, 205, 220]
            } else {
                [60, 70, 85, 220]
            };
            self.draw_text(
                &mut pixmap,
                pad_x,
                (height as f32 - font_px) / 2.0,
                "RustyEngine",
                font_px,
                fg,
            );
        } else {
            let mut cursor_x = pad_x;
            let mut cursor_y = pad_y + 2.0 * scale;
            let row_h = icon_sz.max(font_px) + 8.0 * scale;

            for (idx, (seg, (seg_w, text))) in segments.iter().zip(seg_metrics.iter()).enumerate() {
                let y_center = if pill_cfg.orientation == PillOrientation::Horizontal {
                    height as f32 / 2.0
                } else {
                    cursor_y + row_h / 2.0 - 2.0 * scale
                };

                let dim_alpha = if seg.is_asleep && pill_cfg.dim_asleep {
                    150u8
                } else {
                    255u8
                };

                let (rgb, fg_alpha) = if seg.is_low_battery {
                    (palette.low_battery, dim_alpha)
                } else if seg.is_charging {
                    (palette.charging, dim_alpha)
                } else if seg.is_dpi_highlighted {
                    (palette.dpi_highlight, 255)
                } else {
                    (palette.text, dim_alpha)
                };
                let fg = [rgb[0], rgb[1], rgb[2], fg_alpha];

                let icon_type = match seg.kind {
                    PeripheralKind::Mouse => PixelIconType::Mouse,
                    PeripheralKind::Headset | PeripheralKind::Earbuds => PixelIconType::Headset,
                    PeripheralKind::Keyboard => PixelIconType::Keyboard,
                    PeripheralKind::Controller => PixelIconType::Controller,
                    PeripheralKind::Other => PixelIconType::Battery,
                };

                draw_pixel_icon_scaled(
                    &mut pixmap,
                    cursor_x as i32,
                    (y_center - icon_sz / 2.0) as i32,
                    icon_type,
                    (icon_sz / 7.0).round().max(1.0) as i32,
                    fg,
                );

                self.draw_text(
                    &mut pixmap,
                    cursor_x + icon_sz + gap,
                    y_center - font_px * 0.55,
                    text,
                    font_px,
                    fg,
                );

                if pill_cfg.orientation == PillOrientation::Horizontal {
                    cursor_x += seg_w + seg_gap;
                    if idx + 1 < segments.len() {
                        let div_x = (cursor_x - seg_gap / 2.0).round();
                        let div_y = pad_y.round();
                        let div_h = (height as f32 - div_y * 2.0).max(4.0).round();
                        let mut div_paint = Paint {
                            anti_alias: false,
                            ..Default::default()
                        };
                        div_paint.set_color(if dark {
                            Color::from_rgba8(255, 255, 255, 40)
                        } else {
                            Color::from_rgba8(0, 0, 0, 35)
                        });
                        if let Some(rect) = tiny_skia::Rect::from_xywh(div_x, div_y, 1.0, div_h) {
                            pixmap.fill_rect(rect, &div_paint, Transform::identity(), None);
                        }
                    }
                } else {
                    cursor_y += row_h;
                }
            }
        }

        // tiny-skia stores premultiplied RGBA8888; convert to BGRA premultiplied for Win32 UpdateLayeredWindow
        let raw = pixmap.data();
        let mut bgra_premul = Vec::with_capacity(raw.len());
        let mut rgba = Vec::with_capacity(raw.len());
        for &[r, g, b, a] in raw.as_chunks::<4>().0 {
            bgra_premul.extend_from_slice(&[b, g, r, a]);
            if a == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let af = f32::from(a) / 255.0;
                rgba.extend_from_slice(&[
                    (f32::from(r) / af).min(255.0) as u8,
                    (f32::from(g) / af).min(255.0) as u8,
                    (f32::from(b) / af).min(255.0) as u8,
                    a,
                ]);
            }
        }

        RenderedPill {
            width,
            height,
            bgra_premul,
            rgba,
            segments,
        }
    }

    fn measure_text(&self, text: &str, font_px: f32) -> f32 {
        if let Some(font) = &self.font {
            let scaled = font.as_scaled(PxScale::from(font_px));
            let mut w = 0.0f32;
            let mut prev = None;
            for ch in text.chars() {
                let gid = scaled.glyph_id(ch);
                if let Some(p) = prev {
                    w += scaled.kern(p, gid);
                }
                w += scaled.h_advance(gid);
                prev = Some(gid);
            }
            w
        } else {
            let s = (font_px / 7.0).round().max(1.0) as i32;
            PixelFont5x7::measure_width(text, s, 1) as f32
        }
    }

    fn draw_text(
        &self,
        pixmap: &mut Pixmap,
        x: f32,
        y: f32,
        text: &str,
        font_px: f32,
        rgba: [u8; 4],
    ) {
        if let Some(font) = &self.font {
            let scaled = font.as_scaled(PxScale::from(font_px));
            let baseline = y + scaled.ascent();
            let mut cursor_x = x;
            let mut prev = None;
            let w = pixmap.width() as i32;
            let h = pixmap.height() as i32;
            let data = pixmap.data_mut();

            for ch in text.chars() {
                let gid = scaled.glyph_id(ch);
                if let Some(p) = prev {
                    cursor_x += scaled.kern(p, gid);
                }
                let glyph = gid.with_scale_and_position(
                    PxScale::from(font_px),
                    ab_glyph::point(cursor_x, baseline),
                );
                if let Some(outlined) = font.outline_glyph(glyph) {
                    let bounds = outlined.px_bounds();
                    outlined.draw(|gx, gy, cov| {
                        let px = bounds.min.x as i32 + gx as i32;
                        let py = bounds.min.y as i32 + gy as i32;
                        if px >= 0 && py >= 0 && px < w && py < h && cov > 0.01 {
                            let src_a = (f32::from(rgba[3]) / 255.0) * cov;
                            let idx = ((py * w + px) * 4) as usize;
                            blend_premul_pixel(
                                &mut data[idx..idx + 4],
                                rgba[0],
                                rgba[1],
                                rgba[2],
                                src_a,
                            );
                        }
                    });
                }
                cursor_x += scaled.h_advance(gid);
                prev = Some(gid);
            }
        } else {
            let s = (font_px / 7.0).round().max(1.0) as i32;
            let tw = PixelFont5x7::measure_width(text, s, 1).max(1) as usize;
            let th = (PixelFont5x7::GLYPH_HEIGHT * s).max(1) as usize;
            let mut canvas = PixelCanvas::new(tw, th);
            PixelFont5x7::draw_text(&mut canvas, 0, 0, text, s, 1, true);
            blit_mono_canvas(pixmap, x as i32, y as i32, &canvas, rgba);
        }
    }
}

impl Default for PillRenderer {
    fn default() -> Self {
        Self::new()
    }
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

fn draw_pixel_icon_scaled(
    pixmap: &mut Pixmap,
    x: i32,
    y: i32,
    icon: PixelIconType,
    scale: i32,
    rgba: [u8; 4],
) {
    let mut canvas = PixelCanvas::new(7, 7);
    PixelIcons::draw(&mut canvas, 0, 0, icon, true);
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let src_a = f32::from(rgba[3]) / 255.0;
    for row in 0..7 {
        for col in 0..7 {
            if canvas.get_pixel_raw(col, row) {
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = x + col as i32 * scale + dx;
                        let py = y + row as i32 * scale + dy;
                        if px >= 0 && py >= 0 && px < w && py < h {
                            let idx = ((py * w + px) * 4) as usize;
                            blend_premul_pixel(
                                &mut data[idx..idx + 4],
                                rgba[0],
                                rgba[1],
                                rgba[2],
                                src_a,
                            );
                        }
                    }
                }
            }
        }
    }
}

fn blit_mono_canvas(pixmap: &mut Pixmap, x: i32, y: i32, canvas: &PixelCanvas, rgba: [u8; 4]) {
    let w = pixmap.width() as i32;
    let h = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let src_a = f32::from(rgba[3]) / 255.0;
    for row in 0..canvas.height {
        for col in 0..canvas.width {
            if canvas.get_pixel_raw(col, row) {
                let px = x + col as i32;
                let py = y + row as i32;
                if px >= 0 && py >= 0 && px < w && py < h {
                    let idx = ((py * w + px) * 4) as usize;
                    blend_premul_pixel(&mut data[idx..idx + 4], rgba[0], rgba[1], rgba[2], src_a);
                }
            }
        }
    }
}

fn blend_premul_pixel(dst: &mut [u8], sr: u8, sg: u8, sb: u8, sa: f32) {
    let inv_sa = 1.0 - sa;
    let out_r = f32::from(sr) * sa + f32::from(dst[0]) * inv_sa;
    let out_g = f32::from(sg) * sa + f32::from(dst[1]) * inv_sa;
    let out_b = f32::from(sb) * sa + f32::from(dst[2]) * inv_sa;
    let out_a = 255.0 * sa + f32::from(dst[3]) * inv_sa;
    dst[0] = out_r.round().clamp(0.0, 255.0) as u8;
    dst[1] = out_g.round().clamp(0.0, 255.0) as u8;
    dst[2] = out_b.round().clamp(0.0, 255.0) as u8;
    dst[3] = out_a.round().clamp(0.0, 255.0) as u8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use rusty_engine_core::peripherals::{
        BatteryState, ConnectionKind, MouseDpiState, PeripheralCapabilities,
    };

    #[test]
    fn pill_renderer_renders_multi_device_capsule_with_dpi_and_sleep_cache() {
        let peripherals = vec![
            PeripheralState {
                id: "incott:522c".to_string(),
                default_name: "Incott G23 V2 Pro".to_string(),
                driver_id: "incott".to_string(),
                kind: PeripheralKind::Mouse,
                connection: ConnectionKind::Dongle24Ghz,
                status: DeviceStatus::Asleep,
                capabilities: PeripheralCapabilities::BATTERY | PeripheralCapabilities::DPI,
                battery: Some(BatteryState {
                    percent: Some(74),
                    raw_percent: Some(74),
                    is_charging: false,
                    is_full: false,
                    is_cached: true,
                    parts: Vec::new(),
                }),
                dpi: Some(MouseDpiState {
                    dpi_x: 1600,
                    dpi_y: None,
                    stage: Some(2),
                    polling_rate_hz: Some(8000),
                    changed_at_ms: 0,
                }),
                updated_at: Utc::now(),
            },
            PeripheralState {
                id: "steelseries:2232".to_string(),
                default_name: "SteelSeries Arctis Nova 5".to_string(),
                driver_id: "steelseries".to_string(),
                kind: PeripheralKind::Headset,
                connection: ConnectionKind::Dongle24Ghz,
                status: DeviceStatus::Online,
                capabilities: PeripheralCapabilities::BATTERY,
                battery: Some(BatteryState::live(84, false)),
                dpi: None,
                updated_at: Utc::now(),
            },
            PeripheralState {
                id: "bt:keychron_k2".to_string(),
                default_name: "Keychron K2 Pro".to_string(),
                driver_id: "windows-bluetooth".to_string(),
                kind: PeripheralKind::Keyboard,
                connection: ConnectionKind::BluetoothLe,
                status: DeviceStatus::Online,
                capabilities: PeripheralCapabilities::BATTERY,
                battery: Some(BatteryState::live(62, false)),
                dpi: None,
                updated_at: Utc::now(),
            },
        ];

        let renderer = PillRenderer::new();
        let pill_cfg = PillWidgetConfig::default();
        let periph_cfg = PeripheralsConfig::default();
        let bat_alert = BatteryAlertConfig::default();
        let rendered = renderer.render(&peripherals, &pill_cfg, &periph_cfg, &bat_alert, 1.0);

        assert_eq!(rendered.segments.len(), 3);
        assert_eq!(rendered.segments[0].battery_text, "74%");
        assert_eq!(rendered.segments[0].dpi_text.as_deref(), Some("1600 DPI"));
        assert!(rendered.segments[0].is_asleep);
        assert_eq!(rendered.segments[1].battery_text, "84%");
        assert_eq!(rendered.segments[2].battery_text, "62%");
        assert_eq!(
            rendered.bgra_premul.len(),
            (rendered.width * rendered.height * 4) as usize
        );
        assert!(rendered.rgba.iter().any(|&b| b != 0));
    }
}
