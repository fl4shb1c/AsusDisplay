//! Monitor feature pages: generic VCP renderer + Picture, OLED Care, and System page layouts.

use std::rc::Rc;

use asusdisplay::Kind;
use gpui::{AnyElement, App, Entity, FontWeight, IntoElement, ParentElement, SharedString, Styled, Window, div, px};

use crate::state::{DaemonState, HIDDEN_FEATURES, Page, page_of, section_of, undo};
use crate::theme::{self, i18n::UiLanguage, tokens};
use crate::ui::builders::{DEFAULT_DROPDOWN_WIDTH, hbox, hint, opts, segmented_row, switch_row, value_row, vbox, warn_hint};
use crate::ui::components::{Callback, Variant, button, card, dropdown, row, row_badged, segmented, slider, switch};
use crate::ui::shell::{MainView, menu_toggle, on_daemon, on_daemon_val, on_view_val, prompt_pick};
use crate::worker::{FeatureState, LockReason, MonitorCmd, OsCmd};

fn is_off_on_enum(f: &FeatureState) -> bool {
    f.choices.len() == 2 && f.choices.iter().any(|c| c.name == "off") && f.choices.iter().any(|c| c.name == "on")
}

fn feature_row(vr: &MainView, state: &DaemonState, f: &FeatureState, view: &Entity<MainView>) -> AnyElement {
    let (key, locked, id) = (f.key, f.is_locked(), SharedString::from(f.key));
    let write: Callback<String> = on_view_val(view, move |input, t, cx| t.write(key, input, cx));

    let raw_ctrl: AnyElement = if f.force && f.kind == Kind::Toggle {
        let lbl = if key == "pixel-cleaning" { "Run Pixel Cleaning…".into() } else { format!("Run {}…", f.label) };
        button(id, lbl, Variant::Danger, locked, move |w, cx| write("on".into(), w, cx)).into_any_element()
    } else if key == "gameplus-position" {
        let dir = |bid: &'static str, sym: &'static str, cmd: &'static str| {
            let (has, write) = (f.choices.iter().any(|c| c.name == cmd), write.clone());
            button(bid, sym, Variant::Normal, locked || !has, move |w, cx| write(cmd.into(), w, cx))
        };
        vbox(tokens::SPACE_1).items_center().child(dir("gp-up", "↑", "up"))
            .child(hbox(tokens::SPACE_1).child(dir("gp-left", "←", "left")).child(div().w(px(28.))).child(dir("gp-right", "→", "right")))
            .child(dir("gp-down", "↓", "down")).into_any_element()
    } else if f.kind == Kind::Enum && is_off_on_enum(f) {
        let on = f.selected.as_deref() == Some("on");
        switch(id, on, locked, move |w, cx| write(if on { "off" } else { "on" }.into(), w, cx)).into_any_element()
    } else {
        match f.kind {
            Kind::Continuous => {
                let on_chg: Callback<u16> = Rc::new(move |v: u16, w: &mut Window, cx: &mut App| write(v.to_string(), w, cx));
                slider(id, f.current, f.max, f.is_scaled_readout().then(|| f.text.clone()), locked, on_chg).into_any_element()
            }
            Kind::Toggle => { let n = if f.on { "off" } else { "on" }; switch(id, f.on, locked, move |w, cx| write(n.into(), w, cx)).into_any_element() }
            Kind::Enum => {
                let ch: Vec<(&str, &str)> = f.choices.iter().map(|c| (c.name.as_ref(), c.label.as_ref())).collect();
                if ch.len() <= 4 && ch.iter().map(|(_, l)| l.len()).sum::<usize>() <= 28 { segmented(key, &ch, f.selected.as_deref(), locked, write).into_any_element() }
                else { dropdown(key, &ch, f.selected.as_deref(), vr.is_menu_open(key), locked, px(DEFAULT_DROPDOWN_WIDTH), "Select…", menu_toggle(view, id), write).into_any_element() }
            }
            Kind::Action => hbox(6.).flex_wrap().justify_end().children(f.choices.iter().map(|c| {
                let (write, name, v) = (write.clone(), c.name.to_string(), if f.force { Variant::Danger } else { Variant::Normal });
                button(SharedString::from(format!("{key}-{}", c.name)), c.label.to_string(), v, locked, move |w, cx| write(name.clone(), w, cx))
            })).into_any_element(),
            Kind::Info => div().text_size(px(tokens::TYPE_BODY)).text_color(theme::subtle()).child(f.text.clone()).into_any_element(),
        }
    };

    let ctrl = if matches!(f.lock_reason, Some(LockReason::ColorTempNotUser)) {
        hbox(tokens::SPACE_2).flex_wrap().justify_end()
            .child(button(SharedString::from(format!("{key}-switch-user")), "Switch to User", Variant::Primary, false, on_daemon(&vr.daemon, |s, cx| s.write("color-temp", "user".into(), false, cx))))
            .child(raw_ctrl).into_any_element()
    } else if undo::tracked(f) {
        // Fixed-width slot, filled only when the setting has changed, so the control never shifts under the cursor.
        let active = state.active;
        let undo_btn = state.unsaved_was(key).is_some().then(|| button(SharedString::from(format!("{key}-undo")), "Undo", Variant::Normal, false, on_daemon(&vr.daemon, move |s, cx| s.revert_setting(active, key, cx))));
        hbox(tokens::SPACE_2).flex_shrink_0().justify_end()
            .child(div().w(px(UNDO_SLOT_W)).flex_shrink_0().flex().justify_end().children(undo_btn))
            .child(raw_ctrl).into_any_element()
    } else { raw_ctrl };
    let sub = f.lock_reason.as_ref().map(|r| (SharedString::from(r.display_text()), theme::gold())).or_else(|| f.note.and_then(hint));
    let badge = state.is_pending(state.active, key).then(|| (SharedString::new_static("Syncing…"), theme::foam()));
    row_badged(f.label, sub, badge, ctrl).into_any_element()
}

