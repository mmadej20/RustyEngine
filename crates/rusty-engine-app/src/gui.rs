//! On-demand `egui` / `eframe` desktop editor for RustyEngine.
//! Created only when the user opens the window and destroyed when minimized to System Tray,
//! keeping background memory usage at ~5–13 MB RAM.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Duration as ChronoDuration;
use eframe::egui::{self, Color32, ColorImage, RichText, TextureHandle, TextureOptions};
use rusty_engine_core::config::{ConfigPresets, ConfigService};
use rusty_engine_core::gamesense::{GameSenseClient, GameSenseClientApi, GameSenseConnectionState};
use rusty_engine_core::localization::{AppLanguage, Localizer};
use rusty_engine_core::models::{
    AppConfig, LayoutTemplate, MetricCatalog, MetricType, NetworkSpeedUnit, OledDeviceSpec,
    OledRenderMode, PillOrientation, PillTheme, ScreenConfig, SparklineStyle, TemperatureUnit,
    WidgetSlotConfig, localize_screen_names,
};
use rusty_engine_core::peripherals::{DeviceStatus, PeripheralState};
use rusty_engine_core::scheduler::{RenderedFrame, ScreenSchedulerService};
use rusty_engine_peripherals::PeripheralManager;
use rusty_engine_telemetry::TelemetryService;

use crate::pill_renderer::PillRenderer;
use crate::windows_sys;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Screens,
    PillWidget,
    Peripherals,
    Alerts,
    Sensors,
    Settings,
}

pub struct SharedAppState {
    pub config_service: ConfigService,
    pub config: Arc<Mutex<AppConfig>>,
    pub peripherals: Arc<Mutex<Vec<PeripheralState>>>,
    pub peripheral_manager: Arc<PeripheralManager>,
    pub scheduler: Arc<ScreenSchedulerService<TelemetryService, GameSenseClient>>,
    pub last_frame: Arc<Mutex<Option<RenderedFrame>>>,
    pub quit_requested: Arc<AtomicBool>,
}

