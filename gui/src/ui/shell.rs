//! MainView window chrome: titlebar with live status tabs, two-zone sidebar, action-specific Confirm modal, and undo-able toast.

use std::path::PathBuf;
use std::rc::Rc;

use asusdisplay::{Kind, ProductLine};
use gpui::{
    AnyElement, App, Context, Decorations, Div, Entity, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, PathPromptOptions, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::FluentBuilder, px, rgb,
};

use crate::pages;
use crate::state::{DaemonState, Page, PageScope};
use crate::theme::assets::{ICON_CLOSE, ICON_IDENTIFY, ICON_LOGO, ICON_MAX, ICON_MIN, ICON_REFRESH, ICON_WIN_RESTORE, icon};
use crate::theme::{self, i18n::UiLanguage, tokens};
use crate::ui::builders::{hbox, section_header, vbox};
use crate::ui::components::{Callback, TextInput, Variant, button, toolbar_button};
use crate::worker::{ConfigCmd, MonitorInfo};

struct Confirm { key: &'static str, input: String, title: String, body: String, confirm_label: String }

pub struct MainView {
    pub(crate) daemon: Entity<DaemonState>,
    _sub: Subscription, page: Page, pub(crate) open_menu: Option<SharedString>, confirm: Option<Confirm>,
    pub(crate) profile_name: TextInput, pub(crate) export_dwc: bool,
    pub(crate) rule_process: TextInput, pub(crate) rule_mode: Option<String>,
    pub(crate) schedule_time: TextInput, pub(crate) schedule_target: Option<String>,
    pub(crate) lb_rule_process: TextInput, pub(crate) lb_rule_preset: Option<String>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    move_pending: bool,
}

impl MainView {
    pub fn new(daemon: Entity<DaemonState>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_page = daemon.update(cx, |s, _| { if s.installed_apps.is_empty() { s.worker.config(ConfigCmd::RefreshInstalledApps); } s.requested_page.take() });
        Self {
            _sub: cx.observe(&daemon, |t, d, cx| { if let Some(p) = d.update(cx, |s, _| s.requested_page.take()) { t.page = p; } cx.notify(); }),
            daemon, page: initial_page.unwrap_or(Page::Picture), open_menu: None, confirm: None,
            profile_name: TextInput::new("Profile name, e.g. Night", cx), export_dwc: false,
            rule_process: TextInput::new("App name, e.g. cs2 or mpv", cx), rule_mode: None,
            schedule_time: TextInput::new("Time (24h), e.g. 21:00", cx), schedule_target: Some("bright:40".into()),
            lb_rule_process: TextInput::new("App name for Light Bar preset", cx), lb_rule_preset: None, move_pending: false,
        }
    }

    pub(crate) fn is_menu_open(&self, id: &str) -> bool { self.open_menu.as_deref() == Some(id) }

    pub(crate) fn write(&mut self, key: &'static str, input: String, cx: &mut Context<Self>) {
        match self.daemon.read(cx).feature(key).cloned() {
            Some(f) if f.force && !(f.kind == Kind::Toggle && input == "off") => {
                let ch = f.choices.iter().find(|c| c.name == input).map(|c| c.label.to_string());
                let confirm_label = confirm_action_label(key, &input, f.label, ch.as_deref());
                self.confirm = Some(Confirm {
                    key, input, confirm_label,
                    title: ch.map_or_else(|| format!("{}?", f.label), |c| format!("{}: {c}?", f.label)),
                    body: f.note.unwrap_or("This can interrupt what's on screen.").to_string(),
                });
            }
            _ => self.daemon.update(cx, |s, cx| s.write(key, input, false, cx)),
        }
        cx.notify();
    }

