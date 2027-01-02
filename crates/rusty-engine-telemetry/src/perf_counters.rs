//! Windows performance counters (PDH) for values no lighter API returns correctly.
//! Counter paths are added by their English names, so they work on every Windows language.

/// Adapter identifier, with the same layout as the Windows `LUID`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Luid {
    pub low: u32,
    pub high: i32,
}

/// Parses a `GPU Adapter Memory` instance such as `luid_0x00000000_0x0000E542_phys_0`.
pub fn parse_luid_instance(name: &str) -> Option<Luid> {
    let lower = name.to_ascii_lowercase();
    let mut parts = lower.strip_prefix("luid_0x")?.split("_0x");
    let high = u32::from_str_radix(parts.next()?, 16).ok()?;
    let low = u32::from_str_radix(parts.next()?.split('_').next()?, 16).ok()?;
    Some(Luid {
        low,
        high: high as i32,
    })
}

#[cfg(windows)]
mod win_impl {
    use windows::Win32::System::Performance::{
        PDH_FMT, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_MORE_DATA, PdhAddEnglishCounterW,
        PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW,
    };
    use windows::core::PCWSTR;

    use super::{Luid, parse_luid_instance};

    /// Keeps values above 100 % (from `pdh.h`, missing in the `windows` crate).
    const PDH_FMT_NOCAP100: u32 = 0x8000;

    /// One PDH query with one counter path, which may contain a `*` instance.
    struct CounterQuery {
        query: isize,
        counter: isize,
    }

    impl CounterQuery {
        fn open(path: &str) -> Option<Self> {
            let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let mut query = 0isize;
            // SAFETY: `wide` is NUL-terminated and outlives the calls. Drop closes the query.
            unsafe {
                if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                    return None;
                }
                let mut this = Self { query, counter: 0 };
                let rc = PdhAddEnglishCounterW(query, PCWSTR(wide.as_ptr()), 0, &mut this.counter);
                (rc == 0).then_some(this)
            }
        }

        fn collect(&self) -> bool {
            // SAFETY: the query is open for as long as `self` lives.
            unsafe { PdhCollectQueryData(self.query) == 0 }
        }

        fn values(&self, format: PDH_FMT) -> Vec<(String, f64)> {
            let (mut bytes, mut count) = (0u32, 0u32);
            // SAFETY: the first call asks for the size; the second gets an aligned buffer of at
            // least that size. Names point into that buffer and are copied before it is freed.
            unsafe {
                let rc = PdhGetFormattedCounterArrayW(
                    self.counter,
                    format,
                    &mut bytes,
                    &mut count,
                    None,
                );
                if rc != PDH_MORE_DATA || bytes == 0 {
                    return Vec::new();
                }
                let item = std::mem::size_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
                let mut buf =
                    vec![PDH_FMT_COUNTERVALUE_ITEM_W::default(); (bytes as usize).div_ceil(item)];
                let rc = PdhGetFormattedCounterArrayW(
                    self.counter,
                    format,
                    &mut bytes,
                    &mut count,
                    Some(buf.as_mut_ptr()),
                );
                if rc != 0 {
                    return Vec::new();
                }
                buf.iter()
                    .take(count as usize)
                    .filter(|i| i.FmtValue.CStatus <= 1)
                    .filter_map(|i| {
                        let value = i.FmtValue.Anonymous.doubleValue;
                        let name = i.szName.to_string().ok()?;
                        value.is_finite().then_some((name, value))
                    })
                    .collect()
            }
        }
    }

    impl Drop for CounterQuery {
        fn drop(&mut self) {
            // SAFETY: closes the query opened in `open` exactly once.
            unsafe {
                let _ = PdhCloseQuery(self.query);
            }
        }
    }

    /// Dedicated memory in use per adapter: the "Dedicated GPU memory" of Task Manager.
    pub struct GpuMemoryCounter(CounterQuery);

    impl GpuMemoryCounter {
        pub fn open() -> Option<Self> {
            CounterQuery::open(r"\GPU Adapter Memory(*)\Dedicated Usage").map(Self)
        }

        pub fn dedicated_bytes_by_luid(&self) -> Vec<(Luid, f64)> {
            if !self.0.collect() {
                return Vec::new();
            }
            self.0
                .values(PDH_FMT_DOUBLE)
                .into_iter()
                .filter_map(|(name, v)| Some((parse_luid_instance(&name)?, v)))
                .collect()
        }
    }

    /// Current CPU speed relative to the base clock. Above 100 while the CPU boosts.
    pub struct CpuPerformanceCounter(CounterQuery);

    impl CpuPerformanceCounter {
        pub fn open() -> Option<Self> {
            let q = CounterQuery::open(r"\Processor Information(_Total)\% Processor Performance")?;
            q.collect(); // a rate counter needs a first sample
            Some(Self(q))
        }

        pub fn percent_of_base(&self) -> Option<f32> {
            if !self.0.collect() {
                return None;
            }
            self.0
                .values(PDH_FMT(PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100))
                .first()
                .map(|(_, v)| *v as f32)
                .filter(|v| *v > 0.0)
        }
    }
}

#[cfg(windows)]
pub use win_impl::{CpuPerformanceCounter, GpuMemoryCounter};

#[cfg(not(windows))]
pub struct GpuMemoryCounter;

#[cfg(not(windows))]
impl GpuMemoryCounter {
    pub fn open() -> Option<Self> {
        None
    }

    pub fn dedicated_bytes_by_luid(&self) -> Vec<(Luid, f64)> {
        Vec::new()
    }
}

#[cfg(not(windows))]
pub struct CpuPerformanceCounter;

#[cfg(not(windows))]
impl CpuPerformanceCounter {
    pub fn open() -> Option<Self> {
        None
    }

    pub fn percent_of_base(&self) -> Option<f32> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_memory_instance_names_parse_to_luids() {
        assert_eq!(
            parse_luid_instance("luid_0x00000000_0x0000E542_phys_0"),
            Some(Luid {
                low: 0xE542,
                high: 0
            })
        );
        assert_eq!(
            parse_luid_instance("luid_0xFFFFFFFF_0x00000001_phys_1"),
            Some(Luid { low: 1, high: -1 })
        );
        assert_eq!(parse_luid_instance("_total"), None);
        assert_eq!(parse_luid_instance("luid_0x1"), None);
    }
}
