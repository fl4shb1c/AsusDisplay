//! Worker automation loops: config persistence, AppSync, Day/Night schedule, idle dim, Light Bar auto, ZenScreen, and auto-rotate.

use std::time::Duration;
use asusdisplay::{ProductLine, appsync, lightbar::{self, LightBarAutoMode, LightBarAutoOff}, multiframe, os_controls, schedule, zenscreen::{self, ZenScreenAction}};
use crate::{state::daemon::same_display_id, system::idle, worker::{WorkerState, protocol::{ConfigCmd, WorkerEvent}}};

pub(crate) type ProcessSnapshot = (Option<String>, Option<String>, Vec<String>);
fn with_procs<R>(shared: Option<&ProcessSnapshot>, f: impl FnOnce(&ProcessSnapshot) -> R) -> R { match shared { Some(s) => f(s), None => f(&appsync::running_apps_with_monitor()) } }

impl WorkerState {
    pub(crate) fn handle_config_cmd(&mut self, cmd: ConfigCmd) {
        macro_rules! save_cfg { ($res:expr, $lbl:literal, $ok:block) => { match $res { Ok(()) => $ok Err(e) => self.emit_status(format!("Couldn't save {}: {e}", $lbl), true) } }; }
        match cmd {
            ConfigCmd::AppSync(c) => save_cfg!(appsync::save_appsync_config(&c), "app rules", { self.appsync_config = c.clone(); self.last_appsync_key = None; self.emit(WorkerEvent::AppSyncUpdated { config: c, active_rule: None }); }),
            ConfigCmd::AppSyncPollMs(ms) => self.appsync_poll_ms = ms.clamp(500, 60_000),
            ConfigCmd::RefreshInstalledApps => self.emit(WorkerEvent::InstalledAppsUpdated { apps: appsync::discover_installed_apps() }),
            ConfigCmd::Schedule(c) => save_cfg!(schedule::save_schedule_config(&c), "schedule", { self.schedule_config = c.clone(); self.last_schedule_key = None; self.emit(WorkerEvent::ScheduleUpdated { config: c, active_entry: None }); self.poll_schedule(); }),
            ConfigCmd::MultiFrame(c) => save_cfg!(multiframe::save_config(&c), "MultiFrame", { self.multiframe_cfg = c.clone(); self.emit(WorkerEvent::MultiFrameUpdated { config: c }); }),
            ConfigCmd::ZenScreen(c) => save_cfg!(zenscreen::save_config(&c), "ZenScreen settings", { self.zenscreen_cfg = c.clone(); self.zenscreen_dirty = true; self.emit(WorkerEvent::ZenScreenUpdated { config: c }); self.poll_zenscreen(); }),
            ConfigCmd::LightBarAuto(c) => save_cfg!(lightbar::save_auto_config(&c), "Light Bar automation", { self.lightbar_auto = c; self.lightbar_last_auto = None; self.emit_lightbar_snapshot(None); }),
        }
    }

    fn resolve_targets(&self, selector: Option<&str>, default_all: bool) -> Vec<usize> {
        if self.monitors.is_empty() { return Vec::new(); }
        match selector {
            Some("all") => (0..self.monitors.len()).collect(), None if default_all => (0..self.monitors.len()).collect(),
            None => vec![self.active_monitor.min(self.monitors.len() - 1)],
            Some(model) => self.monitors.iter().enumerate().filter(|(_, m)| m.model.eq_ignore_ascii_case(model)).map(|(i, _)| i).collect(),
        }
    }

