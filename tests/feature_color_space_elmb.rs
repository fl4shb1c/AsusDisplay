//! Display Color Space (0xDC high byte) and ELMB (0xEE), probed on an XG27AQDMES (firmware 103).
//! GameVisual mode is 0xDC's low byte: writing it must leave the colour space alone.

use std::{collections::HashMap, sync::{Arc, Mutex}};
use asusdisplay::{Ddc, Edid, Monitor, Vcp};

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

fn monitor(model: &str, caps: &str, entries: &[(u8, u16, u16)]) -> (Monitor, Values) {
    let values = Arc::new(Mutex::new(entries.iter().map(|&(c, current, max)| (c, Vcp { current, max })).collect::<HashMap<_, _>>()));
    let edid = Edid { manufacturer: "AUS".into(), name: Some(model.into()), serial: None };
    let mut m = Monitor::new(Box::new(FakeDdc { values: values.clone(), caps: caps.into() }), "fake".into(), None, Some(edid), None);
    m.set_skip_sleeps(true);
    (m, values)
}

/// As probed: Racing mode (0x05) in Wide Gamut (0x00), ELMB off (0xEE reads max 0 while off), Adaptive-Sync on.
fn xg27aqdmes(dc: u16) -> (Monitor, Values) {
    monitor("XG27AQDMES", XG27AQDMES_CAPS, &[(0x10, 40, 100), (0xDC, dc, 0x020A), (0xEE, 0, 0), (0xEF, 0x00B1, 0x0217), (0xFD, 0x7829, 0x787D), (0xFF, 0x0030, 103)])
}

fn text(m: &mut Monitor, key: &str) -> String { let f = m.feature(key).unwrap(); m.read(&f).unwrap().text }
fn set(m: &mut Monitor, key: &str, v: &str) { let f = m.feature(key).unwrap(); m.write(&f, v, false).unwrap(); }

#[test]
fn reads_colour_space_and_mode_from_their_own_bytes() {
    // Probe: Wide Gamut 0x0005, sRGB 0x0105, DCI-P3 0x0205, all in Racing mode.
    for (dc, space) in [(0x0005, "Wide Gamut"), (0x0105, "sRGB"), (0x0205, "DCI-P3")] {
        let (mut m, _) = xg27aqdmes(dc);
        assert_eq!((text(&mut m, "color-space"), text(&mut m, "mode")), (space.to_string(), "Racing".to_string()));
    }
}

#[test]
fn changing_gamevisual_keeps_the_colour_space() {
    // Before this change, a GameVisual write sent the whole 0xDC value and reset an sRGB/DCI-P3 user to Wide Gamut.
    let (mut m, values) = xg27aqdmes(0x0105);
    set(&mut m, "mode", "fps");
    assert_eq!(values.lock().unwrap()[&0xDC].current, 0x0107);
}

#[test]
fn changing_colour_space_keeps_the_mode() {
    let (mut m, values) = xg27aqdmes(0x0005);
    set(&mut m, "color-space", "dci-p3");
    assert_eq!(values.lock().unwrap()[&0xDC].current, 0x0205);
    set(&mut m, "color-space", "wide-gamut");
    assert_eq!(values.lock().unwrap()[&0xDC].current, 0x0005);
}

#[test]
fn elmb_reads_and_writes_0xee() {
    let (mut m, values) = xg27aqdmes(0x0005);
    assert_eq!(text(&mut m, "elmb"), "Off");
    set(&mut m, "elmb", "on");
    assert_eq!(values.lock().unwrap()[&0xEE].current, 1);
}

#[test]
fn older_gaming_monitors_are_unchanged() {
    // Legacy VCP table: 0xEE is Power Saving, 0xDC holds only the mode and is written whole.
    let caps = "(prot(monitor)type(LCD)model(XG27AQ)vcp(10 12 DC(01 02 04 05 06 07 08) EE(00 01) EF FF)mccs_ver(2.2))";
    let (mut m, values) = monitor("XG27AQ", caps, &[(0x10, 50, 100), (0xDC, 0x0005, 8), (0xEE, 0, 1), (0xEF, 0x00B1, 0x0110), (0xFF, 1, 1)]);
    let keys: Vec<&str> = m.features(false).iter().map(|f| f.key).collect();
    assert!(!keys.contains(&"color-space") && !keys.contains(&"elmb") && keys.contains(&"power-saving"), "{keys:?}");
    let mode = m.feature("mode").unwrap();
    assert!(!mode.packed);
    m.write(&mode, "fps", false).unwrap();
    assert_eq!(values.lock().unwrap()[&0xDC].current, 0x0007);
}
