//! Background worker thread owning DDC/CI monitor handles, cached HID peripherals, and automation loops.
mod automation; mod monitor_ops; mod peripherals; pub mod protocol;
#[cfg(test)] mod tests_picture_links;
pub use protocol::*;

use std::{collections::{BTreeMap, HashMap, HashSet, VecDeque}, sync::mpsc::{self, Receiver, RecvTimeoutError, Sender}, thread, time::{Duration, Instant}};
use asusdisplay::{
    Feature, Kind, Monitor, Options, Reading, appsync::{self, AppSyncConfig}, dial::DialDevice,
    lightbar::{self, LightBar, LightBarAutoConfig, LightBarAutoMode, LightBarHwState, LightBarPreset},
    multiframe::{self, MultiFrameConfig}, os_controls::DisplayOsInfo, protocol::{parse_bool, parse_number, sanitize_sleep_multiplier},
    schedule::{self, ScheduleConfig}, zenscreen::{self, ZenScreenConfig, ZenScreenController},
};
use crate::state::GuiSettings;

macro_rules! fwd { ($($m:ident($t:ty => $v:ident)),* $(,)?) => { $(pub fn $m(&self, c: $t) { self.send(WorkerCommand::$v(c)); })* }; }

#[derive(Clone)]
pub struct WorkerHandle { pub cmd_tx: Sender<WorkerCommand> }
impl WorkerHandle {
    pub fn send(&self, cmd: WorkerCommand) { let _ = self.cmd_tx.send(cmd); }
    fwd!(monitor(MonitorCmd => Monitor), profile(ProfileCmd => Profile), lightbar(LightBarCmd => LightBar), proart(ProArtCmd => ProArt), os(OsCmd => Os), config(ConfigCmd => Config), update(UpdateCmd => Update));
}

fn due(last: &mut Instant, iv: Duration) -> bool { if last.elapsed() >= iv { *last = Instant::now(); true } else { false } }

pub(crate) struct WorkerState {
    pub(crate) monitors: Vec<Monitor>, pub(crate) loaded: HashSet<usize>, pub(crate) retried: HashSet<String>, pub(crate) active_monitor: usize,
    pub(crate) sleep_multiplier: f64, pub(crate) mode_sync: bool, pub(crate) show_unsupported: bool, pub(crate) os_displays: Vec<DisplayOsInfo>,
    pub(crate) display_sig: Vec<(String, u32, u32)>, pub(crate) appsync_config: AppSyncConfig, pub(crate) appsync_poll_ms: u64,
    pub(crate) last_appsync_key: Option<(Option<String>, Vec<usize>)>, pub(crate) schedule_config: ScheduleConfig,
    pub(crate) last_schedule_key: Option<(Option<String>, Vec<usize>)>, pub(crate) idle_dim_minutes: u16, pub(crate) idle_dim_level: u16,
    pub(crate) idle_saved_brightness: Option<Vec<(String, u16)>>, pub(crate) auto_rotate_enabled: bool, pub(crate) last_orientations: HashMap<String, u16>,
    pub(crate) compare_baselines: HashMap<usize, BTreeMap<u8, u16>>, pub(crate) compare_live: HashMap<usize, BTreeMap<u8, u16>>,
    pub(crate) last_pip_mode: u16, pub(crate) ez_osd_open: Option<usize>, pub(crate) lightbar_devs: Vec<LightBar>, pub(crate) lightbar_state: LightBarHwState,
    pub(crate) lightbar_presets: Vec<LightBarPreset>, pub(crate) lightbar_auto: LightBarAutoConfig, pub(crate) lightbar_last_auto: Option<String>,
    pub(crate) lightbar_screen_off: bool, pub(crate) dial_dev: Option<DialDevice>, pub(crate) zenscreen_cfg: ZenScreenConfig,
    pub(crate) zenscreen_ctrl: ZenScreenController, pub(crate) zenscreen_dirty: bool, pub(crate) multiframe_cfg: MultiFrameConfig,
    pub(crate) auto_check_updates: bool, pub(crate) ev_tx: async_channel::Sender<WorkerEvent>,
}