    fn titlebar(&self, state: &DaemonState, view: &Entity<Self>, window: &Window) -> impl IntoElement {
        let controls = cfg!(windows) || (cfg!(target_os = "linux") && matches!(window.window_decorations(), Decorations::Client { .. }));
        let tabs = state.monitors.iter().enumerate().map(|(i, m)| {
            let (active, meta) = (i == state.active, monitor_meta(m));
            let dot = if state.failed.contains(&i) { theme::love() } else if !state.has_features(i) { theme::gold() } else if active { theme::accent() } else { theme::foam() };
            div().id(("monitor-tab", i)).h(px(28.)).px(px(10.)).rounded(px(tokens::R_SM)).flex().items_center().gap(px(tokens::SPACE_2))
                .text_size(px(tokens::TYPE_NUM)).text_color(if active { theme::text() } else { theme::subtle() })
                .when(active, |d| d.bg(theme::overlay()).font_weight(FontWeight::MEDIUM)).cursor_pointer().hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                .on_click(on_daemon(&self.daemon, move |s, cx| s.select_monitor(i, cx)).pipe_click())
                .child(div().size(px(7.)).flex_shrink_0().rounded_full().bg(dot)).child(monitor_label(&state.monitors, i))
                .when(!meta.is_empty(), |d| d.child(div().text_size(px(tokens::TYPE_SECTION)).text_color(theme::muted()).child(meta)))
        });
        div().h(px(40.)).flex_shrink_0().flex().items_center().bg(theme::surface()).border_b_1().border_color(theme::border_subtle())
            .child(drag_area(div().id("title"), view).h_full().pl(px(14.)).pr(px(tokens::SPACE_4)).flex().items_center().gap(px(tokens::SPACE_2))
                .child(icon(ICON_LOGO, 18., theme::accent())).child(div().text_size(px(tokens::TYPE_NUM)).font_weight(FontWeight::SEMIBOLD).child("AsusDisplay")))
            .child(hbox(tokens::SPACE_1).children(tabs))
            .child(drag_area(div().id("title-drag"), view).flex_1().h_full())
            .child(hbox(tokens::SPACE_1).pr(px(6.))
                .when(state.monitors.len() > 1, |d| d.child(toolbar_button("identify", ICON_IDENTIFY, "Identify", on_daemon(&self.daemon, |s, _| s.identify_monitors()))))
                .child(toolbar_button("rescan", ICON_REFRESH, if state.scanning { "Scanning…" } else { "Rescan" }, on_daemon(&self.daemon, |s, cx| s.discover(cx)))))
            .when(controls, |d| d.child(self.window_controls(window)))
    }

    fn window_controls(&self, window: &Window) -> impl IntoElement {
        let max_icon = if window.is_maximized() { ICON_WIN_RESTORE } else { ICON_MAX };
        let ctrl = |id: &'static str, data: &'static [u8], close: bool| {
            div().id(id).group(id).w(px(46.)).h_full().flex().items_center().justify_center()
                .hover(move |s| if close { s.bg(rgb(0xc42b1c)) } else { s.bg(theme::hover()) })
                .child(gpui::svg().data(data).size(px(14.)).text_color(theme::subtle()).group_hover(id, move |s| s.text_color(if close { rgb(0xffffff) } else { theme::text() })))
        };
        #[cfg(not(target_os = "linux"))]
        let buttons = [
            ctrl("win-min", ICON_MIN, false).window_control_area(gpui::WindowControlArea::Min),
            ctrl("win-max", max_icon, false).window_control_area(gpui::WindowControlArea::Max),
            ctrl("win-close", ICON_CLOSE, true).window_control_area(gpui::WindowControlArea::Close),
        ];
        #[cfg(target_os = "linux")]
        let buttons = {
            let daemon = self.daemon.clone();
            [
                ctrl("win-min", ICON_MIN, false).on_click(|_, w, _| w.minimize_window()),
                ctrl("win-max", max_icon, false).on_click(|_, w, _| w.zoom_window()),
                ctrl("win-close", ICON_CLOSE, true).on_click(move |_, w, cx| { daemon.update(cx, |s, _| s.sync_window_visible(false)); w.remove_window(); }),
            ]
        };
        div().h_full().flex().children(buttons)
    }

