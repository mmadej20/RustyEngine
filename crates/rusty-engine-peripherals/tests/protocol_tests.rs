use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusty_engine_core::models::PeripheralsConfig;
use rusty_engine_core::peripherals::{DeviceStatus, PeripheralKind};
use rusty_engine_peripherals::hid_transport::{HidDeviceInfo, HidError, HidHandle, HidTransport};
use rusty_engine_peripherals::manager::PeripheralManager;
use rusty_engine_peripherals::protocols::{
    controllers, incott, logitech, oem_families, razer, steelseries, universal,
};

#[test]
fn steelseries_nova5_parses_online_charging_and_offline_frames() {
    // Online 84%, not charging (data[1]=0x01 online, data[3]=84, data[4]=0x00)
    let mut online = [0u8; 64];
    online[0] = 0xB0;
    online[1] = 0x01;
    online[3] = 84;
    online[4] = 0x00;
    assert_eq!(
        steelseries::parse_nova5_status_frame(&online),
        Some(steelseries::SteelSeriesBatteryReading::Available {
            percent: 84,
            charging: false,
        })
    );

    // Charging 92% with Windows leading 0x00 report ID
    let mut charging = [0u8; 65];
    charging[0] = 0x00;
    charging[1] = 0xB0;
    charging[2] = 0x01;
    charging[4] = 92;
    charging[5] = 0x01;
    assert_eq!(
        steelseries::parse_nova5_status_frame(&charging),
        Some(steelseries::SteelSeriesBatteryReading::Available {
            percent: 92,
            charging: true,
        })
    );

    // Headset offline (data[1] == 0x02)
    let mut offline = [0u8; 64];
    offline[0] = 0xB0;
    offline[1] = 0x02;
    assert_eq!(
        steelseries::parse_nova5_status_frame(&offline),
        Some(steelseries::SteelSeriesBatteryReading::Offline)
    );
}

#[test]
fn incott_g23_v2_pro_decodes_device_info_live_battery_and_paw3950_dpi() {
    // Feature 0x09 0x8F reply: model 12 = G23 V2 Pro, receiver 2 = 8K, sensor 241 = PAW3950
    let info_reply = [0x09, 0x8F, 0x01, 12, 2, 241, 0, 0, 0x5A];
    let info = incott::parse_device_info_reply(&info_reply).expect("valid 0x8F");
    assert_eq!(info.model_name, "Incott G23 V2 Pro");
    assert_eq!(info.receiver_kind, incott::IncottReceiverKind::EightK);
    assert_eq!(info.sensor, incott::IncottSensor::Paw3950);

    // Packed Input Report 0x09:
    // d0 = 78% discharging (0x4E)
    // d1 = rate idx 4 (8000 Hz) | dpi stage 2 << 4 = 0x24
    // d2 = debounce 4 ms
    // d3..d5 = DPI 1600 -> hw = (1600/50) - 1 = 31 (0x1F) for X and Y
    let push_frame = [0x09, 78, 0x24, 4, 0x00, 31, 31, 0x11, 0x00];
    let mut layout = incott::IncottStatusLayout::Unknown;
    let parsed = incott::parse_input_status_report(&push_frame, &mut layout, info.sensor)
        .expect("packed push frame");
    assert_eq!(parsed.percent_raw, 78);
    assert!(!parsed.charging);
    assert_eq!(parsed.dpi_x, Some(1600));
    assert_eq!(parsed.dpi_y, None); // equal to X
    assert_eq!(parsed.dpi_stage, Some(2));
    assert_eq!(parsed.polling_rate_hz, Some(8000));
}

#[test]
fn incott_li_ion_calibration_smooths_firmware_jump() {
    // Must be monotonically non-decreasing across the full 0..=100% range (no cliff in 46..=56%).
    let mut prev = 0u8;
    for raw in 0..=100u8 {
        let (pct, is_full) = incott::calibrate_incott_li_ion(raw, false, false);
        assert!(
            pct >= prev,
            "calibration dropped at raw={raw}%: {prev}% -> {pct}%"
        );
        assert!(!is_full);
        prev = pct;
    }

    let (p45, _) = incott::calibrate_incott_li_ion(45, false, false);
    let (p52, _) = incott::calibrate_incott_li_ion(52, false, false);
    let (p57, _) = incott::calibrate_incott_li_ion(57, false, false);
    assert!(p45 <= p52 && p52 <= p57);
    assert!(
        p57 - p45 <= 5,
        "transition across 45..=57% should be smooth: {p45}% -> {p52}% -> {p57}%"
    );

    // Active charging must not inflate raw % with discharge-sag compensation.
    assert_eq!(incott::calibrate_incott_li_ion(84, true, true), (84, false));
    assert_eq!(
        incott::calibrate_incott_li_ion(100, true, true),
        (99, false)
    );

    // Wired + finished charging reports full.
    assert_eq!(
        incott::calibrate_incott_li_ion(90, false, true),
        (100, true)
    );
}

