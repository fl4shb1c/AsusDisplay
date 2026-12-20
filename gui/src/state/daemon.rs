//! Daemon state: O(1) feature index, cached page visibility, batched worker reducer, zero-clone mutators, pending-write tracking, Undo toasts.

use std::{collections::{HashMap, HashSet}, path::PathBuf, time::{Duration, Instant}};
use asusdisplay::{
    Kind, ProductLine, appsync::{AppSyncConfig, InstalledApp}, color_report::FactoryColorReport, dial::DialInfo,
    firmware::FirmwareCheckResult, hotkeys_config::{self, HotkeyConfig}, lightbar::{LightBarAutoConfig, LightBarHwState},
    multiframe::MultiFrameConfig, os_controls::{DisplayOsInfo, OsThemes}, profiles::MonitorProfile,
    schedule::{ScheduleConfig, ScheduleEntry}, updater::UpdateInfo, zenscreen::ZenScreenConfig,
};
use gpui::{ClipboardItem, Context};
use crate::state::{page::{Page, PageScope, compute_visible_mask}, settings::{self, GuiSettings}, undo::{self, Baseline}};
use crate::system::{autostart, gamepad::GamepadManager, hotkeys::HotkeyManager, ipc, overlays::{MultiFrameHookManager, TargetModeManager, flash_monitor_numbers}, tray::{SystemTrayHandle, TrayAction, TrayStateSnapshot}};
use crate::theme::{self, i18n::UiLanguage};
use crate::worker::{ConfigCmd, FeatureState, LightBarCmd, LightBarSnapshot, LockReason, MonitorCmd, MonitorInfo, ProfileCmd, UpdateCmd, WorkerCommand, WorkerEvent, WorkerHandle};

#[derive(Debug, Clone)]
pub enum UndoAction { Profile(MonitorProfile), Schedule(ScheduleConfig), AppSync(AppSyncConfig), Hotkeys(HotkeyConfig) }
#[derive(Debug, Clone)]
pub struct ToastState { pub message: String, pub is_error: bool, pub undo: Option<UndoAction> }