pub fn render(vr: &MainView, state: &DaemonState, page: Page, view: &Entity<MainView>) -> Vec<AnyElement> {
    let mut cards = Vec::new();
    if state.is_reloading_mode(state.active) && matches!(page, Page::Picture | Page::Color | Page::Gaming | Page::OledCare) {
        cards.push(hbox(tokens::SPACE_2).px(px(tokens::SPACE_4)).py(px(tokens::SPACE_2)).rounded(px(tokens::R_MD)).bg(theme::surface()).border_1().border_color(theme::border_subtle())
            .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(theme::foam()))
            .child(div().text_size(px(tokens::TYPE_NUM)).text_color(theme::foam()).child("Updating picture controls…")).into_any_element());
    }
    match page {
        Page::Picture => render_picture(vr, state, view, &mut cards),
        Page::OledCare => render_oled_care(vr, state, view, &mut cards),
        Page::System => { render_generic(vr, state, Page::System, view, &mut cards); if let Some(osd) = state.feature("osd") { cards.push(osd_remote_card(osd, view)); } cards.push(device_info_and_fw_card(vr, state)); cards.push(os_tweaks_card(vr, state)); }
        _ => render_generic(vr, state, page, view, &mut cards),
    }
    cards
}

const UNDO_SLOT_W: f32 = 64.0;
/// Height of the unsaved-changes footer on monitor pages. It's always shown (greyed out when there's nothing
/// to save), so the page never resizes or gets covered while a control is being adjusted.
pub const UNSAVED_FOOTER_H: f32 = 56.0;

/// "N unsaved changes · Revert all · Keep" footer for the active monitor, docked below the scrolling page.
pub fn unsaved_footer(vr: &MainView, state: &DaemonState) -> AnyElement {
    let (active, keys) = (state.active, state.unsaved_keys(state.active));
    let n = keys.len();
    let mut items: Vec<String> = keys.iter().take(3).filter_map(|k| {
        let f = state.feature(k)?;
        Some(match state.unsaved_was(k) { Some(was) => format!("{} (was {was})", f.label), None => f.label.to_string() })
    }).collect();
    if n > 3 { items.push(format!("+{} more", n - 3)); }
    let (title, detail) = if n == 0 { ("No unsaved changes".to_string(), "Changes apply instantly. Revert or keep them here.".to_string()) }
        else { (format!("{n} unsaved change{}", if n == 1 { "" } else { "s" }), items.join(", ")) };
    div().flex_shrink_0().h(px(UNSAVED_FOOTER_H)).w_full().border_t_1().border_color(if n == 0 { theme::border_subtle() } else { theme::gold() }).bg(theme::surface())
        .child(hbox(tokens::SPACE_3).h_full().w_full().max_w(px(860.)).mx_auto().px(px(tokens::SPACE_8))
            .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(if n == 0 { theme::border_control() } else { theme::gold() }))
            .child(vbox(2.).flex_1().min_w(px(0.))
                .child(div().text_size(px(tokens::TYPE_NUM)).font_weight(FontWeight::MEDIUM).text_color(if n == 0 { theme::subtle() } else { theme::text() }).child(title))
                .child(div().text_size(px(tokens::TYPE_META)).text_color(theme::subtle()).truncate().child(detail)))
            .child(button("undo-revert-all", "Revert all", Variant::Danger, n == 0, on_daemon(&vr.daemon, move |s, cx| s.revert_all(active, cx))))
            .child(button("undo-keep", "Keep", Variant::Primary, n == 0, on_daemon(&vr.daemon, move |s, cx| s.keep_changes(active, cx)))))
        .into_any_element()
}