    fn sidebar(&self, state: &DaemonState, lang: UiLanguage, view: &Entity<Self>) -> impl IntoElement {
        let active_model = state.monitors.get(state.active).map(|m| m.model_name.clone());
        let nav = |p: Page| {
            let active = p == self.page;
            div().id(SharedString::from(p.i18n_key())).relative().h(px(36.)).pl(px(tokens::SPACE_3)).pr(px(10.)).rounded(px(tokens::R_SM))
                .flex().items_center().gap(px(10.)).text_size(px(tokens::TYPE_BODY)).text_color(if active { theme::text() } else { theme::subtle() })
                .when(active, |d| d.bg(theme::overlay()).font_weight(FontWeight::MEDIUM).child(div().absolute().left_0().top(px(6.)).bottom(px(6.)).w(px(3.)).rounded_full().bg(theme::accent())))
                .cursor_pointer().hover(|s| s.bg(theme::hover()).text_color(theme::text()))
                .on_click(on_view(view, move |t, _| { t.page = p; t.open_menu = None; }).pipe_click())
                .child(icon(p.icon(), 16., if active { theme::accent() } else { theme::muted() })).child(p.label(lang))
        };
        div().id("sidebar").w(px(208.)).flex_shrink_0().h_full().overflow_y_scroll().p(px(10.)).flex().flex_col().gap(px(2.))
            .bg(theme::surface()).border_r_1().border_color(theme::border_subtle())
            .child(vbox(2.).pb(px(tokens::SPACE_1)).child(section_header("Active Monitor")).children(active_model.map(|m| {
                div().px(px(tokens::SPACE_1)).text_size(px(tokens::TYPE_META)).font_weight(FontWeight::MEDIUM).text_color(theme::subtle()).overflow_hidden().whitespace_nowrap().child(m)
            })))
            .children(state.visible_pages_for(PageScope::Monitor).into_iter().map(nav))
            .child(div().h(px(1.)).my(px(tokens::SPACE_2)).bg(theme::border_subtle()))
            .child(div().pb(px(tokens::SPACE_1)).child(section_header("App")))
            .children(state.visible_pages_for(PageScope::App).into_iter().map(nav))
    }

    fn update_banner(&self, state: &DaemonState) -> Option<impl IntoElement> {
        let info = state.update_info.as_ref().filter(|u| u.update_available)?;
        if state.update_dismissed.as_deref() == Some(info.tag.as_str()) { return None; }
        let applying = state.update_applying.is_some();
        let title = state.update_applying.clone().unwrap_or_else(|| format!("Update available: {} (current v{})", info.tag, info.current_version.trim_start_matches('v')));
        let primary = if info.install_kind.can_self_update() && info.asset_url.is_some() {
            let ic = info.clone();
            button("update-banner-apply", "Update now", Variant::Primary, applying, on_daemon(&self.daemon, move |s, cx| s.start_update_apply(ic.clone(), cx))).into_any_element()
        } else {
            let url = info.release_url.clone();
            button("update-banner-dl", "Download", Variant::Primary, false, move |_, cx| cx.open_url(&url)).into_any_element()
        };
        let (notes_url, dismiss_tag) = (info.release_url.clone(), info.tag.clone());
        Some(div().flex().items_center().justify_between().gap(px(tokens::SPACE_4)).px(px(tokens::SPACE_4)).py(px(tokens::SPACE_3))
            .rounded(px(tokens::R_LG)).bg(theme::surface()).border_1().border_color(theme::accent())
            .child(hbox(10.).flex_1().min_w(px(140.)).child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(theme::accent())).child(
                vbox(2.).flex_1().child(div().text_size(px(tokens::TYPE_BODY)).font_weight(FontWeight::SEMIBOLD).child(title))
                    .child(div().text_size(px(tokens::TYPE_META)).text_color(theme::subtle()).child(format!("{} installation", info.install_kind.label()))),
            ))
            .child(hbox(6.).flex_shrink_0().child(primary)
                .child(button("update-banner-notes", "Notes", Variant::Normal, false, move |_, cx| cx.open_url(&notes_url)))
                .child(button("update-banner-dismiss", "Dismiss", Variant::Normal, applying, on_daemon(&self.daemon, move |s, cx| { s.update_dismissed = Some(dismiss_tag.clone()); cx.notify(); })))))
    }