impl WorkerState {
    fn new(s: &GuiSettings, ev_tx: async_channel::Sender<WorkerEvent>) -> Self {
        Self {
            monitors: Vec::new(), loaded: HashSet::new(), retried: HashSet::new(), active_monitor: 0,
            sleep_multiplier: sanitize_sleep_multiplier(s.sleep_multiplier), mode_sync: s.mode_sync, show_unsupported: std::env::args().any(|a| a == "--all-vcp"),
            os_displays: Vec::new(), display_sig: Vec::new(), appsync_config: appsync::load_appsync_config(), appsync_poll_ms: s.appsync_poll_ms.clamp(500, 60_000),
            last_appsync_key: None, schedule_config: schedule::load_schedule_config(), last_schedule_key: None, idle_dim_minutes: s.idle_dim_minutes,
            idle_dim_level: s.idle_dim_level.min(100), idle_saved_brightness: None, auto_rotate_enabled: s.auto_rotate, last_orientations: HashMap::new(),
            compare_baselines: HashMap::new(), compare_live: HashMap::new(), last_pip_mode: 1, ez_osd_open: None, lightbar_devs: Vec::new(),
            lightbar_state: LightBarHwState::default(), lightbar_presets: lightbar::load_presets_for(None), lightbar_auto: lightbar::load_auto_config(),
            lightbar_last_auto: None, lightbar_screen_off: false, dial_dev: None, zenscreen_cfg: zenscreen::load_config(),
            zenscreen_ctrl: ZenScreenController::default(), zenscreen_dirty: false, multiframe_cfg: multiframe::load_config(), auto_check_updates: s.auto_check_updates, ev_tx,
        }
    }

    pub(crate) fn options(&self) -> Options { Options { sleep_multiplier: self.sleep_multiplier, ..Default::default() } }
    pub(crate) fn emit(&self, ev: WorkerEvent) { let _ = self.ev_tx.try_send(ev); }
    pub(crate) fn emit_status(&self, msg: impl Into<String>, is_error: bool) { self.emit(WorkerEvent::StatusMessage { message: msg.into(), is_error }); }

    fn send_fast_startup(&mut self) {
        self.emit(WorkerEvent::ProfilesUpdated { profiles: asusdisplay::profiles::list_profiles() });
        self.emit(WorkerEvent::AppSyncUpdated { config: self.appsync_config.clone(), active_rule: None });
        self.emit(WorkerEvent::ScheduleUpdated { config: self.schedule_config.clone(), active_entry: None });
        self.emit(WorkerEvent::MultiFrameUpdated { config: self.multiframe_cfg.clone() });
        self.emit(WorkerEvent::ZenScreenUpdated { config: self.zenscreen_cfg.clone() });
        self.emit_os_info(); self.discover(false);
    }

    fn finish_deferred_startup(&mut self) {
        self.emit(WorkerEvent::IccProfilesUpdated { profiles: asusdisplay::icc::list_installed_profiles() });
        self.refresh_lightbar(); self.refresh_dial(); self.poll_schedule();
        if self.auto_check_updates { self.spawn_update_check(false, Some(Duration::from_secs(3))); }
    }

    pub(crate) fn take_toggle_batch(&mut self, index: usize, key: &'static str, input: &str, force: bool, pending: &mut VecDeque<WorkerCommand>) -> Option<Vec<(&'static str, u16, bool)>> {
        let fd_bit = |m: &mut Monitor, k: &str| m.feature(k).filter(|f| f.kind == Kind::Toggle && !f.force && f.code == 0xFD && f.bit != 0).map(|f| f.bit);
        let mut batch = vec![(key, fd_bit(self.monitors.get_mut(index)?, key)?, (!force).then(|| parse_bool(input)).flatten()?)];
        while let Some(WorkerCommand::Monitor(MonitorCmd::Write { index: i, key: k, input: inp, force: frc })) = pending.front() {
            let Some(on) = (*i == index && !*frc).then(|| parse_bool(inp)).flatten() else { break };
            let Some(bit) = self.monitors.get_mut(index).and_then(|m| fd_bit(m, k)) else { break };
            let k = *k; pending.pop_front(); batch.push((k, bit, on));
        }
        (batch.len() > 1).then_some(batch)
    }
}

pub(crate) fn mode_matches(f: &Feature, r: &Reading, input: &str) -> bool {
    let t = input.trim();
    r.selected.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(t)) || (t.eq_ignore_ascii_case("srgb") && r.selected.as_deref() == Some("srgb-cal"))
        || parse_number(t).and_then(|n| u16::try_from(n).ok()).is_some_and(|v| (r.current & f.mask) == (v & f.mask))
}

pub(crate) fn check_interrupt(index: usize, rx: &Receiver<WorkerCommand>, pending: &mut VecDeque<WorkerCommand>) -> bool {
    coalesce(rx, pending);
    pending.iter().any(|c| matches!(c, WorkerCommand::Shutdown | WorkerCommand::Monitor(MonitorCmd::Discover { .. }))
        || matches!(c, WorkerCommand::Monitor(MonitorCmd::Write { index: i, key, .. }) if *i == index && matches!(*key, "mode" | "color-temp" | "reset"))
        || matches!(c, WorkerCommand::Profile(ProfileCmd::Apply { index: i, .. }) if *i == index))
}