fn render_generic(vr: &MainView, state: &DaemonState, page: Page, view: &Entity<MainView>, cards: &mut Vec<AnyElement>) {
    let mut sections: Vec<(&str, Vec<AnyElement>)> = Vec::new();
    for f in state.active_features().iter().filter(|f| page_of(f) == page && !HIDDEN_FEATURES.contains(&f.key)) {
        let (title, el) = (section_of(f), feature_row(vr, state, f, view));
        if let Some((_, rows)) = sections.iter_mut().find(|(t, _)| *t == title) { rows.push(el); } else { sections.push((title, vec![el])); }
    }
    let page_title = page.label(UiLanguage::En);
    for (title, rows) in sections { cards.push(card(if title == page_title { "" } else { title }, rows).into_any_element()); }
}

fn render_picture(vr: &MainView, state: &DaemonState, view: &Entity<MainView>, cards: &mut Vec<AnyElement>) {
    let (d, active) = (&vr.daemon, state.active);
    let feats: Vec<&FeatureState> = state.active_features().iter().filter(|f| page_of(f) == Page::Picture && !HIDDEN_FEATURES.contains(&f.key)).collect();
    let quick: Vec<AnyElement> = ["mode", "brightness", "contrast"].into_iter().filter_map(|k| feats.iter().find(|f| f.key == k)).map(|f| feature_row(vr, state, f, view)).collect();
    if !quick.is_empty() { cards.push(card("Quick Picture", quick).into_any_element()); }
    let tuning: Vec<AnyElement> = feats.iter().filter(|f| f.group != "HDR" && !matches!(f.key, "mode" | "brightness" | "contrast")).map(|f| feature_row(vr, state, f, view)).collect();
    if !tuning.is_empty() { cards.push(card("Image Tuning", tuning).into_any_element()); }

    let mut hdr_rows = Vec::new();
    if let Some(os) = state.active_os_display() {
        let on = os.hdr_enabled;
        hdr_rows.push(switch_row("os-hdr", "OS HDR", hint(if os.hdr_supported { "Toggles Windows/KDE HDR output for this display." } else { "OS reports HDR unsupported on this output." }), on, !os.hdr_supported, on_daemon(d, move |s, _| s.worker.os(OsCmd::SetHdr { index: active, enable: !on }))));
    }
    if let Some(hdr) = feats.iter().find(|f| f.key == "hdr") {
        let opts: Vec<(&str, &str)> = hdr.choices.iter().filter(|c| c.raw != 0 && c.name != "off").map(|c| (c.name.as_ref(), c.label.as_ref())).collect();
        let no_sig = matches!(hdr.lock_reason, Some(LockReason::NoHdrSignal)) || hdr.selected.as_deref() == Some("off");
        let sub = hdr.lock_reason.as_ref().map(|r| (SharedString::from(r.display_text()), theme::gold())).or_else(|| if no_sig { warn_hint("Enable OS HDR or send an HDR signal to select an HDR mode.") } else { hdr.note.and_then(hint) });
        let badge = state.is_pending(active, "hdr").then(|| (SharedString::new_static("Syncing…"), theme::foam()));
        hdr_rows.push(row_badged(hdr.label, sub, badge, dropdown("hdr", &opts, hdr.selected.as_deref().filter(|&s| s != "off"), vr.is_menu_open("hdr"), hdr.is_locked() || no_sig || opts.is_empty(), px(DEFAULT_DROPDOWN_WIDTH), "No HDR signal", menu_toggle(view, "hdr"), on_view_val(view, |v, t, cx| t.write("hdr", v, cx)))).into_any_element());
    }
    if let Some(p) = feats.iter().find(|f| f.key == "hdr-preview") { hdr_rows.push(feature_row(vr, state, p, view)); }
    if !hdr_rows.is_empty() { cards.push(card("HDR", hdr_rows).into_any_element()); }

    let comparing = state.comparing.get(&active).copied().unwrap_or(false);
    let same = state.monitors.get(active).map_or(0, |cur| state.monitors.iter().filter(|m| m.model_name.eq_ignore_ascii_case(&cur.model_name)).count());
    let mut cmp = vec![row("Before / After Compare", hint("Preview your saved baseline settings or capture the current settings as your new baseline."), hbox(6.)
        .child(button("compare-toggle", if comparing { "Restore Edited" } else { "Preview Saved" }, if comparing { Variant::Primary } else { Variant::Normal }, false, on_daemon(d, move |s, _| s.worker.monitor(MonitorCmd::CompareHold { index: active, active: !comparing }))))
        .child(button("compare-commit", "Save as Baseline", Variant::Normal, false, on_daemon(d, move |s, cx| s.keep_changes(active, cx))))).into_any_element()];
    if same > 1 {
        let ms = state.settings.mode_sync;
        cmp.push(switch_row("mode-sync", "Same-model Mode Sync", hint("Replicates Picture/Color changes and Reset across connected monitors of the same model."), ms, false, on_daemon(d, move |s, cx| { s.worker.monitor(MonitorCmd::SetModeSync { enabled: !ms }); s.mutate_settings(|c| c.mode_sync = !ms, cx); })));
    }
    cards.push(card("Compare & Sync", cmp).into_any_element());
}

