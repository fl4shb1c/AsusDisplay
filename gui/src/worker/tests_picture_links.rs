//! Settings the firmware changes together: ELMB switches Adaptive-Sync off (and back), and Display Color Space re-maps
//! the picture. The GUI must re-read the partner setting, not keep showing its old value.

use std::{collections::HashMap, sync::{Arc, Mutex}};
use asusdisplay::{Ddc, Edid, Monitor, Vcp};
use crate::state::GuiSettings;
use crate::worker::{WorkerState, protocol::{FeatureState, WorkerEvent}};

const CAPS: &str = "(prot(monitor)type(LCD)model(XG27AQDMES)vcp(10 DC(0000 0100 0200 01 02 04 05 06 07 08 09 0A) EE EF FD(787D) FF)mccs_ver(2.17))";

struct LinkedDdc { values: Arc<Mutex<HashMap<u8, Vcp>>> }
impl Ddc for LinkedDdc {
    fn get(&mut self, code: u8) -> asusdisplay::Result<Vcp> { self.values.lock().unwrap().get(&code).copied().ok_or_else(|| format!("0x{code:02X} unsupported")) }
    fn set(&mut self, code: u8, value: u16) -> asusdisplay::Result<()> {
        let mut v = self.values.lock().unwrap();
        v.get_mut(&code).ok_or_else(|| format!("0x{code:02X} unsupported"))?.current = value;
        if code == 0xEE && value == 1 && v[&0x10].current == 41 { v.get_mut(&0xEE).unwrap().current = 0; return Ok(()); } // marker: not at 120 Hz, ELMB ignored
        match code {
            0xEE if value == 1 => v.get_mut(&0xFD).unwrap().current &= !0x0001,     // ELMB on: Adaptive-Sync off (probed)
            0xFD if value & 0x0001 != 0 => v.get_mut(&0xEE).unwrap().current = 0,   // Adaptive-Sync on: ELMB off (manual)
            0xDC if value >> 8 == 0x01 => v.get_mut(&0x10).unwrap().current = 80,   // sRGB: firmware picks its own brightness
            _ => {}
        }
        Ok(())
    }
    fn capabilities(&mut self) -> asusdisplay::Result<String> { Ok(CAPS.into()) }
}

fn worker(elmb: u16, fd: u16) -> (WorkerState, async_channel::Receiver<WorkerEvent>) {
    let values = [(0x10, 40, 100), (0xDC, 0x0005, 0x020A), (0xEE, elmb, 1), (0xEF, 0x00B1, 0x0217), (0xFD, fd, 0x787D), (0xFF, 0x0030, 103)]
        .into_iter().map(|(c, current, max)| (c, Vcp { current, max })).collect();
    let edid = Edid { manufacturer: "AUS".into(), name: Some("XG27AQDMES".into()), serial: None };
    let mut m = Monitor::new(Box::new(LinkedDdc { values: Arc::new(Mutex::new(values)) }), "fake".into(), None, Some(edid), None);
    m.set_skip_sleeps(true);
    let (tx, rx) = async_channel::unbounded();
    let mut st = WorkerState::new(&GuiSettings::default(), tx);
    st.monitors = vec![m];
    (st, rx)
}

fn updates(rx: &async_channel::Receiver<WorkerEvent>) -> Vec<FeatureState> {
    let mut out = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        match ev { WorkerEvent::FeatureUpdated { feature, .. } => out.push(feature), WorkerEvent::FeaturesUpdated { features, .. } => out.extend(features), _ => {} }
    }
    out
}

#[test]
fn turning_elmb_on_refreshes_adaptive_sync() {
    let (mut st, rx) = worker(0, 0x7829);
    st.write(0, "elmb", "on", false);
    assert!(updates(&rx).iter().any(|f| f.key == "vrr" && !f.on), "GUI still shows Adaptive-Sync on after ELMB turned it off");
}

#[test]
fn turning_adaptive_sync_on_refreshes_elmb() {
    let (mut st, rx) = worker(1, 0x7828);
    st.write(0, "vrr", "on", false);
    assert!(updates(&rx).iter().any(|f| f.key == "elmb" && f.selected.as_deref() == Some("off")), "GUI still shows ELMB on after Adaptive-Sync turned it off");
}

#[test]
fn changing_colour_space_refreshes_the_picture() {
    let (mut st, rx) = worker(0, 0x7829);
    st.write(0, "color-space", "srgb", false);
    assert!(updates(&rx).iter().any(|f| f.key == "brightness" && f.current == 80), "brightness left stale after the colour space changed it");
}

#[test]
fn a_refused_elmb_says_why() {
    // At 240 Hz the monitor ignores ELMB (confirmed on an XG27AQDMES): the user gets a reason, not a silent flip back.
    let (mut st, rx) = worker(0, 0x7829);
    st.monitors[0].set_vcp(0x10, 41).unwrap();
    st.write(0, "elmb", "on", false);
    let msgs: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok()).filter_map(|e| match e { WorkerEvent::StatusMessage { message, .. } => Some(message), _ => None }).collect();
    assert!(msgs.iter().any(|m| m.contains("120 Hz")), "{msgs:?}");
}
