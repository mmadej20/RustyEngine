//! Intel Arc / Iris / UHD telemetry through the Intel Graphics Control Library (`ControlLib.dll`),
//! which the Intel graphics driver installs. No admin rights and no link-time dependency.
//!
//! Load and power come from monotonic counters, so they need two samples.

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CounterSample {
    pub time_s: f64,
    pub activity_s: Option<f64>,
    pub gpu_energy_j: Option<f64>,
    pub card_energy_j: Option<f64>,
}

/// Load in percent: busy seconds per elapsed second.
pub fn load_percent(prev: &CounterSample, cur: &CounterSample) -> Option<f32> {
    let rate = rate(prev, cur, prev.activity_s, cur.activity_s)?;
    Some((rate * 100.0).clamp(0.0, 100.0) as f32)
}

/// Average power between two samples. Prefers the whole card; some drivers report that counter
/// as supported but leave it at zero, so fall back to the GPU chip.
pub fn power_watts(prev: &CounterSample, cur: &CounterSample) -> Option<f32> {
    rate(prev, cur, prev.card_energy_j, cur.card_energy_j)
        .filter(|w| *w > 0.0)
        .or_else(|| rate(prev, cur, prev.gpu_energy_j, cur.gpu_energy_j))
        .filter(|w| *w < 1500.0)
        .map(|w| w as f32)
}

fn rate(
    prev: &CounterSample,
    cur: &CounterSample,
    from: Option<f64>,
    to: Option<f64>,
) -> Option<f64> {
    let dt = cur.time_s - prev.time_s;
    let delta = to? - from?;
    (dt >= 0.05 && delta >= 0.0).then_some(delta / dt)
}

#[cfg(windows)]
mod win_impl {
    use std::ffi::{CStr, c_void};
    use std::mem::size_of;

    use libloading::Library;
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

    use super::{CounterSample, load_percent, power_watts};
    use crate::gpu::GpuReading;
    use crate::perf_counters::{GpuMemoryCounter, Luid};

    const DLL_PATH: &str = r"C:\Windows\System32\ControlLib.dll";
    const CTL_RESULT_SUCCESS: u32 = 0;
    const CTL_API_VERSION: u32 = (1 << 16) | 1;
    const INTEL_VENDOR_ID: u32 = 0x8086;
    const UNITS_RPM: i32 = 9;
    const UNITS_PERCENT: i32 = 11;
    const FAN_COUNT: usize = 5;
    const PSU_COUNT: usize = 5;