fn render_oled_care(vr: &MainView, state: &DaemonState, view: &Entity<MainView>, cards: &mut Vec<AnyElement>) {
    let (d, tm) = (&vr.daemon, state.settings.target_mode);
    let mut top = Vec::new();
    if let Some(u) = state.feature("usage-hours").filter(|f| !f.is_locked()) { top.push(value_row("Panel usage time", hint("Reported directly by the monitor."), u.text.clone(), theme::text())); }
    let tm_hint = if cfg!(windows) { "Dims everything outside the active foreground window with a click-through black veil." } else { "Overlay dimmer requires Windows or an X11 compositor; Wayland restricts global overlays." };
    top.push(switch_row("oled-target-mode", "OLED Target Mode", hint(tm_hint), tm, !cfg!(windows), on_daemon(d, move |s, cx| { s.mutate_settings(|c| c.target_mode = !tm, cx); s.sync_target_mode_overlay(); })));
    cards.push(card("Panel Usage & Target Mode", top).into_any_element());
    let (mut prot, mut maint) = (Vec::new(), Vec::new());
    for f in state.active_features().iter().filter(|f| page_of(f) == Page::OledCare && !HIDDEN_FEATURES.contains(&f.key)) {
        let r = feature_row(vr, state, f, view); if f.key == "pixel-cleaning" { maint.push(r); } else { prot.push(r); }
    }
    if !prot.is_empty() { cards.push(card("Protection", prot).into_any_element()); }
    if !maint.is_empty() { cards.push(card("Panel Maintenance", maint).into_any_element()); }
}

fn osd_remote_card(osd: &FeatureState, view: &Entity<MainView>) -> AnyElement {
    let has = |n: &str| osd.choices.iter().any(|c| c.name == n);
    let kb = |id: &'static str, lbl: &'static str, cmd: &'static str, v: Variant| { let view = view.clone(); button(id, lbl, v, !has(cmd), move |_, cx| view.update(cx, |t, cx| t.write("osd", cmd.into(), cx))) };
    let dpad = vbox(6.).items_center().child(kb("osd-up", "Up", "up", Variant::Normal))
        .child(hbox(6.).child(kb("osd-left", "Left", "left", Variant::Normal)).child(kb("osd-enter", "Enter", "enter", Variant::Primary)).child(kb("osd-right", "Right", "right", Variant::Normal)))
        .child(kb("osd-down", "Down", "down", Variant::Normal));
    let nav = hbox(6.).flex_wrap().justify_end().child(kb("osd-show", "Menu", "show", Variant::Primary)).child(kb("osd-back", "Back", "back", Variant::Normal)).child(kb("osd-close", "Close", "close", Variant::Normal));
    let mut ex = hbox(6.).flex_wrap().justify_end().child(kb("osd-input", "Input", "input", Variant::Normal)).child(kb("osd-quickfit", "QuickFit", "quickfit", Variant::Normal)).child(kb("osd-s1", "Shortcut 1", "shortcut1", Variant::Normal)).child(kb("osd-s2", "Shortcut 2", "shortcut2", Variant::Normal));
    if has("self-calibration") { ex = ex.child(kb("osd-cal", "Self Calibration", "self-calibration", Variant::Primary)); }
    card("On-Screen Menu Remote", vec![
        row("Menu", hint("Open or dismiss the monitor's own OSD menu."), nav).into_any_element(),
        row("Navigation", hint("Move through the OSD without reaching behind the monitor."), dpad).into_any_element(),
        row("Quick Keys", hint("Trigger monitor input, QuickFit, shortcuts, or ProArt self-calibration."), ex).into_any_element(),
    ]).into_any_element()
}

