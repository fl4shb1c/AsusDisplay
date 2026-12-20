//! WCAG 2.1 AA + SC 1.4.11 & Fitts's Law GPUI UI primitives.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use asusdisplay::os_controls::ScreenRect;
use gpui::{
    AnyElement, App, Bounds, ClipboardItem, DispatchPhase, Div, ElementId, FocusHandle, FontWeight,
    InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    ParentElement, Pixels, Rgba, ScrollDelta, ScrollWheelEvent, SharedString,
    StatefulInteractiveElement, Styled, Window, anchored, canvas, deferred, div,
    prelude::FluentBuilder, px, relative,
};

use crate::theme::assets::{ICON_CHECK, ICON_CHEVRON, icon};
use crate::theme::{self, tokens};

pub type Callback<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Variant { Normal, Primary, Danger }

const NUM_0_100: [&str; 101] = [
    "0","1","2","3","4","5","6","7","8","9","10","11","12","13","14","15","16","17","18","19","20","21","22","23","24","25",
    "26","27","28","29","30","31","32","33","34","35","36","37","38","39","40","41","42","43","44","45","46","47","48","49","50",
    "51","52","53","54","55","56","57","58","59","60","61","62","63","64","65","66","67","68","69","70","71","72","73","74","75",
    "76","77","78","79","80","81","82","83","84","85","86","87","88","89","90","91","92","93","94","95","96","97","98","99","100",
];

pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, variant: Variant, disabled: bool, on_click: impl Fn(&mut Window, &mut App) + 'static) -> impl IntoElement {
    let (bg, fg, border, hover_bg) = match variant {
        Variant::Normal => (theme::overlay(), theme::text(), theme::border_control(), theme::hover()),
        Variant::Primary => (theme::accent_soft(), theme::accent(), theme::accent(), theme::accent_hover()),
        Variant::Danger => (theme::love_soft(), theme::love(), theme::love(), theme::love_hover()),
    };
    div().id(id).flex_shrink_0().min_h(px(tokens::BUTTON_MIN_HEIGHT)).px(px(tokens::SPACE_3)).py(px(6.)).rounded(px(tokens::R_SM))
        .bg(bg).border_1().border_color(border).flex().items_center().justify_center()
        .text_color(fg).text_size(px(tokens::TYPE_NUM)).font_weight(FontWeight::MEDIUM).child(label.into())
        .when(disabled, |d| d.opacity(0.4))
        .when(!disabled, |d| d.cursor_pointer().hover(move |s| s.bg(hover_bg)).on_click(move |_, w, cx| on_click(w, cx)))
}

pub fn toolbar_button(id: impl Into<ElementId>, data: &'static [u8], label: impl Into<SharedString>, on_click: impl Fn(&mut Window, &mut App) + 'static) -> impl IntoElement {
    div().id(id).min_h(px(tokens::BUTTON_MIN_HEIGHT)).px(px(10.)).rounded(px(tokens::R_SM)).flex().items_center().gap(px(6.))
        .text_size(px(tokens::TYPE_NUM)).text_color(theme::subtle()).cursor_pointer().hover(|s| s.bg(theme::hover()).text_color(theme::text()))
        .on_click(move |_, w, cx| on_click(w, cx)).child(icon(data, 14., theme::subtle())).child(label.into())
}

pub fn switch(id: impl Into<ElementId>, on: bool, disabled: bool, on_toggle: impl Fn(&mut Window, &mut App) + 'static) -> impl IntoElement {
    let pill = div().w(px(40.)).h(px(22.)).p(px(3.)).rounded_full().flex().items_center()
        .when(on, |d| d.justify_end().bg(theme::accent())).when(!on, |d| d.bg(theme::border_control()))
        .child(div().size(px(16.)).rounded_full().bg(if on { theme::base() } else { theme::text() }));
    div().id(id).flex_shrink_0().min_h(px(tokens::BUTTON_MIN_HEIGHT)).flex().items_center().child(pill)
        .when(disabled, |d| d.opacity(0.4)).when(!disabled, |d| d.cursor_pointer().on_click(move |_, w, cx| on_toggle(w, cx)))
}