    type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Default)]
    struct InitArgs {
        size: u32,
        version: u8,
        app_version: u32,
        flags: u32,
        supported_version: u32,
        application_uid: [u32; 4],
    }

    #[repr(C)]
    struct AdapterProperties {
        size: u32,
        version: u8,
        device_id: *mut c_void,
        device_id_size: u32,
        device_type: i32,
        subfunction_flags: u32,
        driver_version: u64,
        firmware_version: [u64; 3],
        pci_vendor_id: u32,
        pci_device_id: u32,
        rev_id: u32,
        eus_per_sub_slice: u32,
        sub_slices_per_slice: u32,
        slices: u32,
        name: [u8; 100],
        adapter_flags: u32,
        frequency: u32,
        pci_subsys_id: u16,
        pci_subsys_vendor_id: u16,
        bus_device_function: [u8; 3],
        xe_cores: u32,
        reserved: [u8; 108],
    }

    /// `supported` stays a byte: a C `bool` written by a driver is not trusted to be 0 or 1.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct TelemetryItem {
        pub supported: u8,
        pub units: i32,
        pub data_type: i32,
        pub bits: u64,
    }

    impl TelemetryItem {
        /// Decodes the C union. All supported targets are little-endian, so narrow values are
        /// the low bytes.
        pub fn value(&self) -> Option<f64> {
            if self.supported == 0 {
                return None;
            }
            let b = self.bits;
            let v = match self.data_type {
                0 => f64::from(b as i8),
                1 => f64::from(b as u8),
                2 => f64::from(b as i16),
                3 => f64::from(b as u16),
                4 => f64::from(b as i32),
                5 => f64::from(b as u32),
                6 => (b as i64) as f64,
                7 => b as f64,
                8 => f64::from(f32::from_bits(b as u32)),
                9 => f64::from_bits(b),
                _ => return None,
            };
            v.is_finite().then_some(v)
        }
    }

    #[repr(C)]
    struct PsuInfo {
        supported: u8,
        psu_type: i32,
        energy: TelemetryItem,
        voltage: TelemetryItem,
    }

    #[repr(C)]
    struct PowerTelemetry {
        size: u32,
        version: u8,
        timestamp: TelemetryItem,
        gpu_energy: TelemetryItem,
        gpu_voltage: TelemetryItem,
        gpu_clock: TelemetryItem,
        gpu_temperature: TelemetryItem,
        global_activity: TelemetryItem,
        render_activity: TelemetryItem,
        media_activity: TelemetryItem,
        gpu_limits: [u8; 5],
        vram_energy: TelemetryItem,
        vram_voltage: TelemetryItem,
        vram_clock: TelemetryItem,
        vram_effective_clock: TelemetryItem,
        vram_read_counter: TelemetryItem,
        vram_write_counter: TelemetryItem,
        vram_temperature: TelemetryItem,
        vram_limits: [u8; 5],
        card_energy: TelemetryItem,
        psu: [PsuInfo; PSU_COUNT],
        fans: [TelemetryItem; FAN_COUNT],
        /// VR temperatures, effective clock, limits in percent and bandwidths.
        rest: [TelemetryItem; 9],
    }

    const _: () = assert!(size_of::<TelemetryItem>() == 24);
    const _: () = assert!(size_of::<PowerTelemetry>() == 1024);
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<AdapterProperties>() == 320);

    type FnInit = unsafe extern "C" fn(*mut InitArgs, *mut Handle) -> u32;
    type FnClose = unsafe extern "C" fn(Handle) -> u32;
    type FnEnumerate = unsafe extern "C" fn(Handle, *mut u32, *mut Handle) -> u32;
    type FnProperties = unsafe extern "C" fn(Handle, *mut AdapterProperties) -> u32;
    type FnTelemetry = unsafe extern "C" fn(Handle, *mut PowerTelemetry) -> u32;

    struct Device {
        handle: Handle,
        name: String,
        luid: Luid,
        vram_total_mb: Option<f32>,
        last: Option<CounterSample>,
    }

    pub struct IgclReader {
        // Kept loaded for as long as the function pointers are used.
        _lib: Library,
        api: Handle,
        close: FnClose,
        telemetry: FnTelemetry,
        devices: Vec<Device>,
    }

    // SAFETY: the handles are opaque driver tokens without thread affinity, and the service
    // serializes every call behind a mutex.
    unsafe impl Send for IgclReader {}

    impl IgclReader {
        /// Returns `None` when there is no Intel graphics driver or no Intel GPU.
        pub fn try_new() -> Option<Self> {
            // SAFETY: loaded from an absolute System32 path, and every symbol has the signature
            // and structure layout of Intel's `igcl_api.h` (sizes are asserted above).
            unsafe {
                let lib = Library::new(DLL_PATH).ok()?;
                let init = *lib.get::<FnInit>(b"ctlInit\0").ok()?;
                let close = *lib.get::<FnClose>(b"ctlClose\0").ok()?;
                let enumerate = *lib.get::<FnEnumerate>(b"ctlEnumerateDevices\0").ok()?;
                let properties = *lib.get::<FnProperties>(b"ctlGetDeviceProperties\0").ok()?;
                let telemetry = *lib.get::<FnTelemetry>(b"ctlPowerTelemetryGet\0").ok()?;

                let mut args = InitArgs {
                    size: size_of::<InitArgs>() as u32,
                    app_version: CTL_API_VERSION,
                    ..Default::default()
                };
                let mut api: Handle = std::ptr::null_mut();
                if init(&mut args, &mut api) != CTL_RESULT_SUCCESS || api.is_null() {
                    return None;
                }
                // Built first, so that Drop closes the API on every path below.
                let mut reader = Self {
                    _lib: lib,
                    api,
                    close,
                    telemetry,
                    devices: Vec::new(),
                };

                let mut count = 0u32;
                if enumerate(api, &mut count, std::ptr::null_mut()) != CTL_RESULT_SUCCESS
                    || count == 0
                {
                    return None;
                }
                let mut handles: Vec<Handle> = vec![std::ptr::null_mut(); count as usize];
                if enumerate(api, &mut count, handles.as_mut_ptr()) != CTL_RESULT_SUCCESS {
                    return None;
                }
                handles.truncate(count as usize);

                let memory = dedicated_memory_by_luid();
                for handle in handles.into_iter().filter(|h| !h.is_null()) {
                    let Some((name, luid)) = read_identity(properties, handle) else {
                        continue;
                    };
                    let vram_total_mb = memory
                        .iter()
                        .find(|(l, bytes)| *l == luid && *bytes > 0)
                        .map(|(_, bytes)| (*bytes as f64 / (1024.0 * 1024.0)) as f32);
                    reader.devices.push(Device {
                        handle,
                        name,
                        luid,
                        vram_total_mb,
                        last: None,
                    });
                }
                (!reader.devices.is_empty()).then_some(reader)
            }
        }

        /// Returns `None` when no device answered, e.g. after a driver update replaced the
        /// library: the caller then reopens the reader.
        pub fn read_all(&mut self, memory: Option<&GpuMemoryCounter>) -> Option<Vec<GpuReading>> {
            let used = memory.map(GpuMemoryCounter::dedicated_bytes_by_luid);
            let telemetry = self.telemetry;
            let mut any_ok = false;
            let out = self
                .devices
                .iter_mut()
                .map(|dev| {
                    let mut reading = GpuReading {
                        name: dev.name.clone(),
                        hardware_type: "GpuIntel",
                        vram_total_mb: dev.vram_total_mb,
                        ..Default::default()
                    };
                    reading.vram_used_mb = used
                        .as_ref()
                        .and_then(|list| list.iter().find(|(l, _)| *l == dev.luid))
                        .map(|(_, bytes)| (bytes / (1024.0 * 1024.0)) as f32);
                    if let (Some(u), Some(t)) = (reading.vram_used_mb, reading.vram_total_mb) {
                        reading.vram_percent = Some((u / t * 100.0).clamp(0.0, 100.0));
                    }

                    // SAFETY: all-zero is a valid value for this plain C structure.
                    let mut t: PowerTelemetry = unsafe { std::mem::zeroed() };
                    t.size = size_of::<PowerTelemetry>() as u32;
                    t.version = 1;
                    // SAFETY: the handle belongs to this open API instance, and `size` tells the
                    // driver how much it may write.
                    if unsafe { telemetry(dev.handle, &mut t) } != CTL_RESULT_SUCCESS {
                        dev.last = None;
                        return reading;
                    }
                    any_ok = true;

                    let celsius = |item: &TelemetryItem| {
                        item.value()
                            .filter(|v| *v > 0.0 && *v < 150.0)
                            .map(|v| v as f32)
                    };
                    reading.temp_c = celsius(&t.gpu_temperature);
                    reading.vram_temp_c = celsius(&t.vram_temperature);
                    reading.clock_mhz = t.gpu_clock.value().map(|v| v as f32);
                    let fan = |units: i32| {
                        t.fans
                            .iter()
                            .filter(|f| f.units == units)
                            .filter_map(TelemetryItem::value)
                            .filter(|v| *v >= 0.0)
                            .reduce(f64::max)
                            .map(|v| v as f32)
                    };
                    reading.fan_rpm = fan(UNITS_RPM);
                    reading.fan_percent = fan(UNITS_PERCENT);

                    let sample = t.timestamp.value().map(|time_s| CounterSample {
                        time_s,
                        activity_s: t.global_activity.value(),
                        gpu_energy_j: t.gpu_energy.value(),
                        card_energy_j: t.card_energy.value(),
                    });
                    if let (Some(prev), Some(cur)) = (&dev.last, &sample) {
                        reading.load_percent = load_percent(prev, cur);
                        reading.power_watts = power_watts(prev, cur);
                    }
                    dev.last = sample;
                    reading
                })
                .collect();
            any_ok.then_some(out)
        }
    }

    impl Drop for IgclReader {
        fn drop(&mut self) {
            // SAFETY: `api` came from a successful ctlInit and is closed only here.
            unsafe {
                let _ = (self.close)(self.api);
            }
        }
    }

    unsafe fn read_identity(properties: FnProperties, handle: Handle) -> Option<(String, Luid)> {
        let mut luid = Luid::default();
        // SAFETY: all-zero is a valid value for this plain C structure.
        let mut p: AdapterProperties = unsafe { std::mem::zeroed() };
        p.size = size_of::<AdapterProperties>() as u32;
        p.version = 2;
        p.device_id = (&raw mut luid).cast();
        p.device_id_size = size_of::<Luid>() as u32;
        // SAFETY: `device_id` points to a live buffer of `device_id_size` bytes.
        let rc = unsafe { properties(handle, &mut p) };
        if rc != CTL_RESULT_SUCCESS || p.pci_vendor_id != INTEL_VENDOR_ID {
            return None;
        }
        let name = CStr::from_bytes_until_nul(&p.name)
            .map(|c| c.to_string_lossy().trim().to_string())
            .unwrap_or_default();
        let name = if name.is_empty() {
            "Intel GPU".to_string()
        } else {
            name
        };
        Some((name, luid))
    }

    /// Dedicated memory of every adapter. DXGI is used once and released again.
    fn dedicated_memory_by_luid() -> Vec<(Luid, u64)> {
        let mut out = Vec::new();
        // SAFETY: plain COM calls on interfaces owned by this function.
        unsafe {
            let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else {
                return out;
            };
            let mut idx = 0;
            while let Ok(adapter) = factory.EnumAdapters1(idx) {
                if let Ok(desc) = adapter.GetDesc1() {
                    let luid = Luid {
                        low: desc.AdapterLuid.LowPart,
                        high: desc.AdapterLuid.HighPart,
                    };
                    out.push((luid, desc.DedicatedVideoMemory as u64));
                }
                idx += 1;
            }
        }
        out
    }
}