fn device_info_and_fw_card(vr: &MainView, state: &DaemonState) -> AnyElement {
    let (d, active, info) = (&vr.daemon, state.active, state.monitors.get(state.active));
    let res = state.active_os_display().map_or_else(|| "–".into(), |o| format!("{}×{} @ {}Hz ({}°)", o.width, o.height, o.refresh_hz, o.orientation_deg));
    let (sn, fw) = (info.and_then(|m| m.serial.as_deref()).unwrap_or("–"), state.fw_checks.get(&active));
    let fw_hint = match fw { Some(r) if r.up_to_date => format!("Up to date ({})", r.current_fw_label.as_deref().unwrap_or("?")), Some(r) => format!("Update available: MCM{}", r.latest_fw.unwrap_or(0)), None => "Checks public ASUS CDN for newer scalar/MCU firmware.".into() };
    let mut btns = hbox(6.).child(button("fw-check", "Check Update", Variant::Primary, info.is_none(), on_daemon(d, move |s, _| s.worker.monitor(MonitorCmd::CheckFirmware { index: active }))));
    if let Some(url) = fw.and_then(|r| r.download_url.clone()) {
        let w = state.worker.clone();
        btns = btns.child(button("fw-dl", "Download ZIP…", Variant::Normal, false, move |_, cx| { let (w, u) = (w.clone(), url.clone()); prompt_pick(cx, true, move |dest_dir| w.monitor(MonitorCmd::DownloadFirmware { url: u, dest_dir })); }));
    }
    card("Device Info & Firmware", vec![value_row("Resolution & Refresh", hint(format!("Serial: {sn}")), res, theme::text()), row("Monitor Firmware Update", hint(fw_hint), btns).into_any_element()]).into_any_element()
}

fn os_tweaks_card(vr: &MainView, state: &DaemonState) -> AnyElement {
    let (d, active, auto_rot) = (&vr.daemon, state.active, state.settings.auto_rotate);
    let (cur_deg, rot_opts) = (state.active_os_display().map(|o| o.orientation_deg.to_string()), opts(&[("0", "0°"), ("90", "90°"), ("180", "180°"), ("270", "270°")]));
    let mut rows = vec![
        segmented_row("os-rotate", "Display Orientation", hint("Manually rotate the active monitor via OS display settings."), &rot_opts, cur_deg.as_deref(), state.monitors.is_empty(), on_daemon_val(d, move |v: String, s, _| if let Ok(degrees) = v.parse::<u16>() { s.worker.os(OsCmd::RotateDisplay { index: active, degrees }); })),
        switch_row("sys-auto-rotate", "Auto-Rotate", hint("Automatically rotates when pivoting supported ProArt or ZenScreen monitors."), auto_rot, false, on_daemon(d, move |s, cx| { s.worker.monitor(MonitorCmd::SetAutoRotate { enabled: !auto_rot }); s.mutate_settings(|c| c.auto_rotate = !auto_rot, cx); })),
    ];
    #[cfg(windows)]
    { let tb = state.taskbar_autohide.unwrap_or(false); rows.push(switch_row("os-taskbar-hide", "Windows Taskbar Auto-Hide", hint("Reduces static taskbar burn-in risk on OLED monitors."), tb, false, on_daemon(d, move |s, _| s.worker.os(OsCmd::SetTaskbarAutoHide { enable: !tb })))); }
    let (sys_l, app_l) = (state.os_themes.system_light, state.os_themes.app_light);
    rows.push(row("OS Light / Dark Theme", hint("Toggles Windows Personalize or GNOME/KDE dark mode."), hbox(tokens::SPACE_2)
        .child(button("os-sys-theme", if sys_l { "System: Light" } else { "System: Dark" }, Variant::Normal, false, on_daemon(d, move |s, _| s.worker.os(OsCmd::SetThemes { system_light: !sys_l, app_light: app_l }))))
        .child(button("os-app-theme", if app_l { "Apps: Light" } else { "Apps: Dark" }, Variant::Normal, false, on_daemon(d, move |s, _| s.worker.os(OsCmd::SetThemes { system_light: sys_l, app_light: !app_l }))))
        .child(button("os-refresh", "Refresh", Variant::Normal, false, on_daemon(d, |s, _| s.worker.os(OsCmd::RefreshInfo))))).into_any_element());
    card("OS Integration & Rotation", rows).into_any_element()
}
