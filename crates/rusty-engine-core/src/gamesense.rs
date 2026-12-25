use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::localization::Localizer;
use crate::models::{OledDeviceSpec, OledRenderMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameSenseConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Error,
}

#[derive(Debug, Clone)]
pub struct GameSenseStatus {
    pub state: GameSenseConnectionState,
    pub endpoint_url: Option<String>,
    pub last_error: Option<String>,
}

pub trait GameSenseClientApi: Send + Sync {
    fn status(&self) -> GameSenseStatus;
    fn ensure_connected(&self, device_spec: OledDeviceSpec, render_mode: OledRenderMode) -> bool;
    fn send_bitmap_frame(&self, device_spec: OledDeviceSpec, packed_bytes: &[u8]) -> bool;
    fn send_text_frame(&self, device_spec: OledDeviceSpec, line1: &str, line2: &str) -> bool;
    fn send_heartbeat(&self);
    fn stop_game(&self);
}

struct InnerState {
    state: GameSenseConnectionState,
    base_url: Option<String>,
    last_error: Option<String>,
    bound_device: Option<OledDeviceSpec>,
    bound_mode: Option<OledRenderMode>,
    last_attempt_device: Option<OledDeviceSpec>,
    last_attempt_mode: Option<OledRenderMode>,
    last_heartbeat: Option<Instant>,
    next_reconnect_attempt: Option<Instant>,
}

pub struct GameSenseClient {
    agent: ureq::Agent,
    address_resolver: Box<dyn Fn() -> Option<String> + Send + Sync>,
    frame_counter: AtomicU32,
    inner: Mutex<InnerState>,
}

impl GameSenseClient {
    pub const GAME_NAME: &'static str = "RUSTY_ENGINE";
    pub const GAME_DISPLAY_NAME: &'static str = "RustyEngine";
    pub const BITMAP_EVENT_NAME: &'static str = "OLED_BITMAP_UPDATE";
    pub const TEXT_EVENT_NAME: &'static str = "OLED_TEXT_UPDATE";

    pub fn new() -> Self {
        Self::with_resolver(Box::new(Self::read_address_from_core_props))
    }

    pub fn with_resolver(resolver: Box<dyn Fn() -> Option<String> + Send + Sync>) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(3)))
            .build();
        Self {
            agent: ureq::Agent::new_with_config(config),
            address_resolver: resolver,
            frame_counter: AtomicU32::new(0),
            inner: Mutex::new(InnerState {
                state: GameSenseConnectionState::Disconnected,
                base_url: None,
                last_error: None,
                bound_device: None,
                bound_mode: None,
                last_attempt_device: None,
                last_attempt_mode: None,
                last_heartbeat: None,
                next_reconnect_attempt: None,
            }),
        }
    }

    pub fn read_address_from_core_props() -> Option<String> {
        let program_data = std::env::var("ProgramData")
            .or_else(|_| std::env::var("PROGRAMDATA"))
            .unwrap_or_else(|_| r"C:\ProgramData".to_string());
        let path = PathBuf::from(program_data)
            .join("SteelSeries")
            .join("SteelSeries Engine 3")
            .join("coreProps.json");

        let json_str = fs::read_to_string(path).ok()?;
        let doc: Value = serde_json::from_str(&json_str).ok()?;
        let addr = doc.get("address")?.as_str()?.trim();
        if addr.is_empty() {
            return None;
        }
        if addr.starts_with("http://") || addr.starts_with("https://") {
            Some(addr.trim_end_matches('/').to_string())
        } else {
            Some(format!("http://{}", addr.trim_end_matches('/')))
        }
    }

    fn post_json(&self, url: &str, payload: &Value) -> Result<(), String> {
        match self.agent.post(url).send_json(payload) {
            Ok(resp) if resp.status().is_success() => Ok(()),
            Ok(mut resp) => {
                let code = resp.status().as_u16();
                let body = resp.body_mut().read_to_string().unwrap_or_default();
                Err(Localizer::format(
                    "GameSense_ApiError",
                    &[&format!("{code}: {body}")],
                ))
            }
            Err(err) => Err(Localizer::format(
                "GameSense_NoConnection",
                &[&err.to_string()],
            )),
        }
    }

    fn bind_bitmap_event(&self, base_url: &str, device_spec: OledDeviceSpec) -> Result<(), String> {
        let blank_image = vec![0u8; device_spec.byte_length()];
        let bind = json!({
            "game": Self::GAME_NAME,
            "event": Self::BITMAP_EVENT_NAME,
            "value_optional": true,
            "handlers": [{
                "device-type": device_spec.device_type,
                "zone": "one",
                "mode": "screen",
                "datas": [{
                    "has-text": false,
                    "image-data": blank_image
                }]
            }]
        });
        self.post_json(&format!("{base_url}/bind_game_event"), &bind)
    }

    fn bind_text_event(&self, base_url: &str, device_spec: OledDeviceSpec) -> Result<(), String> {
        let bind = json!({
            "game": Self::GAME_NAME,
            "event": Self::TEXT_EVENT_NAME,
            "value_optional": true,
            "handlers": [{
                "device-type": device_spec.device_type,
                "zone": "one",
                "mode": "screen",
                "datas": [{
                    "lines": [
                        { "has-text": true, "context-frame-key": "line1" },
                        { "has-text": true, "context-frame-key": "line2" }
                    ]
                }]
            }]
        });
        self.post_json(&format!("{base_url}/bind_game_event"), &bind)
    }
}

impl Default for GameSenseClient {
    fn default() -> Self {
        Self::new()
    }
}