#[cfg(windows)]
pub use win_impl::IgclReader;

#[cfg(not(windows))]
pub struct IgclReader;

#[cfg(not(windows))]
impl IgclReader {
    pub fn try_new() -> Option<Self> {
        None
    }

    pub fn read_all(
        &mut self,
        _memory: Option<&crate::perf_counters::GpuMemoryCounter>,
    ) -> Option<Vec<crate::gpu::GpuReading>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(time_s: f64, activity: f64, gpu_j: f64, card_j: f64) -> CounterSample {
        CounterSample {
            time_s,
            activity_s: Some(activity),
            gpu_energy_j: Some(gpu_j),
            card_energy_j: Some(card_j),
        }
    }

    #[test]
    fn load_and_power_come_from_counter_deltas() {
        let (a, b) = (
            sample(10.0, 5.0, 100.0, 500.0),
            sample(12.0, 6.0, 160.0, 700.0),
        );
        assert_eq!(load_percent(&a, &b), Some(50.0));
        assert_eq!(power_watts(&a, &b), Some(100.0));
    }

    #[test]
    fn stuck_card_counter_falls_back_to_the_gpu_counter() {
        // Seen on an Arc B580: totalCardEnergyCounter is "supported" but always 0.
        let (a, b) = (sample(10.0, 0.0, 100.0, 0.0), sample(11.0, 0.0, 123.3, 0.0));
        assert!((power_watts(&a, &b).unwrap() - 23.3).abs() < 0.01);
        assert_eq!(load_percent(&a, &b), Some(0.0));
    }

    #[test]
    fn counter_reset_or_repeated_sample_gives_no_reading() {
        let (a, b) = (sample(10.0, 5.0, 100.0, 0.0), sample(11.0, 1.0, 20.0, 0.0));
        assert_eq!(load_percent(&a, &b), None);
        assert_eq!(power_watts(&a, &b), None);
        assert_eq!(load_percent(&a, &a), None);
    }

    #[cfg(windows)]
    #[test]
    fn telemetry_items_decode_by_their_declared_type() {
        use super::win_impl::TelemetryItem;
        let item = |supported, data_type, bits| TelemetryItem {
            supported,
            units: 0,
            data_type,
            bits,
        };
        assert_eq!(item(1, 9, 35.5f64.to_bits()).value(), Some(35.5));
        assert_eq!(item(1, 8, u64::from(2.5f32.to_bits())).value(), Some(2.5));
        assert_eq!(item(1, 4, 0xFFFF_FFFF).value(), Some(-1.0));
        assert_eq!(item(1, 9, f64::NAN.to_bits()).value(), None);
        assert_eq!(item(0, 9, 35.5f64.to_bits()).value(), None);
        assert_eq!(item(1, 10, 1).value(), None);
    }
}
