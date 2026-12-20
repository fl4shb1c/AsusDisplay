//! Worker command/event protocol, `MonitorInfo`, `FeatureState`, structured `LockReason`, and 16-bit caps choice filtering.
use std::{path::PathBuf, sync::mpsc::SyncSender};
use asusdisplay::{
    Choice, Feature, Kind, Monitor, ProductLine, Reading, appsync::{AppSyncConfig, InstalledApp}, color_report::FactoryColorReport,
    daemon_ipc::{DaemonReply, DaemonRequest}, dial::{DialInfo, DialMode}, firmware::FirmwareCheckResult, hotkeys_config::HotkeyAction,
    lightbar::{Effect, LightBarAutoConfig, LightBarHwState, LightBarPreset}, multiframe::MultiFrameConfig,
    os_controls::{DisplayOsInfo, OsThemes}, profiles::MonitorProfile, schedule::ScheduleConfig, updater::UpdateInfo, zenscreen::ZenScreenConfig,
};

pub type RgbEffect = Effect;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    pub id: String, pub model_name: String, pub connector: String, pub serial: Option<String>,
    pub product_line: ProductLine, pub is_oled: bool, pub is_dock: bool, pub is_self_calibration: bool,
}
impl MonitorInfo {
    pub(crate) fn from_monitor(m: &Monitor) -> Self {
        Self { id: m.id.clone(), model_name: m.model.clone(), connector: m.connector.clone().unwrap_or_default(), serial: m.edid.as_ref().and_then(|e| e.serial.clone()), product_line: m.product_line(), is_oled: m.is_oled(), is_dock: m.is_dock(), is_self_calibration: m.is_self_calibration() }
    }
}