#[test]
fn logitech_hidpp_parses_unified_battery_and_live_dpi() {
    let bat_reply = [0x10, 0x01, 0x05, 0x1A, 65, 0, 1]; // 65% charging
    let bat = logitech::parse_hidpp_battery_reply(0x1004, &bat_reply).unwrap();
    assert_eq!(bat.percent, 65);
    assert!(bat.charging);

    // 3200 DPI = 0x0C80
    let dpi_reply = [0x10, 0x01, 0x08, 0x1A, 0x00, 0x0C, 0x80];
    assert_eq!(logitech::parse_hidpp_dpi_reply(&dpi_reply), Some(3200));
}

#[test]
fn razer_and_oem_families_and_controllers_parse_golden_frames() {
    // Razer 91-byte battery reply (raw 191/255 = 74%)
    let mut razer_rep = [0u8; 91];
    razer_rep[1] = 0x02;
    razer_rep[10] = 191;
    assert_eq!(razer::parse_razer_battery_reply(&razer_rep), Some(74));

    // Corsair Bragi 875 tenths -> 88%
    let bragi = [0x01, 0x01, 0x02, 0x00, 0x6B, 0x03, 0x00, 0x00];
    assert_eq!(oem_families::parse_corsair_bragi_battery(&bragi), Some(88));

    // CompX 17-byte reply: 63% charging
    let mut compx = [0u8; 17];
    compx[0] = 0x08;
    compx[1] = 0x04;
    compx[6] = 63;
    compx[7] = 1;
    assert_eq!(
        oem_families::parse_compx_17byte_reply(&compx),
        Some((63, true))
    );

    // Sony DualSense USB report (byte 53 = 0x15 -> charging, level 5 -> 55%)
    let mut ds = [0u8; 64];
    ds[0] = 0x01;
    ds[53] = 0x15;
    assert_eq!(controllers::parse_dualsense_report(&ds), Some((55, true)));

    // Nintendo Switch Pro report 0x30 (byte 2 upper nibble 0x70 -> charging + medium 75%)
    let sw = [0x30, 0x00, 0x70];
    assert_eq!(controllers::parse_switch_report(&sw), Some((75, true)));

    // Bluetooth classifier handles keyboards, controllers, earbuds, mice, headsets
    assert_eq!(
        universal::classify_bluetooth_device_kind("Keychron K2 Pro"),
        PeripheralKind::Keyboard
    );
    assert_eq!(
        universal::classify_bluetooth_device_kind("Xbox Wireless Controller"),
        PeripheralKind::Controller
    );
    assert_eq!(
        universal::classify_bluetooth_device_kind("AirPods Pro"),
        PeripheralKind::Earbuds
    );
}

struct MockHandle {
    inputs: Arc<Mutex<VecDeque<Vec<u8>>>>,
    features: Arc<Mutex<VecDeque<Vec<u8>>>>,
}

impl HidHandle for MockHandle {
    fn write_output(&mut self, data: &[u8]) -> Result<usize, HidError> {
        Ok(data.len())
    }
    fn read_input(&mut self, buf: &mut [u8], _timeout: Duration) -> Result<usize, HidError> {
        let mut q = self.inputs.lock().unwrap();
        let Some(next) = q.pop_front() else {
            return Err(HidError::Timeout);
        };
        let n = next.len().min(buf.len());
        buf[..n].copy_from_slice(&next[..n]);
        Ok(n)
    }
    fn send_feature_report(&mut self, _data: &[u8]) -> Result<(), HidError> {
        Ok(())
    }
    fn get_feature_report(&mut self, _report_id: u8, buf: &mut [u8]) -> Result<usize, HidError> {
        let mut q = self.features.lock().unwrap();
        let Some(next) = q.pop_front() else {
            return Err(HidError::Timeout);
        };
        let n = next.len().min(buf.len());
        buf[..n].copy_from_slice(&next[..n]);
        Ok(n)
    }
}

struct MockTransport {
    devices: Vec<HidDeviceInfo>,
    inputs: Arc<Mutex<VecDeque<Vec<u8>>>>,
    features: Arc<Mutex<VecDeque<Vec<u8>>>>,
}

