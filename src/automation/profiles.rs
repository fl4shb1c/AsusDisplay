//! Monitor profile capture, safe application, persistence, and DisplayWidget Center import/export.

use std::{collections::BTreeMap, fs, path::{Path, PathBuf}};
use serde::{Deserialize, Serialize};
use crate::{device::monitor::Monitor, platform::{config_dir, write_json}, protocol::{Result, catalog::{Feature, Kind, ProductLine}, parse_number}};

const CORE_VCP_CODES: [u8; 7] = [0xDC, 0x10, 0x12, 0x14, 0x16, 0x18, 0x1A];
const BLOCKED_VCP_CODES: [u8; 10] = [0x04, 0x05, 0x06, 0x08, 0x0A, 0xD6, 0xE2, 0xE8, 0xEB, 0xEC];
const PIXEL_CLEANING_BIT: u16 = 0x0010;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MonitorProfile { pub name: String, pub model: String, pub vcp_values: BTreeMap<String, u16>, #[serde(default)] pub asus_compat: BTreeMap<String, i32> }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DwcExportJson {
    #[serde(rename = "ModelName", default)] pub model_name: String, #[serde(rename = "ProductLine", default)] pub product_line: String,
    #[serde(rename = "DisplayMode", default)] pub display_mode: String, #[serde(default)] pub vcp: BTreeMap<String, String>,
}

pub fn profiles_dir() -> PathBuf { let d = config_dir().join("profiles"); let _ = fs::create_dir_all(&d); d }

pub fn sanitize_profile_name(name: &str) -> String {
    let mapped: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ') { c } else { '_' }).collect();
    let t = mapped.trim_matches(|c| c == ' ' || c == '_');
    let b = t.as_bytes();
    let res = ["CON", "PRN", "AUX", "NUL"].iter().any(|r| t.eq_ignore_ascii_case(r))
        || (b.len() == 4 && (b[..3].eq_ignore_ascii_case(b"COM") || b[..3].eq_ignore_ascii_case(b"LPT")) && (b'1'..=b'9').contains(&b[3]));
    if t.is_empty() { "profile".into() } else if res { format!("_{t}") } else { t.into() }
}

fn read_profile(path: &Path) -> Option<MonitorProfile> { fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()) }

fn find_profile_file(dir: &Path, name: &str) -> Option<(PathBuf, MonitorProfile)> {
    let direct = dir.join(format!("{}.json", sanitize_profile_name(name)));
    if let Some(p) = read_profile(&direct) && p.name.eq_ignore_ascii_case(name) { return Some((direct, p)); }
    fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find_map(|path| {
        (path.extension().and_then(|s| s.to_str()) == Some("json")).then(|| read_profile(&path)).flatten().filter(|p| p.name.eq_ignore_ascii_case(name)).map(|p| (path, p))
    })
}

pub fn list_profiles() -> Vec<MonitorProfile> {
    let mut profiles: Vec<_> = fs::read_dir(profiles_dir()).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json")).filter_map(|p| read_profile(&p)).collect();
    profiles.sort_by(|a, b| a.name.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.name.bytes().map(|c| c.to_ascii_lowercase())).then_with(|| a.name.cmp(&b.name)));
    profiles
}

pub fn load_profile(name: &str) -> Result<MonitorProfile> { find_profile_file(&profiles_dir(), name).map(|(_, p)| p).ok_or_else(|| format!("profile '{name}' not found")) }
pub fn save_profile_to_disk(profile: &MonitorProfile) -> Result<PathBuf> { let p = profiles_dir().join(format!("{}.json", sanitize_profile_name(&profile.name))); write_json(&p, profile)?; Ok(p) }
pub fn delete_profile(name: &str) -> Result<()> {
    let (path, _) = find_profile_file(&profiles_dir(), name).ok_or_else(|| format!("profile '{name}' not found"))?;
    fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))
}
pub fn export_profile(profile: &MonitorProfile, path: &Path) -> Result<()> { write_json(path, profile) }

pub fn export_dwc_profile(profile: &MonitorProfile, product_line: ProductLine, path: &Path) -> Result<()> {
    let vcp = profile.vcp_values.iter().filter_map(|(k, v)| Some((format!("{:02X}", parse_vcp_code(k)?), v.to_string()))).collect();
    write_json(path, &DwcExportJson { model_name: profile.model.clone(), product_line: format!("{product_line:?}"), display_mode: profile.name.clone(), vcp })
}

pub fn import_profile(path: &Path) -> Result<MonitorProfile> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let fb = path.file_stem().and_then(|s| s.to_str()).map(sanitize_profile_name).filter(|s| !s.is_empty()).unwrap_or_else(|| "imported".into());
    let profile = parse_imported_profile(&text, &fb)?;
    save_profile_to_disk(&profile)?;
    Ok(profile)
}

