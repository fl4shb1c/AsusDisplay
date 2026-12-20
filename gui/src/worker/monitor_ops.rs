//! DDC/CI monitor discovery, feature read/write, batch `0xFD` toggles, hotkeys, compare mode, profiles, and daemon CLI.

use std::{collections::{HashMap, VecDeque}, path::PathBuf, sync::mpsc::Receiver, thread, time::Duration};
use asusdisplay::{
    Feature, Kind, Monitor, ProductLine, Reading, Vcp, os_controls, profiles,
    daemon_ipc::{DaemonItem, DaemonMonitorInfo, DaemonMonitorStatus, DaemonReply, DaemonRequest},
    hotkeys_config::HotkeyAction, protocol::sanitize_sleep_multiplier,
};
use crate::state::daemon::same_display_id;
use crate::worker::{WorkerState, check_interrupt, has_pending_write, mode_matches, protocol::{FeatureState, MonitorCmd, MonitorInfo, ProfileCmd, WorkerCommand, WorkerEvent, declared_choices}};

fn is_syncable_picture_key(k: &str) -> bool {
    matches!(k, "mode" | "brightness" | "contrast" | "sharpness" | "saturation" | "hue" | "color-temp" | "red" | "green" | "blue" | "gamma" | "blue-light" | "shadow-boost" | "dynamic-dimming" | "ascr" | "od" | "offset-red" | "offset-green" | "offset-blue" | "signal" | "backlight" | "input-range" | "rest-reminder" | "reset")
}
pub(crate) fn display_signature(displays: &[os_controls::DisplayOsInfo]) -> Vec<(String, u32, u32)> { displays.iter().map(|d| (d.id.clone(), d.width, d.height)).collect() }
fn declared(m: &mut Monitor, code: u8) -> Option<Vec<u16>> { m.capabilities().ok().and_then(|c| c.values(code).map(|s| s.to_vec())) }

fn daemon_feat_item(m: &Monitor, f: &Feature, text: String, with_group: bool, error: Option<String>) -> DaemonItem {
    DaemonItem { model: m.model.clone(), id: m.id.clone(), text, key: Some(f.key.into()), label: Some(f.label.into()), group: with_group.then(|| f.group.into()), code: Some(format!("0x{:02X}", f.code)), error, ..Default::default() }
}
fn daemon_item(m: &Monitor, f: &Feature, r: Reading) -> DaemonItem {
    let mut item = daemon_feat_item(m, f, r.text, true, None);
    (item.current, item.max, item.unavailable, item.on, item.selected) = (Some(r.current), Some(r.max), Some(r.unavailable), r.on, r.selected);
    item
}

impl WorkerState {
    pub(crate) fn handle_monitor_cmd(&mut self, cmd: MonitorCmd, rx: &Receiver<WorkerCommand>, pending: &mut VecDeque<WorkerCommand>) {
        use MonitorCmd as M;
        match cmd {
            M::Discover { fresh } => { self.retried.clear(); self.discover(fresh); }
            M::Load { index } => if !self.loaded.contains(&index) { self.load_monitor(index); },
            M::SetActive { index } => self.active_monitor = index,
            M::Write { index, key, input, force } => if let Some(b) = self.take_toggle_batch(index, key, &input, force, pending) { self.write_toggle_batch(index, &b); } else { self.write_with_interrupt(index, key, &input, force, Some((rx, pending))); },
            M::StepBrightness { index, mut delta } => {
                while let Some(WorkerCommand::Monitor(M::StepBrightness { index: i, delta: d })) = pending.front() { if *i != index { break; } delta = delta.saturating_add(*d); pending.pop_front(); }
                self.step_feature(index, "brightness", delta);
            }
            M::ExecuteHotkey { action, target_under_cursor } => self.execute_hotkey(action, target_under_cursor),
            M::OsdOperate { index, op } => self.osd_operate(index, op),
            M::CompareHold { index, active } => self.compare_hold(index, active),
            M::CommitCompareBaseline { index } => self.commit_compare_baseline(index),
            M::SetModeSync { enabled } => self.mode_sync = enabled,
            M::SetSleepMultiplier { multiplier } => { self.sleep_multiplier = sanitize_sleep_multiplier(multiplier); self.discover(false); }
            M::SetIdleDim { minutes, level } => { (self.idle_dim_minutes, self.idle_dim_level) = (minutes, level.min(100)); if minutes == 0 { self.restore_idle_brightness(); } }
            M::SetAutoRotate { enabled } => { self.auto_rotate_enabled = enabled; self.last_orientations.clear(); }
            M::GenerateReport { index } => if let Some(m) = self.monitors.get_mut(index) { let markdown = asusdisplay::report::generate_device_report(m); self.emit(WorkerEvent::ReportGenerated { markdown }); },
            M::CheckFirmware { index } => self.check_firmware(index),
            M::DownloadFirmware { url, dest_dir } => self.download_firmware(&url, &dest_dir),
        }
    }

