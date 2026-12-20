//! System Setup controls probed on an XG27AQDMES (firmware 103): Mute (0x8D), the 0xFC switch bits,
//! and OSD timeout / transparency sharing 0xE9 (low byte seconds, high byte percent).

use std::{collections::HashMap, sync::{Arc, Mutex}};
use asusdisplay::{Ddc, Edid, Monitor, Vcp, profiles};

const XG27AQDMES_CAPS: &str = "(prot(monitor)type(LCD)model(XG27AQDMES)cmds(01 02 03 07 0C E3 F3)vcp(02 04 08 10 12 14(03 04 05 06 07 08 09 0B) 16 18 1A 52 59 5A 5B 5C 5D 5E 5F(0001) 60(0F 11 12) 61(01 02) 62 72(5000 6400 7800 8C00 A000) 87(00 0A 14 1E 28 32 3C 46 50 5A 64) 8A 8D(01 02) C0 CC(01 02 03 04 05 06 07 08 09 0A 0C 0D 11 12 14 1A 1E 1F 23 24 25 26 27) D6(01 05) DC(0000 0100 0200 01 02 04 05 06 07 08 09 0A) E1(00 01) E2(0000 0100 00 01 02 03) E3(00 07 08 09 0A 0B 0C 0D 0E 0F) E4(00 01 02 03 04 05) E5(00 01 02 03 04) E6 E7(00 01) E8(01 02 03 04 05 06 07 08) E9 EA(00 01 02) EB(00 01 02 03 04 05 06 07) EC(01 FF) ED(0500 0A00 0F00 00 01 02 03 FF) EE EF F0(00 01) F8(00 02 04 08) F9(00 01 02 03) FA(00 01 02 03) FB(0100 0200 0300 0400 0500 0600 0700 0800 0900 0A00 0B00 01 02 03 04 05 06 07 08 09 0A 0B) FC(089F) FD(787D) FF)mswhql(1)asset_eep(40)mccs_ver(2.17))";

type Values = Arc<Mutex<HashMap<u8, Vcp>>>;
struct FakeDdc { values: Values, caps: String }
impl Ddc for FakeDdc {
    fn get(&mut self, code: u8) -> asusdisplay::Result<Vcp> { self.values.lock().unwrap().get(&code).copied().ok_or_else(|| format!("0x{code:02X} unsupported")) }
    fn set(&mut self, code: u8, value: u16) -> asusdisplay::Result<()> {
        self.values.lock().unwrap().get_mut(&code).map(|v| v.current = value).ok_or_else(|| format!("0x{code:02X} unsupported"))
    }
    fn capabilities(&mut self) -> asusdisplay::Result<String> { Ok(self.caps.clone()) }
}

/// Values as the probe read them before any change: unmuted, power LED off, no locks, auto input on, OSD 30 s / 20 %.
fn xg27aqdmes() -> (Monitor, Values) {
    let values: HashMap<u8, Vcp> = [(0x10, 40, 100), (0x8D, 2, 2), (0xDC, 5, 0x020A), (0xE9, 0x141E, 0x6478), (0xEF, 0x00B1, 0x0217), (0xFC, 0x0810, 0x081F), (0xFD, 0x7829, 0x787D), (0xFF, 0x0030, 103)]
        .into_iter().map(|(c, current, max)| (c, Vcp { current, max })).collect();
    let values = Arc::new(Mutex::new(values));
    let edid = Edid { manufacturer: "AUS".into(), name: Some("XG27AQDMES".into()), serial: None };
    let mut m = Monitor::new(Box::new(FakeDdc { values: values.clone(), caps: XG27AQDMES_CAPS.into() }), "fake".into(), None, Some(edid), None);
    m.set_skip_sleeps(true);
    (m, values)
}

fn text(m: &mut Monitor, key: &str) -> String { let f = m.feature(key).unwrap(); m.read(&f).unwrap().text }
fn set(m: &mut Monitor, key: &str, v: &str) { let f = m.feature(key).unwrap(); m.write(&f, v, false).unwrap(); }

#[test]
fn all_system_controls_are_offered() {
    let (mut m, _) = xg27aqdmes();
    let keys: Vec<&str> = m.features(false).iter().map(|f| f.key).collect();
    for k in ["mute", "power-indicator", "power-key-lock", "key-lock", "auto-input", "osd-timeout", "osd-transparency"] { assert!(keys.contains(&k), "missing {k}: {keys:?}"); }
}