thread_local! { static DRAGGING: RefCell<Option<SharedString>> = const { RefCell::new(None) }; }
const THUMB: f32 = 16.0;

pub fn slider(id: impl Into<SharedString>, value: u16, max: u16, readout: Option<String>, disabled: bool, on_change: Callback<u16>) -> impl IntoElement {
    let (id, max) = (id.into(), max.max(1));
    let value = value.min(max);
    let ratio = if disabled { 0. } else { f32::from(value) / f32::from(max) };
    let readout_str: SharedString = if disabled { SharedString::new_static("–") }
        else if let Some(custom) = readout { SharedString::from(custom) }
        else if value <= 100 { SharedString::new_static(NUM_0_100[usize::from(value)]) }
        else { SharedString::from(value.to_string()) };
    let is_dragging = !disabled && DRAGGING.with(|d| d.borrow().as_ref() == Some(&id));
    let bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
    let pick = move |x: Pixels, b: Bounds<Pixels>| -> u16 {
        (((f32::from(x - b.origin.x) - THUMB / 2.) / (f32::from(b.size.width) - THUMB).max(1.)).clamp(0., 1.) * f32::from(max)).round() as u16
    };
    let watch = {
        let (bounds, id, on_change) = (bounds.clone(), id.clone(), on_change.clone());
        canvas(move |b, _, _| bounds.set(Some(b)), move |b, _, window, _| {
            if disabled { return; }
            let (mid, uid, oc) = (id.clone(), id.clone(), on_change.clone());
            window.on_mouse_event(move |ev: &MouseMoveEvent, ph, w, cx| {
                if ph == DispatchPhase::Bubble && DRAGGING.with(|d| d.borrow().as_ref() == Some(&mid)) {
                    if !ev.dragging() { DRAGGING.with(|d| { let mut d = d.borrow_mut(); if d.as_ref() == Some(&mid) { *d = None; } }); }
                    else { let n = pick(ev.position.x, b); if n != value { oc(n, w, cx); } }
                }
            });
            window.on_mouse_event(move |_: &MouseUpEvent, ph, _, _| if ph == DispatchPhase::Bubble {
                DRAGGING.with(|d| { let mut d = d.borrow_mut(); if d.as_ref() == Some(&uid) { *d = None; } });
            });
        }).absolute().size_full()
    };
    let (half, rail_top, thumb_top, wc) = (px(THUMB / 2.), px((tokens::SLIDER_HIT_HEIGHT - 4.0) / 2.0), px((tokens::SLIDER_HIT_HEIGHT - THUMB) / 2.0), on_change.clone());
    let track = div().id(id.clone()).relative().h(px(tokens::SLIDER_HIT_HEIGHT)).flex_1().min_w(px(160.)).child(watch)
        .child(div().absolute().top(rail_top).left(half).right(half).h(px(4.)).rounded_full().bg(theme::border_control()).child(div().h_full().w(relative(ratio)).rounded_full().bg(theme::accent())))
        .child(div().absolute().top_0().bottom_0().left_0().right(px(THUMB)).child(
            div().absolute().top(thumb_top).left(relative(ratio)).size(px(THUMB)).rounded_full()
                .bg(theme::text()).border_2().border_color(if is_dragging { theme::focus_ring() } else { theme::accent() }).when(is_dragging, |d| d.shadow_sm()),
        ))
        .when(disabled, |d| d.opacity(0.4))
        .when(!disabled, |d| d.cursor_pointer().hover(|s| s.opacity(0.95))
            .on_mouse_down(MouseButton::Left, move |ev, w, cx| {
                DRAGGING.with(|d| *d.borrow_mut() = Some(id.clone()));
                if let Some(b) = bounds.get() { let n = pick(ev.position.x, b); if n != value { on_change(n, w, cx); } }
            })
            .on_scroll_wheel(move |ev: &ScrollWheelEvent, w, cx| {
                let dy = match ev.delta { ScrollDelta::Lines(p) => p.y, ScrollDelta::Pixels(p) => f32::from(p.y) };
                if dy != 0.0 {
                    let step = if ev.modifiers.shift { 5i32 } else { 1 };
                    let n = (i32::from(value) + if dy > 0.0 { step } else { -step }).clamp(0, i32::from(max)) as u16;
                    if n != value { wc(n, w, cx); }
                    cx.stop_propagation();
                }
            }));
    div().flex().items_center().gap(px(tokens::SPACE_3)).w(px(300.)).child(track)
        .child(div().w(px(68.)).flex_shrink_0().flex().justify_end().whitespace_nowrap().text_size(px(tokens::TYPE_NUM)).text_color(theme::subtle()).child(readout_str))
}