pub fn run_editor_window(shared: Arc<SharedAppState>) {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("RustyEngine")
            .with_inner_size([1040.0, 680.0])
            .with_min_inner_size([840.0, 560.0]),
        ..Default::default()
    };

    let app = RustyEditorApp::new(shared);
    let _ = eframe::run_native(
        "RustyEngine",
        options,
        Box::new(move |cc| {
            apply_steelseries_dark_theme(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    );

    // Reclaim GPU / UI working set after closing editor back to tray
    windows_sys::trim_working_set();
}

struct RustyEditorApp {
    shared: Arc<SharedAppState>,
    tab: ActiveTab,
    selected_screen_idx: usize,
    sensor_filter: String,
    oled_texture: Option<TextureHandle>,
    pill_texture: Option<TextureHandle>,
    pill_renderer: PillRenderer,
    status_toast: Option<String>,
    is_admin: bool,
    pawnio_installed: bool,
    pawnio_bundled: bool,
}

impl RustyEditorApp {
    fn new(shared: Arc<SharedAppState>) -> Self {
        Self {
            shared,
            tab: ActiveTab::Screens,
            selected_screen_idx: 0,
            sensor_filter: String::new(),
            oled_texture: None,
            pill_texture: None,
            pill_renderer: PillRenderer::new(),
            status_toast: None,
            is_admin: windows_sys::is_running_as_administrator(),
            pawnio_installed: TelemetryService::is_pawnio_installed(),
            pawnio_bundled: windows_sys::is_pawnio_bundled(),
        }
    }

    fn save_config(&self, cfg: &AppConfig) {
        self.shared.scheduler.update_config(cfg.clone());
        let _ = self.shared.config_service.save(cfg);
    }
}

impl eframe::App for RustyEditorApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if self.shared.quit_requested.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        ctx.request_repaint_after(std::time::Duration::from_millis(500));

        let mut cfg = self
            .shared
            .config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut cfg_dirty = false;

        let last_frame = self
            .shared
            .last_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let peripherals = self
            .shared
            .peripherals
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        // Top bar: brand, GameSense status, live OLED preview & playback controls
        egui::TopBottomPanel::top("top_header").show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("RustyEngine")
                        .size(20.0)
                        .strong()
                        .color(Color32::from_rgb(255, 90, 31)),
                );
                ui.separator();

                let gs = self.shared.scheduler.gamesense().status();
                let (dot_color, label) = match gs.state {
                    GameSenseConnectionState::Connected => (
                        Color32::from_rgb(76, 217, 130),
                        Localizer::get("Connection_Connected"),
                    ),
                    GameSenseConnectionState::Connecting => (
                        Color32::from_rgb(255, 193, 7),
                        Localizer::get("Connection_Connecting"),
                    ),
                    GameSenseConnectionState::Error => (
                        Color32::from_rgb(245, 86, 86),
                        gs.last_error
                            .unwrap_or_else(|| Localizer::get("Connection_Error")),
                    ),
                    GameSenseConnectionState::Disconnected => {
                        (Color32::GRAY, Localizer::get("Connection_Disconnected"))
                    }
                };
                ui.colored_label(dot_color, format!("● {label}"));

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("⏭").clicked() {
                        self.shared.scheduler.next_screen();
                    }
                    let paused = self.shared.scheduler.is_paused();
                    if ui.button(if paused { "▶" } else { "⏸" }).clicked() {
                        self.shared.scheduler.toggle_pause();
                    }
                    if ui.button("⏮").clicked() {
                        self.shared.scheduler.previous_screen();
                    }
                });
            });

            // Optional PawnIO / Administrator banner
            if !self.pawnio_installed || !self.is_admin {
                ui.add_space(4.0);
                egui::Frame::group(ui.style())
                    .fill(Color32::from_rgb(45, 32, 22))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if !self.pawnio_installed {
                                ui.label(Localizer::get("Driver_WarningText"));
                                if self.pawnio_bundled {
                                    if ui.button(Localizer::get("Driver_Install")).clicked() {
                                        let _ = windows_sys::run_pawnio_setup();
                                        self.pawnio_installed =
                                            TelemetryService::is_pawnio_installed();
                                    }
                                } else if ui.button(Localizer::get("Driver_OpenSite")).clicked() {
                                    windows_sys::open_url(windows_sys::PAWNIO_WEBSITE);
                                }
                            } else if !self.is_admin {
                                ui.label(Localizer::get("Admin_WarningText"));
                                if ui.button(Localizer::get("Admin_Restart")).clicked()
                                    && windows_sys::restart_as_administrator()
                                {
                                    self.shared.quit_requested.store(true, Ordering::Relaxed);
                                }
                            }
                        });
                    });
            }

            // Live 1:1 OLED Preview
            if let Some(frame) = &last_frame {
                ui.add_space(6.0);
                let rgba = frame
                    .canvas
                    .to_rgba8([255, 255, 255, 255], [10, 13, 18, 255]);
                let img = ColorImage::from_rgba_unmultiplied(
                    [frame.canvas.width, frame.canvas.height],
                    &rgba,
                );
                let tex = self.oled_texture.get_or_insert_with(|| {
                    ctx.load_texture("oled_preview", img.clone(), TextureOptions::NEAREST)
                });
                tex.set(img, TextureOptions::NEAREST);

                ui.horizontal(|ui| {
                    egui::Frame::group(ui.style())
                        .fill(Color32::BLACK)
                        .stroke(egui::Stroke::new(1.5_f32, Color32::from_rgb(255, 90, 31)))
                        .show(ui, |ui| {
                            let sz = egui::vec2(
                                frame.canvas.width as f32 * 2.5,
                                frame.canvas.height as f32 * 2.5,
                            );
                            ui.image((tex.id(), sz));
                        });
                    ui.vertical(|ui| {
                        let screen_name = frame
                            .active_screen
                            .as_ref()
                            .map(|s| s.name.as_str())
                            .unwrap_or("--");
                        ui.label(RichText::new(screen_name).strong());
                        ui.label(format!(
                            "{} | {:.0}s",
                            frame.device_spec.display_name, frame.seconds_remaining
                        ));
                        if let Some(toast) = &self.status_toast {
                            ui.colored_label(Color32::from_rgb(76, 217, 130), toast);
                        }
                    });
                });
            }

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Screens,
                    Localizer::get("Tab_Screens"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::PillWidget,
                    Localizer::get("Tab_PillWidget"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Peripherals,
                    Localizer::get("Tab_Peripherals"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Alerts,
                    Localizer::get("Tab_Alerts"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Sensors,
                    Localizer::get("Tab_Sensors"),
                );
                ui.selectable_value(
                    &mut self.tab,
                    ActiveTab::Settings,
                    Localizer::get("Tab_Settings"),
                );
            });
            ui.add_space(4.0);
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| match self.tab {
                ActiveTab::Screens => {
                    self.render_screens_tab(ui, &mut cfg, &mut cfg_dirty);
                }
                ActiveTab::PillWidget => {
                    self.render_pill_tab(ctx, ui, &mut cfg, &peripherals, &mut cfg_dirty);
                }
                ActiveTab::Peripherals => {
                    self.render_peripherals_tab(ui, &mut cfg, &peripherals, &mut cfg_dirty);
                }
                ActiveTab::Alerts => {
                    self.render_alerts_tab(ui, &mut cfg, &last_frame, &mut cfg_dirty);
                }
                ActiveTab::Sensors => {
                    self.render_sensors_tab(ui, &last_frame);
                }
                ActiveTab::Settings => {
                    self.render_settings_tab(ui, &mut cfg, &last_frame, &mut cfg_dirty);
                }
            });
        });

        if cfg_dirty {
            ConfigService::normalize(&mut cfg);
            if let Ok(mut guard) = self.shared.config.lock() {
                *guard = cfg.clone();
            }
            self.save_config(&cfg);
        }
    }
}

