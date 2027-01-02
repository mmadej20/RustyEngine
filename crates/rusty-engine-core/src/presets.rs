//! Named presets: the settings of an exported file, kept inside the app to switch between.
//!
//! Language, autostart, window behaviour, updater state and the pill position belong to the PC
//! rather than to a preset, so applying one leaves them alone.

use serde::{Deserialize, Serialize};

use crate::localization::{AppLanguage, ScreenNames};
use crate::models::{AppConfig, UpdaterConfig, localize_screen_names};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preset {
    pub name: String,
    pub settings: AppConfig,
}

impl AppConfig {
    pub const MAX_PRESETS: usize = 30;

    /// The part of the settings that a preset stores.
    fn preset_settings(&self) -> AppConfig {
        let defaults = AppConfig::default();
        let mut settings = AppConfig {
            language: None,
            start_minimized_to_tray: defaults.start_minimized_to_tray,
            minimize_to_tray_on_close: defaults.minimize_to_tray_on_close,
            start_with_windows: false,
            pin_edited_screen: defaults.pin_edited_screen,
            app_theme: defaults.app_theme,
            start_with_windows_elevated: false,
            updater: UpdaterConfig::default(),
            presets: Vec::new(),
            active_preset: None,
            ..self.clone()
        };
        settings.pill_widget.pos_x = None;
        settings.pill_widget.pos_y = None;
        // Built-in screen names follow the app language, so store them independently of it.
        for screen in &mut settings.screens {
            if let Some(key) = &screen.name_key {
                screen.name = ScreenNames::get_in(key, AppLanguage::En);
            }
        }
        settings
    }

    pub fn preset(&self, name: &str) -> Option<&Preset> {
        let name = name.trim().to_lowercase();
        self.presets.iter().find(|p| p.name.to_lowercase() == name)
    }

    /// Stores the current settings under `name`, replacing a preset with the same name.
    pub fn save_preset(&mut self, name: &str) -> bool {
        let name = name.trim();
        let settings = self.preset_settings();
        let lower = name.to_lowercase();
        let full = self.presets.len() >= Self::MAX_PRESETS;
        match self
            .presets
            .iter_mut()
            .find(|p| p.name.to_lowercase() == lower)
        {
            Some(preset) => preset.settings = settings,
            None if name.is_empty() || full => return false,
            None => self.presets.push(Preset {
                name: name.to_string(),
                settings,
            }),
        }
        self.active_preset = Some(name.to_string());
        true
    }

    pub fn apply_preset(&mut self, name: &str) -> bool {
        let Some(preset) = self.preset(name).cloned() else {
            return false;
        };
        let current = std::mem::take(self);
        *self = AppConfig {
            language: current.language,
            start_minimized_to_tray: current.start_minimized_to_tray,
            minimize_to_tray_on_close: current.minimize_to_tray_on_close,
            start_with_windows: current.start_with_windows,
            pin_edited_screen: current.pin_edited_screen,
            app_theme: current.app_theme,
            start_with_windows_elevated: current.start_with_windows_elevated,
            updater: current.updater,
            presets: current.presets,
            active_preset: Some(preset.name),
            ..preset.settings
        };
        self.pill_widget.pos_x = current.pill_widget.pos_x;
        self.pill_widget.pos_y = current.pill_widget.pos_y;
        localize_screen_names(self);
        true
    }

    /// Renames the active preset. Fails if the name is empty or belongs to another preset.
    pub fn rename_active_preset(&mut self, new_name: &str) -> bool {
        let new_name = new_name.trim();
        let Some(active) = self.active_preset.clone() else {
            return false;
        };
        if new_name.is_empty() || self.preset(new_name).is_some_and(|p| p.name != active) {
            return false;
        }
        let Some(preset) = self.presets.iter_mut().find(|p| p.name == active) else {
            return false;
        };
        preset.name = new_name.to_string();
        self.active_preset = Some(new_name.to_string());
        true
    }

    pub fn delete_active_preset(&mut self) {
        if let Some(active) = self.active_preset.take() {
            self.presets.retain(|p| p.name != active);
        }
    }

    /// Whether the settings differ from the active preset.
    pub fn is_active_preset_modified(&self) -> bool {
        let Some(preset) = self.active_preset.as_deref().and_then(|n| self.preset(n)) else {
            return false;
        };
        let json = |settings: &AppConfig| serde_json::to_value(settings).ok();
        json(&self.preset_settings()) != json(&preset.settings)
    }

    /// The settings without the preset list, for a file to share.
    pub fn without_presets(&self) -> AppConfig {
        AppConfig {
            presets: Vec::new(),
            active_preset: None,
            ..self.clone()
        }
    }

