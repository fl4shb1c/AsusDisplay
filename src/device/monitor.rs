//! High-level monitor controller over [`Ddc`] with cached O(1) feature lookup,
//! inline VCP shadow state, coalesced toggle/batch writes, and ASUS hardware quirks.

use std::collections::{BTreeMap, HashMap};
use std::thread::sleep;
use std::time::Duration;

use serde::Serialize;

pub use crate::protocol::parse_number;
use crate::protocol::caps::{self, Capabilities};
use crate::protocol::catalog::{self, Feature, Kind, ProductLine};
use crate::protocol::edid::Edid;
use crate::protocol::{Result, Vcp, format_fw_label, parse_bool};
use crate::transport::Ddc;

pub const BLOCKED_BATCH_CODES: [u8; 10] = [0x04, 0x05, 0x06, 0x08, 0x0A, 0xD6, 0xE2, 0xE8, 0xEB, 0xEC];
pub const PIXEL_CLEANING_BIT: u16 = 0x0010;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reading {
    pub current: u16, pub max: u16, pub text: String, pub unavailable: bool,
    #[serde(skip_serializing_if = "Option::is_none")] pub on: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")] pub selected: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Support { #[serde(flatten)] pub feature: Feature, pub reason: String }

pub struct Monitor {
    pub id: String, pub connector: Option<String>, pub model: String, pub edid: Option<Edid>,
    product_line: ProductLine, is_oled: bool, is_dock: bool, is_self_cal: bool, is_asus: bool, usage_time_unit: catalog::UsageTimeUnit,
    ddc: Box<dyn Ddc>, caps: Option<Result<Capabilities>>, use_cache: bool, skip_sleeps: bool,
    version: Option<Option<Vcp>>, shadow: [Option<Vcp>; 256],
    table_features: Option<Vec<Feature>>, feature_index: HashMap<&'static str, usize>, supported_indices: Option<Vec<usize>>,
}

impl Monitor {
    pub fn new(ddc: Box<dyn Ddc>, id: String, connector: Option<String>, edid: Option<Edid>, os_name: Option<String>) -> Monitor {
        let model = edid.as_ref().and_then(|e| e.name.clone()).or(os_name).unwrap_or_else(|| "unknown".into());
        let product_line = ProductLine::from_model(&model);
        let is_asus = edid.as_ref().is_some_and(|e| e.manufacturer == "AUS") || product_line != ProductLine::Unknown;
        Monitor {
            id, connector, edid, product_line, is_asus, ddc,
            is_oled: catalog::is_oled(&model), is_dock: catalog::is_dock(&model), is_self_cal: catalog::is_self_calibration(&model), usage_time_unit: catalog::usage_time_unit(&model), model,
            caps: None, use_cache: false, skip_sleeps: false, version: None, shadow: [None; 256],
            table_features: None, feature_index: HashMap::new(), supported_indices: None,
        }
    }

    pub fn set_use_cache(&mut self, use_cache: bool) { self.use_cache = use_cache; }
    pub fn set_skip_sleeps(&mut self, skip: bool) { self.skip_sleeps = skip; }
    #[inline] pub fn is_asus(&self) -> bool { self.is_asus }
    #[inline] pub fn product_line(&self) -> ProductLine { self.product_line }
    #[inline] pub fn is_oled(&self) -> bool { self.is_oled }
    #[inline] pub fn is_dock(&self) -> bool { self.is_dock }
    #[inline] pub fn is_self_calibration(&self) -> bool { self.is_self_cal }
    #[inline] pub fn usage_time_unit(&self) -> catalog::UsageTimeUnit { self.usage_time_unit }
    #[inline] pub fn is_blocked_code(code: u8, new_table: bool) -> bool { BLOCKED_BATCH_CODES.contains(&code) || (!new_table && code == catalog::HDR_LEGACY) }
    #[inline] pub fn is_locked_vcp(f: &Feature, vcp: Vcp) -> bool { is_locked_vcp(f, vcp) }
    #[inline] fn delay(&self, ms: u64) { if !self.skip_sleeps { sleep(Duration::from_millis(ms)); } }
    #[inline] fn shadow_eq(&self, code: u8, val: u16) -> bool { self.shadow[usize::from(code)].is_some_and(|v| v.current == val) }

    fn raw_get(&mut self, code: u8) -> Result<Vcp> {
        let res = self.ddc.get(code);
        if let Ok(v) = res {
            self.shadow[usize::from(code)] = Some(v);
            if code == catalog::TABLE_VERSION && self.version.is_none() { self.version = Some(Some(v)); }
        }
        res
    }

    fn raw_set(&mut self, code: u8, value: u16) -> Result<()> {
        self.ddc.set(code, value)?;
        let (is_mode, idx) = (code == catalog::MODE || (code == catalog::PROART_PRESET && self.product_line == ProductLine::ProArt), usize::from(code));
        if is_mode || matches!(code, 0x04 | 0x05 | 0x06 | 0x08 | 0x0A | catalog::RESET_MODE) {
            let max = self.shadow[idx].map_or(0, |p| p.max);
            self.shadow = [None; 256];
            if is_mode && !(code == catalog::PROART_PRESET && matches!(value, 0x1100 | 0x1200)) { self.shadow[idx] = Some(Vcp { current: value, max }); }
        } else {
            self.shadow[idx] = Some(Vcp { current: value, max: self.shadow[idx].map_or(0, |p| p.max) });
            for &c in match code { catalog::BLUE_LIGHT => &[catalog::BRIGHTNESS, catalog::BLUE_GAIN][..], catalog::COLOR_TEMP => &[catalog::RED_GAIN, catalog::GREEN_GAIN, catalog::BLUE_GAIN][..], _ => &[] } {
                self.shadow[usize::from(c)] = None;
            }
        }
        Ok(())
    }

    pub fn capabilities(&mut self) -> Result<&Capabilities> {
        if self.caps.is_none() {
            let live_fw = self.use_cache.then(|| self.shadow[usize::from(catalog::FIRMWARE)].or_else(|| self.raw_get(catalog::FIRMWARE).ok()).map(|v| v.max)).flatten();
            let key = self.use_cache.then(|| caps::cache_key(&self.model, self.edid.as_ref().and_then(|e| e.serial.as_deref()))).flatten();
            self.caps = Some(if let Some(c) = key.as_deref().and_then(|k| caps::load_cached_with_fw(k, live_fw)) { Ok(Capabilities::parse(&c)) } else {
                match self.ddc.capabilities() {
                    Ok(raw) => { if let Some(k) = &key { caps::save_cached_with_fw(k, &raw, live_fw); } Ok(Capabilities::parse(&raw)) }
                    Err(e) => caps::fallback(&self.model).map(Capabilities::parse).ok_or(e),
                }
            });
        }
        self.caps.as_ref().expect("caps").as_ref().map_err(Clone::clone)
    }

    pub fn firmware_raw(&mut self) -> Option<u16> { self.raw_get(catalog::FIRMWARE).ok().map(|v| v.max) }
    pub fn firmware_display(&mut self) -> Option<String> { self.firmware_raw().map(format_fw_label) }
    pub fn mcu_firmware_raw(&mut self) -> Option<u16> { (!self.is_dock).then(|| self.raw_get(catalog::MCU_FIRMWARE).ok().map(|v| v.current).filter(|&v| v != 0 && v != 254)).flatten() }
    fn version(&mut self) -> Option<Vcp> { *self.version.get_or_insert_with(|| self.ddc.get(catalog::TABLE_VERSION).ok().inspect(|&v| self.shadow[usize::from(catalog::TABLE_VERSION)] = Some(v))) }
    pub fn new_table(&mut self) -> bool { self.version().is_some_and(|v| v.max >> 8 == 2) }
    pub fn is_asus_vcp(&mut self) -> bool { self.version().is_some_and(|v| catalog::is_asus_vendor(v.current)) }
    pub fn get_vcp(&mut self, code: u8) -> Result<Vcp> { self.raw_get(code) }
    pub fn set_vcp(&mut self, code: u8, value: u16) -> Result<()> { self.raw_set(code, value) }

    pub fn read_vcp_cached(&mut self, code: u8, cache: &mut HashMap<u8, Result<Vcp>>) -> Result<Vcp> {
        if let Some(res) = cache.get(&code) { return res.clone(); }
        let res = if code == catalog::TABLE_VERSION && let Some(Some(v)) = self.version { Ok(v) } else { self.raw_get(code) };
        cache.insert(code, res.clone());
        res
    }

    pub fn select_indices(monitors: &[Monitor], selector: Option<&str>) -> Result<Vec<usize>> {
        if monitors.is_empty() { return Err("no DDC/CI monitors found".into()); }
        let Some(raw) = selector else { return Ok(vec![0]); };
        let s = raw.trim();
        if s.is_empty() { return Err("monitor selector cannot be empty".into()); }
        if s.eq_ignore_ascii_case("all") { return Ok((0..monitors.len()).collect()); }
        if s.bytes().all(|b| b.is_ascii_digit()) && let Ok(i) = s.parse::<usize>() { return if i < monitors.len() { Ok(vec![i]) } else { Err(format!("no monitor {i}, see 'list'")) }; }
        let nl = (!s.is_ascii()).then(|| s.to_lowercase());
        let found: Vec<usize> = monitors.iter().enumerate().filter_map(|(i, m)| {
            let fields = [m.id.as_str(), m.connector.as_deref().unwrap_or(""), m.edid.as_ref().and_then(|e| e.serial.as_deref()).unwrap_or("")];
            let hit = match &nl {
                Some(l) => m.model.to_lowercase().contains(l) || fields.iter().any(|v| v.to_lowercase() == *l),
                None => contains_ascii_ci(m.model.as_bytes(), s.as_bytes()) || fields.iter().any(|v| v.eq_ignore_ascii_case(s)),
            };
            hit.then_some(i)
        }).collect();
        if found.is_empty() { Err(format!("no monitor matches '{s}', see 'list'")) } else { Ok(found) }
    }

    fn ensure_catalog(&mut self) {
        if self.table_features.is_some() { return; }
        let nt = self.new_table();
        let mut feats = catalog::all_for_table(&self.model, nt);
        feats.sort_by_key(Feature::group_rank);
        self.feature_index = feats.iter().enumerate().map(|(i, f)| (f.key, i)).collect();
        self.table_features = Some(feats);
    }

    fn support_context(&mut self) -> (bool, bool) { let a = self.is_asus_vcp(); let _ = self.capabilities(); (a, self.is_oled) }

    pub fn feature_ref(&mut self, key: &str) -> Option<&Feature> {
        self.ensure_catalog();
        let idx = self.feature_index.get(key).copied().or_else(|| {
            if key.len() > 64 || !key.bytes().any(|b| b.is_ascii_uppercase()) { return None; }
            let mut buf = [0u8; 64];
            for (d, &s) in buf.iter_mut().zip(key.as_bytes()) { *d = s.to_ascii_lowercase(); }
            std::str::from_utf8(&buf[..key.len()]).ok().and_then(|lo| self.feature_index.get(lo).copied())
        })?;
        self.table_features.as_ref()?.get(idx)
    }
    pub fn feature(&mut self, key: &str) -> Option<Feature> { self.feature_ref(key).cloned() }

    pub fn features(&mut self, all: bool) -> Vec<Feature> {
        self.ensure_catalog();
        if all { return self.table_features.as_ref().expect("catalog").clone(); }
        if self.supported_indices.is_none() {
            let (asus, oled) = self.support_context();
            let caps = self.caps.as_ref().and_then(|r| r.as_ref().ok());
            self.supported_indices = Some(self.table_features.as_ref().expect("catalog").iter().enumerate().filter_map(|(i, f)| support_reason_with(f, asus, oled, caps).is_none().then_some(i)).collect());
        }
        let feats = self.table_features.as_ref().expect("catalog");
        self.supported_indices.as_ref().expect("supported").iter().map(|&i| feats[i].clone()).collect()
    }
    pub fn unsupported(&mut self) -> Vec<Support> {
        self.ensure_catalog();
        let (asus, oled) = self.support_context();
        let caps = self.caps.as_ref().and_then(|r| r.as_ref().ok());
        self.table_features.as_ref().expect("catalog").iter().filter_map(|f| support_reason_with(f, asus, oled, caps).map(|reason| Support { feature: f.clone(), reason })).collect()
    }
    pub fn support_reason(&mut self, f: &Feature) -> Option<String> { let (a, o) = self.support_context(); support_reason_with(f, a, o, self.caps.as_ref().and_then(|r| r.as_ref().ok())) }

    pub fn read(&mut self, f: &Feature) -> Result<Reading> { self.read_cached(f, &mut HashMap::new()) }

    pub fn read_cached(&mut self, f: &Feature, cache: &mut HashMap<u8, Result<Vcp>>) -> Result<Reading> {
        if f.kind == Kind::Action { return Err(format!("{} is write-only", f.key)); }
        let vcp = self.read_vcp_cached(f.code, cache)?;
        let mut r = describe(f, vcp);
        if !r.unavailable {
            if f.code == catalog::USAGE_HOURS {
                r.text = catalog::format_usage_time(vcp.current, self.usage_time_unit);
            } else if f.code == catalog::BRIGHTNESS {
                if self.product_line == ProductLine::ProArt && let Ok(c) = self.capabilities() && let Some((lo, div)) = c.brightness_nits_params() {
                    r.text = format!("{} (step {} / {})", caps::step_to_nits(vcp.current, vcp.max, lo, div), vcp.current, vcp.max);
                } else if self.is_dock { r.text = format!("{} / {}", vcp.current.saturating_add(1), vcp.max.saturating_add(1)); }
            }
            let scale = f.display_scale(self.product_line, self.new_table(), r.max);
            if scale > 1 { r.text = format!("{} / {}", u32::from(vcp.current) * u32::from(scale), u32::from(r.max) * u32::from(scale)); }
            // Like the OSD, the proximity screen-off time only applies while a detection distance is set.
            if f.key == "proximity-timer" && vcp.current & 0x00FF == 0 {
                (r.unavailable, r.text) = (true, "turn on the detection distance first".into());
            }
            if matches!(f.key, "red" | "green" | "blue") && self.product_line != ProductLine::ProArt && !self.read_vcp_cached(catalog::COLOR_TEMP, cache).map(|v| (v.current & 0xFF) == 0x0B).unwrap_or(true) {
                (r.unavailable, r.text) = (true, "set Color Temperature to User".into());
            }
        }
        Ok(r)
    }

    pub fn write(&mut self, f: &Feature, input: &str, force: bool) -> Result<()> {
        if f.kind == Kind::Info { return Err(format!("{} is read-only", f.key)); }
        if f.force && !force { return Err(format!("{}: {} Use --force to do it anyway.", f.key, f.note.unwrap_or("disruptive."))); }
        let input = input.trim();
        match f.kind {
            Kind::Continuous if f.packed => { let v = self.packed_slider_raw(f, input)?; self.raw_set(f.code, v)?; }
            Kind::Continuous => { let v = self.slider_value(f, input)?; self.raw_set(f.code, v)?; if f.code == catalog::BLUE_LIGHT { self.delay(100); } }
            Kind::Toggle => { if !force && self.support_reason(f).is_some() { return Err(format!("{} does not support {}", self.model, f.key)); } let v = self.toggle_value(f, input)?; self.raw_set(f.code, v)?; }
            _ => { let v = self.choice_value(f, input, force)?; self.write_choice(f, v)?; }
        }
        Ok(())
    }

    pub fn write_toggles_batch(&mut self, toggles: &[(u16, bool)]) -> Result<()> {
        if toggles.is_empty() { return Ok(()); }
        let cur = self.raw_get(catalog::TOGGLES)?.current;
        let next = toggles.iter().fold(cur, |acc, &(b, on)| if on { acc | b } else { acc & !b });
        if next != cur { self.raw_set(catalog::TOGGLES, next)?; }
        Ok(())
    }

    pub fn apply_vcp_batch(&mut self, values: &BTreeMap<u8, u16>, skip_unchanged: bool) -> Result<usize> {
        let nt = self.new_table();
        let mut pending: BTreeMap<u8, u16> = values.iter().filter(|&(&c, _)| !Self::is_blocked_code(c, nt)).map(|(&c, &v)| (c, v)).collect();
        let (mut applied, mode_code) = (0usize, if self.product_line == ProductLine::ProArt { catalog::PROART_PRESET } else { catalog::MODE });
        if let Some(target) = pending.remove(&mode_code) {
            let cur = self.shadow[usize::from(mode_code)].map(|v| v.current).or_else(|| self.raw_get(mode_code).ok().map(|v| v.current));
            let unchanged = cur == Some(target);
            if !(skip_unchanged && unchanged) {
                if mode_code == catalog::PROART_PRESET && matches!(target, 0x11FF | 0x12FF) { self.raw_set(mode_code, target & 0xFF00)?; self.delay(100); }
                self.raw_set(mode_code, target)?; applied += 1; self.delay(if unchanged { 150 } else { 1000 });
            }
        }
        if let Some(temp) = pending.remove(&catalog::COLOR_TEMP) && !(skip_unchanged && self.shadow_eq(catalog::COLOR_TEMP, temp)) { self.raw_set(catalog::COLOR_TEMP, temp)?; applied += 1; }
        let (saved_b, saved_blue, mut wrote_blf) = (pending.get(&catalog::BRIGHTNESS).copied(), pending.get(&catalog::BLUE_GAIN).copied(), false);
        for (code, value) in pending {
            let safe = if code == catalog::TOGGLES { value & !PIXEL_CLEANING_BIT } else { value };
            if skip_unchanged && self.shadow_eq(code, safe) { continue; }
            self.raw_set(code, safe)?; applied += 1; wrote_blf |= code == catalog::BLUE_LIGHT;
        }
        if wrote_blf && (saved_b.is_some() || saved_blue.is_some()) {
            self.delay(150);
            for (c, opt) in [(catalog::BRIGHTNESS, saved_b), (catalog::BLUE_GAIN, saved_blue)] { if let Some(v) = opt { self.raw_set(c, v)?; applied += 1; } }
        }
        Ok(applied)
    }

    pub fn capture_compare_snapshot(&mut self) -> BTreeMap<u8, u16> { self.capture_compare_snapshot_cached(&mut HashMap::new()) }

    pub fn capture_compare_snapshot_cached(&mut self, cache: &mut HashMap<u8, Result<Vcp>>) -> BTreeMap<u8, u16> {
        let (nt, mut snap, mut locked_codes) = (self.new_table(), BTreeMap::new(), [false; 256]);
        for f in self.features(false) {
            if matches!(f.kind, Kind::Action | Kind::Info) || f.force || matches!(f.code, catalog::INPUT_SOURCE | 0xF3 | catalog::TOGGLES | 0xFC) || Self::is_blocked_code(f.code, nt) { continue; }
            if let Ok(v) = self.read_vcp_cached(f.code, cache) {
                if is_locked_vcp(&f, v) { locked_codes[usize::from(f.code)] = true; snap.remove(&f.code); }
                else if !locked_codes[usize::from(f.code)] { snap.insert(f.code, v.current); }
            }
        }
        snap
    }

    pub fn restore_compare_snapshot(&mut self, snap: &BTreeMap<u8, u16>) -> Result<()> { self.apply_vcp_batch(snap, true).map(|_| ()) }

    fn slider_value(&mut self, f: &Feature, input: &str) -> Result<u16> {
        let bad = || format!("{} needs a number, got '{input}'", f.key);
        let eff_max = |m: u16| if f.code == catalog::HUE && m == 0 { 100 } else { m };
        if let Some((add, step)) = input.strip_prefix('+').map(|s| (true, s)).or_else(|| input.strip_prefix('-').map(|s| (false, s))) {
            let delta = parse_number(step).filter(|&n| n >= 0).ok_or_else(bad)?;
            let vcp = self.raw_get(f.code)?;
            let cur = i64::from(vcp.current);
            return Ok((if add { cur.saturating_add(delta) } else { cur.saturating_sub(delta) }).clamp(0, i64::from(eff_max(vcp.max))) as u16);
        }
        let n = parse_number(input).ok_or_else(bad)?;
        let raw_max = match self.shadow[usize::from(f.code)] { Some(v) if v.max > 0 => v.max, _ => self.raw_get(f.code)?.max };
        let max = eff_max(raw_max);
        if n < 0 || n > i64::from(max) { return Err(format!("{} goes from 0 to {max}", f.key)); }
        Ok(n as u16)
    }

    /// A slider that owns one byte of a shared code (e.g. OSD timeout and transparency in 0xE9): checks the input against
    /// that byte's own range and returns the whole code's new value with the other byte left as it is.
    fn packed_slider_raw(&mut self, f: &Feature, input: &str) -> Result<u16> {
        let bad = || format!("{} needs a number, got '{input}'", f.key);
        let raw = self.raw_get(f.code)?;
        let (part, shift) = (packed_slider_part(f, raw), f.mask.trailing_zeros());
        let cur = i64::from(part.current);
        let n = match input.strip_prefix('+').map(|s| (true, s)).or_else(|| input.strip_prefix('-').map(|s| (false, s))) {
            Some((add, step)) => { let d = parse_number(step).filter(|&n| n >= 0).ok_or_else(bad)?; (if add { cur + d } else { cur - d }).clamp(0, i64::from(part.max)) }
            None => { let n = parse_number(input).ok_or_else(bad)?; if n < 0 || n > i64::from(part.max) { return Err(format!("{} goes from 0 to {}", f.key, part.max)); } n }
        };
        Ok((raw.current & !f.mask) | (((n as u16) << shift) & f.mask))
    }

    fn toggle_value(&mut self, f: &Feature, input: &str) -> Result<u16> {
        let cur = self.raw_get(f.code)?.current;
        let on = parse_bool(input).or_else(|| input.eq_ignore_ascii_case("toggle").then_some(cur & f.bit == 0))
            .ok_or_else(|| format!("{} takes on, off or toggle", f.key))?;
        Ok(if on { cur | f.bit } else { cur & !f.bit })
    }

    fn choice_value(&mut self, f: &Feature, input: &str, force: bool) -> Result<u16> {
        let mut value = f.choices.iter().find(|c| c.name.eq_ignore_ascii_case(input)).map(|c| c.raw)
            .or_else(|| parse_number(input).and_then(|n| u16::try_from(n).ok()).map(|v| if f.mask == 0xFF00 && v > 0 && v <= 0xFF { v << 8 } else { v }))
            .ok_or_else(|| format!("{} takes one of: {}", f.key, f.choices.iter().map(|c| c.name.as_ref()).collect::<Vec<_>>().join(", ")))?;
        if f.key == "hdr" && value == 0 && !force { return Err("can't switch HDR off over DDC/CI; turn off HDR in your display settings".into()); }
        if force { return Ok(value); }
        let (model, line) = (self.model.clone(), self.product_line);
        let Ok(caps) = self.capabilities() else { return Ok(value) };
        let declared = caps.values(f.code).ok_or_else(|| format!("{model} does not support {}", f.key))?;
        if declared.is_empty() { return Ok(value); }
        if line == ProductLine::Gaming && f.code == catalog::MODE && value == 3 && declared.contains(&0x0A) { value = 10; }
        if choice_is_declared(f, value, declared) { Ok(value) }
        else { Err(format!("{model} doesn't list {input} as a value for {}. Use --force to send it anyway.", f.key)) }
    }

    fn write_choice(&mut self, f: &Feature, value: u16) -> Result<()> {
        if f.packed { let cur = self.raw_get(f.code)?.current; return self.raw_set(f.code, (cur & !f.mask) | (value & f.mask)); }
        let proart_mode = f.code == catalog::PROART_PRESET && f.key == "mode";
        if proart_mode && matches!(value, 0x11FF | 0x12FF) { self.raw_set(f.code, value & 0xFF00)?; self.delay(100); }
        self.raw_set(f.code, value)?;
        if f.code == catalog::MODE || proart_mode { self.delay(150); }
        Ok(())
    }
}

/// The byte a packed slider owns, shifted down: current and max of 0x141E/0x6478 read as 0x1E/0x78 for mask 0x00FF.
fn packed_slider_part(f: &Feature, v: Vcp) -> Vcp {
    if !(f.packed && f.kind == Kind::Continuous) { return v; }
    let shift = f.mask.trailing_zeros();
    Vcp { current: (v.current & f.mask) >> shift, max: (v.max & f.mask) >> shift }
}

pub fn choice_is_declared(f: &Feature, value: u16, declared: &[u16]) -> bool {
    if declared.is_empty() || declared.contains(&value) { return true; }
    if f.key == "hdr" {
        let (has_groups, lo, grp) = (declared.iter().any(|&v| v > 0xFF && (v & 0xFF) == 0), value & 0xFF, value & 0xFF00);
        return if has_groups && grp != 0 { declared.contains(&grp) && declared.contains(&lo) } else { declared.contains(&lo) };
    }
    if f.mask == 0xFF00 || (f.code == catalog::PROART_PRESET && f.key == "mode") { return declared.contains(&(value >> 8)); }
    f.mask == 0x00FF && declared.contains(&(value & 0xFF))
}

fn support_reason_with(f: &Feature, is_asus_vcp: bool, is_oled: bool, caps: Option<&Capabilities>) -> Option<String> {
    if catalog::is_private(f.code) && !is_asus_vcp { return Some("ASUS-only setting; this isn't an ASUS monitor".into()); }
    if f.hide_oled && is_oled { return Some("not used on OLED panels".into()); }
    let Some(values) = caps?.values(f.code) else { return Some(format!("not advertised (VCP 0x{:02X})", f.code)); };
    if f.kind == Kind::Toggle && values.len() == 1 && values[0] & f.bit == 0 { return Some("not in the monitor's toggle set".into()); }
    if !f.need.is_empty() && !f.need.iter().any(|v| values.contains(v)) { return Some("not available on this monitor".into()); }
    if f.avoid.iter().any(|v| values.contains(v)) { return Some("marked not available".into()); }
    None
}

fn describe(f: &Feature, vcp: Vcp) -> Reading {
    let mut r = Reading { current: vcp.current, max: vcp.max, text: String::new(), unavailable: is_locked_vcp(f, vcp), on: None, selected: None };
    r.text = match f.kind {
        _ if r.unavailable => if matches!(f.group, "Picture" | "Color" | "Gaming" | "GamePlus" | "HDR") { "n/a in current mode" } else { "n/a" }.into(),
        Kind::Continuous if f.packed => { let p = packed_slider_part(f, vcp); (r.current, r.max) = (p.current, p.max); format!("{} / {}", p.current, p.max) }
        Kind::Continuous => { r.max = if f.code == catalog::HUE && vcp.max == 0 { 100 } else { vcp.max }; format!("{} / {}", vcp.current, r.max) }
        Kind::Toggle => { let on = vcp.current & f.bit != 0; r.on = Some(on); (if on { "on" } else { "off" }).into() }
        Kind::Enum => match f.choice_for(vcp.current) {
            Some(c) => { r.selected = Some(c.name.as_ref().into()); c.label.as_ref().into() }
            None => format!("unknown (0x{:04X})", vcp.current),
        },
        Kind::Info if f.code == catalog::TABLE_VERSION => format!("{}.{} ({})", vcp.max >> 8, vcp.max & 0xFF, if vcp.max >> 8 == 2 { "new" } else { "legacy" }),
        Kind::Info if f.code == catalog::FIRMWARE => format!("{} ({}, panel {})", vcp.max, format_fw_label(vcp.max), vcp.current & 0xFF),
        Kind::Info if f.key == "mcu-firmware" => if vcp.current == 254 { "none".into() } else { vcp.current.to_string() },
        Kind::Info if f.code == catalog::ORIENTATION => match vcp.current & 0xFF { 1 | 0xF1 => "0°".into(), 2 | 0xF3 => "90°".into(), 3 | 0xF2 => "180°".into(), 4 | 0xF0 => "270°".into(), o => format!("0x{o:02X}") },
        Kind::Info if f.code == catalog::USAGE_HOURS => catalog::format_usage_time(vcp.current, catalog::UsageTimeUnit::Hours),
        Kind::Info if f.code == catalog::BATTERY => format!("{}%", vcp.current),
        _ => vcp.current.to_string(),
    };
    r
}

pub fn is_locked_vcp(f: &Feature, vcp: Vcp) -> bool {
    if matches!(f.kind, Kind::Toggle | Kind::Info | Kind::Action) || f.key == "mcu-firmware" { return false; }
    let b254 = |v: u16| (f.mask & 0x00FF != 0 && (v & 0xFF) == 0xFE) || (f.mask & 0xFF00 != 0 && (v >> 8) == 0xFE);
    if f.packed {
        return b254(vcp.current) || (vcp.current == 0x00FE && vcp.max == 0x00FE && f.choice_for(vcp.current).is_none());
    }
    if f.kind == Kind::Continuous {
        return vcp.max <= 254 && (b254(vcp.current) || b254(vcp.max) || (f.code != catalog::HUE && vcp.max == 0));
    }
    if f.key == "hdr" {
        return b254(vcp.current) || vcp.max == 0 || (b254(vcp.max) && vcp.current == 0);
    }
    if f.code == catalog::GAMMA {
        let (ch, cl, mh, ml) = (vcp.current >> 8, vcp.current & 0xFF, vcp.max >> 8, vcp.max & 0xFF);
        return vcp.max == 0 || ch == 0xFE || mh == 0xFE || (ch == 0 && mh == 0 && (cl == 0xFE || ml == 0xFE));
    }
    if matches!(f.key, "mode" | "input" | "language" | "power" | "rest-reminder" | "pixel-clean-reminder" | "screen-move") {
        return b254(vcp.current);
    }
    b254(vcp.current) || b254(vcp.max)
}

#[inline] fn contains_ascii_ci(h: &[u8], n: &[u8]) -> bool { !n.is_empty() && h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n)) }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::mock::MockDdc;

    #[test]
    fn shadow_caches_slider_max_and_invalidates_on_mode_change() {
        let (ddc, log) = MockDdc::new(&[(0x10, 70, 100), (0xDC, 4, 10), (0xEF, 0xB1, 0x0217)], "(model(XG27ACDMS)vcp(10 DC(04 05) EF))");
        let mut m = Monitor::new(Box::new(ddc), "fake".into(), None, Some(Edid { manufacturer: "AUS".into(), name: Some("XG27ACDMS".into()), serial: None }), None);
        m.set_skip_sleeps(true);
        let br = m.feature("brightness").unwrap();
        log.clear();
        for v in ["10", "20", "30"] { m.write(&br, v, false).unwrap(); }
        assert_eq!((log.gets(), log.sets().len()), (vec![0x10], 3));
        m.set_vcp(0xDC, 5).unwrap();
        assert!(m.shadow[0x10].is_none() && m.shadow[0xDC].map(|v| v.current) == Some(5));
    }
}