struct MonitorFeatures { list: Vec<FeatureState>, index: HashMap<&'static str, usize> }
impl MonitorFeatures {
    fn from_vec(list: Vec<FeatureState>) -> Self { let index = list.iter().enumerate().map(|(i, f)| (f.key, i)).collect(); Self { list, index } }
    #[inline] fn get(&self, k: &str) -> Option<&FeatureState> { self.index.get(k).and_then(|&i| self.list.get(i)) }
    #[inline] fn get_mut(&mut self, k: &str) -> Option<&mut FeatureState> { self.index.get(k).copied().and_then(|i| self.list.get_mut(i)) }
}

#[inline]
pub fn same_display_id(a: &str, b: &str) -> bool { a.split('#').next().unwrap_or(a).eq_ignore_ascii_case(b.split('#').next().unwrap_or(b)) }
fn parse_trailing_id_num(id: &str) -> Option<u64> { id.rsplit('-').next()?.parse().ok() }

pub struct DaemonState {
    pub worker: WorkerHandle, tray: Option<SystemTrayHandle>, hotkeys: HotkeyManager, pub hotkeys_cfg: HotkeyConfig,
    gamepad: GamepadManager, target_mode: TargetModeManager, multiframe_hooks: MultiFrameHookManager,
    pub settings: GuiSettings, window_visible: bool, pub monitors: Vec<MonitorInfo>, pub active: usize,
    pub scanning: bool, pub discovery_hint: Option<String>, features: HashMap<usize, MonitorFeatures>,
    pub failed: HashSet<usize>, pub lightbar: Option<LightBarSnapshot>, lightbar_loaded: bool,
    pub profiles: Vec<MonitorProfile>, pub appsync: AppSyncConfig, pub appsync_match: Option<String>,
    pub installed_apps: Vec<InstalledApp>, pub schedule: ScheduleConfig, pub schedule_active: Option<String>,
    pub multiframe: MultiFrameConfig, pub zenscreen: ZenScreenConfig, pub fw_checks: HashMap<usize, FirmwareCheckResult>,
    pub color_reports: HashMap<usize, FactoryColorReport>, pub icc_profiles: Vec<PathBuf>, pub dial: Option<DialInfo>,
    dial_loaded: bool, pub os_displays: Vec<DisplayOsInfo>, pub os_themes: OsThemes,
    #[cfg_attr(not(windows), allow(dead_code))] pub taskbar_autohide: Option<bool>,
    pub comparing: HashMap<usize, bool>, pub requested_page: Option<Page>, pub toast: Option<ToastState>, toast_seq: u64,
    pub autostart: bool, pub update_info: Option<UpdateInfo>, pub update_checking: bool,
    pub update_applying: Option<String>, pub update_dismissed: Option<String>, visible_pages_mask: u16,
    pending_writes: HashMap<(usize, &'static str), Instant>, reloading_mode: HashSet<usize>, next_id_seq: u64,
    /// Undo baselines keyed by monitor id (survives rediscovery reordering).
    baselines: HashMap<String, Baseline>, pub quit_prompt: bool, quitting: bool,
}

impl DaemonState {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        worker: WorkerHandle, tray: Option<SystemTrayHandle>, hotkeys: HotkeyManager, hotkeys_cfg: HotkeyConfig,
        gamepad: GamepadManager, target_mode: TargetModeManager, multiframe_hooks: MultiFrameHookManager,
        settings: GuiSettings, window_visible: bool, initial_monitor: Option<usize>, initial_page: Option<Page>, _cx: &mut Context<Self>,
    ) -> Self {
        let mut s = Self {
            worker, tray, hotkeys, hotkeys_cfg, gamepad, target_mode, multiframe_hooks, settings, window_visible,
            monitors: Vec::new(), active: initial_monitor.unwrap_or(0), scanning: true, discovery_hint: None,
            features: HashMap::new(), failed: HashSet::new(), lightbar: None, lightbar_loaded: false, profiles: Vec::new(),
            appsync: AppSyncConfig::default(), appsync_match: None, installed_apps: Vec::new(), schedule: ScheduleConfig::default(),
            schedule_active: None, multiframe: MultiFrameConfig::default(), zenscreen: ZenScreenConfig::default(),
            fw_checks: HashMap::new(), color_reports: HashMap::new(), icc_profiles: Vec::new(), dial: None, dial_loaded: false,
            os_displays: Vec::new(), os_themes: OsThemes { system_light: false, app_light: false }, taskbar_autohide: None,
            comparing: HashMap::new(), requested_page: initial_page, toast: None, toast_seq: 0,
            autostart: autostart::is_autostart_enabled(), update_info: None, update_checking: false, update_applying: None,
            update_dismissed: None, visible_pages_mask: 0, pending_writes: HashMap::new(), reloading_mode: HashSet::new(), next_id_seq: 1,
            baselines: HashMap::new(), quit_prompt: false, quitting: false,
        };
        s.recompute_visible_pages(); s
    }

    pub fn stop_background_managers(&mut self) { self.hotkeys.stop(); self.gamepad.stop(); self.target_mode.stop(); self.multiframe_hooks.stop(); }
    pub fn sync_window_visible(&mut self, v: bool) { if self.window_visible != v { self.window_visible = v; self.sync_tray(); } }
    pub fn request_page(&mut self, name: &str, cx: &mut Context<Self>) { if let Some(p) = Page::parse(name) { self.requested_page = Some(p); cx.notify(); } }
    fn recompute_visible_pages(&mut self) { self.visible_pages_mask = compute_visible_mask(self.monitors.get(self.active), self.active_features(), self.lightbar.is_some(), self.dial.is_some()); }
    #[inline] pub fn is_page_visible(&self, p: Page) -> bool { (self.visible_pages_mask & p.bit()) != 0 }
    #[inline] pub fn active_features(&self) -> &[FeatureState] { self.features.get(&self.active).map_or(&[], |mf| mf.list.as_slice()) }
    #[inline] pub fn has_active_features(&self) -> bool { self.features.contains_key(&self.active) }
    #[inline] pub fn has_features(&self, i: usize) -> bool { self.features.contains_key(&i) }
    #[inline] pub fn feature(&self, k: &str) -> Option<&FeatureState> { self.feature_on(self.active, k) }
    #[inline] fn feature_on(&self, i: usize, k: &str) -> Option<&FeatureState> { self.features.get(&i)?.get(k).filter(|f| f.supported) }
    #[inline] pub fn is_pending(&self, i: usize, k: &'static str) -> bool { self.pending_writes.get(&(i, k)).is_some_and(|t| t.elapsed() >= Duration::from_millis(120)) }
    #[inline] pub fn is_reloading_mode(&self, i: usize) -> bool { self.reloading_mode.contains(&i) }
    pub fn identify_monitors(&self) { flash_monitor_numbers(self.os_displays.clone()); }
    pub fn sync_theme(&self) { theme::set_active_theme(self.settings.theme, self.monitors.get(self.active).map_or(ProductLine::Unknown, |m| m.product_line)); }
    pub fn visible_pages_for(&self, s: PageScope) -> Vec<Page> { Page::ALL.into_iter().filter(|&p| p.scope() == s && self.is_page_visible(p)).collect() }
    pub fn active_os_display_index(&self) -> Option<usize> { let m = self.monitors.get(self.active)?; self.os_displays.iter().position(|d| same_display_id(&d.id, &m.id)) }
    pub fn active_os_display(&self) -> Option<&DisplayOsInfo> { self.active_os_display_index().and_then(|i| self.os_displays.get(i)) }
    pub fn can_validate_page(&self, p: Page) -> bool { match p { Page::Picture | Page::MultiScreen | Page::HotKeys | Page::Profiles | Page::Settings => true, Page::LightBar => self.lightbar_loaded, Page::ProArt => self.has_active_features() && self.dial_loaded, _ => self.has_active_features() } }