    /// Prepares an imported file to replace `current`: own presets stay, those of the file are
    /// added if their name is free, the window keeps its theme, and autostart keeps showing what is
    /// set in Windows.
    pub fn adopt_import(mut self, current: &AppConfig) -> AppConfig {
        let imported = std::mem::replace(&mut self.presets, current.presets.clone());
        for preset in imported {
            if self.presets.len() < Self::MAX_PRESETS && self.preset(&preset.name).is_none() {
                self.presets.push(preset);
            }
        }
        self.active_preset = None;
        self.app_theme = current.app_theme;
        self.start_with_windows = current.start_with_windows;
        self.start_with_windows_elevated = current.start_with_windows_elevated;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigPresets, ConfigService};
    use crate::localization::Localizer;
    use crate::models::PillTheme;
    use crate::models::TemperatureUnit;

    fn config() -> AppConfig {
        let mut cfg = ConfigPresets::create_default();
        ConfigService::normalize(&mut cfg);
        cfg
    }

    #[test]
    fn a_preset_restores_the_settings_but_not_what_belongs_to_the_pc() {
        let mut cfg = config();
        cfg.pill_widget.enabled = true;
        assert!(cfg.save_preset(" Gaming "));
        assert_eq!(cfg.active_preset.as_deref(), Some("Gaming"));
        assert!(!cfg.is_active_preset_modified());
        let screens = cfg.screens.len();

        cfg.screens.truncate(1);
        cfg.temperature_unit = TemperatureUnit::Fahrenheit;
        cfg.pill_widget.enabled = false;
        cfg.pill_widget.pos_x = Some(7);
        cfg.language = Some("de".to_string());
        cfg.start_with_windows = true;
        assert!(cfg.is_active_preset_modified());

        assert!(cfg.apply_preset("gaming"));
        assert_eq!(cfg.screens.len(), screens);
        assert_eq!(cfg.temperature_unit, TemperatureUnit::Celsius);
        assert!(cfg.pill_widget.enabled);
        assert_eq!(cfg.pill_widget.pos_x, Some(7));
        assert_eq!(cfg.language.as_deref(), Some("de"));
        assert!(cfg.start_with_windows);
        assert!(!cfg.is_active_preset_modified());
        assert_eq!(cfg.presets.len(), 1);
        assert!(!cfg.apply_preset("missing"));
    }

    #[test]
    fn presets_survive_the_settings_file_and_another_language() {
        let mut cfg = config();
        cfg.save_preset("A");
        for screen in &mut cfg.screens {
            if let Some(key) = &screen.name_key {
                screen.name = ScreenNames::get_in(key, AppLanguage::Cs);
            }
        }
        ConfigService::normalize(&mut cfg);
        assert!(!cfg.is_active_preset_modified());

        let json = serde_json::to_string(&cfg).unwrap();
        let mut loaded: AppConfig = serde_json::from_str(&json).unwrap();
        ConfigService::normalize(&mut loaded);
        assert_eq!(loaded.presets.len(), 1);
        assert!(!loaded.is_active_preset_modified());
    }

    #[test]
    fn names_are_unique_and_the_active_preset_can_be_renamed_and_deleted() {
        let mut cfg = config();
        cfg.save_preset("A");
        cfg.save_preset("B");
        assert!(!cfg.save_preset("  "));
        assert!(!cfg.rename_active_preset("a"));
        assert!(cfg.rename_active_preset("b"));
        assert_eq!(cfg.active_preset.as_deref(), Some("b"));
        cfg.delete_active_preset();
        assert_eq!(cfg.active_preset, None);
        assert_eq!(cfg.presets.len(), 1);
        for i in 1..AppConfig::MAX_PRESETS {
            assert!(cfg.save_preset(&format!("P{i}")));
        }
        assert!(!cfg.save_preset("one too many"));
    }

    #[test]
    fn import_keeps_own_presets_and_export_leaves_them_out() {
        let mut own = config();
        own.save_preset("Mine");
        own.start_with_windows = true;
        own.app_theme = PillTheme::Light;
        assert!(own.without_presets().presets.is_empty());

        let mut file = config();
        file.save_preset("mine");
        file.save_preset("Theirs");
        let merged = file.adopt_import(&own);
        let names: Vec<&str> = merged.presets.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["Mine", "Theirs"]);
        assert_eq!(merged.active_preset, None);
        assert!(merged.start_with_windows);
        assert_eq!(merged.app_theme, PillTheme::Light);

        let mut switched = own.clone();
        switched.app_theme = PillTheme::DarkSteel;
        assert!(!switched.is_active_preset_modified());
        switched.apply_preset("Mine");
        assert_eq!(switched.app_theme, PillTheme::DarkSteel);
    }

    #[test]
    fn preset_limit_text_has_room_for_the_number() {
        let text = Localizer::format("Preset_Limit", &[&AppConfig::MAX_PRESETS.to_string()]);
        assert!(text.contains("30"));
    }
}