pub fn segmented<V: AsRef<str>, L: AsRef<str>>(id: &str, options: &[(V, L)], selected: Option<&str>, disabled: bool, on_select: Callback<String>) -> impl IntoElement {
    div().flex().flex_shrink_0().items_center().min_h(px(tokens::BUTTON_MIN_HEIGHT)).gap(px(2.)).p(px(2.))
        .rounded(px(tokens::R_MD)).bg(theme::base()).border_1().border_color(theme::border_control()).when(disabled, |d| d.opacity(0.4))
        .children(options.iter().map(|(v, l)| {
            let (value, label) = (v.as_ref().to_string(), l.as_ref().to_string());
            let (active, on_select) = (selected == Some(value.as_str()), on_select.clone());
            div().id(SharedString::from(format!("{id}-{value}"))).px(px(tokens::SPACE_3)).py(px(4.)).rounded(px(tokens::R_SM))
                .text_size(px(tokens::TYPE_NUM)).text_color(if active { theme::text() } else { theme::subtle() })
                .when(active, |d| d.bg(theme::overlay()).font_weight(FontWeight::MEDIUM)).child(label)
                .when(!disabled, |d| d.cursor_pointer().hover(|s| s.text_color(theme::text())).on_click(move |_, w, cx| on_select(value.clone(), w, cx)))
        }))
}

#[allow(clippy::too_many_arguments)]
pub fn dropdown<V: AsRef<str>, L: AsRef<str>>(id: &str, options: &[(V, L)], selected: Option<&str>, open: bool, disabled: bool, width: Pixels, placeholder: &'static str, on_open: Callback<bool>, on_select: Callback<String>) -> impl IntoElement {
    let matched = selected.and_then(|s| options.iter().find(|(v, _)| v.as_ref() == s));
    let (current, toggle) = (matched.map_or_else(|| placeholder.to_string(), |(_, l)| l.as_ref().to_string()), on_open.clone());
    // The trigger's bounds, so a press on it isn't treated as "outside the menu" (which would close the menu and
    // let the click that follows reopen it). Pressing the trigger again now closes the menu.
    let trigger_bounds: Rc<Cell<Option<Bounds<Pixels>>>> = Rc::new(Cell::new(None));
    let tb = trigger_bounds.clone();
    let trigger = div().id(SharedString::from(format!("{id}-trigger"))).relative().min_w(width).min_h(px(tokens::BUTTON_MIN_HEIGHT))
        .child(canvas(move |b, _, _| tb.set(Some(b)), |_, _, _, _| {}).absolute().size_full())
        .px(px(tokens::SPACE_3)).py(px(6.)).rounded(px(tokens::R_SM)).bg(theme::overlay())
        .border_1().border_color(if open { theme::focus_ring() } else { theme::border_control() })
        .flex().items_center().justify_between().gap(px(tokens::SPACE_2))
        .text_size(px(tokens::TYPE_NUM)).text_color(if matched.is_some() { theme::text() } else { theme::subtle() })
        .child(current).child(icon(ICON_CHEVRON, 14., theme::subtle())).when(disabled, |d| d.opacity(0.4))
        .when(!disabled, |d| d.cursor_pointer().hover(|s| s.bg(theme::hover())).on_click(move |_, w, cx| toggle(!open, w, cx)));
    let menu = open.then(|| {
        let close = on_open.clone();
        deferred(anchored().snap_to_window_with_margin(px(tokens::SPACE_2)).child(
            div().id(SharedString::from(format!("{id}-menu"))).occlude().mt(px(tokens::SPACE_1)).min_w(width).max_h(px(320.)).overflow_y_scroll()
                .p(px(tokens::SPACE_1)).rounded(px(tokens::R_MD)).bg(theme::surface()).border_1().border_color(theme::border_control()).shadow_lg()
                .on_mouse_down_out(move |ev: &MouseDownEvent, w, cx| if !trigger_bounds.get().is_some_and(|b| b.contains(&ev.position)) { close(false, w, cx) })
                .children(options.iter().map(|(v, l)| {
                    let (value, label) = (v.as_ref().to_string(), l.as_ref().to_string());
                    let (active, on_select, on_open) = (selected == Some(value.as_str()), on_select.clone(), on_open.clone());
                    div().id(SharedString::from(format!("{id}-opt-{value}"))).px(px(10.)).py(px(6.)).rounded(px(5.))
                        .flex().items_center().justify_between().gap(px(tokens::SPACE_2)).text_size(px(tokens::TYPE_NUM))
                        .text_color(if active { theme::accent() } else { theme::text() }).when(active, |d| d.bg(theme::accent_soft()).font_weight(FontWeight::MEDIUM))
                        .cursor_pointer().hover(|s| s.bg(theme::hover())).on_click(move |_, w, cx| { on_open(false, w, cx); on_select(value.clone(), w, cx); })
                        .child(label).when(active, |d| d.child(icon(ICON_CHECK, 12., theme::accent())))
                })),
        )).priority(1)
    });
    div().flex_shrink_0().flex().flex_col().child(trigger).child(div().children(menu))
}