impl RustyEditorApp {
    fn render_screens_tab(&mut self, ui: &mut egui::Ui, cfg: &mut AppConfig, dirty: &mut bool) {
        ui.horizontal(|ui| {
            if ui.button("+ Add Screen").clicked() {
                cfg.screens.push(ScreenConfig {
                    id: uuid::Uuid::new_v4().simple().to_string(),
                    name: Localizer::get("Screen_New"),
                    name_key: None,
                    enabled: true,
                    duration_seconds: 5,
                    layout: LayoutTemplate::TwoLines,
                    show_icons: true,
                    show_dividers: true,
                    invert_colors: false,
                    slots: vec![WidgetSlotConfig::default(), WidgetSlotConfig::default()],
                });
                self.selected_screen_idx = cfg.screens.len() - 1;
                *dirty = true;
            }
            if ui.button("+ Peripherals Screen").clicked() {
                cfg.screens.push(ConfigPresets::create_peripherals_screen());
                self.selected_screen_idx = cfg.screens.len() - 1;
                *dirty = true;
            }
            if ui.button("Preset: Default").clicked() {
                cfg.screens = ConfigPresets::create_default().screens;
                self.selected_screen_idx = 0;
                *dirty = true;
            }
            if ui.button("Preset: Grid 2x2").clicked() {
                cfg.screens = ConfigPresets::create_telemetry_grid_preset_screens();
                self.selected_screen_idx = 0;
                *dirty = true;
            }
            if ui.button("Export JSON").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .set_file_name("rusty-engine-config.json")
                    .save_file()
                && self.shared.config_service.export_to(cfg, &path).is_ok()
            {
                self.status_toast = Some("Config exported".to_string());
            }
            if ui.button("Import JSON").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("JSON", &["json"])
                    .pick_file()
                && let Ok(imported) = self.shared.config_service.import_from(&path)
            {
                *cfg = imported;
                self.selected_screen_idx = 0;
                *dirty = true;
                self.status_toast = Some("Config imported".to_string());
            }
        });

        ui.separator();
        ui.columns(2, |cols| {
            cols[0].heading("Screens");
            let mut remove_idx = None;
            let mut dup_idx = None;
            for (idx, sc) in cfg.screens.iter_mut().enumerate() {
                cols[0].horizontal(|ui| {
                    if ui.checkbox(&mut sc.enabled, "").changed() {
                        *dirty = true;
                    }
                    if ui
                        .selectable_label(self.selected_screen_idx == idx, &sc.name)
                        .clicked()
                    {
                        self.selected_screen_idx = idx;
                        self.shared.scheduler.select_screen_by_id(&sc.id);
                    }
                    if ui.small_button("Dup").clicked() {
                        dup_idx = Some(idx);
                    }
                    if ui.small_button("X").clicked() {
                        remove_idx = Some(idx);
                    }
                });
            }
            if let Some(i) = dup_idx {
                let cloned = cfg.screens[i].duplicate();
                cfg.screens.insert(i + 1, cloned);
                *dirty = true;
            }
            if let Some(i) = remove_idx
                && cfg.screens.len() > 1
            {
                cfg.screens.remove(i);
                self.selected_screen_idx = self.selected_screen_idx.min(cfg.screens.len() - 1);
                *dirty = true;
            }

            if let Some(screen) = cfg.screens.get_mut(self.selected_screen_idx) {
                cols[1].heading("Screen Editor");
                cols[1].horizontal(|ui| {
                    ui.label("Name:");
                    if ui.text_edit_singleline(&mut screen.name).changed() {
                        screen.name_key = None;
                        *dirty = true;
                    }
                });
                cols[1].horizontal(|ui| {
                    ui.label("Duration (s):");
                    if ui
                        .add(egui::Slider::new(&mut screen.duration_seconds, 1..=60))
                        .changed()
                    {
                        *dirty = true;
                    }
                });
                egui::ComboBox::from_label("Layout")
                    .selected_text(MetricCatalog::layout_display_name(screen.layout))
                    .show_ui(&mut cols[1], |ui| {
                        for layout in [
                            LayoutTemplate::TwoLines,
                            LayoutTemplate::ThreeLines,
                            LayoutTemplate::Grid2x2,
                            LayoutTemplate::ProgressBars,
                            LayoutTemplate::Sparkline,
                            LayoutTemplate::HeroSingle,
                        ] {
                            if ui
                                .selectable_value(
                                    &mut screen.layout,
                                    layout,
                                    MetricCatalog::layout_display_name(layout),
                                )
                                .changed()
                            {
                                *dirty = true;
                            }
                        }
                    });
                cols[1].horizontal(|ui| {
                    if ui.checkbox(&mut screen.show_icons, "Icons").changed() {
                        *dirty = true;
                    }
                    if ui.checkbox(&mut screen.show_dividers, "Dividers").changed() {
                        *dirty = true;
                    }
                    if ui.checkbox(&mut screen.invert_colors, "Invert").changed() {
                        *dirty = true;
                    }
                });

                let req = MetricCatalog::required_slot_count(screen.layout);
                while screen.slots.len() < req {
                    screen.slots.push(WidgetSlotConfig {
                        primary_metric: MetricType::None,
                        ..Default::default()
                    });
                }

                for (s_idx, slot) in screen.slots.iter_mut().take(req).enumerate() {
                    cols[1].separator();
                    cols[1].label(RichText::new(format!("Slot #{}", s_idx + 1)).strong());
                    egui::ComboBox::from_id_salt(("prim", s_idx))
                        .selected_text(MetricCatalog::get(slot.primary_metric).display_name())
                        .show_ui(&mut cols[1], |ui| {
                            for m in MetricCatalog::ALL {
                                if ui
                                    .selectable_value(
                                        &mut slot.primary_metric,
                                        m.metric_type,
                                        m.display_name(),
                                    )
                                    .changed()
                                {
                                    *dirty = true;
                                }
                            }
                        });
                    egui::ComboBox::from_id_salt(("sec", s_idx))
                        .selected_text(MetricCatalog::get(slot.secondary_metric).display_name())
                        .show_ui(&mut cols[1], |ui| {
                            for m in MetricCatalog::ALL {
                                if ui
                                    .selectable_value(
                                        &mut slot.secondary_metric,
                                        m.metric_type,
                                        m.display_name(),
                                    )
                                    .changed()
                                {
                                    *dirty = true;
                                }
                            }
                        });
                    cols[1].horizontal(|ui| {
                        if ui
                            .checkbox(&mut slot.show_progress_bar, "Progress Bar")
                            .changed()
                        {
                            *dirty = true;
                        }
                        if screen.layout == LayoutTemplate::Sparkline {
                            egui::ComboBox::from_id_salt(("spark", s_idx))
                                .selected_text(format!("{:?}", slot.sparkline_style))
                                .show_ui(ui, |ui| {
                                    for st in [
                                        SparklineStyle::FilledArea,
                                        SparklineStyle::Line,
                                        SparklineStyle::Bars,
                                    ] {
                                        if ui
                                            .selectable_value(
                                                &mut slot.sparkline_style,
                                                st,
                                                format!("{st:?}"),
                                            )
                                            .changed()
                                        {
                                            *dirty = true;
                                        }
                                    }
                                });
                        }
                    });
                }
            }
        });
    }