    fn toast(&self, state: &DaemonState) -> Option<impl IntoElement> {
        let toast = state.toast.as_ref()?;
        let lift = if self.page.scope() == PageScope::Monitor && state.has_active_features() { pages::features::UNSAVED_FOOTER_H + tokens::SPACE_4 } else { tokens::SPACE_4 };
        Some(div().absolute().bottom(px(lift)).right(px(tokens::SPACE_4)).max_w(px(460.)).px(px(14.)).py(px(10.))
            .rounded(px(tokens::R_MD)).bg(theme::overlay()).border_1().border_color(if toast.is_error { theme::love() } else { theme::border_control() }).shadow_lg()
            .flex().items_center().gap(px(10.)).text_size(px(tokens::TYPE_NUM))
            .child(div().size(px(8.)).flex_shrink_0().rounded_full().bg(if toast.is_error { theme::love() } else { theme::foam() }))
            .child(div().flex_1().child(toast.message.clone()))
            .when(toast.undo.is_some(), |d| d.child(button("toast-undo", "Undo", Variant::Primary, false, on_daemon(&self.daemon, |s, cx| s.apply_undo(cx))))))
    }

    fn confirm_dialog(&self, view: &Entity<Self>) -> Option<impl IntoElement> {
        let c = self.confirm.as_ref()?;
        let (key, input, dismiss) = (c.key, c.input.clone(), on_view(view, |t, _| t.confirm = None));
        Some(div().id("confirm").absolute().top_0().left_0().size_full().occlude().bg(theme::backdrop()).flex().items_center().justify_center()
            .on_mouse_down(MouseButton::Left, move |_, w, cx| dismiss(w, cx))
            .child(vbox(tokens::SPACE_3).w(px(420.)).p(px(20.)).rounded(px(tokens::R_XL)).bg(theme::surface()).border_1().border_color(theme::border_control()).shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(c.title.clone()))
                .child(div().text_size(px(tokens::TYPE_NUM)).text_color(theme::subtle()).child(c.body.clone()))
                .child(hbox(tokens::SPACE_2).pt(px(tokens::SPACE_2)).justify_end()
                    .child(button("confirm-cancel", "Cancel", Variant::Primary, false, on_view(view, |t, _| t.confirm = None)))
                    .child(button("confirm-ok", c.confirm_label.clone(), Variant::Danger, false, on_view(view, move |t, cx| { t.confirm = None; t.daemon.update(cx, |s, cx| s.write(key, input.clone(), true, cx)); }))))))
    }

    fn quit_dialog(&self, state: &DaemonState) -> Option<impl IntoElement> {
        if !state.quit_prompt { return None; }
        let n = state.unsaved_total();
        let (d, cancel) = (self.daemon.clone(), on_daemon(&self.daemon, |s, cx| { s.quit_prompt = false; cx.notify(); }));
        let body = format!("{n} monitor setting{} changed since AsusDisplay started, or since you last clicked Keep. Put them back before quitting, or leave them as they are?", if n == 1 { "" } else { "s" });
        Some(div().id("quit-confirm").absolute().top_0().left_0().size_full().occlude().bg(theme::backdrop()).flex().items_center().justify_center()
            .on_mouse_down(MouseButton::Left, move |_, w, cx| cancel(w, cx))
            .child(vbox(tokens::SPACE_3).w(px(440.)).p(px(20.)).rounded(px(tokens::R_XL)).bg(theme::surface()).border_1().border_color(theme::border_control()).shadow_lg()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Quit with unsaved changes?"))
                .child(div().text_size(px(tokens::TYPE_NUM)).text_color(theme::subtle()).child(body))
                .child(hbox(tokens::SPACE_2).pt(px(tokens::SPACE_2)).justify_end()
                    .child(button("quit-cancel", "Cancel", Variant::Normal, false, on_daemon(&self.daemon, |s, cx| { s.quit_prompt = false; cx.notify(); })))
                    .child(button("quit-keep", "Keep & Quit", Variant::Primary, false, move |_, cx| { d.update(cx, |s, _| s.quit_prompt = false); crate::shutdown_app(&d, cx); }))
                    .child(button("quit-revert", "Revert & Quit", Variant::Danger, false, on_daemon(&self.daemon, |s, cx| s.revert_all_and_quit(cx)))))))
    }

    fn placeholder(&self, state: &DaemonState) -> Option<AnyElement> {
        let rescan = || button("placeholder-rescan", "Rescan", Variant::Primary, false, on_daemon(&self.daemon, |s, cx| s.discover(cx)));
        let card_msg = |title: String, body: &str| {
            vbox(6.).p(px(tokens::SPACE_6)).rounded(px(tokens::R_LG)).bg(theme::surface()).border_1().border_color(theme::border_subtle())
                .child(div().text_size(px(15.)).font_weight(FontWeight::MEDIUM).child(title))
                .child(div().text_size(px(tokens::TYPE_NUM)).text_color(theme::subtle()).child(body.to_string()))
        };
        if state.monitors.is_empty() {
            return Some(if state.scanning { card_msg("Looking for monitors…".into(), "This takes a few seconds.").into_any_element() }
                else { card_msg("No monitors found".into(), state.discovery_hint.as_deref().unwrap_or("Make sure DDC/CI is turned on in your monitor's menu (usually under System Setup), then rescan.")).child(div().pt(px(tokens::SPACE_2)).child(rescan())).into_any_element() });
        }
        let model = state.monitors.get(state.active).map_or("monitor", |m| m.model_name.as_str());
        if state.failed.contains(&state.active) {
            return Some(card_msg(format!("Can't reach {model}"), state.discovery_hint.as_deref().unwrap_or("It stopped answering after a driver restart or cable change. Check DDC/CI in the monitor menu, then rescan.")).child(div().pt(px(tokens::SPACE_2)).child(rescan())).into_any_element());
        }
        (!state.has_active_features()).then(|| card_msg(format!("Reading settings from {model}…"), "This takes a few seconds the first time.").into_any_element())
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (view, daemon) = (cx.entity(), self.daemon.clone());
        let (state, lang) = (daemon.read(cx), daemon.read(cx).settings.ui_language);
        if state.can_validate_page(self.page) && !state.is_page_visible(self.page) { self.page = Page::Picture; }
        let body = match self.page {
            Page::LightBar => pages::lightbar::render(self, state, &view, window),
            Page::MultiScreen => pages::multiframe::render(self, state),
            Page::HotKeys => pages::hotkeys::render(self, state, &view),
            Page::ProArt => pages::proart::render(self, state),
            Page::ZenScreen => pages::zenscreen::render(self, state),
            Page::Profiles => pages::profiles::render(self, state, &view, window),
            Page::Settings => pages::settings::render(self, state, &view),
            page => self.placeholder(state).map_or_else(|| pages::features::render(self, state, page, &view), |el| vec![el]),
        };
        let monitor_page = self.page.scope() == PageScope::Monitor;
        let scroll = div().id("content").flex_1().min_h(px(0.)).overflow_y_scroll().child(
            vbox(tokens::SPACE_6).w_full().max_w(px(860.)).mx_auto().px(px(tokens::SPACE_8)).py(px(tokens::SPACE_6))
                .children(self.update_banner(state))
                .child(div().text_size(px(tokens::TYPE_TITLE)).font_weight(FontWeight::SEMIBOLD).child(self.page.label(lang)))
                .children(body),
        );
        let footer = (monitor_page && state.has_active_features()).then(|| pages::features::unsaved_footer(self, state));
        let content = div().flex_1().h_full().min_w(px(0.)).flex().flex_col().child(scroll).children(footer);
        let client_dec = matches!(window.window_decorations(), Decorations::Client { .. });
        div().id("root").relative().size_full().flex().flex_col().bg(theme::base()).text_color(theme::text()).text_size(px(tokens::TYPE_BODY))
            .when(cfg!(target_os = "linux") && client_dec, |d| d.border_1().border_color(theme::border_subtle()))
            .on_key_down(cx.listener(|t, ev: &KeyDownEvent, _, cx| {
                let ks = &ev.keystroke;
                if ks.key == "escape" { (t.open_menu, t.confirm) = (None, None); t.daemon.update(cx, |s, _| s.quit_prompt = false); cx.notify(); }
                else if (ks.modifiers.control || ks.modifiers.platform) && !ks.modifiers.alt && !ks.modifiers.shift && let Ok(n @ 1..=9) = ks.key.parse::<usize>() {
                    t.daemon.update(cx, |s, cx| s.select_monitor(n - 1, cx));
                }
            }))
            .child(self.titlebar(state, &view, window))
            .child(div().flex_1().min_h(px(0.)).flex().child(self.sidebar(state, lang, &view)).child(content))
            .children(self.toast(state)).children(self.confirm_dialog(&view)).children(self.quit_dialog(state)).children(resize_handles(window))
    }
}