    fn mark_pending(&mut self, index: usize, key: &'static str, cx: &mut Context<Self>) {
        let now = Instant::now(); self.pending_writes.insert((index, key), now);
        if key == "mode" { self.reloading_mode.insert(index); }
        cx.spawn(async move |this, cx| { cx.background_executor().timer(Duration::from_millis(130)).await; let _ = this.update(cx, |s, cx| if s.pending_writes.get(&(index, key)) == Some(&now) { cx.notify(); }); }).detach();
    }
    pub fn sync_target_mode_overlay(&mut self) { self.target_mode.sync(self.settings.target_mode, (self.settings.target_mode && self.monitors.get(self.active).is_some_and(|m| m.is_oled)).then(|| self.active_os_display().map(|d| d.work_area)).flatten()); }
    pub fn discover(&mut self, cx: &mut Context<Self>) { self.scanning = true; self.worker.monitor(MonitorCmd::Discover { fresh: true }); self.worker.lightbar(LightBarCmd::Refresh); cx.notify(); }
    pub fn select_monitor(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.monitors.len() { return; }
        self.active = index; self.recompute_visible_pages(); self.sync_theme(); self.sync_target_mode_overlay();
        self.worker.monitor(MonitorCmd::SetActive { index }); self.worker.monitor(MonitorCmd::Load { index }); self.sync_tray(); cx.notify();
    }

    pub fn write(&mut self, key: &'static str, input: String, force: bool, cx: &mut Context<Self>) {
        if self.settings.sync_brightness && key == "brightness" && self.monitors.len() > 1 && let Ok(v) = input.parse::<i32>() {
            let (active, af) = (self.active, self.feature("brightness"));
            let (amax, delta) = (i32::from(af.map_or(100, |f| f.max.max(1))), af.map(|f| v - i32::from(f.current)));
            for index in 0..self.monitors.len() {
                let target = if index == active { v.clamp(0, amax) as u16 }
                    else if let (Some(d), Some(f)) = (delta, self.feature_on(index, "brightness")) { (i32::from(f.current) + d).clamp(0, i32::from(f.max.max(1))) as u16 }
                    else { v.clamp(0, 100) as u16 };
                if let Some(f) = self.features.get_mut(&index).and_then(|mf| mf.get_mut("brightness")) { f.set_current(target); }
                self.mark_pending(index, key, cx); self.worker.monitor(MonitorCmd::Write { index, key, input: target.to_string(), force });
            }
        } else {
            self.write_on(self.active, key, input, force, cx);
        }
        self.sync_tray(); cx.notify();
    }

    /// Writes one setting on one monitor, updating the GUI optimistically (no brightness sync).
    fn write_on(&mut self, index: usize, key: &'static str, input: String, force: bool, cx: &mut Context<Self>) {
        let proart = self.monitors.get(index).is_some_and(|m| m.product_line == ProductLine::ProArt);
        if let Some(mf) = self.features.get_mut(&index) {
            if let Some(f) = mf.get_mut(key) {
                match f.kind {
                    Kind::Continuous => { if let Ok(v) = input.parse() { f.set_current(v); } }
                    Kind::Toggle => f.on = input == "on",
                    Kind::Enum => { f.selected = Some(input.clone()); if let Some(c) = f.choices.iter().find(|c| c.name == input) { f.text = c.label.to_string(); } }
                    _ => {}
                }
            }
            if key == "color-temp" && !proart {
                let user = input.eq_ignore_ascii_case("user");
                for g in ["red", "green", "blue"] { if let Some(f) = mf.get_mut(g) { if !user { f.lock_reason = Some(LockReason::ColorTempNotUser); } else if matches!(f.lock_reason, Some(LockReason::ColorTempNotUser)) { f.lock_reason = None; } } }
            }
        }
        self.mark_pending(index, key, cx); self.worker.monitor(MonitorCmd::Write { index, key, input, force });
    }