#[test]
fn reads_the_probed_state() {
    let (mut m, _) = xg27aqdmes();
    assert_eq!(text(&mut m, "mute"), "Off");
    assert_eq!([text(&mut m, "power-indicator"), text(&mut m, "power-key-lock"), text(&mut m, "key-lock"), text(&mut m, "auto-input")], ["off", "off", "off", "on"]);
    assert_eq!([text(&mut m, "osd-timeout"), text(&mut m, "osd-transparency")], ["30 / 120", "20 / 100"]);
}

#[test]
fn each_switch_changes_only_its_own_bit() {
    let (mut m, values) = xg27aqdmes();
    let fc = |v: &Values| v.lock().unwrap()[&0xFC].current;
    set(&mut m, "power-indicator", "on"); assert_eq!(fc(&values), 0x0811);
    set(&mut m, "key-lock", "on"); assert_eq!(fc(&values), 0x0815);
    set(&mut m, "key-lock", "off"); assert_eq!(fc(&values), 0x0811);
    set(&mut m, "auto-input", "off"); assert_eq!(fc(&values), 0x0801);
    set(&mut m, "mute", "on"); assert_eq!(values.lock().unwrap()[&0x8D].current, 1);
}

#[test]
fn osd_sliders_write_their_own_byte_of_0xe9() {
    // Probe: timeout 30 -> 20 s gave 0x141E -> 0x1414; transparency 20 -> 60 gave 0x141E -> 0x3C1E.
    let (mut m, values) = xg27aqdmes();
    let e9 = |v: &Values| v.lock().unwrap()[&0xE9].current;
    set(&mut m, "osd-timeout", "20"); assert_eq!(e9(&values), 0x1414);
    set(&mut m, "osd-transparency", "60"); assert_eq!(e9(&values), 0x3C14);
    set(&mut m, "osd-timeout", "+10"); assert_eq!(e9(&values), 0x3C1E);
    let f = m.feature("osd-timeout").unwrap();
    assert!(m.write(&f, "130", false).is_err(), "timeout above the monitor's 120 s maximum must be refused");
    assert_eq!(e9(&values), 0x3C1E);
}

#[test]
fn profiles_never_capture_the_key_locks() {
    let (mut m, _) = xg27aqdmes();
    let p = profiles::capture_profile(&mut m, "test").unwrap();
    assert!(!p.vcp_values.contains_key("0xFC"), "applying a profile could lock the joystick: {:?}", p.vcp_values.keys());
    assert!(!m.capture_compare_snapshot().contains_key(&0xFC));
}

#[test]
fn switches_stay_off_non_gaming_monitors() {
    let caps = "(prot(monitor)type(LCD)model(PA32QCV)vcp(10 12 8D(01 02) E3 E9 EF FC(001F) FF)mccs_ver(2.2))";
    let values: HashMap<u8, Vcp> = [(0x10, 50, 100), (0x8D, 2, 2), (0xEF, 0x00B1, 0x0217), (0xFC, 0, 0x1F), (0xFF, 1, 1)].into_iter().map(|(c, current, max)| (c, Vcp { current, max })).collect();
    let edid = Edid { manufacturer: "AUS".into(), name: Some("PA32QCV".into()), serial: None };
    let mut m = Monitor::new(Box::new(FakeDdc { values: Arc::new(Mutex::new(values)), caps: caps.into() }), "fake".into(), None, Some(edid), None);
    let keys: Vec<&str> = m.features(false).iter().map(|f| f.key).collect();
    assert!(keys.contains(&"mute"), "Mute is standard MCCS: {keys:?}");
    assert!(!keys.contains(&"key-lock") && !keys.contains(&"osd-timeout"), "0xFC/0xE9 meanings are only probed on ROG monitors: {keys:?}");
}

#[test]
fn an_osd_byte_reading_0xfe_shows_as_unavailable_on_its_own() {
    // ASUS marks an unavailable value with 0xFE; for a shared code that applies per byte, like the other packed settings.
    let (mut m, values) = xg27aqdmes();
    values.lock().unwrap().get_mut(&0xE9).unwrap().current = 0xFE1E;
    let (timeout, transparency) = (m.feature("osd-timeout").unwrap(), m.feature("osd-transparency").unwrap());
    assert!(!m.read(&timeout).unwrap().unavailable);
    assert!(m.read(&transparency).unwrap().unavailable);
}