    pub(crate) fn poll_schedule(&mut self) {
        if !self.schedule_config.enabled || self.monitors.is_empty() { return; }
        let (h, m) = schedule::local_time_hm();
        let (entry, targets) = (schedule::active_entry(&self.schedule_config, h, m).cloned(), self.resolve_targets(self.schedule_config.target_monitor.as_deref(), true));
        let dedup = (entry.as_ref().map(|e| e.id.clone()), targets.clone());
        if self.last_schedule_key.as_ref() == Some(&dedup) { return; }
        self.last_schedule_key = Some(dedup);
        let active_entry = entry.as_ref().map(|e| format!("{} ({})", e.name, e.time_label()));
        if let Some(e) = entry {
            for i in targets {
                if let Some(p) = &e.target_profile { self.apply_profile(i, p); self.accept_baseline(i, None); }
                else if let Some(lvl) = e.target_brightness { self.write(i, "brightness", &lvl.to_string(), false); if let Some(f) = self.monitors.get_mut(i).and_then(|m| m.feature("brightness")) { self.reload_feature(i, &f); } self.accept_baseline(i, Some(vec!["brightness"])); }
            }
        }
        self.emit(WorkerEvent::ScheduleUpdated { config: self.schedule_config.clone(), active_entry });
    }

    pub(crate) fn poll_appsync(&mut self, shared: Option<&ProcessSnapshot>) {
        if !self.appsync_config.enabled || self.monitors.is_empty() { return; }
        let (matched, fg_mon) = with_procs(shared, |(fg, fg_mon, procs)| (appsync::match_active_rule_with_foreground(&self.appsync_config, fg.as_deref(), procs).cloned(), fg_mon.clone()));
        let mut targets = self.resolve_targets(matched.as_ref().and_then(|r| r.monitor.as_deref()).or(self.appsync_config.target_monitor.as_deref()), false);
        if self.appsync_config.only_when_on_monitor && let Some(fg_dev) = fg_mon.as_deref() { targets.retain(|&i| same_display_id(&self.monitors[i].id, fg_dev)); }
        let dedup = (matched.as_ref().map(|r| r.id.clone()), targets.clone());
        if self.last_appsync_key.as_ref() == Some(&dedup) { return; }
        self.last_appsync_key = Some(dedup);
        let active_rule = matched.as_ref().map(|r| r.name.clone());
        match matched {
            Some(rule) => for i in targets {
                if let Some(p) = &rule.target_profile { self.apply_profile(i, p); self.accept_baseline(i, None); }
                else if let Some(m) = rule.target_mode { self.write(i, "mode", &m.to_string(), false); let keys = self.affected_keys(i, "mode"); self.accept_baseline(i, keys); }
            },
            None => if let Some(m) = self.appsync_config.default_mode { let s = m.to_string(); for i in targets { self.write(i, "mode", &s, false); let keys = self.affected_keys(i, "mode"); self.accept_baseline(i, keys); } },
        }
        self.emit(WorkerEvent::AppSyncUpdated { config: self.appsync_config.clone(), active_rule });
    }

    pub(crate) fn restore_idle_brightness(&mut self) {
        let Some(saved) = self.idle_saved_brightness.take() else { return };
        for (mon_id, level) in saved {
            if let Some(i) = self.monitors.iter().position(|m| m.id == mon_id) && let Some(m) = self.monitors.get_mut(i) { let _ = m.set_vcp(0x10, level); if let Some(f) = m.feature("brightness") { self.reload_feature(i, &f); } }
        }
    }

    pub(crate) fn poll_idle_dim(&mut self) {
        if self.idle_dim_minutes == 0 || self.monitors.is_empty() { return self.restore_idle_brightness(); }
        let Some(idle_dur) = idle::idle_duration() else { return };
        let threshold = Duration::from_secs(u64::from(self.idle_dim_minutes) * 60);
        if idle_dur >= threshold && self.idle_saved_brightness.is_none() {
            let (mut saved, dim_to) = (Vec::new(), self.idle_dim_level);
            for i in 0..self.monitors.len() {
                if let Some(m) = self.monitors.get_mut(i) && let Ok(v) = m.get_vcp(0x10) && v.current > dim_to && m.set_vcp(0x10, dim_to).is_ok() {
                    saved.push((m.id.clone(), v.current)); if let Some(f) = m.feature("brightness") { self.reload_feature(i, &f); }
                }
            }
            if !saved.is_empty() { self.idle_saved_brightness = Some(saved); }
        } else if idle_dur < threshold && self.idle_saved_brightness.is_some() { self.restore_idle_brightness(); }
    }