#[derive(Debug, Clone)]
pub struct LightBarSnapshot { pub state: LightBarHwState, pub count: usize, pub presets: Vec<LightBarPreset>, pub auto_config: LightBarAutoConfig, pub active_preset: Option<String> }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LockReason { OsHdrActive, NoHdrSignal, ColorTempNotUser, PictureMode(String), Unavailable, Other(String) }
impl LockReason {
    pub fn display_text(&self) -> String {
        match self {
            Self::OsHdrActive => "Locked while OS HDR is active".into(), Self::NoHdrSignal => "No HDR signal detected — enable OS HDR first".into(),
            Self::ColorTempNotUser => "Set Color Temperature to User".into(), Self::PictureMode(m) if !m.is_empty() => format!("Not available in {m} mode"),
            Self::PictureMode(_) => "Not available in this picture mode".into(), Self::Unavailable => "Not currently available".into(), Self::Other(msg) => msg.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FeatureState {
    pub key: &'static str, pub label: &'static str, pub group: &'static str, pub kind: Kind, pub note: Option<&'static str>, pub force: bool,
    pub choices: Vec<Choice>, pub current: u16, pub max: u16, pub text: String, pub on: bool, pub selected: Option<String>, pub lock_reason: Option<LockReason>, pub supported: bool,
}
impl FeatureState {
    #[inline] pub fn is_locked(&self) -> bool { self.lock_reason.is_some() }
    pub fn is_scaled_readout(&self) -> bool { self.kind == Kind::Continuous && !self.text.is_empty() && self.text != format!("{} / {}", self.current, self.max) }
    /// Optimistically sets `current`, keeping a plain `"cur / max"` text in step so the readout
    /// isn't mistaken for a scaled one and frozen at the pre-write value. Scaled text (nits, Kelvin, …)
    /// is left alone: the worker re-reads those after the write.
    pub fn set_current(&mut self, v: u16) {
        let plain = !self.is_scaled_readout();
        self.current = v;
        if plain && !self.text.is_empty() { self.text = format!("{} / {}", v, self.max); }
    }
    pub(crate) fn from_reading(f: &Feature, declared: Option<&[u16]>, reading: Result<Reading, String>, os_hdr: bool, mode: Option<&str>) -> Self {
        let mut s = Self { key: f.key, label: f.label, group: f.group, kind: f.kind, note: f.note, force: f.force, choices: declared_choices(f, declared), current: 0, max: 0, text: String::new(), on: false, selected: None, lock_reason: None, supported: true };
        match reading {
            Ok(r) => { if r.unavailable { s.lock_reason = Some(classify_lock(f, &r.text, os_hdr, mode)); } (s.current, s.max, s.on, s.selected, s.text) = (r.current, r.max, r.on.unwrap_or(false), r.selected, r.text); }
            Err(_) if f.kind == Kind::Action => {}
            Err(reason) => { s.supported = false; s.lock_reason = Some(LockReason::Other(reason)); }
        }
        s
    }
}

fn classify_lock(f: &Feature, text: &str, os_hdr: bool, mode: Option<&str>) -> LockReason {
    if f.key == "hdr" { return LockReason::NoHdrSignal; }
    if matches!(f.key, "red" | "green" | "blue") && text.eq_ignore_ascii_case("set Color Temperature to User") { return LockReason::ColorTempNotUser; }
    if matches!(text, "n/a" | "n/a in current mode") {
        if !matches!(f.group, "Picture" | "Color" | "Gaming" | "GamePlus") { return LockReason::Unavailable; }
        return if os_hdr && matches!(f.group, "Picture" | "Color") && f.key != "brightness" { LockReason::OsHdrActive } else { LockReason::PictureMode(mode.unwrap_or_default().into()) };
    }
    let mut c = text.chars();
    LockReason::Other(c.next().map(|first| first.to_uppercase().chain(c).collect()).unwrap_or_default())
}

pub(crate) fn declared_choices(f: &Feature, declared: Option<&[u16]>) -> Vec<Choice> {
    let Some(declared) = declared.filter(|d| !d.is_empty()) else { return f.choices.to_vec() };
    let out: Vec<Choice> = f.choices.iter().filter(|c| asusdisplay::device::monitor::choice_is_declared(f, c.raw, declared)).cloned().collect();
    if out.is_empty() { f.choices.to_vec() } else { out }
}

#[derive(Debug, Clone)]
pub enum MonitorCmd {
    Discover { fresh: bool }, Load { index: usize }, SetActive { index: usize }, Write { index: usize, key: &'static str, input: String, force: bool },
    StepBrightness { index: usize, delta: i16 }, ExecuteHotkey { action: HotkeyAction, target_under_cursor: bool }, OsdOperate { index: usize, op: u16 },
    CompareHold { index: usize, active: bool }, CommitCompareBaseline { index: usize }, SetModeSync { enabled: bool }, SetSleepMultiplier { multiplier: f64 },
    SetIdleDim { minutes: u16, level: u16 }, SetAutoRotate { enabled: bool }, GenerateReport { index: usize }, CheckFirmware { index: usize }, DownloadFirmware { url: String, dest_dir: PathBuf },
}
#[derive(Debug, Clone)]
pub enum ProfileCmd {
    Save { index: usize, name: String }, Apply { index: usize, name: String }, Delete { name: String },
    Restore { profile: MonitorProfile }, Export { name: String, path: PathBuf, dwc_format: bool }, Import { path: PathBuf },
}
#[derive(Debug, Clone)]
pub enum LightBarCmd {
    Refresh, SetPower { on: bool }, SetBrightness { level: u8 }, SetFront { on: bool, brightness: u8, kelvin: u16 },
    SetRgb { on: bool, effect: RgbEffect, r: u8, g: u8, b: u8 }, ApplyPreset { name: String }, SavePreset { name: String }, ResetPreset { name: String },
}
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum ProArtCmd {
    FetchColorReport { index: usize }, SaveColorReportHtml { report: FactoryColorReport, path: PathBuf }, RefreshIccProfiles,
    InstallIccProfile { path: PathBuf }, LaunchCalibration { index: usize }, RefreshDial, SetDialMode { mode: DialMode }, SetDialVibration { on: bool },
}
#[derive(Debug, Clone)]
pub enum OsCmd {
    RefreshInfo, SetHdr { index: usize, enable: bool }, RotateDisplay { index: usize, degrees: u16 },
    #[cfg_attr(not(windows), allow(dead_code))] SetTaskbarAutoHide { enable: bool },
    SetThemes { system_light: bool, app_light: bool }, SnapActiveZone { display_idx: usize, layout: u8, zone: usize },
}
#[derive(Debug, Clone)]
pub enum ConfigCmd { AppSync(AppSyncConfig), AppSyncPollMs(u64), RefreshInstalledApps, Schedule(ScheduleConfig), MultiFrame(MultiFrameConfig), ZenScreen(ZenScreenConfig), LightBarAuto(LightBarAutoConfig) }
#[derive(Debug, Clone)]
pub enum UpdateCmd { Check { manual: bool }, Apply { info: Box<UpdateInfo> }, SetAutoCheck { enabled: bool } }
#[derive(Debug, Clone)]
pub enum WorkerCommand { Monitor(MonitorCmd), Profile(ProfileCmd), LightBar(LightBarCmd), ProArt(ProArtCmd), Os(OsCmd), Config(ConfigCmd), Update(UpdateCmd), DaemonCli { req: DaemonRequest, reply_tx: SyncSender<DaemonReply> }, Shutdown }

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    MonitorsDiscovered { monitors: Vec<MonitorInfo>, hint: Option<String> }, MonitorLoaded { index: usize, features: Vec<FeatureState> },
    MonitorFailed { index: usize, hint: Option<String> }, FeatureUpdated { index: usize, feature: FeatureState },
    FeaturesUpdated { index: usize, features: Vec<FeatureState> }, WriteFinished { index: usize, key: &'static str },
    LightBarLoaded { snapshot: Option<LightBarSnapshot> }, ProfilesUpdated { profiles: Vec<MonitorProfile> },
    AppSyncUpdated { config: AppSyncConfig, active_rule: Option<String> }, InstalledAppsUpdated { apps: Vec<InstalledApp> },
    ScheduleUpdated { config: ScheduleConfig, active_entry: Option<String> }, FirmwareChecked { index: usize, result: FirmwareCheckResult },
    ColorReportLoaded { index: usize, report: FactoryColorReport }, IccProfilesUpdated { profiles: Vec<PathBuf> },
    DialUpdated { info: Option<DialInfo> }, OsInfoUpdated { displays: Vec<DisplayOsInfo>, themes: OsThemes, taskbar_autohide: Option<bool> },
    MultiFrameUpdated { config: MultiFrameConfig }, ZenScreenUpdated { config: ZenScreenConfig }, ReportGenerated { markdown: String },
    CompareStateChanged { index: usize, comparing: bool }, UpdateChecked { info: UpdateInfo, manual: bool }, UpdateApplying { status: String },
    UpdateApplyFailed { error: String }, UpdateManualRequired { message: String, url: String }, UpdateRestarting { message: String }, StatusMessage { message: String, is_error: bool },
    /// Automation (schedule, AppSync, CLI) changed these settings (`None` = all): fold them into the undo baseline.
    BaselineAccepted { index: usize, keys: Option<Vec<&'static str>> },
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;
    use asusdisplay::protocol::catalog::Table;
    use super::*;
    fn mf(key: &'static str, code: u8, choices: Vec<Choice>) -> Feature {
        Feature { key, label: key, code, kind: Kind::Enum, group: "Picture", choices: Cow::Owned(choices), mask: 0xFFFF, bit: 0, table: Table::Any, packed: false, need: &[], avoid: &[], hide_oled: false, force: false, note: None }
    }
    fn slider_state(current: u16, max: u16, text: &str) -> FeatureState {
        FeatureState { key: "brightness", label: "Brightness", group: "Picture", kind: Kind::Continuous, note: None, force: false, choices: Vec::new(), current, max, text: text.into(), on: false, selected: None, lock_reason: None, supported: true }
    }
    #[test]
    fn optimistic_slider_write_keeps_plain_readout_in_step() {
        // Issue #5: dragging from 50 to 0 left the readout stuck at "50 / 100".
        let mut f = slider_state(50, 100, "50 / 100");
        assert!(!f.is_scaled_readout());
        f.set_current(0);
        assert_eq!((f.current, f.text.as_str(), f.is_scaled_readout()), (0, "0 / 100", false));
        // Scaled readouts keep their text until the worker re-reads them.
        let mut s = slider_state(40, 100, "400 / 1000");
        assert!(s.is_scaled_readout());
        s.set_current(70);
        assert_eq!((s.current, s.text.as_str()), (70, "400 / 1000"));
    }
    #[test]
    fn declared_choices_rejects_false_hdr_high_byte_matches() {
        let hdr = mf("hdr", 0xE2, vec![Choice::borrowed(0x0000, "off", "Off"), Choice::borrowed(0x0101, "cinema", "Cinema"), Choice::borrowed(0x0104, "hdr400", "HDR400"), Choice::borrowed(0x0108, "hdr500", "HDR500"), Choice::borrowed(0x0205, "dolby-bright", "Dolby"), Choice::borrowed(0x0208, "dolby-sw", "Dolby SW")]);
        let names = |f: &Feature, d: &[u16]| declared_choices(f, Some(d)).into_iter().map(|c| c.name.into_owned()).collect::<Vec<_>>();
        assert_eq!(names(&hdr, &[0x0000, 0x0100, 0, 1, 2, 3, 4]), ["off", "cinema", "hdr400"]);
        assert_eq!(names(&hdr, &[1, 2, 3]), ["cinema"]);
        let pa = mf("mode", 0xE3, vec![Choice::borrowed(0x01FF, "native", "Native"), Choice::borrowed(0x05FF, "srgb", "sRGB"), Choice::borrowed(0x0F00, "hdr-pq", "HDR PQ")]);
        assert_eq!(names(&pa, &[0x05, 0x0F]), ["srgb", "hdr-pq"]);
    }

    #[test]
    fn classify_lock_only_blames_picture_mode_for_picture_groups() {
        let mut osd = mf("osd-shortcut-2", 0xFB, vec![]);
        osd.group = "OSD";
        assert_eq!(classify_lock(&osd, "n/a", false, Some("User 1")), LockReason::Unavailable);
        assert_eq!(classify_lock(&osd, "n/a in current mode", false, Some("User 1")), LockReason::Unavailable);
        let pic = mf("contrast", 0x12, vec![]);
        assert_eq!(classify_lock(&pic, "n/a in current mode", false, Some("User 1")), LockReason::PictureMode("User 1".into()));
        assert_eq!(classify_lock(&pic, "n/a in current mode", true, Some("User 1")), LockReason::OsHdrActive);
    }
}
