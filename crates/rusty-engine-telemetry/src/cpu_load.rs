//! Accurate total CPU load, identical to Task Manager's "Utilization".
//!
//! `sysinfo::global_cpu_usage()` can report a stuck 100% on some Windows installs (e.g. when its idle-time
//! counter is unavailable, giving `100 - idle(0)`). On Windows we instead sample `GetSystemTimes` and compute
//! `1 - delta(idle) / (delta(kernel) + delta(user))` (kernel time already includes idle time).

use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Cumulative CPU times in 100 ns ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimes {
    pub idle: u64,
    pub kernel: u64,
    pub user: u64,
}

/// Pure load computation between two samples. Returns `None` when there is no usable delta.
pub fn cpu_load_from_deltas(prev: CpuTimes, cur: CpuTimes) -> Option<f32> {
    let idle = cur.idle.checked_sub(prev.idle)?;
    let kernel = cur.kernel.checked_sub(prev.kernel)?;
    let user = cur.user.checked_sub(prev.user)?;
    let total = kernel.checked_add(user)?; // kernel includes idle
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(idle);
    Some(((busy as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32)
}

const MIN_SAMPLE_INTERVAL: Duration = Duration::from_millis(200);

struct SamplerState {
    last: Option<(Instant, CpuTimes)>,
    last_value: Option<f32>,
}

pub struct CpuLoadSampler {
    state: Mutex<SamplerState>,
}

impl Default for CpuLoadSampler {
    fn default() -> Self {
        Self::new()
    }
}

impl CpuLoadSampler {
    pub fn new() -> Self {
        let s = Self {
            state: Mutex::new(SamplerState {
                last: None,
                last_value: None,
            }),
        };
        let _ = s.sample(); // prime the baseline
        s
    }

    /// Returns the load since the previous sample (cached value if called faster than 200 ms).
    /// `None` until a valid delta exists (the UI then shows `--` instead of a bogus number).
    pub fn sample(&self) -> Option<f32> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some((t, _)) = st.last
            && now.duration_since(t) < MIN_SAMPLE_INTERVAL
        {
            return st.last_value;
        }
        let Some(cur) = read_system_times() else {
            return st.last_value;
        };
        match st.last {
            Some((_, prev)) => {
                let v = cpu_load_from_deltas(prev, cur);
                st.last = Some((now, cur));
                if v.is_some() {
                    st.last_value = v;
                }
                st.last_value
            }
            None => {
                st.last = Some((now, cur));
                None
            }
        }
    }
}

#[cfg(windows)]
fn read_system_times() -> Option<CpuTimes> {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetSystemTimes;
    let (mut idle, mut kernel, mut user) = (
        FILETIME::default(),
        FILETIME::default(),
        FILETIME::default(),
    );
    unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)).ok()? };
    let to_u64 = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    Some(CpuTimes {
        idle: to_u64(idle),
        kernel: to_u64(kernel),
        user: to_u64(user),
    })
}

#[cfg(not(windows))]
fn read_system_times() -> Option<CpuTimes> {
    // /proc/stat (jiffies): idle = idle+iowait, kernel = system+idle+iowait+irq+softirq, user = user+nice
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let line = stat.lines().next()?;
    let v: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .filter_map(|x| x.parse().ok())
        .collect();
    if v.len() < 7 {
        return None;
    }
    let idle = v[3] + v[4];
    Some(CpuTimes {
        idle,
        kernel: v[2] + idle + v[5] + v[6],
        user: v[0] + v[1],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(idle: u64, kernel: u64, user: u64) -> CpuTimes {
        CpuTimes { idle, kernel, user }
    }

    #[test]
    fn idle_machine_reports_near_zero() {
        // 1000 ticks elapsed on one core: 990 idle (kernel includes idle), 5 user, 5 other kernel.
        let l = cpu_load_from_deltas(t(0, 0, 0), t(990, 995, 5)).unwrap();
        assert!(l < 2.0, "{l}");
    }

    #[test]
    fn twelve_percent_load_matches_task_manager() {
        let l = cpu_load_from_deltas(t(1000, 2000, 500), t(1880, 3000, 620)).unwrap();
        // total = 1000 + 120 = 1120, idle = 880 -> busy = 240 -> 21.4%
        assert!((l - 21.43).abs() < 0.1, "{l}");
        let l = cpu_load_from_deltas(t(0, 0, 0), t(880, 1000, 120)).unwrap();
        assert!((l - 21.43).abs() < 0.1, "{l}");
        let l = cpu_load_from_deltas(t(0, 0, 0), t(8800, 10000, 0)).unwrap();
        assert!((l - 12.0).abs() < 0.01, "{l}");
    }

    #[test]
    fn fully_busy_is_100_and_no_delta_is_none() {
        assert_eq!(
            cpu_load_from_deltas(t(0, 0, 0), t(0, 500, 500)),
            Some(100.0)
        );
        assert_eq!(cpu_load_from_deltas(t(5, 5, 5), t(5, 5, 5)), None);
        assert_eq!(cpu_load_from_deltas(t(10, 10, 10), t(5, 5, 5)), None);
    }
}
