use std::ffi::{CStr, c_char, c_int, c_uint, c_ulonglong, c_void};

use libloading::Library;

#[derive(Debug, Clone)]
pub struct NvidiaGpuReading {
    pub name: String,
    pub load_percent: Option<f32>,
    pub temp_c: Option<f32>,
    pub vram_used_mb: Option<f32>,
    pub vram_total_mb: Option<f32>,
    pub vram_percent: Option<f32>,
    pub power_watts: Option<f32>,
    pub fan_percent: Option<f32>,
}

#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: c_uint,
    memory: c_uint,
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

type NvmlDevice = *mut c_void;
type NvmlReturn = c_int;
const NVML_SUCCESS: NvmlReturn = 0;
const NVML_TEMPERATURE_GPU: c_uint = 0;

/// Dynamically loads NVIDIA's `nvml.dll` (or `libnvidia-ml.so.1` on Linux) with zero link-time dependency.
/// Works without administrator privileges and supports RTX 5060 Ti 16GB (Blackwell) out of the box.
pub struct NvmlReader {
    lib: Library,
    initialized: bool,
}

impl NvmlReader {
    pub fn try_new() -> Option<Self> {
        let candidates: &[&str] = if cfg!(windows) {
            &[
                "nvml.dll",
                r"C:\Windows\System32\nvml.dll",
                r"C:\Program Files\NVIDIA Corporation\NVSMI\nvml.dll",
            ]
        } else {
            &["libnvidia-ml.so.1", "libnvidia-ml.so"]
        };

        for path in candidates {
            if let Ok(lib) = unsafe { Library::new(path) } {
                let init_ok = unsafe {
                    lib.get::<unsafe extern "C" fn() -> NvmlReturn>(b"nvmlInit_v2\0")
                        .ok()
                        .is_some_and(|f| f() == NVML_SUCCESS)
                };
                if init_ok {
                    return Some(Self {
                        lib,
                        initialized: true,
                    });
                }
            }
        }
        None
    }

    pub fn read_all(&self) -> Vec<NvidiaGpuReading> {
        if !self.initialized {
            return Vec::new();
        }
        let mut out = Vec::new();
        unsafe {
            let Ok(get_count) = self
                .lib
                .get::<unsafe extern "C" fn(*mut c_uint) -> NvmlReturn>(b"nvmlDeviceGetCount_v2\0")
            else {
                return out;
            };
            let Ok(get_handle) =
                self.lib
                    .get::<unsafe extern "C" fn(c_uint, *mut NvmlDevice) -> NvmlReturn>(
                        b"nvmlDeviceGetHandleByIndex_v2\0",
                    )
            else {
                return out;
            };
            let get_name = self
                .lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_char, c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetName\0",
                )
                .ok();
            let get_util = self
                .lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut NvmlUtilization) -> NvmlReturn>(
                    b"nvmlDeviceGetUtilizationRates\0",
                )
                .ok();
            let get_temp = self
                .lib
                .get::<unsafe extern "C" fn(NvmlDevice, c_uint, *mut c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetTemperature\0",
                )
                .ok();
            let get_mem = self
                .lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut NvmlMemory) -> NvmlReturn>(
                    b"nvmlDeviceGetMemoryInfo\0",
                )
                .ok();
            let get_power = self
                .lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetPowerUsage\0",
                )
                .ok();
            let get_fan = self
                .lib
                .get::<unsafe extern "C" fn(NvmlDevice, *mut c_uint) -> NvmlReturn>(
                    b"nvmlDeviceGetFanSpeed\0",
                )
                .ok();

            let mut count = 0u32;
            if get_count(&mut count) != NVML_SUCCESS {
                return out;
            }

            for idx in 0..count {
                let mut dev: NvmlDevice = std::ptr::null_mut();
                if get_handle(idx, &mut dev) != NVML_SUCCESS || dev.is_null() {
                    continue;
                }

                let name = if let Some(f) = &get_name {
                    let mut buf = [0u8; 96];
                    if f(dev, buf.as_mut_ptr().cast(), buf.len() as u32) == NVML_SUCCESS {
                        CStr::from_ptr(buf.as_ptr().cast())
                            .to_string_lossy()
                            .trim()
                            .to_string()
                    } else {
                        format!("NVIDIA GPU #{idx}")
                    }
                } else {
                    format!("NVIDIA GPU #{idx}")
                };

                let load_percent = get_util.as_ref().and_then(|f| {
                    let mut u = NvmlUtilization::default();
                    (f(dev, &mut u) == NVML_SUCCESS).then_some(u.gpu as f32)
                });

                // Filter out Blackwell 0xFF00 / 255C lock values (>= 250C)
                let temp_c = get_temp.as_ref().and_then(|f| {
                    let mut t = 0u32;
                    (f(dev, NVML_TEMPERATURE_GPU, &mut t) == NVML_SUCCESS && t > 0 && t < 250)
                        .then_some(t as f32)
                });

                let (vram_used_mb, vram_total_mb, vram_percent) = if let Some(f) = &get_mem {
                    let mut m = NvmlMemory::default();
                    if f(dev, &mut m) == NVML_SUCCESS && m.total > 0 {
                        let used = (m.used as f64 / (1024.0 * 1024.0)) as f32;
                        let total = (m.total as f64 / (1024.0 * 1024.0)) as f32;
                        let pct =
                            ((m.used as f64 / m.total as f64) * 100.0).clamp(0.0, 100.0) as f32;
                        (Some(used), Some(total), Some(pct))
                    } else {
                        (None, None, None)
                    }
                } else {
                    (None, None, None)
                };

                let power_watts = get_power.as_ref().and_then(|f| {
                    let mut mw = 0u32;
                    (f(dev, &mut mw) == NVML_SUCCESS).then_some(mw as f32 / 1000.0)
                });

                let fan_percent = get_fan.as_ref().and_then(|f| {
                    let mut pct = 0u32;
                    (f(dev, &mut pct) == NVML_SUCCESS && pct <= 100).then_some(pct as f32)
                });

                out.push(NvidiaGpuReading {
                    name,
                    load_percent,
                    temp_c,
                    vram_used_mb,
                    vram_total_mb,
                    vram_percent,
                    power_watts,
                    fan_percent,
                });
            }
        }
        out
    }
}

impl Drop for NvmlReader {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                if let Ok(shutdown) = self
                    .lib
                    .get::<unsafe extern "C" fn() -> NvmlReturn>(b"nvmlShutdown\0")
                {
                    let _ = shutdown();
                }
            }
        }
    }
}