pub fn row(label: impl Into<SharedString>, hint: Option<(SharedString, Rgba)>, control: impl IntoElement) -> Div { row_badged(label, hint, None, control) }

pub fn row_badged(label: impl Into<SharedString>, hint: Option<(SharedString, Rgba)>, badge: Option<(SharedString, Rgba)>, control: impl IntoElement) -> Div {
    let title = div().flex().items_center().gap(px(tokens::SPACE_2))
        .child(div().text_size(px(tokens::TYPE_BODY)).font_weight(FontWeight::MEDIUM).text_color(theme::text()).child(label.into()))
        .children(badge.map(|(t, c)| div().px(px(6.)).py(px(1.)).rounded_full().bg(theme::overlay()).border_1().border_color(theme::border_subtle()).text_size(px(11.)).font_weight(FontWeight::MEDIUM).text_color(c).child(t)));
    div().flex().items_center().justify_between().min_h(px(tokens::ROW_MIN_HEIGHT)).gap(px(tokens::SPACE_6)).px(px(tokens::SPACE_4)).py(px(tokens::SPACE_3))
        .child(div().flex_1().min_w(px(120.)).flex().flex_col().gap(px(2.)).child(title).children(hint.map(|(t, c)| div().text_size(px(tokens::TYPE_META)).text_color(c).child(t))))
        .child(control)
}

pub fn card(title: &str, rows: Vec<AnyElement>) -> Div {
    let count = rows.len();
    div().flex().flex_col().gap(px(tokens::SPACE_2))
        .children((!title.is_empty()).then(|| div().px(px(tokens::SPACE_1)).text_size(px(tokens::TYPE_SECTION)).font_weight(FontWeight::SEMIBOLD).text_color(theme::subtle()).child(title.to_uppercase())))
        .child(div().flex().flex_col().rounded(px(tokens::R_LG)).bg(theme::surface()).border_1().border_color(theme::border_subtle())
            .children(rows.into_iter().enumerate().map(|(i, r)| div().when(i + 1 < count, |d| d.border_b_1().border_color(theme::border_subtle())).child(r))))
}

