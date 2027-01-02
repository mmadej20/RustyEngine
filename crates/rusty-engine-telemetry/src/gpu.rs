//! Vendor-neutral GPU reading shared by the NVIDIA (`nvml.rs`) and Intel (`igcl.rs`) readers.

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuReading {
    pub name: String,
    /// Sensor catalog type, e.g. `GpuNvidia` or `GpuIntel`.
    pub hardware_type: &'static str,
    pub load_percent: Option<f32>,
    pub temp_c: Option<f32>,
    pub vram_temp_c: Option<f32>,
    pub clock_mhz: Option<f32>,
    pub vram_used_mb: Option<f32>,
    pub vram_total_mb: Option<f32>,
    pub vram_percent: Option<f32>,
    pub power_watts: Option<f32>,
    pub fan_percent: Option<f32>,
    pub fan_rpm: Option<f32>,
}

/// Picks the GPU the user selected, otherwise the one with the most dedicated memory,
/// so a discrete card wins over integrated graphics.
pub fn select_gpu<'a>(
    candidates: &'a [GpuReading],
    preferred: Option<&str>,
) -> Option<&'a GpuReading> {
    if let Some(pref) = preferred.filter(|s| !s.trim().is_empty())
        && let Some(found) = candidates
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(pref))
    {
        return Some(found);
    }
    candidates.iter().max_by(|a, b| {
        a.vram_total_mb
            .unwrap_or(0.0)
            .total_cmp(&b.vram_total_mb.unwrap_or(0.0))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(name: &str, vram: Option<f32>) -> GpuReading {
        GpuReading {
            name: name.to_string(),
            vram_total_mb: vram,
            ..Default::default()
        }
    }

    #[test]
    fn discrete_gpu_wins_unless_the_user_chose_another() {
        let list = [
            gpu("Intel(R) UHD Graphics 770", Some(128.0)),
            gpu("Intel(R) Arc(TM) B580 Graphics", Some(12_288.0)),
        ];
        assert_eq!(select_gpu(&list, None).unwrap().name, list[1].name);
        assert_eq!(select_gpu(&list, Some(" ")).unwrap().name, list[1].name);
        assert_eq!(
            select_gpu(&list, Some("intel(r) uhd graphics 770"))
                .unwrap()
                .name,
            list[0].name
        );
        assert_eq!(select_gpu(&list, Some("gone")).unwrap().name, list[1].name);
        assert!(select_gpu(&[], None).is_none());
    }
}
