//! App settings split into Appearance & Language, Behavior & Power, and Advanced & Diagnostics.

use gpui::{AnyElement, Entity, IntoElement, ParentElement, Styled};

use crate::state::DaemonState;
use crate::theme::{AppTheme, i18n::UiLanguage};
use crate::ui::builders::{button_row, dropdown_row, hbox, hint, opts, segmented_row, slider_row, switch_row};
use crate::ui::components::{Variant, button, card, row};
use crate::ui::shell::{MainView, menu_toggle, on_daemon, on_daemon_val};
use crate::worker::{ConfigCmd, MonitorCmd, UpdateCmd};

const REPO_URL: &str = "https://github.com/KharalDipendra/AsusDisplay";

pub fn render(vr: &MainView, state: &DaemonState, view: &Entity<MainView>) -> Vec<AnyElement> {
    let d = &vr.daemon;

    let theme_opts: Vec<(&str, &str)> = AppTheme::ALL.iter().map(|t| (t.id(), t.label())).collect();
    let lang_opts: Vec<(&str, &str)> = UiLanguage::ALL.iter().map(|l| (l.id(), l.label())).collect();
    let sync_osd = state.settings.sync_osd_language;
    let appearance = vec![
        segmented_row("app-theme", "App Theme", hint("Auto matches ROG, ProArt, or Standard to the active monitor."), &theme_opts, Some(state.settings.theme.id()), false, on_daemon_val(d, |v: String, s, cx| { s.mutate_settings(|c| c.theme = AppTheme::parse(&v), cx); s.sync_theme(); })),
        dropdown_row("ui-lang-menu", "Language", hint("UI display language across navigation and settings."), &lang_opts, Some(state.settings.ui_language.id()), vr.is_menu_open("ui-lang-menu"), false, menu_toggle(view, "ui-lang-menu"), on_daemon_val(d, |v: String, s, cx| {
            let lang = UiLanguage::parse(&v); s.mutate_settings(|c| c.ui_language = lang, cx);
            if s.settings.sync_osd_language { s.write("language", lang.osd_choice_name().into(), false, cx); }
        })),
        switch_row("sync-osd-lang", "Sync Monitor OSD Language", hint("Updates the monitor's own OSD menu language when changing app language."), sync_osd, false, on_daemon(d, move |s, cx| s.mutate_settings(|c| c.sync_osd_language = !sync_osd, cx))),
    ];

    let (autostart, sync_br, idle_mins, idle_lvl) = (state.autostart, state.settings.sync_brightness, state.settings.idle_dim_minutes, state.settings.idle_dim_level);
    let (idle_opts, cur_idle) = (opts(&[("0", "Off"), ("5", "5m"), ("10", "10m"), ("15", "15m"), ("30", "30m")]), idle_mins.to_string());
    let behavior = vec![
        switch_row("autostart", "Launch at login", hint("Starts AsusDisplay in the system tray when you sign in."), autostart, false, on_daemon(d, move |s, cx| s.set_autostart(!autostart, cx))),
        switch_row("sync-brightness", "Sync brightness across monitors", hint("Adjusts all monitors together while keeping each monitor's brightness offset."), sync_br, false, on_daemon(d, move |s, cx| s.mutate_settings(|c| c.sync_brightness = !sync_br, cx))),
        segmented_row("idle-dim", "Idle dimming (OLED)", hint("Dims screens when away without triggering display sleep, then restores on input."), &idle_opts, Some(cur_idle.as_str()), false, on_daemon_val(d, move |v: String, s, cx| {
            if let Ok(minutes) = v.parse::<u16>() { s.mutate_settings(|c| c.idle_dim_minutes = minutes, cx); s.worker.monitor(MonitorCmd::SetIdleDim { minutes, level: idle_lvl }); }
        })),
        slider_row("idle-dim-level", "Idle dim target brightness", hint(if idle_mins == 0 { "Enable idle dimming above to adjust target brightness." } else { "Brightness level applied while idle." }), idle_lvl, 50, Some(format!("{idle_lvl}%")), idle_mins == 0, on_daemon_val(d, move |level: u16, s, cx| {
            s.mutate_settings(|c| c.idle_dim_level = level, cx); s.worker.monitor(MonitorCmd::SetIdleDim { minutes: idle_mins, level });
        })),
    ];

    let (poll_opts, cur_poll) = (opts(&[("1000", "1s"), ("2000", "2s"), ("3000", "3s"), ("5000", "5s")]), state.settings.appsync_poll_ms.to_string());
    let (timings, cur_timing) = (opts(&[("1.0", "1×"), ("1.5", "1.5×"), ("2.0", "2×"), ("3.0", "3×")]), format!("{:.1}", state.settings.sleep_multiplier));
    let (auto_upd, applying) = (state.settings.auto_check_updates, state.update_applying.is_some());
    let update_hint = if let Some(st) = &state.update_applying { st.clone() }
        else if state.update_checking { "Checking…".into() }
        else { match &state.update_info {
            Some(i) if i.update_available => format!("v{} available ({})", i.latest_version.trim_start_matches('v'), i.install_kind.label()),
            Some(i) => format!("Up to date (v{})", i.current_version.trim_start_matches('v')),
            None => format!("Current version v{}", env!("CARGO_PKG_VERSION")),
        } };
    let mut upd_btns = hbox(6.).flex_shrink_0().child(button("update-check-now", "Check now", Variant::Normal, state.update_checking || applying, on_daemon(d, |s, cx| s.start_update_check(cx))));
    if let Some(info) = state.update_info.as_ref().filter(|u| u.update_available) {
        if info.install_kind.can_self_update() && info.asset_url.is_some() {
            let ic = info.clone();
            upd_btns = upd_btns.child(button("update-settings-apply", format!("Update to {}", info.tag), Variant::Primary, applying, on_daemon(d, move |s, cx| s.start_update_apply(ic.clone(), cx))));
        } else {
            let url = info.release_url.clone();
            upd_btns = upd_btns.child(button("update-settings-open", "Open release", Variant::Primary, false, move |_, cx| cx.open_url(&url)));
        }
    }

    let d_quit = d.clone();
    let advanced = vec![
        segmented_row("appsync-poll-ms", "AppSync poll interval", hint("How often active windows are checked for AppSync rules."), &poll_opts, Some(cur_poll.as_str()), false, on_daemon_val(d, |v: String, s, cx| if let Ok(ms) = v.parse::<u64>() { s.mutate_settings(|c| c.appsync_poll_ms = ms, cx); s.worker.config(ConfigCmd::AppSyncPollMs(ms)); })),
        segmented_row("sleep-mult", "DDC/CI timing", hint("Raise this if your monitor occasionally drops reads or writes."), &timings, Some(cur_timing.as_str()), false, on_daemon_val(d, |v: String, s, cx| if let Ok(m) = v.parse::<f64>() { s.mutate_settings(|c| c.sleep_multiplier = m, cx); s.worker.monitor(MonitorCmd::SetSleepMultiplier { multiplier: m }); })),
        button_row("report", "Support report", hint("Copies this monitor's details so you can paste them into a bug report."), "Copy report", Variant::Normal, state.monitors.is_empty(), on_daemon(d, |s, _| s.worker.monitor(MonitorCmd::GenerateReport { index: s.active }))),
        switch_row("auto-check-updates", "Check for updates automatically", hint("Checks GitHub Releases in the background on startup and every 6 hours."), auto_upd, false, on_daemon(d, move |s, cx| { s.worker.update(UpdateCmd::SetAutoCheck { enabled: !auto_upd }); s.mutate_settings(|c| c.auto_check_updates = !auto_upd, cx); })),
        row("App updates", hint(update_hint), upd_btns).into_any_element(),
        button_row("github", format!("AsusDisplay {}", env!("CARGO_PKG_VERSION")), hint("Free and open source. A star on GitHub helps other people find it."), "Open GitHub", Variant::Primary, false, |_, cx| cx.open_url(REPO_URL)),
        button_row("quit", "Quit AsusDisplay", hint("Closing the window keeps it running in the tray. This stops it."), "Quit", Variant::Normal, false, move |_, cx| { crate::request_quit(&d_quit, cx); }),
    ];

    vec![card("Appearance & Language", appearance).into_any_element(), card("Behavior & Power", behavior).into_any_element(), card("Advanced & Diagnostics", advanced).into_any_element()]
}
