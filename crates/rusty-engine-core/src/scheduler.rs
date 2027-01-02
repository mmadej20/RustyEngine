use std::collections::HashSet;
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};

use crate::gamesense::GameSenseClientApi;
use crate::hardware::{MetricFormatter, MetricHistoryStore};
use crate::models::{
    AlertKind, AlertStatus, AppConfig, HardwareSnapshot, LayoutTemplate, MetricType,
    OledDeviceSpec, OledRenderMode, ScreenConfig,
};
use crate::rendering::{OledRenderer, PixelCanvas};

pub trait SnapshotProvider: Send + Sync {
    fn capture_snapshot(&self, config: &AppConfig) -> HardwareSnapshot;
}

#[derive(Debug, Clone)]
pub struct RenderedFrame {
    pub canvas: PixelCanvas,
    pub device_spec: OledDeviceSpec,
    pub active_screen: Option<ScreenConfig>,
    pub active_screen_index: usize,
    pub enabled_screen_count: usize,
    pub seconds_remaining: f64,
    pub snapshot: HardwareSnapshot,
    pub alert: AlertStatus,
    pub is_paused: bool,
    pub sent_to_device: bool,
}

struct SchedulerState {
    config: AppConfig,
    current_screen_index: usize,
    screen_started_utc: DateTime<Utc>,
    last_shift_utc: DateTime<Utc>,
    shift_step: usize,
    alert_flash_phase: bool,
    is_paused: bool,
    last_live_snapshot: Option<HardwareSnapshot>,
    frozen_snapshot: Option<HardwareSnapshot>,
    pinned_screen_id: Option<String>,
    test_alert_until_utc: Option<DateTime<Utc>>,
}

pub struct ScreenSchedulerService<P: SnapshotProvider, G: GameSenseClientApi> {
    provider: P,
    gamesense: G,
    renderer: OledRenderer,
    history: MetricHistoryStore,
    state: Mutex<SchedulerState>,
}

impl<P: SnapshotProvider, G: GameSenseClientApi> ScreenSchedulerService<P, G> {
    const PIXEL_SHIFT_PATTERN: [(i32, i32); 6] = [(0, 0), (1, 0), (1, 1), (0, 1), (-1, 0), (0, -1)];

    pub fn new(provider: P, gamesense: G, initial_config: AppConfig) -> Self {
        let now = Utc::now();
        Self {
            provider,
            gamesense,
            renderer: OledRenderer,
            history: MetricHistoryStore::new(128),
            state: Mutex::new(SchedulerState {
                config: initial_config,
                current_screen_index: 0,
                screen_started_utc: now,
                last_shift_utc: now,
                shift_step: 0,
                alert_flash_phase: false,
                is_paused: false,
                last_live_snapshot: None,
                frozen_snapshot: None,
                pinned_screen_id: None,
                test_alert_until_utc: None,
            }),
        }
    }

    pub fn gamesense(&self) -> &G {
        &self.gamesense
    }

    pub fn provider(&self) -> &P {
        &self.provider
    }

    pub fn update_config(&self, config: AppConfig) {
        if let Ok(mut s) = self.state.lock() {
            // Samples are stored in display units, so old ones would bend the graph.
            if s.config.temperature_unit != config.temperature_unit
                || s.config.network_speed_unit != config.network_speed_unit
            {
                self.history.clear();
            }
            s.config = config;
        }
    }

    pub fn is_paused(&self) -> bool {
        self.state.lock().map(|s| s.is_paused).unwrap_or(false)
    }

    pub fn set_paused(&self, paused: bool) {
        if let Ok(mut s) = self.state.lock() {
            s.is_paused = paused;
            if !paused {
                s.screen_started_utc = Utc::now();
            }
        }
    }