impl HidTransport for MockTransport {
    fn enumerate(&self) -> Vec<HidDeviceInfo> {
        self.devices.clone()
    }
    fn open(&self, _path: &str, _rw: bool) -> Result<Box<dyn HidHandle>, HidError> {
        Ok(Box::new(MockHandle {
            inputs: Arc::clone(&self.inputs),
            features: Arc::clone(&self.features),
        }))
    }
}

#[test]
fn incott_sleep_retains_cached_battery_and_dpi_never_shows_zero() {
    let inputs = Arc::new(Mutex::new(VecDeque::from([
        // Poll 1: Mouse is awake on 8K dongle, pushes 76% and 1600 DPI
        vec![0x09, 76, 0x24, 4, 0x00, 31, 31, 0x11, 0x00],
        // Poll 2: Mouse is asleep -> no input packets (Timeout)
    ])));
    let features = Arc::new(Mutex::new(VecDeque::from([
        // Poll 1: 0x8F device info -> G23 V2 Pro, 8K receiver
        vec![0x09, 0x8F, 0x01, 12, 2, 241, 0, 0, 0x5A],
        // Poll 2: 0x8F device info -> still G23 V2 Pro, 8K receiver
        vec![0x09, 0x8F, 0x01, 12, 2, 241, 0, 0, 0x5A],
    ])));

    let transport: Arc<dyn HidTransport> = Arc::new(MockTransport {
        devices: vec![HidDeviceInfo {
            path: "mock://incott-8k".to_string(),
            vendor_id: incott::VENDOR_PIXART,
            product_id: incott::PID_WIRELESS_DONGLE,
            usage_page: incott::USAGE_PAGE_INCOTT,
            usage: incott::USAGE_INCOTT,
            interface_number: Some(2),
            product_string: Some("INCOTT 8K Receiver".to_string()),
            manufacturer_string: None,
            input_report_len: 9,
            output_report_len: 9,
            feature_report_len: 9,
        }],
        inputs,
        features,
    });

    let tmp_cache = std::env::temp_dir().join("rusty_engine_test_incott_cache.json");
    let _ = std::fs::remove_file(&tmp_cache);

    let manager = PeripheralManager::with_transport(Arc::clone(&transport), tmp_cache.clone());
    let cfg = PeripheralsConfig {
        enable_bluetooth: false,
        enable_controllers: false,
        ..Default::default()
    };

    // Poll 1: Awake
    let list1 = manager.poll_once(&cfg, true);
    assert_eq!(list1.len(), 1);
    assert_eq!(list1[0].status, DeviceStatus::Online);
    assert_eq!(list1[0].effective_battery_percent(), Some(76));
    assert_eq!(list1[0].dpi.as_ref().map(|d| d.dpi_x), Some(1600));

    // Poll 2 (immediate silent poll within 90s grace): stays Online instead of flickering to Asleep!
    let list2 = manager.poll_once(&cfg, false);
    assert_eq!(list2.len(), 1);
    assert_eq!(list2[0].status, DeviceStatus::Online);
    assert_eq!(list2[0].effective_battery_percent(), Some(76));
    assert!(!list2[0].battery.as_ref().unwrap().is_cached);
    assert_eq!(list2[0].dpi.as_ref().map(|d| d.dpi_x), Some(1600));

    // The master switch hides every device, also the cached ones.
    let off = PeripheralsConfig {
        enabled: false,
        ..cfg.clone()
    };
    assert!(manager.poll_once(&off, true).is_empty());

    // Flush cache and simulate a fresh daemon startup while mouse is asleep (no pushes yet):
    // MUST hydrate 76% and 1600 DPI from disk cache as Asleep instead of 0% / None!
    manager.flush_cache();
    let manager_after_restart = PeripheralManager::with_transport(transport, tmp_cache.clone());
    let list3 = manager_after_restart.poll_once(&cfg, true);
    assert_eq!(list3.len(), 1);
    assert_eq!(list3[0].status, DeviceStatus::Asleep);
    assert_eq!(list3[0].effective_battery_percent(), Some(76));
    assert!(list3[0].battery.as_ref().unwrap().is_cached);
    assert_eq!(list3[0].dpi.as_ref().map(|d| d.dpi_x), Some(1600));

    let _ = std::fs::remove_file(&tmp_cache);
}