pub fn parse_imported_profile(json: &str, fallback_name: &str) -> Result<MonitorProfile> {
    if let Ok(mut p) = serde_json::from_str::<MonitorProfile>(json) {
        if p.vcp_values.is_empty() { return Err("no VCP values found in profile JSON".into()); }
        if p.name.trim().is_empty() { p.name = fallback_name.into(); }
        return Ok(p);
    }
    let map: BTreeMap<String, serde_json::Value> = serde_json::from_str(json).map_err(|e| format!("invalid profile JSON: {e}"))?;
    let model = map.get("ModelName").or_else(|| map.get("model")).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).unwrap_or("ASUS").into();
    let name = map.get("DisplayMode").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()).map(sanitize_profile_name).unwrap_or_else(|| fallback_name.into());
    let entries: Vec<_> = map.get("vcp").and_then(|v| v.as_object()).map_or_else(|| map.iter().collect(), |o| o.iter().collect());
    let (mut vcp_values, mut asus_compat) = (BTreeMap::new(), BTreeMap::new());
    for (k, v) in entries {
        let (Some(c), Some(n)) = (parse_vcp_code(k), v.as_i64().or_else(|| v.as_str().and_then(parse_number))) else { continue };
        let hex = format!("0x{c:02X}");
        if let Ok(v16) = u16::try_from(n) { vcp_values.insert(hex.clone(), v16); }
        if let Ok(v32) = i32::try_from(n) { asus_compat.insert(hex, v32); }
    }
    if vcp_values.is_empty() { return Err("no VCP values found in profile JSON".into()); }
    Ok(MonitorProfile { name, model, vcp_values, asus_compat })
}

pub fn capture_profile(mon: &mut Monitor, name: &str) -> Result<MonitorProfile> {
    let (legacy, is_asus) = (!mon.new_table(), mon.is_asus() || mon.is_asus_vcp());
    let mut codes: BTreeMap<u8, Vec<Feature>> = BTreeMap::new();
    for f in mon.features(false) {
        // 0xFC holds the key locks: a profile must never lock the joystick when applied.
        if matches!(f.kind, Kind::Action | Kind::Info) || f.force || BLOCKED_VCP_CODES.contains(&f.code) || (legacy && f.code == 0xF8) || f.code == 0xFC { continue; }
        codes.entry(f.code).or_default().push(f);
    }
    for c in CORE_VCP_CODES {
        if c == 0xDC {
            if is_asus { codes.entry(if mon.product_line() == ProductLine::ProArt { 0xE3 } else { 0xDC }).or_default(); }
        } else {
            codes.entry(c).or_default();
        }
    }
    let (mut vcp_values, mut asus_compat, mut last_err) = (BTreeMap::new(), BTreeMap::new(), None);
    for (code, feats) in codes {
        match mon.get_vcp(code) {
            Ok(vcp) => {
                let locked = if feats.is_empty() { code != 0xFD && vcp.current == 0xFE && vcp.max == 0xFE } else { feats.iter().any(|f| Monitor::is_locked_vcp(f, vcp)) };
                if locked { continue; }
                let val = if code == 0xFD { vcp.current & !PIXEL_CLEANING_BIT } else { vcp.current };
                let hex = format!("0x{code:02X}");
                vcp_values.insert(hex.clone(), val);
                if CORE_VCP_CODES.contains(&code) || (code == 0xE3 && mon.product_line() == ProductLine::ProArt) { asus_compat.insert(hex, i32::from(val)); }
            }
            Err(e) => last_err = Some(e),
        }
    }
    if vcp_values.is_empty() && let Some(err) = last_err { return Err(err); }
    Ok(MonitorProfile { name: name.into(), model: mon.model.clone(), vcp_values, asus_compat })
}

pub fn apply_profile(mon: &mut Monitor, profile: &MonitorProfile) -> Result<usize> {
    let parsed: BTreeMap<u8, u16> = profile.vcp_values.iter().filter_map(|(k, &v)| Some((parse_vcp_code(k)?, v))).collect();
    mon.apply_vcp_batch(&parsed, true)
}

fn parse_vcp_code(key: &str) -> Option<u8> {
    let t = key.trim();
    let hex = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    (!hex.is_empty() && hex.len() <= 2 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u8::from_str_radix(hex, 16).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn find_profile_collision_rename_and_vcp_code_signs() {
        for bad in ["", "+1", "-1", "0x+1", "0x-1", "+0x10", "100", "ZZ"] { assert_eq!(parse_vcp_code(bad), None); }
        let tmp = std::env::temp_dir().join(format!("asusdisplay_prof_wb_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let vcp_values = BTreeMap::from([("0x10".into(), 50)]);
        let p1 = MonitorProfile { name: "A/B".into(), model: "X".into(), vcp_values: vcp_values.clone(), asus_compat: BTreeMap::new() };
        write_json(&tmp.join(format!("{}.json", sanitize_profile_name(&p1.name))), &p1).unwrap();
        assert!(find_profile_file(&tmp, "A:B").is_none() && find_profile_file(&tmp, "A/B").is_some());
        let custom = tmp.join("renamed_file.json");
        write_json(&custom, &MonitorProfile { name: "Renamed".into(), model: "X".into(), vcp_values, asus_compat: BTreeMap::new() }).unwrap();
        assert_eq!(find_profile_file(&tmp, "renamed").map(|(p, _)| p), Some(custom));
        let _ = fs::remove_dir_all(&tmp);
    }
}