    pub fn toggle_pause(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.is_paused = !s.is_paused;
            if !s.is_paused {
                s.screen_started_utc = Utc::now();
            }
        }
    }

    pub fn pin_screen(&self, screen_id: Option<String>) {
        if let Ok(mut s) = self.state.lock() {
            // After unpinning, the rotation goes on from the pinned screen.
            if let Some(idx) = screen_id.as_deref().and_then(|id| {
                let mut enabled =
                    (s.config.screens.iter()).filter(|sc| s.config.is_in_rotation(sc));
                enabled.position(|sc| sc.id == id)
            }) {
                s.current_screen_index = idx;
            }
            s.pinned_screen_id = screen_id;
            s.screen_started_utc = Utc::now();
        }
    }

    pub fn next_screen(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.pinned_screen_id = None;
            let count = (s.config.screens.iter())
                .filter(|sc| s.config.is_in_rotation(sc))
                .count();
            if count > 0 {
                s.current_screen_index = (s.current_screen_index + 1) % count;
                s.screen_started_utc = Utc::now();
            }
        }
    }

    pub fn previous_screen(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.pinned_screen_id = None;
            let count = (s.config.screens.iter())
                .filter(|sc| s.config.is_in_rotation(sc))
                .count();
            if count > 0 {
                s.current_screen_index = (s.current_screen_index + count - 1) % count;
                s.screen_started_utc = Utc::now();
            }
        }
    }

    pub fn trigger_test_alert(&self, duration: Duration) {
        if let Ok(mut s) = self.state.lock() {
            s.test_alert_until_utc = Some(Utc::now() + duration);
        }
    }

    pub fn step_once(&self, utc_now: DateTime<Utc>) -> RenderedFrame {
        let cfg = {
            let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            s.config.clone()
        };

        let snapshot = self.provider.capture_snapshot(&cfg);

        let (displayed, record_history) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if s.is_paused {
                let fallback = s
                    .last_live_snapshot
                    .clone()
                    .unwrap_or_else(|| snapshot.clone());
                let frozen = s.frozen_snapshot.get_or_insert(fallback).clone();
                (frozen, false)
            } else {
                s.frozen_snapshot = None;
                s.last_live_snapshot = Some(snapshot.clone());
                (snapshot.clone(), true)
            }
        };

        if record_history {
            self.record_history_samples(&snapshot, &cfg);
        }

        let (
            active_screen,
            active_idx,
            enabled_count,
            seconds_remaining,
            is_paused,
            shift,
            flash_phase,
            is_test_alert,
        ) = {
            let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let is_paused = s.is_paused;
            let enabled: Vec<ScreenConfig> = cfg
                .screens
                .iter()
                .filter(|sc| cfg.is_in_rotation(sc))
                .cloned()
                .collect();
            let enabled_count = enabled.len();

            let (active_screen, active_idx, seconds_remaining) = if enabled_count == 0 {
                (cfg.screens.first().cloned(), 0, 0.0)
            } else if let Some(pinned_id) = &s.pinned_screen_id
                && let Some(pinned) = cfg.screens.iter().find(|sc| &sc.id == pinned_id).cloned()
            {
                let idx = enabled
                    .iter()
                    .position(|sc| sc.id == pinned.id)
                    .unwrap_or(0);
                let dur = f64::from(Self::effective_duration_seconds(&cfg, &pinned));
                (Some(pinned), idx, dur)
            } else {
                if s.current_screen_index >= enabled_count {
                    s.current_screen_index = 0;
                }
                let mut current = enabled[s.current_screen_index].clone();
                let mut dur = f64::from(Self::effective_duration_seconds(&cfg, &current));
                let mut elapsed =
                    (utc_now - s.screen_started_utc).num_milliseconds() as f64 / 1000.0;

                if !is_paused && enabled_count > 1 && elapsed >= dur {
                    s.current_screen_index = (s.current_screen_index + 1) % enabled_count;
                    current = enabled[s.current_screen_index].clone();
                    s.screen_started_utc = utc_now;
                    dur = f64::from(Self::effective_duration_seconds(&cfg, &current));
                    elapsed = 0.0;
                }
                (
                    Some(current),
                    s.current_screen_index,
                    (dur - elapsed).max(0.0),
                )
            };

            let active_screen = if cfg.peripherals.enabled {
                active_screen
            } else {
                active_screen.map(ScreenConfig::without_peripherals)
            };
            let shift = Self::compute_pixel_shift(&mut s, &cfg, utc_now);
            s.alert_flash_phase = !s.alert_flash_phase;
            let flash_phase = s.alert_flash_phase;
            let is_test = s.test_alert_until_utc.is_some_and(|until| utc_now < until);
            (
                active_screen,
                active_idx,
                enabled_count,
                seconds_remaining,
                is_paused,
                shift,
                flash_phase,
                is_test,
            )
        };

        let device_spec = OledDeviceSpec::from_profile(cfg.device_profile);
        let alert = if is_test_alert {
            let thr = cfg.temperature_alert.cpu_temp_threshold_c;
            AlertStatus {
                is_active: true,
                title: AlertKind::Test.title(),
                detail: format!("CPU {:.0}C (>{thr:.0}C)", thr + 5.0),
                current_temp_c: thr + 5.0,
                threshold_c: thr,
                kind: AlertKind::Test,
            }
        } else {
            let temp_alert = snapshot.evaluate_temperature_alert(&cfg.temperature_alert);
            if temp_alert.is_active {
                temp_alert
            } else {
                snapshot.evaluate_battery_alert(&cfg.battery_alert)
            }
        };

        let fallback_screen = ScreenConfig {
            id: String::new(),
            name: String::new(),
            name_key: None,
            enabled: true,
            duration_seconds: 5,
            layout: LayoutTemplate::TwoLines,
            show_icons: true,
            show_dividers: true,
            invert_colors: false,
            slots: Vec::new(),
        };
        let screen_ref = active_screen.as_ref().unwrap_or(&fallback_screen);

        let mut canvas = self.renderer.render_screen(
            screen_ref,
            &displayed,
            &self.history,
            &cfg,
            device_spec,
            &alert,
            flash_phase,
            shift.0,
            shift.1,
        );

        let sent = if cfg.render_mode == OledRenderMode::TextFallback {
            let (line1, line2) = self
                .renderer
                .render_text_fallback(screen_ref, &displayed, &cfg, &alert);
            canvas = self
                .renderer
                .render_text_preview(device_spec, &line1, &line2);
            self.gamesense.send_text_frame(device_spec, &line1, &line2)
        } else {
            let packed = canvas.to_gamesense_bytes();
            self.gamesense.send_bitmap_frame(device_spec, &packed)
        };

        if !sent {
            self.gamesense.send_heartbeat();
        }

        RenderedFrame {
            canvas,
            device_spec,
            active_screen,
            active_screen_index: active_idx,
            enabled_screen_count: enabled_count,
            seconds_remaining,
            snapshot,
            alert,
            is_paused,
            sent_to_device: sent,
        }
    }

    /// Adds one sample per metric and tick, no matter how many slots show the metric.
    fn record_history_samples(&self, snapshot: &HardwareSnapshot, config: &AppConfig) {
        let mut recorded = HashSet::new();
        for metric in [
            MetricType::CpuLoad,
            MetricType::CpuTemp,
            MetricType::GpuLoad,
            MetricType::GpuTemp,
            MetricType::RamPercent,
            MetricType::NetworkDownload,
            MetricType::NetworkUpload,
            MetricType::HeadsetBattery,
            MetricType::MouseBattery,
        ] {
            self.record_metric(snapshot, metric, None, config, &mut recorded);
        }

        for screen in &config.screens {
            for slot in &screen.slots {
                if slot.primary_metric != MetricType::None {
                    self.record_metric(
                        snapshot,
                        slot.primary_metric,
                        slot.custom_sensor_id.as_deref(),
                        config,
                        &mut recorded,
                    );
                }
                if slot.secondary_metric != MetricType::None {
                    self.record_metric(
                        snapshot,
                        slot.secondary_metric,
                        slot.custom_sensor_id.as_deref(),
                        config,
                        &mut recorded,
                    );
                }
            }
        }
    }

    fn record_metric(
        &self,
        snapshot: &HardwareSnapshot,
        metric: MetricType,
        custom_id: Option<&str>,
        config: &AppConfig,
        recorded: &mut HashSet<String>,
    ) {
        let key = MetricFormatter::history_key(metric, custom_id);
        if recorded.contains(&key) {
            return;
        }
        let resolved = MetricFormatter::resolve(snapshot, metric, config, custom_id, 0, false);
        if let Some(val) = resolved.numeric_value {
            self.history.add_sample(&key, val);
        }
        recorded.insert(key);
    }

    /// Recorded graph values of a metric, oldest first.
    pub fn history_samples(&self, metric: MetricType, custom_id: Option<&str>) -> Vec<f64> {
        self.history
            .get_samples(&MetricFormatter::history_key(metric, custom_id))
    }

    fn effective_duration_seconds(config: &AppConfig, screen: &ScreenConfig) -> u32 {
        if config.use_global_screen_duration {
            config.global_screen_duration_seconds.clamp(1, 300)
        } else {
            screen.duration_seconds.clamp(1, 300)
        }
    }

    fn compute_pixel_shift(
        state: &mut SchedulerState,
        config: &AppConfig,
        utc_now: DateTime<Utc>,
    ) -> (i32, i32) {
        if !config.enable_pixel_shift {
            return (0, 0);
        }
        let elapsed_mins = (utc_now - state.last_shift_utc).num_seconds() as f64 / 60.0;
        if elapsed_mins >= f64::from(config.pixel_shift_interval_minutes) {
            state.last_shift_utc = utc_now;
            state.shift_step = (state.shift_step + 1) % Self::PIXEL_SHIFT_PATTERN.len();
        }
        Self::PIXEL_SHIFT_PATTERN[state.shift_step]
    }
}