    // ---- Unsaved changes (undo) ----

    fn monitor_id(&self, index: usize) -> Option<&str> { self.monitors.get(index).map(|m| m.id.as_str()) }

    /// Unsaved changes on monitor `index`, in safe revert order. Empty while Compare is previewing the baseline.
    pub fn unsaved_keys(&self, index: usize) -> Vec<&'static str> {
        if self.comparing.get(&index).copied().unwrap_or(false) { return Vec::new(); }
        match (self.features.get(&index), self.monitor_id(index).and_then(|id| self.baselines.get(id))) {
            (Some(mf), Some(base)) => undo::changed_keys(&mf.list, base),
            _ => Vec::new(),
        }
    }
    pub fn unsaved_total(&self) -> usize { (0..self.monitors.len()).map(|i| self.unsaved_keys(i).len()).sum() }

    /// The baseline display text for an unsaved setting on the active monitor (`None` when unchanged).
    pub fn unsaved_was(&self, key: &str) -> Option<&str> {
        if self.comparing.get(&self.active).copied().unwrap_or(false) { return None; }
        let (f, b) = (self.feature(key)?, self.baselines.get(self.monitor_id(self.active)?)?.get(key)?);
        undo::is_changed(f, b).then_some(b.text.as_str())
    }

    pub fn revert_setting(&mut self, index: usize, key: &'static str, cx: &mut Context<Self>) {
        let Some(input) = self.monitor_id(index).and_then(|id| self.baselines.get(id)).and_then(|b| b.get(key)).map(undo::revert_input) else { return };
        self.write_on(index, key, input, false, cx); self.sync_tray(); cx.notify();
    }

    pub fn revert_all(&mut self, index: usize, cx: &mut Context<Self>) {
        let keys = self.unsaved_keys(index);
        for key in keys { self.revert_setting(index, key, cx); }
    }

    /// Accepts the current settings of monitor `index` as the new baseline (also Compare's saved baseline).
    pub fn keep_changes(&mut self, index: usize, cx: &mut Context<Self>) {
        if let (Some(id), Some(mf)) = (self.monitor_id(index).map(str::to_owned), self.features.get(&index)) { self.baselines.insert(id, undo::capture(&mf.list)); }
        self.worker.monitor(MonitorCmd::CommitCompareBaseline { index }); cx.notify();
    }

    fn accept_baseline(&mut self, index: usize, keys: Option<Vec<&'static str>>) {
        let Some(id) = self.monitor_id(index).map(str::to_owned) else { return };
        let Some(mf) = self.features.get(&index) else { return };
        let base = self.baselines.entry(id).or_default();
        match keys {
            None => *base = undo::capture(&mf.list),
            Some(keys) => for k in keys { match mf.get(k).and_then(undo::base_of) { Some(b) => { base.insert(k, b); } None => { base.remove(k); } } },
        }
    }