    pub(crate) fn poll_lightbar_automation(&mut self, shared: Option<&ProcessSnapshot>) {
        if self.lightbar_devs.is_empty() { return; }
        if self.lightbar_auto.auto_off == LightBarAutoOff::FollowScreenOff && !self.monitors.is_empty() {
            let off = self.monitors.iter_mut().all(|m| m.get_vcp(0xD6).is_ok_and(|v| matches!(v.current, 4 | 5)));
            if off != self.lightbar_screen_off { self.lightbar_screen_off = off; if off { for bar in &mut self.lightbar_devs { let _ = bar.off(); } } else { self.apply_lightbar_both(None); } }
        }
        if self.lightbar_screen_off { return; }
        let next = match self.lightbar_auto.mode {
            LightBarAutoMode::None => None,
            LightBarAutoMode::Schedule => { let (h, m) = schedule::local_time_hm(); lightbar::active_schedule_preset(&self.lightbar_auto, h, m).map(|s| s.preset_name.clone()) }
            LightBarAutoMode::AppSync => with_procs(shared, |(fg, _, procs)| self.lightbar_auto.app_rules.iter().filter(|r| r.enabled).find_map(|r| {
                let n = r.process_match.trim().trim_end_matches(".exe").to_ascii_lowercase();
                (!n.is_empty() && (fg.as_deref().is_some_and(|p| p.contains(&n)) || procs.iter().any(|p| p.contains(&n)))).then(|| r.preset_name.clone())
            })),
        };
        if let Some(preset) = next && self.lightbar_last_auto.as_deref() != Some(&preset) { self.lightbar_last_auto = Some(preset.clone()); self.apply_lightbar_preset(&preset); }
    }

    pub(crate) fn poll_zenscreen(&mut self) {
        let cfg = &self.zenscreen_cfg;
        if !(cfg.battery_mode || cfg.optimized_charging || cfg.balanced_laptop_battery || cfg.stop_pd_out || self.zenscreen_dirty) { return; }
        self.zenscreen_dirty = false;
        let host = zenscreen::host_power_status();
        for i in 0..self.monitors.len() {
            if self.monitors[i].product_line() != ProductLine::Portable { continue; }
            let mon = &mut self.monitors[i];
            let (batt, pd_in, cur_b) = (mon.get_vcp(0xD5).ok().map(|v| v.current).filter(|&v| v <= 100), mon.get_vcp(0xD8).ok().map(|v| v.current), mon.get_vcp(0x10).ok().map(|v| v.current));
            let (caps, id) = (mon.capabilities().ok().and_then(|c| c.values(0xD8).map(|s| s.to_vec())).unwrap_or_default(), mon.id.clone());
            for act in zenscreen::evaluate_battery_step(cfg, self.zenscreen_ctrl.runtime_mut(&id), batt, pd_in, &caps, cur_b, host) {
                let (c, v) = match act { ZenScreenAction::SetBrightness(v) => (0x10, v), ZenScreenAction::SetPdIn(v) => (0xD8, v), ZenScreenAction::SetPdOut(v) => (0xD9, v) };
                let _ = self.monitors[i].set_vcp(c, v);
            }
        }
    }

    pub(crate) fn poll_auto_rotate(&mut self) {
        if !self.auto_rotate_enabled { return; }
        for i in 0..self.monitors.len() {
            let (id, conn, line) = { let m = &self.monitors[i]; (m.id.clone(), m.connector.clone(), m.product_line()) };
            if !matches!(line, ProductLine::Portable | ProductLine::ProArt) { continue; }
            let Ok(v) = self.monitors[i].get_vcp(0xAA) else { continue };
            let Some(deg) = os_controls::vcp_aa_to_degrees(v.current) else { continue };
            if self.last_orientations.get(&id) == Some(&deg) { continue; }
            self.last_orientations.insert(id.clone(), deg);
            if os_controls::rotate_display(&id, conn.as_deref(), deg).is_ok() { self.emit_status(format!("Auto-rotated display to {deg}°"), false); }
        }
    }
}