impl GameSenseClientApi for GameSenseClient {
    fn status(&self) -> GameSenseStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        GameSenseStatus {
            state: guard.state,
            endpoint_url: guard.base_url.clone(),
            last_error: guard.last_error.clone(),
        }
    }

    fn ensure_connected(&self, device_spec: OledDeviceSpec, render_mode: OledRenderMode) -> bool {
        let now = Instant::now();
        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.state == GameSenseConnectionState::Connected
                && guard.bound_device == Some(device_spec)
                && guard.bound_mode == Some(render_mode)
                && guard.base_url.is_some()
            {
                return true;
            }

            if let Some(next) = guard.next_reconnect_attempt
                && now < next
                && guard.last_attempt_device == Some(device_spec)
                && guard.last_attempt_mode == Some(render_mode)
            {
                return false;
            }

            guard.state = GameSenseConnectionState::Connecting;
            guard.last_error = None;
            guard.last_attempt_device = Some(device_spec);
            guard.last_attempt_mode = Some(render_mode);
        }

        let Some(base_url) = (self.address_resolver)() else {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.state = GameSenseConnectionState::Error;
            guard.last_error = Some(Localizer::get("GameSense_CorePropsMissing"));
            guard.next_reconnect_attempt = Some(Instant::now() + Duration::from_secs(3));
            return false;
        };

        let metadata = json!({
            "game": Self::GAME_NAME,
            "game_display_name": Self::GAME_DISPLAY_NAME,
            "developer": "mmadej20",
            "deinitialize_timer_length_ms": 15000
        });

        if let Err(err) = self.post_json(&format!("{base_url}/game_metadata"), &metadata) {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.base_url = Some(base_url);
            guard.state = GameSenseConnectionState::Error;
            guard.last_error = Some(err);
            guard.next_reconnect_attempt = Some(Instant::now() + Duration::from_secs(3));
            return false;
        }

        let bind_res = match render_mode {
            OledRenderMode::Bitmap => self.bind_bitmap_event(&base_url, device_spec),
            OledRenderMode::TextFallback => self.bind_text_event(&base_url, device_spec),
        };

        if let Err(err) = bind_res {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.base_url = Some(base_url);
            guard.state = GameSenseConnectionState::Error;
            guard.last_error = Some(err);
            guard.next_reconnect_attempt = Some(Instant::now() + Duration::from_secs(3));
            return false;
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.base_url = Some(base_url);
        guard.bound_device = Some(device_spec);
        guard.bound_mode = Some(render_mode);
        guard.last_heartbeat = Some(Instant::now());
        guard.next_reconnect_attempt = None;
        guard.state = GameSenseConnectionState::Connected;
        guard.last_error = None;
        true
    }

    fn send_bitmap_frame(&self, device_spec: OledDeviceSpec, packed_bytes: &[u8]) -> bool {
        if !self.ensure_connected(device_spec, OledRenderMode::Bitmap) {
            return false;
        }

        let base_url = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match &guard.base_url {
                Some(u) => u.clone(),
                None => return false,
            }
        };

        let tick = self.frame_counter.fetch_add(1, Ordering::Relaxed) % 100_000;
        let payload = json!({
            "game": Self::GAME_NAME,
            "event": Self::BITMAP_EVENT_NAME,
            "data": {
                "value": tick,
                "frame": {
                    device_spec.frame_key(): packed_bytes
                }
            }
        });

        match self.post_json(&format!("{base_url}/game_event"), &payload) {
            Ok(()) => {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.last_heartbeat = Some(Instant::now());
                true
            }
            Err(err) => {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.bound_device = None;
                guard.state = GameSenseConnectionState::Error;
                guard.last_error = Some(err);
                guard.next_reconnect_attempt = Some(Instant::now() + Duration::from_secs(2));
                false
            }
        }
    }

    fn send_text_frame(&self, device_spec: OledDeviceSpec, line1: &str, line2: &str) -> bool {
        if !self.ensure_connected(device_spec, OledRenderMode::TextFallback) {
            return false;
        }

        let base_url = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            match &guard.base_url {
                Some(u) => u.clone(),
                None => return false,
            }
        };

        let tick = self.frame_counter.fetch_add(1, Ordering::Relaxed) % 100_000;
        let payload = json!({
            "game": Self::GAME_NAME,
            "event": Self::TEXT_EVENT_NAME,
            "data": {
                "value": tick,
                "frame": {
                    "line1": line1,
                    "line2": line2
                }
            }
        });

        match self.post_json(&format!("{base_url}/game_event"), &payload) {
            Ok(()) => {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.last_heartbeat = Some(Instant::now());
                true
            }
            Err(err) => {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.bound_device = None;
                guard.state = GameSenseConnectionState::Error;
                guard.last_error = Some(err);
                guard.next_reconnect_attempt = Some(Instant::now() + Duration::from_secs(2));
                false
            }
        }
    }

    fn send_heartbeat(&self) {
        let base_url = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.state != GameSenseConnectionState::Connected {
                return;
            }
            if let Some(last) = guard.last_heartbeat
                && last.elapsed() < Duration::from_secs(8)
            {
                return;
            }
            match &guard.base_url {
                Some(u) => u.clone(),
                None => return,
            }
        };

        let payload = json!({ "game": Self::GAME_NAME });
        if self
            .post_json(&format!("{base_url}/game_heartbeat"), &payload)
            .is_ok()
            && let Ok(mut guard) = self.inner.lock()
        {
            guard.last_heartbeat = Some(Instant::now());
        }
    }

    fn stop_game(&self) {
        let base_url = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.base_url.clone()
        };

        if let Some(base_url) = base_url {
            let payload = json!({ "game": Self::GAME_NAME });
            let _ = self.post_json(&format!("{base_url}/stop_game"), &payload);
        }

        if let Ok(mut guard) = self.inner.lock() {
            guard.bound_device = None;
            guard.state = GameSenseConnectionState::Disconnected;
            guard.last_error = None;
        }
    }
}