    fn render_pill_tab(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        peripherals: &[PeripheralState],
        dirty: &mut bool,
    ) {
        ui.heading(Localizer::get("Pill_Title"));
        ui.add_space(6.0);

        // Live preview of the Floating Pill Widget directly inside the editor!
        let preview = self.pill_renderer.render(
            peripherals,
            &cfg.pill_widget,
            &cfg.peripherals,
            cfg.battery_alert.default_threshold_percent,
            1.0,
        );
        let img = ColorImage::from_rgba_unmultiplied(
            [preview.width as usize, preview.height as usize],
            &preview.rgba,
        );
        let tex = self.pill_texture.get_or_insert_with(|| {
            ctx.load_texture("pill_preview", img.clone(), TextureOptions::LINEAR)
        });
        tex.set(img, TextureOptions::LINEAR);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label("Live Preview:");
            ui.image((
                tex.id(),
                egui::vec2(preview.width as f32, preview.height as f32),
            ));
        });

        ui.add_space(8.0);
        let p = &mut cfg.pill_widget;
        *dirty |= ui
            .checkbox(&mut p.enabled, Localizer::get("Pill_Enable"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.always_on_top, Localizer::get("Pill_AlwaysOnTop"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.lock_position, Localizer::get("Pill_LockPosition"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.click_through, Localizer::get("Pill_ClickThrough"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.show_dpi, Localizer::get("Pill_ShowDpi"))
            .changed();
        *dirty |= ui
            .checkbox(
                &mut p.show_polling_rate,
                Localizer::get("Pill_ShowPollingRate"),
            )
            .changed();
        *dirty |= ui
            .checkbox(&mut p.hide_offline, Localizer::get("Pill_HideOffline"))
            .changed();
        *dirty |= ui
            .checkbox(&mut p.dim_asleep, Localizer::get("Pill_DimAsleep"))
            .changed();
        *dirty |= ui
            .checkbox(
                &mut p.flash_on_dpi_change,
                Localizer::get("Pill_FlashOnDpi"),
            )
            .changed();

        ui.add_space(6.0);
        *dirty |= ui
            .add(egui::Slider::new(&mut p.opacity, 0.35..=1.0).text(Localizer::get("Pill_Opacity")))
            .changed();
        *dirty |= ui
            .add(egui::Slider::new(&mut p.scale, 0.75..=2.0).text(Localizer::get("Pill_Scale")))
            .changed();

        ui.horizontal(|ui| {
            ui.label(Localizer::get("Pill_Orientation"));
            *dirty |= ui
                .selectable_value(
                    &mut p.orientation,
                    PillOrientation::Horizontal,
                    Localizer::get("Pill_Horizontal"),
                )
                .changed();
            *dirty |= ui
                .selectable_value(
                    &mut p.orientation,
                    PillOrientation::Vertical,
                    Localizer::get("Pill_Vertical"),
                )
                .changed();
        });

        ui.horizontal(|ui| {
            ui.label("Theme:");
            *dirty |= ui
                .selectable_value(&mut p.theme, PillTheme::DarkSteel, "Dark Steel")
                .changed();
            *dirty |= ui
                .selectable_value(&mut p.theme, PillTheme::Light, "Light")
                .changed();
        });

        if ui.button(Localizer::get("Pill_ResetPosition")).clicked() {
            p.pos_x = None;
            p.pos_y = None;
            *dirty = true;
        }
    }

    fn render_peripherals_tab(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        peripherals: &[PeripheralState],
        dirty: &mut bool,
    ) {
        ui.heading(Localizer::get("Peripherals_Title"));
        ui.horizontal(|ui| {
            *dirty |= ui
                .checkbox(&mut cfg.peripherals.enable_hid_24ghz, "USB HID 2.4 GHz")
                .changed();
            *dirty |= ui
                .checkbox(&mut cfg.peripherals.enable_bluetooth, "Bluetooth / BLE")
                .changed();
            *dirty |= ui
                .checkbox(
                    &mut cfg.peripherals.enable_controllers,
                    "Controllers (Xbox/PS/Switch)",
                )
                .changed();
        });
        *dirty |= ui
            .checkbox(
                &mut cfg.peripherals.incott_li_ion_curve,
                Localizer::get("Peripherals_IncottCurve"),
            )
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.peripherals.keep_cached_when_headset_off,
                "Keep cached headset battery when switched off",
            )
            .changed();

        if ui
            .button(Localizer::get("Peripherals_CopyReport"))
            .clicked()
        {
            let report = self.shared.peripheral_manager.generate_diagnostic_report();
            ui.ctx().copy_text(report);
            self.status_toast = Some("Diagnostic report copied to clipboard".to_string());
        }

        ui.separator();
        if peripherals.is_empty() {
            ui.label(Localizer::get("Peripherals_NoneDetected"));
        } else {
            for dev in peripherals {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&dev.default_name).strong());
                        ui.label(format!(
                            "({:?} · {})",
                            dev.kind,
                            dev.connection.display_label()
                        ));
                        let status_text = match dev.status {
                            DeviceStatus::Online => Localizer::get("Peripherals_StatusOnline"),
                            DeviceStatus::Charging => Localizer::get("Peripherals_StatusCharging"),
                            DeviceStatus::Full => Localizer::get("Peripherals_StatusFull"),
                            DeviceStatus::Asleep => Localizer::get("Peripherals_StatusAsleep"),
                            DeviceStatus::Offline => Localizer::get("Peripherals_StatusOffline"),
                        };
                        ui.label(format!("[{status_text}]"));

                        if let Some(pct) = dev.effective_battery_percent() {
                            ui.label(RichText::new(format!("{pct}%")).strong());
                        }
                        if let Some(dpi) = &dev.dpi {
                            ui.label(format!("{} DPI", dpi.dpi_x));
                        }
                    });

                    ui.horizontal(|ui| {
                        let mut hidden = cfg.peripherals.hidden_devices.contains(&dev.id);
                        if ui.checkbox(&mut hidden, "Hide on Pill").changed() {
                            if hidden {
                                cfg.peripherals.hidden_devices.push(dev.id.clone());
                            } else {
                                cfg.peripherals.hidden_devices.retain(|h| h != &dev.id);
                            }
                            *dirty = true;
                        }
                        let alias = cfg
                            .peripherals
                            .device_aliases
                            .entry(dev.id.clone())
                            .or_default();
                        ui.label("Alias:");
                        if ui
                            .add(egui::TextEdit::singleline(alias).desired_width(100.0))
                            .changed()
                        {
                            *dirty = true;
                        }
                    });
                });
            }
        }
    }

    fn render_alerts_tab(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        last_frame: &Option<RenderedFrame>,
        dirty: &mut bool,
    ) {
        ui.heading(Localizer::get("Alerts_Title"));
        *dirty |= ui
            .checkbox(
                &mut cfg.temperature_alert.enabled,
                Localizer::get("Alerts_Enable"),
            )
            .changed();
        *dirty |= ui
            .add(
                egui::Slider::new(
                    &mut cfg.temperature_alert.cpu_temp_threshold_c,
                    40.0..=115.0,
                )
                .text(Localizer::get("Alerts_CpuThreshold")),
            )
            .changed();
        *dirty |= ui
            .add(
                egui::Slider::new(
                    &mut cfg.temperature_alert.gpu_temp_threshold_c,
                    40.0..=115.0,
                )
                .text(Localizer::get("Alerts_GpuThreshold")),
            )
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.temperature_alert.flash_invert,
                Localizer::get("Alerts_Flash"),
            )
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.temperature_alert.override_active_screen,
                Localizer::get("Alerts_Override"),
            )
            .changed();

        if let Some(frame) = last_frame {
            ui.label(format!(
                "CPU: {:?}°C | GPU: {:?}°C",
                frame.snapshot.cpu_temp_c, frame.snapshot.gpu_temp_c
            ));
        }
        if ui.button(Localizer::get("Alerts_Test")).clicked() {
            self.shared
                .scheduler
                .trigger_test_alert(ChronoDuration::seconds(5));
        }

        ui.separator();
        ui.heading(Localizer::get("Alerts_BatterySection"));
        *dirty |= ui
            .checkbox(
                &mut cfg.battery_alert.enabled,
                Localizer::get("Alerts_BatteryEnable"),
            )
            .changed();
        *dirty |= ui
            .add(
                egui::Slider::new(&mut cfg.battery_alert.default_threshold_percent, 5..=40)
                    .text(Localizer::get("Alerts_BatteryThreshold")),
            )
            .changed();
    }

    fn render_sensors_tab(&mut self, ui: &mut egui::Ui, last_frame: &Option<RenderedFrame>) {
        ui.horizontal(|ui| {
            ui.label("Filter:");
            ui.text_edit_singleline(&mut self.sensor_filter);
        });
        ui.separator();
        let needle = self.sensor_filter.to_ascii_lowercase();
        if let Some(frame) = last_frame {
            egui::Grid::new("sensors_grid")
                .striped(true)
                .num_columns(5)
                .show(ui, |ui| {
                    ui.strong("Component");
                    ui.strong("Sensor");
                    ui.strong("Type");
                    ui.strong("Value");
                    ui.strong("Identifier");
                    ui.end_row();
                    for s in &frame.snapshot.all_sensors {
                        if !needle.is_empty()
                            && !s.hardware_name.to_ascii_lowercase().contains(&needle)
                            && !s.sensor_name.to_ascii_lowercase().contains(&needle)
                            && !s.identifier.to_ascii_lowercase().contains(&needle)
                        {
                            continue;
                        }
                        ui.label(&s.hardware_name);
                        ui.label(&s.sensor_name);
                        ui.label(&s.sensor_type);
                        let val_str = s
                            .value
                            .map(|v| format!("{v:.1} {}", s.unit))
                            .unwrap_or_else(|| "--".to_string());
                        ui.label(val_str);
                        if ui.small_button(&s.identifier).clicked() {
                            ui.ctx().copy_text(s.identifier.clone());
                            self.status_toast = Some(format!("Copied {}", s.identifier));
                        }
                        ui.end_row();
                    }
                });
        }
    }

    fn render_settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        cfg: &mut AppConfig,
        last_frame: &Option<RenderedFrame>,
        dirty: &mut bool,
    ) {
        let active_lang = AppLanguage::resolve(cfg.language.as_deref());
        egui::ComboBox::from_label("Language / Język / Мова")
            .selected_text(active_lang.native_name())
            .show_ui(ui, |ui| {
                for lang in AppLanguage::ALL {
                    if ui
                        .selectable_label(active_lang == lang, lang.native_name())
                        .clicked()
                    {
                        cfg.language = Some(lang.code().to_string());
                        Localizer::set_language(lang);
                        localize_screen_names(cfg);
                        *dirty = true;
                    }
                }
            });

        egui::ComboBox::from_label("OLED Device Profile")
            .selected_text(OledDeviceSpec::from_profile(cfg.device_profile).display_name)
            .show_ui(ui, |ui| {
                for spec in OledDeviceSpec::ALL {
                    if ui
                        .selectable_value(&mut cfg.device_profile, spec.profile, spec.display_name)
                        .changed()
                    {
                        *dirty = true;
                    }
                }
            });

        ui.horizontal(|ui| {
            ui.label("Render Mode:");
            *dirty |= ui
                .selectable_value(&mut cfg.render_mode, OledRenderMode::Bitmap, "1-bit Bitmap")
                .changed();
            *dirty |= ui
                .selectable_value(
                    &mut cfg.render_mode,
                    OledRenderMode::TextFallback,
                    "Text Fallback",
                )
                .changed();
        });

        *dirty |= ui
            .add(egui::Slider::new(&mut cfg.refresh_interval_ms, 250..=5000).text("Refresh (ms)"))
            .changed();
        *dirty |= ui
            .checkbox(&mut cfg.enable_pixel_shift, "OLED Pixel Shift (±1 px)")
            .changed();
        *dirty |= ui
            .add(
                egui::Slider::new(&mut cfg.pixel_shift_interval_minutes, 1..=60)
                    .text("Pixel Shift Interval (min)"),
            )
            .changed();

        ui.horizontal(|ui| {
            ui.label("Temperature Unit:");
            *dirty |= ui
                .selectable_value(&mut cfg.temperature_unit, TemperatureUnit::Celsius, "°C")
                .changed();
            *dirty |= ui
                .selectable_value(&mut cfg.temperature_unit, TemperatureUnit::Fahrenheit, "°F")
                .changed();
        });

        ui.horizontal(|ui| {
            ui.label("Network Unit:");
            *dirty |= ui
                .selectable_value(
                    &mut cfg.network_speed_unit,
                    NetworkSpeedUnit::BytesPerSecond,
                    "KB/s & MB/s",
                )
                .changed();
            *dirty |= ui
                .selectable_value(
                    &mut cfg.network_speed_unit,
                    NetworkSpeedUnit::BitsPerSecond,
                    "Kbps & Mbps",
                )
                .changed();
        });

        if let Some(frame) = last_frame {
            egui::ComboBox::from_label("GPU")
                .selected_text(
                    cfg.selected_gpu_name
                        .as_deref()
                        .unwrap_or("Auto (Discrete priority)"),
                )
                .show_ui(ui, |ui| {
                    if ui
                        .selectable_label(cfg.selected_gpu_name.is_none(), "Auto")
                        .clicked()
                    {
                        cfg.selected_gpu_name = None;
                        *dirty = true;
                    }
                    for g in &frame.snapshot.gpu_devices {
                        if ui
                            .selectable_label(cfg.selected_gpu_name.as_deref() == Some(g), g)
                            .clicked()
                        {
                            cfg.selected_gpu_name = Some(g.clone());
                            *dirty = true;
                        }
                    }
                });
        }

        ui.separator();
        if ui
            .checkbox(
                &mut cfg.start_with_windows,
                "Start with Windows (Standard user)",
            )
            .changed()
        {
            if cfg.start_with_windows && cfg.start_with_windows_elevated {
                let _ = windows_sys::set_elevated_startup_enabled(false);
                cfg.start_with_windows_elevated = false;
            }
            windows_sys::set_startup_enabled(cfg.start_with_windows);
            *dirty = true;
        }
        if ui
            .checkbox(
                &mut cfg.start_with_windows_elevated,
                Localizer::get("Settings_StartElevated"),
            )
            .changed()
        {
            match windows_sys::set_elevated_startup_enabled(cfg.start_with_windows_elevated) {
                Ok(()) => {
                    if cfg.start_with_windows_elevated {
                        cfg.start_with_windows = false;
                    }
                    self.status_toast = Some(if cfg.start_with_windows_elevated {
                        "Elevated Task Scheduler autostart enabled".to_string()
                    } else {
                        "Elevated autostart removed".to_string()
                    });
                }
                Err(err) => {
                    cfg.start_with_windows_elevated = windows_sys::is_elevated_startup_enabled();
                    self.status_toast = Some(err);
                }
            }
            *dirty = true;
        }
        *dirty |= ui
            .checkbox(&mut cfg.start_minimized_to_tray, "Start minimized to tray")
            .changed();
        *dirty |= ui
            .checkbox(
                &mut cfg.minimize_to_tray_on_close,
                "Minimize to tray on close (frees GUI RAM)",
            )
            .changed();
    }
}

fn apply_steelseries_dark_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(18, 21, 28);
    visuals.panel_fill = Color32::from_rgb(18, 21, 28);
    visuals.selection.bg_fill = Color32::from_rgb(255, 90, 31);
    visuals.widgets.active.bg_fill = Color32::from_rgb(255, 90, 31);
    ctx.set_visuals(visuals);
}
