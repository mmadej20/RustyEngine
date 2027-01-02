//! Dark and light colors of the `egui` editor. The user chooses one of them or the Windows theme.

use eframe::egui::{Color32, Context, Stroke, SystemTheme, Theme, ViewportCommand, Visuals};
use rusty_engine_core::models::PillTheme;

/// Semantic colors that `egui::Visuals` has no slot for.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub accent: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub error: Color32,
    pub info: Color32,
    pub muted: Color32,
    pub info_banner: Color32,
    pub success_banner: Color32,
    pub warning_banner: Color32,
    pub error_banner: Color32,
    pub error_banner_text: Color32,
}

const DARK: Palette = Palette {
    accent: Color32::from_rgb(255, 90, 31),
    success: Color32::from_rgb(76, 217, 130),
    warning: Color32::from_rgb(255, 193, 7),
    error: Color32::from_rgb(245, 86, 86),
    info: Color32::from_rgb(100, 210, 255),
    muted: Color32::GRAY,
    info_banner: Color32::from_rgb(24, 38, 52),
    success_banner: Color32::from_rgb(20, 40, 28),
    warning_banner: Color32::from_rgb(45, 32, 22),
    error_banner: Color32::from_rgb(56, 24, 24),
    error_banner_text: Color32::from_rgb(255, 130, 130),
};

const LIGHT: Palette = Palette {
    accent: Color32::from_rgb(196, 60, 10),
    success: Color32::from_rgb(20, 122, 64),
    warning: Color32::from_rgb(146, 92, 0),
    error: Color32::from_rgb(190, 32, 32),
    info: Color32::from_rgb(0, 98, 160),
    muted: Color32::from_rgb(105, 105, 105),
    info_banner: Color32::from_rgb(226, 240, 250),
    success_banner: Color32::from_rgb(226, 244, 233),
    warning_banner: Color32::from_rgb(255, 241, 224),
    error_banner: Color32::from_rgb(253, 232, 230),
    error_banner_text: Color32::from_rgb(190, 32, 32),
};

impl Palette {
    pub fn of(visuals: &Visuals) -> Self {
        if visuals.dark_mode { DARK } else { LIGHT }
    }
}

pub fn is_dark(theme: PillTheme) -> bool {
    match theme {
        PillTheme::DarkSteel => true,
        PillTheme::Light => false,
        PillTheme::AutoWindows => !crate::windows_sys::is_windows_light_theme(),
    }
}

/// Shows the window in the chosen theme. Called on every frame to notice a change in Windows:
/// `egui` itself misses one that happens while the title bar has a theme of its own.
pub fn apply(ctx: &Context, theme: PillTheme) {
    ctx.set_theme(if is_dark(theme) {
        Theme::Dark
    } else {
        Theme::Light
    });
}

pub fn apply_to_title_bar(ctx: &Context, theme: PillTheme) {
    ctx.send_viewport_cmd(ViewportCommand::SetTheme(match theme {
        PillTheme::DarkSteel => SystemTheme::Dark,
        PillTheme::Light => SystemTheme::Light,
        PillTheme::AutoWindows => SystemTheme::SystemDefault,
    }));
}

/// Registers the colors of both themes.
pub fn install(ctx: &Context) {
    ctx.set_visuals_of(Theme::Dark, dark_visuals());
    ctx.set_visuals_of(Theme::Light, light_visuals());
}

fn dark_visuals() -> Visuals {
    let mut visuals = Visuals::dark();
    visuals.window_fill = Color32::from_rgb(18, 21, 28);
    visuals.panel_fill = Color32::from_rgb(18, 21, 28);
    visuals.selection.bg_fill = DARK.accent;
    visuals.widgets.active.bg_fill = DARK.accent;
    visuals
}

fn light_visuals() -> Visuals {
    let mut visuals = Visuals::light();
    visuals.selection.bg_fill = Color32::from_rgb(255, 214, 194);
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::from_rgb(120, 34, 0));
    visuals.widgets.active.bg_fill = Color32::from_rgb(255, 170, 130);
    visuals
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG 2.1 contrast ratio of two opaque colors.
    fn contrast(a: Color32, b: Color32) -> f32 {
        fn luminance(c: Color32) -> f32 {
            let channel = |v: u8| {
                let v = f32::from(v) / 255.0;
                if v <= 0.03928 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(c.r()) + 0.7152 * channel(c.g()) + 0.0722 * channel(c.b())
        }
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_on_its_background_in_both_themes() {
        for visuals in [dark_visuals(), light_visuals()] {
            let p = Palette::of(&visuals);
            let panel = visuals.panel_fill;
            let pairs = [
                ("accent", p.accent, panel),
                ("success", p.success, panel),
                ("warning", p.warning, panel),
                ("error", p.error, panel),
                ("info", p.info, panel),
                ("muted", p.muted, panel),
                ("info on banner", p.info, p.info_banner),
                ("error on banner", p.error_banner_text, p.error_banner),
                ("text on info", visuals.text_color(), p.info_banner),
                ("text on success", visuals.text_color(), p.success_banner),
                ("text on warning", visuals.text_color(), p.warning_banner),
                (
                    "title on warning",
                    visuals.strong_text_color(),
                    p.warning_banner,
                ),
            ];
            for (name, fg, bg) in pairs {
                let ratio = contrast(fg, bg);
                assert!(
                    ratio >= 4.5,
                    "{name}: contrast {ratio:.2} (dark_mode = {})",
                    visuals.dark_mode
                );
            }
        }
    }

    #[test]
    fn selected_tab_is_readable_in_light_theme() {
        let selection = light_visuals().selection;
        assert!(contrast(selection.stroke.color, selection.bg_fill) >= 4.5);
    }

    #[test]
    fn both_themes_are_installed_regardless_of_the_active_one() {
        for active in [Theme::Dark, Theme::Light] {
            let ctx = Context::default();
            ctx.set_theme(active);
            install(&ctx);
            for (theme, expected) in [
                (Theme::Dark, dark_visuals()),
                (Theme::Light, light_visuals()),
            ] {
                let visuals = ctx.style_of(theme).visuals.clone();
                assert_eq!(visuals.dark_mode, expected.dark_mode);
                assert_eq!(visuals.panel_fill, expected.panel_fill);
                assert_eq!(visuals.selection.bg_fill, expected.selection.bg_fill);
            }
        }
    }
}