    /// Quit requested from the tray or Settings: `true` = nothing unsaved, quit now; otherwise the Quit prompt is shown.
    pub fn request_quit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.unsaved_total() == 0 { return true; }
        self.quit_prompt = true; cx.notify(); false
    }

    /// Reverts every monitor, then quits once the worker has written everything (or after a safety timeout).
    pub fn revert_all_and_quit(&mut self, cx: &mut Context<Self>) {
        self.quit_prompt = false;
        for i in 0..self.monitors.len() { self.revert_all(i, cx); }
        self.quitting = true;
        cx.spawn(async move |this, cx| { cx.background_executor().timer(Duration::from_secs(6)).await; let _ = this.update(cx, |s, cx| s.finish_quit(cx)); }).detach();
        self.maybe_finish_quit(cx);
    }
    fn maybe_finish_quit(&mut self, cx: &mut Context<Self>) { if self.quitting && self.pending_writes.is_empty() { self.finish_quit(cx); } }
    fn finish_quit(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.quitting) { return; }
        let me = cx.entity(); cx.defer(move |cx| crate::shutdown_app(&me, cx));
    }

    pub fn mutate_settings(&mut self, f: impl FnOnce(&mut GuiSettings), cx: &mut Context<Self>) { f(&mut self.settings); if let Err(e) = settings::save(&self.settings) { self.set_status(format!("Couldn't save settings: {e}"), true, cx); } cx.notify(); }
    fn apply_hotkeys(&mut self, cx: &mut Context<Self>) {
        if let Err(e) = hotkeys_config::save_config(&self.hotkeys_cfg) { self.set_status(format!("Couldn't save hotkeys: {e}"), true, cx); }
        if self.settings.hotkeys_enabled != self.hotkeys_cfg.enabled { self.settings.hotkeys_enabled = self.hotkeys_cfg.enabled; let _ = settings::save(&self.settings); }
        self.hotkeys.reload(self.hotkeys_cfg.clone()); self.gamepad.set_enabled(self.hotkeys_cfg.gamepad_osd_enabled); cx.notify();
    }
    pub fn mutate_hotkeys(&mut self, f: impl FnOnce(&mut HotkeyConfig), cx: &mut Context<Self>) { f(&mut self.hotkeys_cfg); self.apply_hotkeys(cx); }
    pub fn mutate_multiframe(&mut self, f: impl FnOnce(&mut MultiFrameConfig), cx: &mut Context<Self>) { f(&mut self.multiframe); self.multiframe_hooks.reload(self.multiframe.clone()); self.worker.config(ConfigCmd::MultiFrame(self.multiframe.clone())); cx.notify(); }
    pub fn mutate_zenscreen(&mut self, f: impl FnOnce(&mut ZenScreenConfig), cx: &mut Context<Self>) { f(&mut self.zenscreen); self.worker.config(ConfigCmd::ZenScreen(self.zenscreen.clone())); cx.notify(); }
    pub fn mutate_appsync(&mut self, f: impl FnOnce(&mut AppSyncConfig), cx: &mut Context<Self>) { f(&mut self.appsync); self.worker.config(ConfigCmd::AppSync(self.appsync.clone())); cx.notify(); }
    pub fn mutate_schedule(&mut self, f: impl FnOnce(&mut ScheduleConfig), cx: &mut Context<Self>) { f(&mut self.schedule); self.schedule.entries.sort_by_key(ScheduleEntry::minutes_of_day); self.worker.config(ConfigCmd::Schedule(self.schedule.clone())); cx.notify(); }
    pub fn mutate_lightbar_auto(&mut self, f: impl FnOnce(&mut LightBarAutoConfig), cx: &mut Context<Self>) { if let Some(lb) = &mut self.lightbar { f(&mut lb.auto_config); self.worker.config(ConfigCmd::LightBarAuto(lb.auto_config.clone())); cx.notify(); } }
    pub fn update_lightbar(&mut self, cmd: LightBarCmd, f: impl FnOnce(&mut LightBarHwState), cx: &mut Context<Self>) { if let Some(lb) = &mut self.lightbar { f(&mut lb.state); } self.worker.lightbar(cmd); self.sync_tray(); cx.notify(); }

    fn bump_id_seq(&mut self, id: &str) { if let Some(n) = parse_trailing_id_num(id) { self.next_id_seq = self.next_id_seq.max(n.saturating_add(1)); } }
    fn alloc_unique_id(&mut self, p: &str, exists: impl Fn(&Self, &str) -> bool) -> String { loop { let id = format!("{p}{}", self.next_id_seq); self.next_id_seq = self.next_id_seq.saturating_add(1); if !exists(self, &id) { return id; } } }
    pub fn next_rule_id(&mut self) -> String { self.alloc_unique_id("rule-", |s, id| s.appsync.rules.iter().any(|r| r.id == id)) }
    pub fn next_schedule_id(&mut self, h: u8, m: u8) -> String { self.alloc_unique_id(&format!("sched-{h:02}{m:02}-"), |s, id| s.schedule.entries.iter().any(|e| e.id == id)) }

    pub fn delete_profile(&mut self, name: &str, cx: &mut Context<Self>) { let bak = self.profiles.iter().find(|p| p.name.eq_ignore_ascii_case(name)).cloned(); self.worker.profile(ProfileCmd::Delete { name: name.into() }); self.set_toast(format!("Deleted profile \"{name}\""), false, bak.map(UndoAction::Profile), cx); }
    pub fn remove_schedule_entry(&mut self, i: usize, cx: &mut Context<Self>) { if i < self.schedule.entries.len() { let (bak, lbl) = (self.schedule.clone(), self.schedule.entries[i].time_label()); self.mutate_schedule(|c| { c.entries.remove(i); }, cx); self.set_toast(format!("Removed schedule entry {lbl}"), false, Some(UndoAction::Schedule(bak)), cx); } }
    pub fn remove_appsync_rule(&mut self, i: usize, cx: &mut Context<Self>) { if i < self.appsync.rules.len() { let (bak, name) = (self.appsync.clone(), self.appsync.rules[i].name.clone()); self.mutate_appsync(|c| { c.rules.remove(i); }, cx); self.set_toast(format!("Removed rule \"{name}\""), false, Some(UndoAction::AppSync(bak)), cx); } }
    pub fn reset_hotkeys(&mut self, cx: &mut Context<Self>) { let (bak, en) = (self.hotkeys_cfg.clone(), self.hotkeys_cfg.enabled); self.hotkeys_cfg = HotkeyConfig { enabled: en, ..Default::default() }; self.apply_hotkeys(cx); self.set_toast("Reset hotkeys to defaults", false, Some(UndoAction::Hotkeys(bak)), cx); }

    pub fn set_status(&mut self, msg: impl Into<String>, is_error: bool, cx: &mut Context<Self>) { self.set_toast(msg, is_error, None, cx); }
    fn set_toast(&mut self, msg: impl Into<String>, is_error: bool, undo: Option<UndoAction>, cx: &mut Context<Self>) {
        let secs = if is_error || undo.is_some() { 8 } else { 4 };
        self.toast = Some(ToastState { message: msg.into(), is_error, undo }); self.toast_seq = self.toast_seq.wrapping_add(1);
        let seq = self.toast_seq;
        cx.spawn(async move |this, cx| { cx.background_executor().timer(Duration::from_secs(secs)).await; let _ = this.update(cx, |s, cx| if s.toast_seq == seq { s.toast = None; cx.notify(); }); }).detach(); cx.notify();
    }

    pub fn apply_undo(&mut self, cx: &mut Context<Self>) {
        let Some(undo) = self.toast.take().and_then(|t| t.undo) else { return };
        match undo {
            UndoAction::Profile(p) => { let n = p.name.clone(); self.worker.profile(ProfileCmd::Restore { profile: p }); self.set_status(format!("Restored profile \"{n}\""), false, cx); }
            UndoAction::Schedule(c) => { self.mutate_schedule(|s| *s = c, cx); self.set_status("Restored schedule", false, cx); }
            UndoAction::AppSync(c) => { self.mutate_appsync(|s| *s = c, cx); self.set_status("Restored AppSync rules", false, cx); }
            UndoAction::Hotkeys(c) => { self.hotkeys_cfg = c; self.apply_hotkeys(cx); self.set_status("Restored hotkey bindings", false, cx); }
        }
    }

    pub fn set_autostart(&mut self, en: bool, cx: &mut Context<Self>) { match autostart::set_autostart_enabled(en) { Ok(()) => self.autostart = autostart::is_autostart_enabled(), Err(e) => self.set_status(format!("Couldn't change launch at login: {e}"), true, cx) } cx.notify(); }
    pub fn start_update_check(&mut self, cx: &mut Context<Self>) { if !self.update_checking && self.update_applying.is_none() { self.update_checking = true; self.worker.update(UpdateCmd::Check { manual: true }); cx.notify(); } }
    pub fn start_update_apply(&mut self, info: UpdateInfo, cx: &mut Context<Self>) { if self.update_applying.is_none() { self.update_applying = Some(format!("Downloading {}…", info.tag)); self.worker.update(UpdateCmd::Apply { info: Box::new(info) }); cx.notify(); } }

    /// Processes an entire worker event batch, calling `sync_tray()` and `cx.notify()` ONCE.
    pub fn handle_worker_events(&mut self, events: Vec<WorkerEvent>, cx: &mut Context<Self>) {
        use WorkerEvent as E;
        let (mut pages_dirty, mut tray_dirty) = (false, false);
        for event in events {
            match event {
                E::MonitorsDiscovered { monitors, hint } => {
                    let prev = self.monitors.get(self.active).map(|m| m.id.clone());
                    (self.monitors, self.scanning, self.discovery_hint) = (monitors, false, hint);
                    self.features.clear(); self.failed.clear(); self.fw_checks.clear(); self.comparing.clear(); self.pending_writes.clear(); self.reloading_mode.clear();
                    if let Some(i) = prev.and_then(|id| self.monitors.iter().position(|m| m.id == id)) { self.active = i; }
                    if self.active >= self.monitors.len() { self.active = 0; }
                    self.sync_theme(); self.sync_target_mode_overlay();
                    if !self.monitors.is_empty() { self.worker.monitor(MonitorCmd::SetActive { index: self.active }); self.worker.monitor(MonitorCmd::Load { index: self.active }); }
                    (pages_dirty, tray_dirty) = (true, true);
                }
                E::MonitorLoaded { index, features } => {
                    self.failed.remove(&index); self.discovery_hint = None; self.pending_writes.retain(|&(i, _), _| i != index); self.reloading_mode.remove(&index);
                    let mf = MonitorFeatures::from_vec(features);
                    if self.settings.sync_osd_language && index == self.active && let Some(l) = mf.get("language").and_then(|f| f.selected.as_deref()).and_then(UiLanguage::from_osd_choice_name) { self.settings.ui_language = l; }
                    if let Some(id) = self.monitors.get(index).map(|m| m.id.clone()) && !self.baselines.contains_key(&id) && !self.comparing.get(&index).copied().unwrap_or(false) { self.baselines.insert(id, undo::capture(&mf.list)); }
                    self.features.insert(index, mf); (pages_dirty, tray_dirty) = (true, true);
                }
                E::MonitorFailed { index, hint } => { self.failed.insert(index); self.pending_writes.retain(|&(i, _), _| i != index); self.reloading_mode.remove(&index); if hint.is_some() { self.discovery_hint = hint; } tray_dirty = true; }
                E::FeatureUpdated { index, feature } => { self.pending_writes.remove(&(index, feature.key)); if let Some(f) = self.features.get_mut(&index).and_then(|mf| mf.get_mut(feature.key)) { *f = feature; } tray_dirty = true; }
                E::FeaturesUpdated { index, features } => { self.reloading_mode.remove(&index); if let Some(mf) = self.features.get_mut(&index) { for feat in features { self.pending_writes.remove(&(index, feat.key)); if let Some(f) = mf.get_mut(feat.key) { *f = feat; } } } tray_dirty = true; }
                E::WriteFinished { index, key } => { self.pending_writes.remove(&(index, key)); if key == "mode" { self.reloading_mode.remove(&index); } }
                E::LightBarLoaded { snapshot } => { self.lightbar_loaded = true; self.lightbar = snapshot; (pages_dirty, tray_dirty) = (true, true); }
                E::ProfilesUpdated { profiles } => { self.profiles = profiles; tray_dirty = true; }
                E::AppSyncUpdated { config, active_rule } => { for r in &config.rules { self.bump_id_seq(&r.id); } (self.appsync, self.appsync_match) = (config, active_rule); }
                E::InstalledAppsUpdated { apps } => self.installed_apps = apps,
                E::ScheduleUpdated { config, active_entry } => { for e in &config.entries { self.bump_id_seq(&e.id); } (self.schedule, self.schedule_active) = (config, active_entry); }
                E::FirmwareChecked { index, result } => { self.fw_checks.insert(index, result); }
                E::ColorReportLoaded { index, report } => { self.color_reports.insert(index, report); }
                E::IccProfilesUpdated { profiles } => self.icc_profiles = profiles,
                E::DialUpdated { info } => { self.dial_loaded = true; self.dial = info; pages_dirty = true; }
                E::OsInfoUpdated { displays, themes, taskbar_autohide } => { self.multiframe_hooks.update_displays(displays.clone()); (self.os_displays, self.os_themes, self.taskbar_autohide) = (displays, themes, taskbar_autohide); self.sync_target_mode_overlay(); }
                E::MultiFrameUpdated { config } => self.multiframe = config,
                E::ZenScreenUpdated { config } => self.zenscreen = config,
                E::ReportGenerated { markdown } => { cx.write_to_clipboard(ClipboardItem::new_string(markdown)); self.set_status("Support report copied to the clipboard", false, cx); }
                E::CompareStateChanged { index, comparing } => { self.comparing.insert(index, comparing); }
                E::UpdateChecked { info, manual } => { self.update_checking = false; let (ok, cur) = (!info.update_available, info.current_version.clone()); if manual && info.update_available { self.update_dismissed = None; } self.update_info = Some(info); if manual && ok { self.set_status(format!("AsusDisplay {cur} is up to date"), false, cx); } }
                E::UpdateApplying { status } => self.update_applying = Some(status),
                E::UpdateApplyFailed { error } => { self.update_applying = None; self.set_status(format!("Update failed: {error}"), true, cx); }
                E::UpdateManualRequired { message, url } => { self.update_applying = None; self.set_status(message, false, cx); cx.open_url(&url); }
                E::UpdateRestarting { message } => { self.update_applying = Some(message); self.stop_background_managers(); self.worker.send(WorkerCommand::Shutdown); ipc::cleanup_ipc_file(); cx.quit(); return; }
                E::BaselineAccepted { index, keys } => self.accept_baseline(index, keys),
                E::StatusMessage { message, is_error } => { if is_error && message.starts_with("Update check failed:") { self.update_checking = false; } self.set_status(message, is_error, cx); }
            }
        }
        if pages_dirty { self.recompute_visible_pages(); }
        if tray_dirty { self.sync_tray(); }
        self.maybe_finish_quit(cx);
        cx.notify();
    }

    pub fn handle_tray_action(&mut self, action: TrayAction, cx: &mut Context<Self>) {
        use TrayAction as A;
        match action {
            A::SelectMonitor(i) => self.select_monitor(i, cx), A::Write { key, input } => self.write(key, input, false, cx),
            A::StepBrightness(delta) if self.settings.sync_brightness && self.monitors.len() > 1 => for index in 0..self.monitors.len() { self.worker.monitor(MonitorCmd::StepBrightness { index, delta }); },
            A::StepBrightness(delta) => self.worker.monitor(MonitorCmd::StepBrightness { index: self.active, delta }),
            A::HotkeyTriggered(action) => self.worker.monitor(MonitorCmd::ExecuteHotkey { action, target_under_cursor: self.hotkeys_cfg.target_under_cursor }),
            A::OsdOperate(op) => self.worker.monitor(MonitorCmd::OsdOperate { index: self.active, op }),
            A::ApplyProfile(name) => self.worker.profile(ProfileCmd::Apply { index: self.active, name }),
            A::SetLightBarPower(on) => self.update_lightbar(LightBarCmd::SetPower { on }, |s| { s.front_on = on; s.rgb_on = on && s.rgb_on; }, cx),
            A::SetLightBarBrightness(level) => self.update_lightbar(LightBarCmd::SetBrightness { level }, |s| { s.front_on = level > 0; s.brightness = level; }, cx),
            A::Standby => self.write("power", "standby".into(), true, cx), A::Refresh => self.discover(cx),
            A::ToggleWindow | A::ShowWindow { .. } | A::Quit => {}
        }
    }

    fn sync_tray(&self) {
        let Some(tray) = &self.tray else { return };
        let info = self.monitors.get(self.active);
        let choices = |k| self.feature(k).map_or_else(Vec::new, |f| f.choices.iter().map(|c| (c.name.to_string(), c.label.to_string())).collect());
        let level = |k| self.feature(k).filter(|f| !f.is_locked()).map(|f| f.current);
        let hdr = self.feature("hdr").map_or_else(Vec::new, |f| f.choices.iter().filter(|c| c.raw != 0).map(|c| (c.name.to_string(), c.label.to_string())).collect());
        tray.update(TrayStateSnapshot {
            monitors: self.monitors.clone(), active_monitor: self.active, model_name: info.map(|m| m.model_name.clone()).unwrap_or_default(),
            connector: info.map(|m| m.connector.clone()).unwrap_or_default(), is_oled: info.is_some_and(|m| m.is_oled), brightness: level("brightness"),
            brightness_max: self.feature("brightness").map_or(100, |f| f.max), contrast: level("contrast"),
            current_mode: self.feature("mode").and_then(|f| f.selected.clone()), available_modes: choices("mode"),
            current_hdr: self.feature("hdr").and_then(|f| f.selected.clone()), available_hdr: hdr,
            current_input: self.feature("input").and_then(|f| f.selected.clone()), available_inputs: choices("input"),
            profiles: self.profiles.iter().map(|p| p.name.clone()).collect(), lightbar_connected: self.lightbar.is_some(),
            lightbar_on: self.lightbar.as_ref().is_some_and(|l| l.state.front_on || l.state.rgb_on), window_visible: self.window_visible,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn display_id_matching_and_trailing_id_parsing() {
        assert!(same_display_id(r"\\.\DISPLAY1#0", r"\\.\display1") && !same_display_id(r"\\.\DISPLAY1", r"\\.\DISPLAY2"));
        assert_eq!((parse_trailing_id_num("rule-42"), parse_trailing_id_num("sched-2100-7"), parse_trailing_id_num("x")), (Some(42), Some(7), None));
    }
}