    /// Tells the GUI that automation (not the user) produced these values, so undo shouldn't offer to revert them.
    pub(crate) fn accept_baseline(&self, index: usize, keys: Option<Vec<&'static str>>) { self.emit(WorkerEvent::BaselineAccepted { index, keys }); }

    /// Settings a write to `key` can change on the monitor (`None` = potentially all of them).
    pub(crate) fn affected_keys(&mut self, index: usize, key: &'static str) -> Option<Vec<&'static str>> {
        let m = self.monitors.get_mut(index)?;
        match key {
            "reset" => None,
            "mode" | "color-space" => Some(m.features(false).into_iter().filter(|f| f.key == "mode" || matches!(f.group, "Picture" | "Color" | "HDR" | "Gaming")).map(|f| f.key).collect()),
            "elmb" | "vrr" => Some(vec!["elmb", "vrr"]),
            "color-temp" => Some(vec!["color-temp", "red", "green", "blue"]),
            "blue-light" => Some(vec!["blue-light", "brightness", "blue"]),
            k => Some(vec![k]),
        }
    }

    fn emit_profiles(&self) { self.emit(WorkerEvent::ProfilesUpdated { profiles: profiles::list_profiles() }); }

    pub(crate) fn handle_profile_cmd(&mut self, cmd: ProfileCmd) {
        use ProfileCmd as P;
        match cmd {
            P::Save { index, name } => if let Some(m) = self.monitors.get_mut(index) { match profiles::capture_profile(m, &name).and_then(|p| profiles::save_profile_to_disk(&p)) { Ok(_) => { self.emit_profiles(); self.emit_status(format!("Saved profile \"{name}\""), false); } Err(e) => self.emit_status(format!("Couldn't save profile: {e}"), true) } },
            P::Apply { index, name } => self.apply_profile(index, &name),
            P::Delete { name } => match profiles::delete_profile(&name) { Ok(()) => self.emit_profiles(), Err(e) => self.emit_status(format!("Couldn't delete profile: {e}"), true) },
            P::Restore { profile } => match profiles::save_profile_to_disk(&profile) { Ok(_) => self.emit_profiles(), Err(e) => self.emit_status(format!("Couldn't restore profile: {e}"), true) },
            P::Export { name, path, dwc_format } => self.export_profile(&name, path, dwc_format),
            P::Import { path } => match profiles::import_profile(&path) { Ok(p) => { self.emit_profiles(); self.emit_status(format!("Imported profile \"{}\"", p.name), false); } Err(e) => self.emit_status(format!("Import failed: {e}"), true) },
        }
    }

    pub(crate) fn discover(&mut self, fresh: bool) { if fresh { asusdisplay::clear_caps_cache(); } self.set_monitors(asusdisplay::enumerate(&self.options())); }

    fn set_monitors(&mut self, monitors: Vec<Monitor>) {
        self.monitors = monitors; self.loaded.clear(); self.compare_baselines.clear(); self.compare_live.clear(); self.ez_osd_open = None;
        let info: Vec<MonitorInfo> = self.monitors.iter().map(MonitorInfo::from_monitor).collect();
        self.emit(WorkerEvent::MonitorsDiscovered { hint: info.is_empty().then(asusdisplay::discovery_hint).flatten(), monitors: info });
    }

    pub(crate) fn check_displays(&mut self) {
        let displays = os_controls::query_displays(); let sig = display_signature(&displays);
        if sig == self.display_sig && self.retried.is_empty() { return; }
        if sig != self.display_sig { self.emit_os_info_from(displays); }
        let fresh = asusdisplay::enumerate(&self.options()); let key = |m: &Monitor| (m.id.clone(), m.model.clone());
        if !fresh.iter().map(key).eq(self.monitors.iter().map(key)) { return self.set_monitors(fresh); }
        for (i, mut m) in fresh.into_iter().enumerate() { if self.retried.contains(&m.id) && m.get_vcp(0x10).is_ok() { self.retried.remove(&m.id); self.monitors[i] = m; self.loaded.remove(&i); } }
    }
    fn recover(&mut self, index: usize) { let Some(id) = self.monitors.get(index).map(|m| m.id.clone()) else { return }; if self.retried.insert(id) { self.discover(false); } else { self.emit(WorkerEvent::MonitorFailed { index, hint: asusdisplay::discovery_hint() }); } }
    pub(crate) fn os_hdr_for(&self, index: usize) -> bool { self.monitors.get(index).is_some_and(|m| self.os_displays.iter().any(|od| same_display_id(&od.id, &m.id) && od.hdr_enabled)) }
    fn read_state_cached(m: &mut Monitor, f: &Feature, cache: &mut HashMap<u8, asusdisplay::Result<Vcp>>, os_hdr: bool, mode: Option<&str>) -> FeatureState { FeatureState::from_reading(f, declared(m, f.code).as_deref(), if f.kind == Kind::Action { Err(String::new()) } else { m.read_cached(f, cache) }, os_hdr, mode) }
    fn current_mode_label(m: &mut Monitor, cache: &mut HashMap<u8, asusdisplay::Result<Vcp>>) -> Option<String> { let f = m.feature("mode")?; m.read_cached(&f, cache).ok().filter(|r| !r.unavailable).map(|r| r.text) }

    pub(crate) fn load_monitor(&mut self, index: usize) {
        let (show_unsupported, os_hdr) = (self.show_unsupported, self.os_hdr_for(index));
        let Some(m) = self.monitors.get_mut(index) else { return };
        let (defs, mut cache) = (m.features(false), HashMap::new());
        let (readable, mode_lbl) = (defs.iter().filter(|f| f.kind != Kind::Action).count(), Self::current_mode_label(m, &mut cache));
        let mut features: Vec<FeatureState> = defs.iter().map(|f| Self::read_state_cached(m, f, &mut cache, os_hdr, mode_lbl.as_deref())).filter(|s| s.supported).collect();
        let answered = features.iter().filter(|s| s.kind != Kind::Action).count();
        if show_unsupported { features.extend(m.unsupported().into_iter().map(|s| FeatureState::from_reading(&s.feature, None, Err(s.reason), os_hdr, None))); }
        let id = m.id.clone(); self.loaded.insert(index);
        if readable > 0 && answered == 0 { return self.recover(index); }
        self.retried.remove(&id);
        if let Some(pip) = features.iter().find(|f| f.key == "pip-mode" && f.current != 0) { self.last_pip_mode = pip.current; }
        self.compare_baselines.entry(index).or_insert_with(|| self.monitors[index].capture_compare_snapshot_cached(&mut cache));
        self.emit(WorkerEvent::MonitorLoaded { index, features });
    }

    pub(crate) fn prewarm_next(&mut self) -> bool {
        let next = (self.active_monitor < self.monitors.len() && !self.loaded.contains(&self.active_monitor)).then_some(self.active_monitor).or_else(|| (0..self.monitors.len()).find(|i| !self.loaded.contains(i)));
        next.is_some_and(|i| { self.load_monitor(i); true })
    }
    pub(crate) fn reload_feature(&mut self, index: usize, f: &Feature) -> bool {
        let os_hdr = self.os_hdr_for(index); let Some(m) = self.monitors.get_mut(index) else { return false };
        let feature = Self::read_state_cached(m, f, &mut HashMap::new(), os_hdr, None); let ok = feature.supported;
        if ok { self.emit(WorkerEvent::FeatureUpdated { index, feature }); } ok
    }

    fn reload_subset(&mut self, index: usize, defs: &[Feature], cache: &mut HashMap<u8, asusdisplay::Result<Vcp>>, mut interrupt: Option<(&Receiver<WorkerCommand>, &mut VecDeque<WorkerCommand>)>) -> bool {
        let (os_hdr, mode_lbl, mut updated) = (self.os_hdr_for(index), self.monitors.get_mut(index).and_then(|m| Self::current_mode_label(m, cache)), Vec::with_capacity(defs.len()));
        for f in defs.iter().filter(|f| f.kind != Kind::Action) {
            if let Some((rx, p)) = interrupt.as_mut() { if check_interrupt(index, rx, p) { return false; } else if has_pending_write(index, f.key, p) { continue; } }
            let Some(m) = self.monitors.get_mut(index) else { return false };
            let feat = Self::read_state_cached(m, f, cache, os_hdr, mode_lbl.as_deref());
            if feat.supported { updated.push(feat); }
        }
        if !updated.is_empty() { self.emit(WorkerEvent::FeaturesUpdated { index, features: updated }); }
        true
    }

    fn refresh_after_write(&mut self, index: usize, f: &Feature, input: &str, force_slider_reload: bool, mut interrupt: Option<(&Receiver<WorkerCommand>, &mut VecDeque<WorkerCommand>)>) {
        match f.key {
            // Colour space re-maps the picture, and ELMB / Adaptive-Sync switch each other off: re-read what moved with them.
            "color-space" => {
                thread::sleep(Duration::from_millis(150));
                if let Some((rx, p)) = interrupt.as_mut() && check_interrupt(index, rx, p) { return; }
                let Some(m) = self.monitors.get_mut(index) else { return };
                let defs: Vec<_> = m.features(false).into_iter().filter(|x| x.key == "mode" || matches!(x.group, "Picture" | "Color" | "HDR" | "Gaming")).collect();
                self.reload_subset(index, &defs, &mut HashMap::new(), interrupt);
            }
            "elmb" | "vrr" => {
                let Some(m) = self.monitors.get_mut(index) else { return };
                let defs: Vec<_> = m.features(false).into_iter().filter(|x| matches!(x.key, "elmb" | "vrr")).collect();
                // The monitor silently ignores ELMB outside 120 Hz: say so instead of just flipping the switch back.
                let refused = f.key == "elmb" && input.trim().eq_ignore_ascii_case("on")
                    && defs.iter().find(|x| x.key == "elmb").and_then(|e| m.read(e).ok()).is_some_and(|r| r.selected.as_deref() == Some("off"));
                self.reload_subset(index, &defs, &mut HashMap::new(), interrupt);
                if refused { self.emit_status("The monitor didn't turn ELMB on. It only works at 120 Hz: set your display to 120 Hz in your system settings first.", true); }
            }
            "mode" => {
                let mut cache = HashMap::new();
                for attempt in 0..7 {
                    if let Some((rx, p)) = interrupt.as_mut() && check_interrupt(index, rx, p) { return; }
                    cache.remove(&f.code);
                    let Some(m) = self.monitors.get_mut(index) else { return };
                    if m.read_cached(f, &mut cache).is_ok_and(|r| mode_matches(f, &r, input)) { break; }
                    if attempt < 6 { thread::sleep(Duration::from_millis(100)); }
                }
                let Some(m) = self.monitors.get_mut(index) else { return };
                let all = m.features(false);
                let (p1, p2): (Vec<_>, Vec<_>) = (all.iter().filter(|x| x.group == "Picture").cloned().collect(), all.into_iter().filter(|x| matches!(x.group, "Color" | "HDR" | "Gaming")).collect());
                if self.reload_subset(index, &p1, &mut cache, interrupt.as_mut().map(|(rx, p)| (*rx, &mut **p))) { self.reload_subset(index, &p2, &mut cache, interrupt); }
            }
            "color-temp" => {
                if let Some((rx, p)) = interrupt.as_mut() && check_interrupt(index, rx, p) { return; }
                let Some(m) = self.monitors.get_mut(index) else { return };
                let defs: Vec<_> = m.features(false).into_iter().filter(|x| matches!(x.key, "color-temp" | "red" | "green" | "blue")).collect();
                self.reload_subset(index, &defs, &mut HashMap::new(), interrupt);
            }
            "reset" => { thread::sleep(Duration::from_millis(300)); self.load_monitor(index); }
            "blue-light" => {
                // Firmware lowers brightness / blue gain with the filter (see `Monitor::raw_set` shadow invalidation).
                // Give it the same settle time `Monitor::apply_vcp_batch` does before reading them back.
                thread::sleep(Duration::from_millis(150));
                if let Some((rx, p)) = interrupt.as_mut() && check_interrupt(index, rx, p) { return; }
                let Some(m) = self.monitors.get_mut(index) else { return };
                let defs: Vec<_> = m.features(false).into_iter().filter(|x| matches!(x.key, "blue-light" | "brightness" | "blue")).collect();
                self.reload_subset(index, &defs, &mut HashMap::new(), interrupt);
            }
            _ if f.kind == Kind::Action || (f.kind == Kind::Continuous && !force_slider_reload) => {}
            _ if f.packed => {
                let Some(m) = self.monitors.get_mut(index) else { return };
                let defs: Vec<_> = m.features(false).into_iter().filter(|x| x.code == f.code).collect();
                self.reload_subset(index, &defs, &mut HashMap::new(), interrupt);
            }
            _ => { self.reload_feature(index, f); }
        }
    }

    fn write_toggle_batch(&mut self, index: usize, batch: &[(&'static str, u16, bool)]) {
        let bits: Vec<(u16, bool)> = batch.iter().map(|&(_, b, on)| (b, on)).collect();
        let Some(m) = self.monitors.get_mut(index) else { return };
        if let Err(e) = m.write_toggles_batch(&bits) { self.emit_status(format!("Couldn't update toggles: {e}"), true); self.recover(index); }
        else {
            let os_hdr = self.os_hdr_for(index);
            if let Some(m) = self.monitors.get_mut(index) {
                let mut cache = HashMap::new();
                let mut keys: Vec<&'static str> = batch.iter().map(|&(k, _, _)| k).collect();
                if keys.contains(&"vrr") { keys.push("elmb"); }
                let updated: Vec<_> = keys.into_iter().filter_map(|k| m.feature(k).map(|f| Self::read_state_cached(m, &f, &mut cache, os_hdr, None))).filter(|s| s.supported).collect();
                if !updated.is_empty() { self.emit(WorkerEvent::FeaturesUpdated { index, features: updated }); }
            }
        }
        for &(key, _, _) in batch { self.emit(WorkerEvent::WriteFinished { index, key }); }
    }
    fn write_single(&mut self, index: usize, key: &'static str, input: &str, force: bool, interrupt: Option<(&Receiver<WorkerCommand>, &mut VecDeque<WorkerCommand>)>) -> bool {
        let Some(m) = self.monitors.get_mut(index) else { return false };
        let Some(f) = m.feature(key) else { self.emit(WorkerEvent::WriteFinished { index, key }); return false; };
        if let Err(e) = m.write(&f, input, force) {
            let model = m.model.clone();
            if self.reload_feature(index, &f) { self.emit_status(format!("Couldn't change {}: {e}", f.label), true); } else { self.emit_status(format!("Lost connection to {model}. Looking for monitors again…"), true); self.recover(index); }
            self.emit(WorkerEvent::WriteFinished { index, key }); return false;
        }
        if key == "pip-mode" && let Some(v) = f.choices.iter().find(|c| c.name.eq_ignore_ascii_case(input)).map(|c| c.raw).or_else(|| input.parse::<u16>().ok()).filter(|&v| v != 0) { self.last_pip_mode = v; }
        let scaled = f.kind == Kind::Continuous && self.monitors.get_mut(index).is_some_and(|m| (f.code == 0x10 && (m.product_line() == ProductLine::ProArt || m.is_dock())) || f.display_scale(m.product_line(), m.new_table(), 100) > 1);
        self.refresh_after_write(index, &f, input, scaled, interrupt); self.emit(WorkerEvent::WriteFinished { index, key }); true
    }

    pub(crate) fn write(&mut self, index: usize, key: &'static str, input: &str, force: bool) { self.write_with_interrupt(index, key, input, force, None); }

    fn write_with_interrupt(&mut self, index: usize, key: &'static str, input: &str, force: bool, interrupt: Option<(&Receiver<WorkerCommand>, &mut VecDeque<WorkerCommand>)>) {
        if !self.write_single(index, key, input, force, interrupt) { return; }
        if self.mode_sync && is_syncable_picture_key(key) && self.monitors.len() > 1 {
            let model = self.monitors[index].model.clone();
            let sibs: Vec<_> = (0..self.monitors.len()).filter(|&i| i != index && self.monitors[i].model.eq_ignore_ascii_case(&model)).collect();
            for sib in sibs {
                // The GUI only updates the active monitor's sliders optimistically, so re-read the sibling's value.
                if self.write_single(sib, key, input, force, None) && let Some(f) = self.monitors.get_mut(sib).and_then(|m| m.feature(key)).filter(|f| f.kind == Kind::Continuous) { self.reload_feature(sib, &f); }
            }
        }
    }

    fn step_feature(&mut self, index: usize, key: &'static str, delta: i16) {
        self.write(index, key, &format!("{delta:+}"), false);
        if let Some(f) = self.monitors.get_mut(index).and_then(|m| m.feature(key)) { self.reload_feature(index, &f); }
    }
    fn read_feat(&mut self, i: usize, k: &str) -> Option<Reading> { let m = self.monitors.get_mut(i)?; let f = m.feature(k)?; m.read(&f).ok() }

    fn execute_hotkey(&mut self, action: HotkeyAction, under_cursor: bool) {
        use HotkeyAction as H;
        if self.monitors.is_empty() { return; }
        let idx = if under_cursor && let Some(os_id) = os_controls::monitor_id_under_cursor() && let Some(i) = self.monitors.iter().position(|m| same_display_id(&m.id, &os_id)) { i } else { self.active_monitor.min(self.monitors.len() - 1) };
        let step = match action {
            H::BrightnessUp => Some(("brightness", 5)), H::BrightnessDown => Some(("brightness", -5)), H::ContrastUp => Some(("contrast", 5)),
            H::ContrastDown => Some(("contrast", -5)), H::SaturationUp => Some(("saturation", 5)), H::SaturationDown => Some(("saturation", -5)),
            H::OverdriveUp => Some(("od", 1)), H::OverdriveDown => Some(("od", -1)), H::BlueLightUp => Some(("blue-light", 1)), H::BlueLightDown => Some(("blue-light", -1)), _ => None,
        };
        if let Some((k, d)) = step { return self.step_feature(idx, k, d); }
        match action {
            H::EzOsdToggle => if self.ez_osd_open == Some(idx) {
                if let Some(m) = self.monitors.get_mut(idx) { let _ = m.set_vcp(0xEB, 0); } self.ez_osd_open = None;
            } else {
                if let Some(prev) = self.ez_osd_open.filter(|&p| p != idx) && let Some(m) = self.monitors.get_mut(prev) { let _ = m.set_vcp(0xEB, 0); }
                if let Some(m) = self.monitors.get_mut(idx) { let _ = m.set_vcp(0xEB, 1); } self.ez_osd_open = Some(idx);
            },
            H::ShadowBoostUp => self.nudge_enum(idx, "shadow-boost", 1, false), H::ShadowBoostDown => self.nudge_enum(idx, "shadow-boost", -1, false),
            H::CycleFpsCounter => self.nudge_enum(idx, "fps-counter", 1, true), H::CycleInput => self.nudge_enum(idx, "input", 1, true),
            H::ToggleAscr => if let Some(r) = self.read_feat(idx, "ascr") { self.write(idx, "ascr", if r.on.unwrap_or(r.current != 0) { "off" } else { "on" }, false); },
            H::TogglePipPbp => if let Some(r) = self.read_feat(idx, "pip-mode") { let t = if r.current != 0 { self.last_pip_mode = r.current; 0 } else { self.last_pip_mode.max(1) }; self.write(idx, "pip-mode", &t.to_string(), false); },
            H::ToggleKvm | H::SwitchKvmUsb => if let Some(Ok(v)) = self.monitors.get_mut(idx).map(|m| m.get_vcp(0xF3)) {
                self.write(idx, "kvm", if matches!(action, H::ToggleKvm) { if v.current == 1 { "2" } else { "1" } } else if v.current == 2 { "3" } else { "2" }, false);
            },
            H::TogglePowerSaving => if let Some(r) = self.read_feat(idx, "power-saving") { self.write(idx, "power-saving", if r.current == 0 { "1" } else { "0" }, false); },
            H::ToggleCrosshair => if let Some(m) = self.monitors.get_mut(idx) && let Some(f) = m.feature("crosshair") && let Ok(r) = m.read(&f) {
                let next = if r.current == 0 { declared_choices(&f, declared(m, f.code).as_deref()).into_iter().find(|c| c.raw != 0).map_or_else(|| "1".into(), |c| c.name.into_owned()) } else { "off".into() };
                self.write(idx, "crosshair", &next, false);
            },
            _ => {}
        }
    }

    fn nudge_enum(&mut self, index: usize, key: &'static str, step: isize, wrap: bool) {
        let Some(m) = self.monitors.get_mut(index) else { return };
        let Some(f) = m.feature(key) else { return };
        let choices = declared_choices(&f, declared(m, f.code).as_deref());
        if choices.is_empty() { return; }
        let Ok(r) = m.read(&f) else { return };
        let (pos, len) = (r.selected.as_deref().and_then(|s| choices.iter().position(|c| c.name == s)).unwrap_or(0) as isize, choices.len() as isize);
        self.write(index, key, &choices[if wrap { (pos + step).rem_euclid(len) } else { (pos + step).clamp(0, len - 1) } as usize].name, false);
    }

    pub(crate) fn osd_operate(&mut self, index: usize, op: u16) {
        if let Some(m) = self.monitors.get_mut(index) && let Err(e) = m.set_vcp(0xEB, op) { self.emit_status(format!("OSD command failed: {e}"), true); }
    }

    fn compare_hold(&mut self, index: usize, active: bool) {
        let Some(m) = self.monitors.get_mut(index) else { return };
        if active {
            if self.compare_live.contains_key(&index) { return; }
            self.compare_live.insert(index, m.capture_compare_snapshot());
            if let Some(base) = self.compare_baselines.get(&index) { let _ = m.restore_compare_snapshot(base); self.load_monitor(index); }
            self.emit(WorkerEvent::CompareStateChanged { index, comparing: true });
        } else if let Some(live) = self.compare_live.remove(&index) {
            let _ = m.restore_compare_snapshot(&live); self.load_monitor(index); self.emit(WorkerEvent::CompareStateChanged { index, comparing: false });
        }
    }

    fn commit_compare_baseline(&mut self, index: usize) {
        let Some(m) = self.monitors.get_mut(index) else { return };
        let snap = m.capture_compare_snapshot(); self.compare_baselines.insert(index, snap); self.compare_live.remove(&index);
        self.emit(WorkerEvent::CompareStateChanged { index, comparing: false }); self.emit_status("Saved Compare baseline", false);
    }
    pub(crate) fn apply_profile(&mut self, index: usize, name: &str) {
        let Some(m) = self.monitors.get_mut(index) else { return };
        match profiles::load_profile(name).and_then(|p| profiles::apply_profile(m, &p)) { Ok(_) => { self.emit_status(format!("Applied profile \"{name}\""), false); self.load_monitor(index); } Err(e) => self.emit_status(format!("Couldn't apply profile \"{name}\": {e}"), true) }
    }
    fn export_profile(&mut self, name: &str, path: PathBuf, dwc_format: bool) {
        let active_line = self.monitors.get(self.active_monitor).map_or(ProductLine::Unknown, Monitor::product_line);
        let res = profiles::load_profile(name).and_then(|p| if dwc_format { profiles::export_dwc_profile(&p, match ProductLine::from_model(&p.model) { ProductLine::Unknown => active_line, l => l }, &path) } else { profiles::export_profile(&p, &path) });
        match res { Ok(()) => self.emit_status(format!("Exported \"{name}\" to {}", path.display()), false), Err(e) => self.emit_status(format!("Export failed: {e}"), true) }
    }

    fn cli_run(&mut self, display: Option<&str>, mut f: impl FnMut(&mut Self, usize) -> Result<DaemonItem, String>) -> DaemonReply {
        let idxs = match Monitor::select_indices(&self.monitors, display) { Ok(i) => i, Err(e) => return DaemonReply::err(e) };
        let mut items = Vec::with_capacity(idxs.len());
        for i in idxs { if i < self.monitors.len() { match f(self, i) { Ok(it) => items.push(it), Err(e) => return DaemonReply::err(e) } } }
        DaemonReply::ok(items)
    }

    /// Serves CLI `list`, `status`, `get`, `set`, and `profile apply` directly from cached handles (ZERO `enumerate()` calls).
    pub(crate) fn handle_daemon_cli(&mut self, req: DaemonRequest) -> DaemonReply {
        use DaemonRequest as R;
        let unknown = |f: &str| format!("unknown feature '{f}', see 'features --all'");
        match req {
            R::List => DaemonReply::ok_monitors(self.monitors.iter().enumerate().map(|(index, m)| DaemonMonitorInfo {
                index, model: m.model.clone(), id: m.id.clone(), connector: m.connector.clone(),
                manufacturer: m.edid.as_ref().map(|e| e.manufacturer.clone()), serial: m.edid.as_ref().and_then(|e| e.serial.clone()),
                product_line: format!("{:?}", m.product_line()), is_asus: m.is_asus(), is_oled: m.is_oled(),
            }).collect()),
            R::Status { display, all } => match Monitor::select_indices(&self.monitors, display.as_deref()) {
                Err(e) => DaemonReply::err(e),
                Ok(idxs) => DaemonReply::ok_statuses(idxs.into_iter().filter_map(|i| {
                    let (m, mut cache) = (self.monitors.get_mut(i)?, HashMap::new());
                    let features = m.features(all).into_iter().filter(|f| f.kind != Kind::Action).map(|f| match m.read_cached(&f, &mut cache) { Ok(r) => daemon_item(m, &f, r), Err(e) => daemon_feat_item(m, &f, String::new(), true, Some(e)) }).collect();
                    Some(DaemonMonitorStatus { model: m.model.clone(), id: m.id.clone(), connector: m.connector.clone(), features })
                }).collect()),
            },
            R::Get { display, feature } => self.cli_run(display.as_deref(), |s, i| { let m = &mut s.monitors[i]; let f = m.feature(&feature).ok_or_else(|| unknown(&feature))?; m.read(&f).map(|r| daemon_item(m, &f, r)) }),
            R::Set { display, feature, value, force } => self.cli_run(display.as_deref(), |s, i| {
                let f = s.monitors[i].feature(&feature).ok_or_else(|| unknown(&feature))?;
                s.monitors[i].write(&f, &value, force)?;
                let item = daemon_feat_item(&s.monitors[i], &f, value.clone(), false, None);
                s.refresh_after_write(i, &f, &value, true, None);
                let keys = s.affected_keys(i, f.key); s.accept_baseline(i, keys);
                Ok(item)
            }),
            R::ApplyProfile { display, name } => match profiles::load_profile(&name) {
                Err(e) => DaemonReply::err(e),
                Ok(profile) => self.cli_run(display.as_deref(), |s, i| {
                    let n = profiles::apply_profile(&mut s.monitors[i], &profile)?;
                    let item = DaemonItem { model: s.monitors[i].model.clone(), id: s.monitors[i].id.clone(), text: format!("applied profile '{}' ({n} settings)", profile.name), ..Default::default() };
                    s.load_monitor(i); s.accept_baseline(i, None);
                    Ok(item)
                }),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::HashMap, sync::{Arc, Mutex}};
    use asusdisplay::{Ddc, Edid, Monitor, Vcp};
    use crate::state::GuiSettings;
    use crate::worker::{WorkerState, protocol::{FeatureState, WorkerEvent}};

    /// Fake DDC/CI bus. `side_effects` mimics firmware that changes other VCPs when one is written.
    struct FakeDdc { values: Arc<Mutex<HashMap<u8, Vcp>>>, side_effects: Vec<(u8, u8, u16)> }
    impl Ddc for FakeDdc {
        fn get(&mut self, code: u8) -> asusdisplay::Result<Vcp> { self.values.lock().unwrap().get(&code).copied().ok_or_else(|| format!("0x{code:02X} unsupported")) }
        fn set(&mut self, code: u8, value: u16) -> asusdisplay::Result<()> {
            let mut v = self.values.lock().unwrap();
            v.get_mut(&code).ok_or_else(|| format!("0x{code:02X} unsupported"))?.current = value;
            for &(trigger, other, to) in &self.side_effects { if trigger == code && let Some(o) = v.get_mut(&other) { o.current = to; } }
            Ok(())
        }
        fn capabilities(&mut self) -> asusdisplay::Result<String> { Ok("(prot(monitor)type(LCD)model(XG27ACDMS)vcp(10 12 1A DC(04 05) E6 EF))".into()) }
    }

    fn fake_monitor(id: &str, side_effects: Vec<(u8, u8, u16)>) -> Monitor {
        let values = [(0x10, 50, 100), (0x12, 80, 100), (0x1A, 100, 100), (0xDC, 4, 10), (0xE6, 0, 4), (0xEF, 0xB1, 0x0217)]
            .into_iter().map(|(c, current, max)| (c, Vcp { current, max })).collect();
        let edid = Edid { manufacturer: "AUS".into(), name: Some("XG27ACDMS".into()), serial: None };
        let mut m = Monitor::new(Box::new(FakeDdc { values: Arc::new(Mutex::new(values)), side_effects }), id.into(), None, Some(edid), None);
        m.set_skip_sleeps(true);
        m
    }

    fn worker(monitors: Vec<Monitor>) -> (WorkerState, async_channel::Receiver<WorkerEvent>) {
        let (tx, rx) = async_channel::unbounded();
        let mut st = WorkerState::new(&GuiSettings::default(), tx);
        st.monitors = monitors;
        (st, rx)
    }

    /// Every feature update the worker sent the GUI for `index`.
    fn updates(rx: &async_channel::Receiver<WorkerEvent>, index: usize) -> Vec<FeatureState> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                WorkerEvent::FeatureUpdated { index: i, feature } if i == index => out.push(feature),
                WorkerEvent::FeaturesUpdated { index: i, features } if i == index => out.extend(features),
                _ => {}
            }
        }
        out
    }

    #[test]
    fn mode_sync_refreshes_sibling_sliders_in_the_gui() {
        let (mut st, rx) = worker(vec![fake_monitor("a", vec![]), fake_monitor("b", vec![])]);
        st.mode_sync = true;
        st.write(0, "brightness", "30", false);
        assert_eq!(st.monitors[1].get_vcp(0x10).unwrap().current, 30, "sibling monitor itself was written");
        let sib = updates(&rx, 1);
        assert!(sib.iter().any(|f| f.key == "brightness" && f.current == 30), "GUI never told the sibling's brightness is now 30");
    }

    /// Runs queued commands the way the worker thread does (coalesce, then handle in order).
    fn drain(st: &mut WorkerState, rx: &std::sync::mpsc::Receiver<crate::worker::WorkerCommand>) {
        let mut pending = std::collections::VecDeque::new();
        loop {
            crate::worker::coalesce(rx, &mut pending);
            match pending.pop_front() { Some(crate::worker::WorkerCommand::Monitor(c)) => st.handle_monitor_cmd(c, rx, &mut pending), Some(_) => {}, None => break }
        }
    }

    #[test]
    fn a_burst_of_revert_writes_reaches_the_monitor() {
        use crate::worker::{WorkerCommand, protocol::MonitorCmd};
        let (mut st, _rx) = worker(vec![fake_monitor("a", vec![])]);
        let (tx, crx) = std::sync::mpsc::channel();
        let w = |key: &'static str, v: &str| WorkerCommand::Monitor(MonitorCmd::Write { index: 0, key, input: v.into(), force: false });
        // User edits, one at a time…
        for c in [w("brightness", "20"), w("contrast", "30"), w("blue-light", "2")] { tx.send(c).unwrap(); drain(&mut st, &crx); }
        // …then Revert all sends every revert at once.
        for c in [w("brightness", "50"), w("contrast", "80"), w("blue-light", "0")] { tx.send(c).unwrap(); }
        drain(&mut st, &crx);
        let m = &mut st.monitors[0];
        assert_eq!([m.get_vcp(0x10).unwrap().current, m.get_vcp(0x12).unwrap().current, m.get_vcp(0xE6).unwrap().current], [50, 80, 0]);
    }

    #[test]
    fn revert_all_order_survives_blue_light_overriding_brightness() {
        use crate::worker::{WorkerCommand, protocol::MonitorCmd};
        use crate::state::undo;
        // Firmware that drops brightness to 20 whenever Blue Light Filter is written (issue seen on an XG27AQDMES).
        let (mut st, _rx) = worker(vec![fake_monitor("a", vec![(0xE6, 0x10, 20)])]);
        st.load_monitor(0);
        let feats = |st: &mut WorkerState| { let m = &mut st.monitors[0]; ["brightness", "blue-light"].map(|k| { let f = m.feature(k).unwrap(); FeatureState::from_reading(&f, None, m.read(&f), false, None) }) };
        let base = undo::capture(&feats(&mut st));
        let (tx, crx) = std::sync::mpsc::channel();
        let w = |key: &'static str, v: String| WorkerCommand::Monitor(MonitorCmd::Write { index: 0, key, input: v, force: false });
        for c in [w("blue-light", "3".into()), w("brightness", "35".into())] { tx.send(c).unwrap(); drain(&mut st, &crx); }
        // Revert all sends every revert at once, in `changed_keys` order.
        let now = feats(&mut st);
        for k in undo::changed_keys(&now, &base) { tx.send(w(k, undo::revert_input(&base[k]))).unwrap(); }
        drain(&mut st, &crx);
        assert!(undo::changed_keys(&feats(&mut st), &base).is_empty(), "monitor still differs from the baseline after one Revert all");
    }

    #[test]
    fn cli_set_is_folded_into_the_undo_baseline_after_its_new_value() {
        // A Waybar/script `asusdisplay set` shouldn't show up as an unsaved change in the GUI.
        let (mut st, rx) = worker(vec![fake_monitor("a", vec![])]);
        let req = asusdisplay::daemon_ipc::DaemonRequest::Set { display: None, feature: "brightness".into(), value: "70".into(), force: false };
        assert!(st.handle_daemon_cli(req).ok);
        let evs: Vec<WorkerEvent> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let upd = evs.iter().position(|e| matches!(e, WorkerEvent::FeatureUpdated { feature, .. } if feature.key == "brightness" && feature.current == 70));
        let acc = evs.iter().position(|e| matches!(e, WorkerEvent::BaselineAccepted { index: 0, keys: Some(k) } if k == &vec!["brightness"]));
        assert!(matches!((upd, acc), (Some(u), Some(a)) if u < a), "expected the new value, then BaselineAccepted");
    }

    #[test]
    fn blue_light_write_refreshes_values_the_firmware_changed() {
        // Many ASUS monitors drop brightness / blue gain when Blue Light Filter is raised.
        let (mut st, rx) = worker(vec![fake_monitor("a", vec![(0xE6, 0x10, 20), (0xE6, 0x1A, 60)])]);
        st.write(0, "blue-light", "4", false);
        let got = updates(&rx, 0);
        assert!(got.iter().any(|f| f.key == "brightness" && f.current == 20), "brightness slider left stale after Blue Light change");
        assert!(got.iter().any(|f| f.key == "blue" && f.current == 60), "blue gain slider left stale after Blue Light change");
    }
}