pub(crate) fn on_view(v: &Entity<MainView>, f: impl Fn(&mut MainView, &mut Context<MainView>) + 'static) -> impl Fn(&mut Window, &mut App) + 'static { let v = v.clone(); move |_, cx| v.update(cx, |t, cx| { f(t, cx); cx.notify(); }) }
pub(crate) fn on_view_val<T: 'static>(v: &Entity<MainView>, f: impl Fn(T, &mut MainView, &mut Context<MainView>) + 'static) -> Callback<T> { let v = v.clone(); Rc::new(move |val, _, cx| v.update(cx, |t, cx| { f(val, t, cx); cx.notify(); })) }
pub(crate) fn on_daemon(d: &Entity<DaemonState>, f: impl Fn(&mut DaemonState, &mut Context<DaemonState>) + 'static) -> impl Fn(&mut Window, &mut App) + 'static { let d = d.clone(); move |_, cx| d.update(cx, |s, cx| f(s, cx)) }
pub(crate) fn on_daemon_val<T: 'static>(d: &Entity<DaemonState>, f: impl Fn(T, &mut DaemonState, &mut Context<DaemonState>) + 'static) -> Callback<T> { let d = d.clone(); Rc::new(move |val, _, cx| d.update(cx, |s, cx| f(val, s, cx))) }
pub(crate) fn on_input_key(v: &Entity<MainView>, f: impl Fn(&mut MainView, &KeyDownEvent, &mut Window, &mut Context<MainView>) + 'static) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static { let v = v.clone(); move |ev, w, cx| v.update(cx, |t, cx| { f(t, ev, w, cx); cx.notify(); }) }
pub(crate) fn menu_toggle(v: &Entity<MainView>, id: impl Into<SharedString>) -> Callback<bool> { let (v, id) = (v.clone(), id.into()); Rc::new(move |open, _, cx| v.update(cx, |t, cx| { t.open_menu = open.then(|| id.clone()); cx.notify(); })) }
pub(crate) fn prompt_pick(cx: &mut App, dirs: bool, f: impl FnOnce(PathBuf) + 'static) {
    let rx = cx.prompt_for_paths(PathPromptOptions { files: !dirs, directories: dirs, multiple: false, prompt: None });
    cx.spawn(async move |_| if let Ok(Ok(Some(paths))) = rx.await && let Some(p) = paths.into_iter().next() { f(p); }).detach();
}
pub(crate) fn prompt_save(cx: &mut App, filename: &str, f: impl FnOnce(PathBuf) + 'static) {
    let rx = cx.prompt_for_new_path(&std::env::home_dir().unwrap_or_default(), Some(filename));
    cx.spawn(async move |_| if let Ok(Ok(Some(path))) = rx.await { f(path); }).detach();
}

fn confirm_action_label(key: &str, input: &str, label: &str, choice: Option<&str>) -> String {
    match key {
        "pixel-cleaning" => "Start 6-min Cleaning".into(), "reset" => "Reset Mode".into(),
        "power" => match input { "off" => "Power Off", "standby" => "Enter Standby", _ => "Apply Power Mode" }.into(),
        _ => choice.map_or_else(|| format!("Run {label}"), |c| format!("Apply {c}")),
    }
}

fn monitor_label(monitors: &[MonitorInfo], i: usize) -> String {
    let m = &monitors[i];
    if monitors.iter().filter(|o| o.model_name == m.model_name).count() > 1 { format!("{} ({})", m.model_name, i + 1) } else { m.model_name.clone() }
}

fn monitor_meta(m: &MonitorInfo) -> String {
    let tag = if m.is_oled { Some("OLED") } else if m.product_line == ProductLine::ProArt { Some("ProArt") } else { None };
    match (tag, m.connector.is_empty()) { (Some(t), false) => format!("{t} · {}", m.connector), (Some(t), true) => t.into(), (None, false) => m.connector.clone(), (None, true) => String::new() }
}

fn drag_area(el: Stateful<Div>, view: &Entity<MainView>) -> Stateful<Div> {
    #[cfg(target_os = "linux")]
    {
        let (down, up, moved) = (view.clone(), view.clone(), view.clone());
        el.on_mouse_down(MouseButton::Left, move |ev, w, cx| if ev.click_count >= 2 { w.zoom_window(); } else { down.update(cx, |t, _| t.move_pending = true); })
            .on_mouse_up(MouseButton::Left, move |_, _, cx| up.update(cx, |t, _| t.move_pending = false))
            .on_mouse_move(move |_, w, cx| if moved.read(cx).move_pending { moved.update(cx, |t, _| t.move_pending = false); w.start_window_move(); })
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = view; el.window_control_area(gpui::WindowControlArea::Drag) }
}

fn resize_handles(window: &Window) -> Vec<AnyElement> {
    #[cfg(target_os = "linux")]
    {
        use gpui::{CursorStyle as C, ResizeEdge as E};
        if !matches!(window.window_decorations(), Decorations::Client { .. }) || window.is_maximized() { return Vec::new(); }
        let s = px(6.);
        let edge = |id: &'static str, e: E, c: C, f: fn(Div, gpui::Pixels) -> Div| f(div().absolute(), s).id(id).cursor(c).on_mouse_down(MouseButton::Left, move |_, w, _| w.start_window_resize(e)).into_any_element();
        vec![
            edge("rz-t", E::Top, C::ResizeUpDown, |d, s| d.top_0().left(s).right(s).h(s)), edge("rz-b", E::Bottom, C::ResizeUpDown, |d, s| d.bottom_0().left(s).right(s).h(s)),
            edge("rz-l", E::Left, C::ResizeLeftRight, |d, s| d.left_0().top(s).bottom(s).w(s)), edge("rz-r", E::Right, C::ResizeLeftRight, |d, s| d.right_0().top(s).bottom(s).w(s)),
            edge("rz-tl", E::TopLeft, C::ResizeUpLeftDownRight, |d, s| d.top_0().left_0().size(s)), edge("rz-tr", E::TopRight, C::ResizeUpRightDownLeft, |d, s| d.top_0().right_0().size(s)),
            edge("rz-bl", E::BottomLeft, C::ResizeUpRightDownLeft, |d, s| d.bottom_0().left_0().size(s)), edge("rz-br", E::BottomRight, C::ResizeUpLeftDownRight, |d, s| d.bottom_0().right_0().size(s)),
        ]
    }
    #[cfg(not(target_os = "linux"))]
    { let _ = window; Vec::new() }
}

trait PipeClick { fn pipe_click(self) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static; }
impl<F: Fn(&mut Window, &mut App) + 'static> PipeClick for F {
    fn pipe_click(self) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static { move |_, w, cx| self(w, cx) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirm_labels_are_action_specific_never_generic_continue() {
        for (k, inp, lbl, ch, exp) in [("pixel-cleaning", "on", "Pixel Cleaning", None, "Start 6-min Cleaning"), ("reset", "reset", "Reset Mode", Some("Reset to defaults"), "Reset Mode"), ("power", "off", "Power", Some("Off"), "Power Off"), ("power", "standby", "Power", Some("Standby"), "Enter Standby")] {
            let got = confirm_action_label(k, inp, lbl, ch);
            assert_eq!(got, exp); assert_ne!(got, "Continue");
        }
    }

    #[test]
    fn monitor_meta_and_twin_disambiguation() {
        let mk = |m: &str, c: &str, oled: bool, line: ProductLine| MonitorInfo { id: m.into(), model_name: m.into(), connector: c.into(), serial: None, product_line: line, is_oled: oled, is_dock: false, is_self_calibration: false };
        let list = [mk("XG27ACDMS", "DP-1", true, ProductLine::Gaming), mk("XG27ACDMS", "HDMI-1", true, ProductLine::Gaming), mk("PA32UCXR", "", false, ProductLine::ProArt)];
        assert_eq!((monitor_label(&list, 0), monitor_label(&list, 1), monitor_label(&list, 2)), ("XG27ACDMS (1)".into(), "XG27ACDMS (2)".into(), "PA32UCXR".into()));
        assert_eq!((monitor_meta(&list[0]), monitor_meta(&list[2])), ("OLED · DP-1".into(), "ProArt".into()));
    }
}