pub fn zone_thumbnail(zones: &[ScreenRect], work_area: ScreenRect) -> Div {
    const W: f32 = 48.0; const H: f32 = 30.0; const PAD: f32 = 2.0; const IW: f32 = W - PAD * 2.0; const IH: f32 = H - PAD * 2.0;
    let (valid, wa_w, wa_h) = (!zones.is_empty() && work_area.width > 0 && work_area.height > 0, work_area.width.max(1) as f32, work_area.height.max(1) as f32);
    div().relative().flex_shrink_0().w(px(W)).h(px(H)).rounded(px(4.)).bg(theme::base()).border_1().border_color(theme::border_subtle()).overflow_hidden()
        .when(!valid, |d| d.child(div().absolute().top(px(PAD)).left(px(PAD)).w(px(IW)).h(px(IH)).rounded(px(2.)).bg(theme::overlay()).border_1().border_color(theme::border_control())))
        .when(valid, |d| d.children(zones.iter().map(|z| {
            let (l, t) = (PAD + ((z.x - work_area.x) as f32 / wa_w).clamp(0.0, 1.0) * IW, PAD + ((z.y - work_area.y) as f32 / wa_h).clamp(0.0, 1.0) * IH);
            div().absolute().left(px(l)).top(px(t)).w(px(((z.width as f32 / wa_w) * IW - 1.5).max(3.0))).h(px(((z.height as f32 / wa_h) * IH - 1.5).max(3.0))).rounded(px(2.)).bg(theme::overlay()).border_1().border_color(theme::border_control())
        })))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditOutcome { None, Submit, Blur, Copy }

fn clamp_b(s: &str, idx: usize) -> usize { let mut i = idx.min(s.len()); while i > 0 && !s.is_char_boundary(i) { i -= 1; } i }
fn prev_b(s: &str, idx: usize) -> usize { s[..clamp_b(s, idx)].char_indices().next_back().map_or(0, |(p, _)| p) }
fn next_b(s: &str, idx: usize) -> usize { let i = clamp_b(s, idx); s[i..].chars().next().map_or(s.len(), |c| i + c.len_utf8()) }
fn prev_word(s: &str, idx: usize) -> usize {
    let mut cs: Vec<_> = s[..clamp_b(s, idx)].char_indices().collect();
    while cs.last().is_some_and(|(_, c)| c.is_whitespace()) { cs.pop(); }
    while cs.last().is_some_and(|(_, c)| !c.is_whitespace()) { cs.pop(); }
    cs.last().map_or(0, |(p, c)| p + c.len_utf8())
}

#[allow(clippy::too_many_arguments)]
fn edit_text(val: &mut String, cur: &mut usize, sel: &mut bool, key: &str, ch: Option<&str>, ctrl: bool, alt: bool, clip: Option<&str>) -> EditOutcome {
    *cur = clamp_b(val, *cur);
    let clear_sel = |v: &mut String, c: &mut usize, s: &mut bool| if *s { v.clear(); *c = 0; *s = false; };
    match key {
        "enter" => return EditOutcome::Submit,
        "escape" => { *sel = false; return EditOutcome::Blur; }
        "left" => { *cur = if *sel { 0 } else { prev_b(val, *cur) }; *sel = false; }
        "right" => { *cur = if *sel { val.len() } else { next_b(val, *cur) }; *sel = false; }
        "home" => { *cur = 0; *sel = false; }
        "end" => { *cur = val.len(); *sel = false; }
        "a" if ctrl => { *sel = !val.is_empty(); *cur = val.len(); }
        "c" if ctrl && *sel && !val.is_empty() => return EditOutcome::Copy,
        "backspace" if ctrl => if *sel { clear_sel(val, cur, sel); } else if *cur > 0 { let s = prev_word(val, *cur); val.drain(s..*cur); *cur = s; },
        "backspace" => if *sel { clear_sel(val, cur, sel); } else if *cur > 0 { let p = prev_b(val, *cur); val.drain(p..*cur); *cur = p; },
        "delete" => if *sel { clear_sel(val, cur, sel); } else if *cur < val.len() { let n = next_b(val, *cur); val.drain(*cur..n); },
        "v" if ctrl => if let Some(first) = clip.and_then(|t| t.lines().next()) { clear_sel(val, cur, sel); val.insert_str(*cur, first); *cur += first.len(); },
        _ if !ctrl && !alt => if let Some(c) = ch.filter(|c| !c.chars().any(char::is_control)) { clear_sel(val, cur, sel); val.insert_str(*cur, c); *cur += c.len(); },
        _ => {}
    }
    EditOutcome::None
}

pub struct TextInput { pub value: String, pub cursor: usize, pub selected_all: bool, pub placeholder: &'static str, pub focus: FocusHandle }
impl TextInput {
    pub fn new(placeholder: &'static str, cx: &App) -> Self { Self { value: String::new(), cursor: 0, selected_all: false, placeholder, focus: cx.focus_handle() } }
    pub fn clear(&mut self) { self.value.clear(); self.cursor = 0; self.selected_all = false; }
    pub fn set_value(&mut self, value: impl Into<String>) { self.value = value.into(); self.cursor = self.value.len(); self.selected_all = false; }

    pub fn key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut App) -> bool {
        let (ks, ctrl) = (&ev.keystroke, ev.keystroke.modifiers.control || ev.keystroke.modifiers.platform);
        let clip = (ks.key == "v" && ctrl).then(|| cx.read_from_clipboard().and_then(|c| c.text())).flatten();
        match edit_text(&mut self.value, &mut self.cursor, &mut self.selected_all, ks.key.as_str(), ks.key_char.as_deref(), ctrl, ks.modifiers.alt, clip.as_deref()) {
            EditOutcome::Submit => true, EditOutcome::Blur => { window.blur(cx); false }
            EditOutcome::Copy => { cx.write_to_clipboard(ClipboardItem::new_string(self.value.clone())); false } EditOutcome::None => false,
        }
    }

    pub fn render(&self, id: impl Into<ElementId>, window: &Window, on_key: impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static) -> impl IntoElement {
        let (focused, focus, empty, pos) = (self.focus.is_focused(window), self.focus.clone(), self.value.is_empty(), clamp_b(&self.value, self.cursor));
        let (before, after) = (self.value[..pos].to_string(), self.value[pos..].to_string());
        div().id(id).track_focus(&self.focus).flex_1().min_w(px(160.)).min_h(px(tokens::BUTTON_MIN_HEIGHT))
            .px(px(10.)).py(px(6.)).rounded(px(tokens::R_SM)).bg(theme::base())
            .border_1().border_color(if focused { theme::focus_ring() } else { theme::border_control() })
            .overflow_hidden().whitespace_nowrap().text_size(px(tokens::TYPE_NUM)).cursor_text()
            .on_click(move |_, w, cx| w.focus(&focus, cx)).on_key_down(move |ev, w, cx| on_key(ev, w, cx)).flex().items_center()
            .when(empty && !focused, |d| d.child(div().text_color(theme::muted()).child(self.placeholder)))
            .when(!empty || focused, |d| if focused && self.selected_all && !empty {
                d.child(div().px(px(2.)).rounded(px(3.)).bg(theme::accent_soft()).text_color(theme::text()).child(self.value.clone()))
            } else {
                d.child(div().text_color(theme::text()).child(before)).when(focused, |d| d.child(div().w(px(1.5)).h(px(16.)).bg(theme::accent())))
                    .when(!after.is_empty(), |d| d.child(div().text_color(theme::text()).child(after)))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_input_cursor_editing_and_escape_preserves_text() {
        let (mut v, mut c, mut s) = (String::new(), 0usize, false);
        edit_text(&mut v, &mut c, &mut s, "h", Some("hello world"), false, false, None);
        let esc = edit_text(&mut v, &mut c, &mut s, "escape", None, false, false, None);
        assert_eq!((v.as_str(), c, esc), ("hello world", 11, EditOutcome::Blur));
        for (k, ctrl) in [("home", false), ("right", false), ("delete", false)] { edit_text(&mut v, &mut c, &mut s, k, None, ctrl, false, None); }
        assert_eq!(v, "hllo world");
        for (k, ctrl) in [("end", false), ("backspace", true)] { edit_text(&mut v, &mut c, &mut s, k, None, ctrl, false, None); }
        assert_eq!(v, "hllo ");
        edit_text(&mut v, &mut c, &mut s, "a", None, true, false, None);
        assert!(s);
        edit_text(&mut v, &mut c, &mut s, "x", Some("日本語"), false, false, None);
        assert_eq!((v.as_str(), s), ("日本語", false));
        for k in ["left", "backspace"] { edit_text(&mut v, &mut c, &mut s, k, None, false, false, None); }
        assert_eq!(v, "日語");
    }
}