pub(crate) fn has_pending_write(index: usize, key: &str, pending: &VecDeque<WorkerCommand>) -> bool {
    pending.iter().any(|c| matches!(c, WorkerCommand::Monitor(MonitorCmd::Write { index: i, key: k, .. }) if *i == index && *k == key)
        || matches!(c, WorkerCommand::Monitor(MonitorCmd::StepBrightness { index: i, .. }) if *i == index && key == "brightness"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CoalesceKey { MonitorWrite(usize, &'static str), LightBarFront, LightBarRgb }

fn coalesce_key(cmd: &WorkerCommand) -> Option<CoalesceKey> {
    match cmd {
        WorkerCommand::Monitor(MonitorCmd::Write { index, key, input, .. }) => {
            let t = input.trim();
            (!matches!(*key, "osd" | "gameplus-position" | "reset") && !t.starts_with(['+', '-']) && !t.eq_ignore_ascii_case("toggle")).then_some(CoalesceKey::MonitorWrite(*index, key))
        }
        WorkerCommand::LightBar(LightBarCmd::SetFront { .. } | LightBarCmd::SetBrightness { .. }) => Some(CoalesceKey::LightBarFront),
        WorkerCommand::LightBar(LightBarCmd::SetRgb { .. }) => Some(CoalesceKey::LightBarRgb), _ => None,
    }
}

fn is_barrier(cmd: &WorkerCommand) -> bool {
    use {LightBarCmd as L, MonitorCmd as M, ProfileCmd as P, WorkerCommand as W};
    matches!(cmd, W::Shutdown | W::DaemonCli { .. } | W::Profile(P::Save { .. } | P::Apply { .. } | P::Restore { .. })
        | W::Monitor(M::Discover { .. } | M::Load { .. } | M::CommitCompareBaseline { .. } | M::CompareHold { .. } | M::ExecuteHotkey { .. } | M::OsdOperate { .. } | M::StepBrightness { .. })
        | W::LightBar(L::Refresh | L::SetPower { .. } | L::ApplyPreset { .. } | L::SavePreset { .. } | L::ResetPreset { .. }))
}

pub(crate) fn coalesce(rx: &Receiver<WorkerCommand>, pending: &mut VecDeque<WorkerCommand>) {
    pending.extend(rx.try_iter());
    let (mut out, mut seg) = (VecDeque::with_capacity(pending.len()), 0usize);
    for cmd in pending.drain(..) {
        if is_barrier(&cmd) { out.push_back(cmd); seg = out.len(); continue; }
        match coalesce_key(&cmd) {
            Some(ck @ CoalesceKey::MonitorWrite(_, "mode" | "color-temp")) => { if out.back().and_then(coalesce_key) == Some(ck) { out.pop_back(); } out.push_back(cmd); seg = out.len(); }
            Some(ck) => { if let Some(rel) = out.range(seg..).position(|c| coalesce_key(c) == Some(ck)) { out.remove(seg + rel); } out.push_back(cmd); }
            None => { let after = matches!(cmd, WorkerCommand::Monitor(MonitorCmd::Write { .. })); out.push_back(cmd); if after { seg = out.len(); } }
        }
    }
    *pending = out;
}

pub fn spawn_worker(settings: &GuiSettings) -> (WorkerHandle, async_channel::Receiver<WorkerEvent>) {
    let ((cmd_tx, cmd_rx), (ev_tx, ev_rx), settings) = (mpsc::channel(), async_channel::unbounded(), settings.clone());
    let _ = thread::Builder::new().name("asusdisplay-worker".into()).spawn(move || {
        use WorkerCommand as W;
        let (mut st, mut pending, mut deferred, mut tk) = (WorkerState::new(&settings, ev_tx), VecDeque::new(), true, [Instant::now(); 8]);
        st.send_fast_startup();
        loop {
            coalesce(&cmd_rx, &mut pending);
            let cmd = match pending.pop_front() {
                Some(c) => Some(c), None if st.prewarm_next() => None,
                None if deferred => { deferred = false; st.finish_deferred_startup(); None }
                None => match cmd_rx.recv_timeout(Duration::from_millis(250)) { Ok(c) => { pending.push_back(c); continue; } Err(RecvTimeoutError::Timeout) => None, Err(RecvTimeoutError::Disconnected) => break },
            };
            if let Some(cmd) = cmd {
                match cmd {
                    W::Monitor(c) => st.handle_monitor_cmd(c, &cmd_rx, &mut pending), W::Profile(c) => st.handle_profile_cmd(c),
                    W::LightBar(c) => st.handle_lightbar_cmd(c), W::ProArt(c) => st.handle_proart_cmd(c), W::Os(c) => st.handle_os_cmd(c), W::Config(c) => st.handle_config_cmd(c),
                    W::Update(c) => { if matches!(c, UpdateCmd::Check { .. }) { tk[7] = Instant::now(); } st.handle_update_cmd(c); }
                    W::DaemonCli { req, reply_tx } => { let _ = reply_tx.send(st.handle_daemon_cli(req)); }
                    W::Shutdown => { st.restore_idle_brightness(); break; }
                }
            }
            let (app_due, pauto_due) = (due(&mut tk[0], Duration::from_millis(st.appsync_poll_ms.clamp(500, 60_000))), due(&mut tk[5], Duration::from_secs(5)));
            let procs = ((app_due && st.appsync_config.enabled && !st.monitors.is_empty()) || (pauto_due && !st.lightbar_devs.is_empty() && st.lightbar_auto.mode == LightBarAutoMode::AppSync)).then(appsync::running_apps_with_monitor);
            if app_due { st.poll_appsync(procs.as_ref()); }
            if due(&mut tk[1], Duration::from_secs(15)) { st.poll_schedule(); }
            if (st.idle_dim_minutes > 0 || st.idle_saved_brightness.is_some()) && due(&mut tk[2], Duration::from_secs(2)) { st.poll_idle_dim(); }
            if cfg!(windows) && pending.is_empty() && due(&mut tk[3], Duration::from_secs(5)) { st.check_displays(); }
            if due(&mut tk[4], Duration::from_secs(3)) { st.poll_auto_rotate(); }
            if pauto_due { st.poll_lightbar_automation(procs.as_ref()); st.poll_zenscreen(); }
            if due(&mut tk[6], Duration::from_secs(15)) { st.poll_peripheral_reconnect(); }
            if st.auto_check_updates && due(&mut tk[7], Duration::from_secs(6 * 3600)) { st.spawn_update_check(false, None); }
            st.poll_dial_linux();
        }
    });
    (WorkerHandle { cmd_tx }, ev_rx)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn w(key: &'static str, input: &str) -> WorkerCommand { WorkerCommand::Monitor(MonitorCmd::Write { index: 0, key, input: input.into(), force: false }) }
    #[test]
    fn coalesce_preserves_barriers_relatives_toggles_and_actions() {
        let ((tx, rx), mut p) = (mpsc::channel(), VecDeque::new());
        for cmd in [w("brightness", "10"), w("contrast", "5"), w("brightness", "40"), WorkerCommand::Profile(ProfileCmd::Save { index: 0, name: "A".into() }), w("brightness", "80"), w("brightness", "+5"), w("brightness", "+5"), w("vrr", "toggle"), w("vrr", "toggle"), w("osd", "up"), w("osd", "up"), w("gameplus-position", "up"), w("gameplus-position", "up"), WorkerCommand::LightBar(LightBarCmd::SetFront { on: true, brightness: 20, kelvin: 4600 }), WorkerCommand::LightBar(LightBarCmd::SetRgb { on: true, effect: RgbEffect::Static, r: 10, g: 0, b: 0 }), WorkerCommand::LightBar(LightBarCmd::SetFront { on: true, brightness: 90, kelvin: 4600 }), WorkerCommand::LightBar(LightBarCmd::Refresh)] { tx.send(cmd).unwrap(); }
        coalesce(&rx, &mut p);
        let got: Vec<String> = p.iter().map(|c| match c {
            WorkerCommand::Monitor(MonitorCmd::Write { key, input, .. }) => format!("{key}={input}"), WorkerCommand::Profile(ProfileCmd::Save { name, .. }) => format!("save:{name}"),
            WorkerCommand::LightBar(LightBarCmd::SetFront { brightness, .. }) => format!("lb-f:{brightness}"), WorkerCommand::LightBar(LightBarCmd::SetRgb { r, .. }) => format!("lb-r:{r}"),
            WorkerCommand::LightBar(LightBarCmd::Refresh) => "lb-ref".into(), _ => "other".into(),
        }).collect();
        assert_eq!(got, ["contrast=5", "brightness=40", "save:A", "brightness=80", "brightness=+5", "brightness=+5", "vrr=toggle", "vrr=toggle", "osd=up", "osd=up", "gameplus-position=up", "gameplus-position=up", "lb-r:10", "lb-f:90", "lb-ref"]);
    }
    #[test]
    fn interrupt_preempts_stale_reloads_and_tracks_pending_writes() {
        let ((tx, rx), mut p) = (mpsc::channel(), VecDeque::new());
        tx.send(w("brightness", "65")).unwrap();
        assert!(!check_interrupt(0, &rx, &mut p) && has_pending_write(0, "brightness", &p) && !has_pending_write(0, "contrast", &p));
        tx.send(w("mode", "fps")).unwrap();
        assert!(check_interrupt(0, &rx, &mut p) && !check_interrupt(1, &rx, &mut p));
    }
}
