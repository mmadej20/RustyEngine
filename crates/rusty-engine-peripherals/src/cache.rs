use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rusty_engine_core::peripherals::{
    BatteryState, ConnectionKind, DeviceStatus, MouseDpiState, PeripheralKind, PeripheralState,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedDeviceEntry {
    pub id: String,
    pub default_name: String,
    pub kind: PeripheralKind,
    pub connection: ConnectionKind,
    pub percent: Option<u8>,
    pub raw_percent: Option<u8>,
    pub dpi_x: Option<u32>,
    pub dpi_y: Option<u32>,
    pub dpi_stage: Option<u8>,
    pub polling_rate_hz: Option<u16>,
    pub updated_at: DateTime<Utc>,
}

/// Two-level (RAM + disk) cache for wireless peripheral battery & DPI.
/// Prevents sleeping mice (e.g. Incott G23 V2 Pro on 2.4GHz/8K dongle) from flashing 0% or ??%.
pub struct PeripheralCache {
    path: PathBuf,
    entries: HashMap<String, CachedDeviceEntry>,
    dirty: bool,
    last_flush: Instant,
}

impl PeripheralCache {
    pub fn load(path: PathBuf) -> Self {
        let entries = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<HashMap<String, CachedDeviceEntry>>(&s).ok())
            .unwrap_or_default();

        Self {
            path,
            entries,
            dirty: false,
            last_flush: Instant::now(),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, id: &str) -> Option<&CachedDeviceEntry> {
        self.entries.get(id)
    }

    /// Records a fresh reading (only updates cached fields when they carry valid live data).
    pub fn record_live(&mut self, state: &PeripheralState) {
        let existing = self.entries.get(&state.id).cloned();

        let new_percent = state
            .battery
            .as_ref()
            .filter(|b| !b.is_cached)
            .and_then(|b| b.effective_percent())
            .or_else(|| existing.as_ref().and_then(|e| e.percent));

        let new_raw = state
            .battery
            .as_ref()
            .filter(|b| !b.is_cached)
            .and_then(|b| b.raw_percent)
            .or_else(|| existing.as_ref().and_then(|e| e.raw_percent));

        let (dpi_x, dpi_y, dpi_stage, polling_rate_hz) = match &state.dpi {
            Some(d) => (
                Some(d.dpi_x),
                d.dpi_y,
                d.stage,
                d.polling_rate_hz
                    .or_else(|| existing.as_ref().and_then(|e| e.polling_rate_hz)),
            ),
            None => (
                existing.as_ref().and_then(|e| e.dpi_x),
                existing.as_ref().and_then(|e| e.dpi_y),
                existing.as_ref().and_then(|e| e.dpi_stage),
                existing.as_ref().and_then(|e| e.polling_rate_hz),
            ),
        };

        let changed = match &existing {
            Some(prev) => {
                prev.percent != new_percent
                    || prev.dpi_x != dpi_x
                    || prev.polling_rate_hz != polling_rate_hz
            }
            None => new_percent.is_some() || dpi_x.is_some(),
        };

        if new_percent.is_some() || dpi_x.is_some() {
            self.entries.insert(
                state.id.clone(),
                CachedDeviceEntry {
                    id: state.id.clone(),
                    default_name: state.default_name.clone(),
                    kind: state.kind,
                    connection: state.connection,
                    percent: new_percent,
                    raw_percent: new_raw,
                    dpi_x,
                    dpi_y,
                    dpi_stage,
                    polling_rate_hz,
                    updated_at: Utc::now(),
                },
            );
            if changed {
                self.dirty = true;
            }
        }
    }

    /// Hydrates a sleeping/temporarily-unresponsive device with its last known cached battery & DPI
    /// instead of emitting 0% or missing values.
    pub fn hydrate_asleep(&self, state: &mut PeripheralState) {
        let Some(entry) = self.entries.get(&state.id) else {
            return;
        };

        let needs_battery = state
            .battery
            .as_ref()
            .and_then(|b| b.effective_percent())
            .is_none();

        if needs_battery && let Some(pct) = entry.percent {
            state.battery = Some(BatteryState {
                percent: Some(pct),
                raw_percent: entry.raw_percent,
                is_charging: false,
                is_full: false,
                is_cached: true,
                parts: Vec::new(),
            });
            if state.status == DeviceStatus::Offline {
                state.status = DeviceStatus::Asleep;
            }
        }

        if state.dpi.is_none()
            && let Some(dpi_x) = entry.dpi_x
        {
            state.dpi = Some(MouseDpiState {
                dpi_x,
                dpi_y: entry.dpi_y,
                stage: entry.dpi_stage,
                polling_rate_hz: entry.polling_rate_hz,
                changed_at_ms: 0,
            });
        }
    }

    pub fn flush_if_needed(&mut self) {
        if self.dirty && self.last_flush.elapsed() >= Duration::from_secs(30) {
            let _ = self.flush();
        }
    }

    pub fn flush(&mut self) -> std::io::Result<()> {
        if !self.dirty {
            return Ok(());
        }
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(&self.entries)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(&tmp, &self.path)?;
        self.dirty = false;
        self.last_flush = Instant::now();
        Ok(())
    }
}
