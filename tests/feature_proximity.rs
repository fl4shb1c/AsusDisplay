//! Neo Proximity Sensor (0xED) on ROG OLED Care Pro monitors, from a probe of an XG27AQDMES (firmware 103).
//! Low byte = detection distance, high byte = screen-off minutes; other models keep 0xED as Rest Reminder.

use std::{collections::HashMap, sync::{Arc, Mutex}};
use asusdisplay::{Ddc, Edid, Monitor, Vcp};

const XG27AQDMES_CAPS: &str = "(prot(monitor)type(LCD)model(XG27AQDMES)cmds(01 02 03 07 0C E3 F3)vcp(02 04 08 10 12 14(03 04 05 06 07 08 09 0B) 16 18 1A 52 59 5A 5B 5C 5D 5E 5F(0001) 60(0F 11 12) 61(01 02) 62 72(5000 6400 7800 8C00 A000) 87(00 0A 14 1E 28 32 3C 46 50 5A 64) 8A 8D(01 02) C0 CC(01 02 03 04 05 06 07 08 09 0A 0C 0D 11 12 14 1A 1E 1F 23 24 25 26 27) D6(01 05) DC(0000 0100 0200 01 02 04 05 06 07 08 09 0A) E1(00 01) E2(0000 0100 00 01 02 03) E3(00 07 08 09 0A 0B 0C 0D 0E 0F) E4(00 01 02 03 04 05) E5(00 01 02 03 04) E6 E7(00 01) E8(01 02 03 04 05 06 07 08) E9 EA(00 01 02) EB(00 01 02 03 04 05 06 07) EC(01 FF) ED(0500 0A00 0F00 00 01 02 03 FF) EE EF F0(00 01) F8(00 02 04 08) F9(00 01 02 03) FA(00 01 02 03) FB(0100 0200 0300 0400 0500 0600 0700 0800 0900 0A00 0B00 01 02 03 04 05 06 07 08 09 0A 0B) FC(089F) FD(787D) FF)mswhql(1)asset_eep(40)mccs_ver(2.17))";

struct FakeDdc { values: Arc<Mutex<HashMap<u8, Vcp>>>, caps: String }
impl Ddc for FakeDdc {
    fn get(&mut self, code: u8) -> asusdisplay::Result<Vcp> { self.values.lock().unwrap().get(&code).copied().ok_or_else(|| format!("0x{code:02X} unsupported")) }
    fn set(&mut self, code: u8, value: u16) -> asusdisplay::Result<()> {
        self.values.lock().unwrap().get_mut(&code).map(|v| v.current = value).ok_or_else(|| format!("0x{code:02X} unsupported"))
    }
    fn capabilities(&mut self) -> asusdisplay::Result<String> { Ok(self.caps.clone()) }
}

fn monitor(model: &str, caps: &str, ed: u16, ed_max: u16) -> (Monitor, Arc<Mutex<HashMap<u8, Vcp>>>) {
    let values: HashMap<u8, Vcp> = [(0x10, 40, 100), (0xDC, 5, 0x020A), (0xED, ed, ed_max), (0xEF, 0x00B1, 0x0217), (0xFF, 0x0030, 103)]
        .into_iter().map(|(c, current, max)| (c, Vcp { current, max })).collect();
    let values = Arc::new(Mutex::new(values));
    let edid = Edid { manufacturer: "AUS".into(), name: Some(model.into()), serial: None };
    let mut m = Monitor::new(Box::new(FakeDdc { values: values.clone(), caps: caps.into() }), "fake".into(), None, Some(edid), None);
    m.set_skip_sleeps(true);
    (m, values)
}

#[test]
fn proximity_sensor_replaces_rest_reminder_when_advertised() {
    let (mut m, _) = monitor("XG27AQDMES", XG27AQDMES_CAPS, 0x0F00, 0x0FFF);
    let keys: Vec<&str> = m.features(false).iter().map(|f| f.key).collect();
    assert!(keys.contains(&"proximity-distance") && keys.contains(&"proximity-timer"), "{keys:?}");
    assert!(!keys.contains(&"rest-reminder"), "0xED is the proximity sensor on this monitor, not Rest Reminder");
}

#[test]
fn reads_the_probed_values() {
    // Probe: 0x0F00 = distance off, 15 minutes; 0x0502 = 90 cm, 5 minutes.
    let (mut m, _) = monitor("XG27AQDMES", XG27AQDMES_CAPS, 0x0F00, 0x0FFF);
    let (dist, timer) = (m.feature("proximity-distance").unwrap(), m.feature("proximity-timer").unwrap());
    assert_eq!(m.read(&dist).unwrap().text, "Off");
    assert!(m.read(&timer).unwrap().unavailable, "screen-off time is greyed out while distance is off");
    let (mut m, _) = monitor("XG27AQDMES", XG27AQDMES_CAPS, 0x0502, 0x0FFF);
    assert_eq!((m.read(&dist).unwrap().text, m.read(&timer).unwrap().text), ("Up to 90 cm".to_string(), "5 minutes".to_string()));
}

#[test]
fn each_half_is_written_without_touching_the_other() {
    let (mut m, values) = monitor("XG27AQDMES", XG27AQDMES_CAPS, 0x0F00, 0x0FFF);
    let (dist, timer) = (m.feature("proximity-distance").unwrap(), m.feature("proximity-timer").unwrap());
    m.write(&dist, "90cm", false).unwrap();
    assert_eq!(values.lock().unwrap()[&0xED].current, 0x0F02);
    m.write(&timer, "5min", false).unwrap();
    assert_eq!(values.lock().unwrap()[&0xED].current, 0x0502);
    m.write(&dist, "off", false).unwrap();
    assert_eq!(values.lock().unwrap()[&0xED].current, 0x0500);
}

#[test]
fn older_models_keep_rest_reminder() {
    let caps = "(prot(monitor)type(LCD)model(XG27AQ)vcp(10 12 DC(01 02 04 05 06 07 08) ED(00 01 02 03 04 05 06) EF FF)mccs_ver(2.2))";
    let (mut m, _) = monitor("XG27AQ", caps, 0x0000, 0x000C);
    let keys: Vec<&str> = m.features(false).iter().map(|f| f.key).collect();
    assert!(keys.contains(&"rest-reminder") && !keys.contains(&"proximity-distance"), "{keys:?}");
}

#[test]
fn screen_off_time_is_unavailable_while_distance_is_off() {
    // Matches the OSD, which greys the timer out until a detection distance is chosen.
    let (mut m, _) = monitor("XG27AQDMES", XG27AQDMES_CAPS, 0x0F00, 0x0FFF);
    let timer = m.feature("proximity-timer").unwrap();
    let r = m.read(&timer).unwrap();
    assert!(r.unavailable && r.text.contains("detection distance"), "{r:?}");
    let (mut m, _) = monitor("XG27AQDMES", XG27AQDMES_CAPS, 0x0F02, 0x0FFF);
    assert!(!m.read(&timer).unwrap().unavailable);
}