#[test]
fn incott_charging_status_persists_across_silent_polls_until_grace_expires() {
    let inputs = Arc::new(Mutex::new(VecDeque::from([
        // Poll 1: Mouse on 8K dongle pushes 82% WITH charging bit (0x80 | 82 = 0xD2) and 1600 DPI
        vec![0x09, 0x80 | 82, 0x24, 4, 0x00, 31, 31, 0x11, 0x00],
    ])));
    let features = Arc::new(Mutex::new(VecDeque::from([vec![
        0x09, 0x8F, 0x01, 14, 2, 241, 0, 0, 0x5A,
    ]])));

    let devices = vec![HidDeviceInfo {
        path: "mock://incott-8k-chg".to_string(),
        vendor_id: incott::VENDOR_PIXART,
        product_id: incott::PID_WIRELESS_DONGLE,
        usage_page: incott::USAGE_PAGE_INCOTT,
        usage: incott::USAGE_INCOTT,
        interface_number: Some(3),
        product_string: Some("incott 8K wireless mouse".to_string()),
        manufacturer_string: None,
        input_report_len: 33,
        output_report_len: 33,
        feature_report_len: 9,
    }];
    let transport = MockTransport {
        devices: devices.clone(),
        inputs,
        features,
    };
    let mut session = incott::IncottSessionState::default();
    let t0 = Instant::now();

    // T0: Live push reports Charging 82%
    let r0 = incott::poll_incott_devices_at(&transport, &devices, true, &mut session, t0);
    assert_eq!(r0[0].status, DeviceStatus::Charging);
    assert!(r0[0].is_charging());
    assert_eq!(r0[0].effective_battery_percent(), Some(82));

    // T0 + 10s (silent poll): MUST stay Charging and NOT drop is_charging to false
    let r1 = incott::poll_incott_devices_at(
        &transport,
        &devices,
        true,
        &mut session,
        t0 + Duration::from_secs(10),
    );
    assert_eq!(r1[0].status, DeviceStatus::Charging);
    assert!(r1[0].is_charging());
    assert_eq!(r1[0].effective_battery_percent(), Some(82));
    assert_eq!(r1[0].dpi.as_ref().map(|d| d.changed_at_ms), Some(0));

    // T0 + 181s (past INCOTT_CHARGING_GRACE): transitions cleanly to Asleep
    let r2 = incott::poll_incott_devices_at(
        &transport,
        &devices,
        true,
        &mut session,
        t0 + incott::INCOTT_CHARGING_GRACE + Duration::from_secs(1),
    );
    assert_eq!(r2[0].status, DeviceStatus::Asleep);
    assert!(!r2[0].is_charging());
}

#[test]
fn steelseries_nova5_rejects_unrelated_async_gg_frames() {
    // Non-0xB0 async frame (e.g., volume/sidetone/EQ report from SteelSeries GG) must be ignored.
    let mut gg_noise = [0u8; 64];
    gg_noise[0] = 0x25; // unrelated command byte
    gg_noise[1] = 0x02; // would falsely look like Offline if 0xB0 wasn't checked!
    gg_noise[3] = 42;
    assert_eq!(steelseries::parse_nova5_status_frame(&gg_noise), None);

    let mut gg_noise_prefixed = [0u8; 65];
    gg_noise_prefixed[0] = 0x00;
    gg_noise_prefixed[1] = 0x31;
    gg_noise_prefixed[4] = 55;
    assert_eq!(
        steelseries::parse_nova5_status_frame(&gg_noise_prefixed),
        None
    );
}

#[test]
fn incott_hw_dpi_decodes_minimum_50_dpi_step() {
    assert_eq!(
        incott::decode_incott_hw_dpi(0, incott::IncottSensor::Paw3950),
        Some(50)
    );
    assert_eq!(
        incott::decode_incott_hw_dpi(31, incott::IncottSensor::Paw3950),
        Some(1600)
    );
}

#[test]
fn steelseries_nova_pro_parses_headset_battery_and_status() {
    let mut online = [0u8; 64];
    online[0] = 0x06;
    online[1] = 0xB0;
    online[6] = 6; // 6/8 = 75%
    online[15] = 0x08; // online
    assert_eq!(
        steelseries::parse_nova_pro_status_frame(&online),
        Some(steelseries::SteelSeriesBatteryReading::Available {
            percent: 75,
            charging: false,
        })
    );

    let mut charging = online;
    charging[6] = 8; // 100%
    charging[15] = 0x02; // cable/charging
    assert_eq!(
        steelseries::parse_nova_pro_status_frame(&charging),
        Some(steelseries::SteelSeriesBatteryReading::Available {
            percent: 100,
            charging: true,
        })
    );

    let mut offline = online;
    offline[15] = 0x01; // offline
    assert_eq!(
        steelseries::parse_nova_pro_status_frame(&offline),
        Some(steelseries::SteelSeriesBatteryReading::Offline)
    );
}
