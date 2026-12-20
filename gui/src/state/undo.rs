//! Unsaved-changes tracking: a per-monitor baseline of user-adjustable settings, diffing, and revert inputs.
//!
//! The baseline is taken when a monitor first loads and again on "Keep". Every setting that differs from it is
//! an unsaved change that can be reverted on its own or all together. Automation (schedule, AppSync, CLI) moves
//! the baseline with it, so only the user's own edits count.

use std::collections::HashMap;
use asusdisplay::Kind;
use crate::worker::FeatureState;

/// Never tracked: disruptive or one-way (input/KVM/power switch, HDR can't be turned off over DDC/CI),
/// live sensor-like values, and controls that aren't settings.
const UNTRACKED: &[&str] = &["input", "kvm", "power", "hdr", "osd", "gameplus-position", "pd-in", "pd-out", "level-roll", "level-yaw", "level-pitch", "vcp-version"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BaseVal { Num(u16), On(bool), Choice { name: Option<String>, raw: u16 } }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Base { pub val: BaseVal, pub locked: bool, pub text: String }

pub type Baseline = HashMap<&'static str, Base>;

/// Whether a feature takes part in undo at all. `force` covers Pixel Cleaning and every other "Run…" action.
pub fn tracked(f: &FeatureState) -> bool {
    f.supported && !f.force && matches!(f.kind, Kind::Continuous | Kind::Toggle | Kind::Enum) && !UNTRACKED.contains(&f.key)
}

pub fn base_of(f: &FeatureState) -> Option<Base> {
    if !tracked(f) { return None; }
    let val = match f.kind {
        Kind::Continuous => BaseVal::Num(f.current),
        Kind::Toggle => BaseVal::On(f.on),
        _ => BaseVal::Choice { name: f.selected.clone(), raw: f.current },
    };
    Some(Base { val, locked: f.is_locked(), text: f.text.clone() })
}

pub fn capture(features: &[FeatureState]) -> Baseline { features.iter().filter_map(|f| base_of(f).map(|b| (f.key, b))).collect() }

/// True when `f` differs from its baseline in a way the user can put back (both ends unlocked).
pub fn is_changed(f: &FeatureState, b: &Base) -> bool {
    if !tracked(f) || b.locked || f.is_locked() { return false; }
    match &b.val {
        BaseVal::Num(v) => f.kind == Kind::Continuous && f.current != *v,
        BaseVal::On(on) => f.kind == Kind::Toggle && f.on != *on,
        BaseVal::Choice { name: Some(n), .. } => f.selected.as_deref() != Some(n.as_str()),
        BaseVal::Choice { name: None, raw } => f.selected.is_some() || f.current != *raw,
    }
}

/// The input string that writes the baseline value back through the normal write path.
pub fn revert_input(b: &Base) -> String {
    match &b.val {
        BaseVal::Num(v) => v.to_string(),
        BaseVal::On(on) => if *on { "on".into() } else { "off".into() },
        BaseVal::Choice { name: Some(n), .. } => n.clone(),
        BaseVal::Choice { name: None, raw } => raw.to_string(),
    }
}

/// Keys of `features` that differ from `baseline`, ordered for a safe bulk revert, like `Monitor::apply_vcp_batch`:
/// picture mode first (it reloads most other values), then colour space (it re-maps the picture), colour temperature
/// (it unlocks RGB gains), Blue Light Filter (firmware overrides brightness and blue gain when it's written), ELMB
/// before Adaptive-Sync (ELMB on switches Adaptive-Sync off), then everything else.
pub fn changed_keys(features: &[FeatureState], baseline: &Baseline) -> Vec<&'static str> {
    let mut keys: Vec<&'static str> = features.iter().filter(|f| baseline.get(f.key).is_some_and(|b| is_changed(f, b))).map(|f| f.key).collect();
    keys.sort_by_key(|k| match *k { "mode" => 0, "color-space" => 1, "color-temp" => 2, "blue-light" => 3, "elmb" => 4, _ => 5 });
    keys
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::LockReason;

    fn feat(key: &'static str, kind: Kind) -> FeatureState {
        FeatureState { key, label: key, group: "Picture", kind, note: None, force: false, choices: Vec::new(), current: 0, max: 100, text: String::new(), on: false, selected: None, lock_reason: None, supported: true }
    }
    fn slider(key: &'static str, v: u16) -> FeatureState { FeatureState { current: v, text: format!("{v} / 100"), ..feat(key, Kind::Continuous) } }
    fn toggle(key: &'static str, on: bool) -> FeatureState { FeatureState { on, ..feat(key, Kind::Toggle) } }
    fn choice(key: &'static str, sel: Option<&str>, raw: u16) -> FeatureState { FeatureState { selected: sel.map(Into::into), current: raw, ..feat(key, Kind::Enum) } }

    #[test]
    fn detects_and_reverts_each_kind() {
        let before = vec![slider("brightness", 50), toggle("vrr", true), choice("mode", Some("racing"), 5)];
        let base = capture(&before);
        assert!(changed_keys(&before, &base).is_empty());
        let after = vec![slider("brightness", 20), toggle("vrr", false), choice("mode", Some("fps"), 6)];
        assert_eq!(changed_keys(&after, &base), ["mode", "brightness", "vrr"]);
        assert_eq!([revert_input(&base["brightness"]), revert_input(&base["vrr"]), revert_input(&base["mode"])], ["50", "on", "racing"]);
    }

    #[test]
    fn mode_then_color_temp_come_first() {
        let base = capture(&[slider("red", 50), choice("color-temp", Some("6500k"), 5), choice("mode", Some("racing"), 5)]);
        let now = [slider("red", 40), choice("color-temp", Some("user"), 11), choice("mode", Some("fps"), 6)];
        assert_eq!(changed_keys(&now, &base), ["mode", "color-temp", "red"]);
    }

    #[test]
    fn blue_light_is_reverted_before_the_values_it_overrides() {
        let base = capture(&[slider("brightness", 50), slider("blue", 100), slider("blue-light", 0)]);
        let now = [slider("brightness", 20), slider("blue", 60), slider("blue-light", 3)];
        assert_eq!(changed_keys(&now, &base), ["blue-light", "brightness", "blue"]);
    }

    #[test]
    fn colour_space_follows_mode_and_elmb_precedes_adaptive_sync() {
        let base = capture(&[choice("mode", Some("racing"), 5), choice("color-space", Some("wide-gamut"), 0), choice("elmb", Some("off"), 0), toggle("vrr", true)]);
        let now = [choice("mode", Some("fps"), 7), choice("color-space", Some("srgb"), 0x100), choice("elmb", Some("on"), 1), toggle("vrr", false)];
        assert_eq!(changed_keys(&now, &base), ["mode", "color-space", "elmb", "vrr"]);
    }

    #[test]
    fn unknown_choice_values_revert_by_raw_number() {
        // e.g. Rest Reminder reporting 0x0F00 on an XG27AQDMES, which has no named choice yet.
        let base = capture(&[choice("rest-reminder", None, 0x0F00)]);
        assert!(!is_changed(&choice("rest-reminder", None, 0x0F00), &base["rest-reminder"]));
        assert!(is_changed(&choice("rest-reminder", Some("off"), 0), &base["rest-reminder"]));
        assert_eq!(revert_input(&base["rest-reminder"]), "3840");
    }

    #[test]
    fn skips_actions_disruptive_keys_and_locked_values() {
        let pixel_clean = FeatureState { force: true, ..toggle("pixel-cleaning", false) };
        let base = capture(&[pixel_clean.clone(), choice("input", Some("dp1"), 15), slider("red", 50)]);
        assert!(!base.contains_key("pixel-cleaning") && !base.contains_key("input"));
        // Locked at either end (e.g. RGB gains while Color Temp isn't User) is never offered for revert.
        let locked_red = FeatureState { lock_reason: Some(LockReason::ColorTempNotUser), ..slider("red", 10) };
        assert!(!is_changed(&locked_red, &base["red"]));
        let base_locked = capture(&[locked_red]);
        assert!(!is_changed(&slider("red", 70), &base_locked["red"]));
    }
}
