//! Deterministic zero-dependency property-based test suite (Xoshiro256** PRNG +
//! edge-bias generators + automatic counterexample shrinker) covering all 10 historical
//! bug classes (A..J, 41 historical bugs + explicit counterexamples, 500-2,000 cases each).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Debug;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use asusdisplay::automation::appsync::{
    AppRule, AppSyncConfig, exe_basename, match_active_rule, match_active_rule_with_foreground,
    parse_desktop_entry,
};
use asusdisplay::automation::profiles::{
    MonitorProfile, apply_profile, capture_profile, parse_imported_profile, sanitize_profile_name,
};
use asusdisplay::automation::schedule::{ScheduleConfig, ScheduleEntry, active_entry, parse_time};
use asusdisplay::device::firmware::{
    candidate_urls, firmware_url, normalize_scalar_version, sanitize_download_filename,
};
use asusdisplay::device::lightbar::{Effect, off_reports, rgb_report, white_duty, white_report};
use asusdisplay::device::monitor::Monitor;
use asusdisplay::device::zenscreen::{
    HostPowerStatus, ZenScreenAction, ZenScreenConfig, ZenScreenRuntime, evaluate_battery_step,
};
use asusdisplay::platform::daemon_ipc::{
    DaemonItem, DaemonReply, DaemonRequest, parse_daemon_endpoint, read_bounded_line, strip_auth,
};
use asusdisplay::protocol::caps::{
    CachedEntry, Capabilities, cache_key, resolve_cached_entry, step_to_nits,
};
use asusdisplay::protocol::catalog::{self, Kind, ProductLine, TOGGLES, UsageTimeUnit};
use asusdisplay::protocol::edid::Edid;
use asusdisplay::protocol::{Result as CoreResult, Vcp, parse_number, sanitize_sleep_multiplier};
use asusdisplay::transport::Ddc;
use asusdisplay::transport::ddc_linux::{
    DrmConnector, I2cAdapter, SelectedBus, is_gpu_adapter, is_internal_connector, select_buses,
};

// ============================================================================
// Zero-Dependency Property-Testing Kernel: Xoshiro256** + Edge Bias + Shrinker
// ============================================================================

#[derive(Clone)]
struct Rng {
    s: [u64; 4],
}

impl Rng {
    fn from_seed(mut seed: u64) -> Self {
        let mut next_sm = || {
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        Self { s: [next_sm(), next_sm(), next_sm(), next_sm()] }
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;
        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);
        result
    }

    #[inline]
    fn gen_bool(&mut self, pct_true: u64) -> bool {
        (self.next_u64() % 100) < pct_true
    }

    #[inline]
    fn range_usize(&mut self, lo: usize, hi_incl: usize) -> usize {
        if lo >= hi_incl {
            return lo;
        }
        let span = (hi_incl - lo) as u64 + 1;
        lo + (self.next_u64() % span) as usize
    }

    #[inline]
    fn choose<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.range_usize(0, items.len() - 1)]
    }

    #[inline]
    fn pick<T: Copy>(&mut self, items: &[T]) -> T {
        items[self.range_usize(0, items.len() - 1)]
    }

    fn edge_u8(&mut self) -> u8 {
        const EDGES: [u8; 11] = [0, 1, 2, 10, 127, 128, 253, 254, 255, 0x10, 0xFD];
        if self.gen_bool(25) {
            *self.choose(&EDGES)
        } else {
            self.next_u64() as u8
        }
    }

    fn edge_u16(&mut self) -> u16 {
        const EDGES: [u16; 14] = [
            0, 1, 2, 10, 100, 253, 254, 255, 256, 400, 0x01FE, 0xFE00, 0xFEFE, u16::MAX,
        ];
        if self.gen_bool(30) {
            *self.choose(&EDGES)
        } else {
            self.next_u64() as u16
        }
    }

    fn edge_f64(&mut self) -> f64 {
        const EDGES: [f64; 14] = [
            0.0,
            -0.0,
            1e-308,
            f64::MIN_POSITIVE,
            0.05,
            0.1,
            1.0,
            20.0,
            20.001,
            -1.0,
            1e30,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ];
        if self.gen_bool(35) {
            *self.choose(&EDGES)
        } else {
            f64::from_bits(self.next_u64())
        }
    }

    fn gen_ascii_str(&mut self, max_len: usize, alphabet: &[u8]) -> String {
        let len = self.range_usize(0, max_len);
        (0..len)
            .map(|_| *self.choose(alphabet) as char)
            .collect()
    }
}

trait Shrink: Sized + Clone {
    fn shrink(&self) -> Vec<Self> {
        Vec::new()
    }
}

impl Shrink for u16 {
    fn shrink(&self) -> Vec<Self> {
        if *self == 0 {
            Vec::new()
        } else {
            vec![0, *self / 2, self.saturating_sub(1)]
        }
    }
}

impl Shrink for String {
    fn shrink(&self) -> Vec<Self> {
        if self.is_empty() {
            return Vec::new();
        }
        let chars: Vec<char> = self.chars().collect();
        let mut out = vec![String::new()];
        if chars.len() > 1 {
            out.push(chars[..chars.len() / 2].iter().collect());
            out.push(chars[chars.len() / 2..].iter().collect());
            out.push(chars[..chars.len() - 1].iter().collect());
            out.push(chars[1..].iter().collect());
        }
        out
    }
}

impl<T: Shrink> Shrink for Vec<T> {
    fn shrink(&self) -> Vec<Self> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut out = vec![Vec::new()];
        if self.len() > 1 {
            out.push(self[..self.len() / 2].to_vec());
            out.push(self[self.len() / 2..].to_vec());
            for i in 0..self.len().min(6) {
                let mut v = self.clone();
                v.remove(i);
                out.push(v);
            }
        }
        out
    }
}

fn check_prop<T, G, P>(name: &str, seed: u64, cases: usize, mut generate: G, mut prop: P)
where
    T: Debug + Clone + Shrink,
    G: FnMut(&mut Rng) -> T,
    P: FnMut(&T) -> Result<(), String>,
{
    let mut rng = Rng::from_seed(seed);
    for case in 0..cases {
        let input = generate(&mut rng);
        if let Err(mut err) = prop(&input) {
            let mut minimal = input;
            for _ in 0..64 {
                let mut improved = false;
                for cand in minimal.shrink() {
                    if let Err(e) = prop(&cand) {
                        minimal = cand;
                        err = e;
                        improved = true;
                        break;
                    }
                }
                if !improved {
                    break;
                }
            }
            panic!(
                "property '{name}' failed (seed=0x{seed:016X}, case={case}):\n  minimal counterexample: {minimal:?}\n  reason: {err}"
            );
        }
    }
}

// ============================================================================
// Shared Recording MockDdc for Integration Property Tests
// ============================================================================

#[derive(Clone, Default)]
struct DdcLog {
    gets: Vec<u8>,
    sets: Vec<(u8, u16)>,
    caps_calls: usize,
}

struct RecordingDdc {
    values: HashMap<u8, Vcp>,
    caps: CoreResult<String>,
    log: Arc<Mutex<DdcLog>>,
    allow_unregistered_sets: bool,
}

impl Ddc for RecordingDdc {
    fn get(&mut self, code: u8) -> CoreResult<Vcp> {
        self.log.lock().unwrap().gets.push(code);
        self.values
            .get(&code)
            .copied()
            .ok_or_else(|| format!("0x{code:02X} unsupported"))
    }

    fn set(&mut self, code: u8, value: u16) -> CoreResult<()> {
        self.log.lock().unwrap().sets.push((code, value));
        if let Some(v) = self.values.get_mut(&code) {
            v.current = value;
            Ok(())
        } else if self.allow_unregistered_sets {
            self.values.insert(code, Vcp { current: value, max: value.max(100) });
            Ok(())
        } else {
            Err(format!("0x{code:02X} unsupported"))
        }
    }

    fn capabilities(&mut self) -> CoreResult<String> {
        self.log.lock().unwrap().caps_calls += 1;
        self.caps.clone()
    }
}

fn make_monitor(
    model: &str,
    mfg: &str,
    values: &[(u8, u16, u16)],
    caps: CoreResult<&str>,
    allow_unregistered_sets: bool,
) -> (Monitor, Arc<Mutex<DdcLog>>) {
    let log = Arc::new(Mutex::new(DdcLog::default()));
    let map: HashMap<u8, Vcp> = values
        .iter()
        .map(|&(c, cur, max)| (c, Vcp { current: cur, max }))
        .collect();
    let ddc = RecordingDdc {
        values: map,
        caps: caps.map(str::to_string),
        log: Arc::clone(&log),
        allow_unregistered_sets,
    };
    let edid = Edid {
        manufacturer: mfg.into(),
        name: (!model.is_empty()).then(|| model.into()),
        serial: Some("SER12345".into()),
    };
    let mut mon = Monitor::new(Box::new(ddc), "mock-bus".into(), Some("DP-1".into()), Some(edid), None);
    mon.set_skip_sleeps(true);
    (mon, log)
}

const XG27_CAPS: &str = "(prot(monitor)type(LCD)model(XG27ACDMS)cmds(01 02 03 07 0C E3 F3)vcp(04 08 0B 0C 10 12 14(03 04 05 06 07 08 09 0B) 16 18 1A 5F(0005) 60(11 0F 1A) 61(01 02) 72 87 8A C0 CC(01 02 03 04 05 06 07 08 09 0A 0C 0D 11 12 14 1A 1E 1F 23 24 25 26 27) D6(01 05) DC(0000 0100 0200 01 02 04 05 06 07 08 09 0A) DD(00 01) E1(00 01) E2(0000 0100 00 01 02 03 04) E3(00 07 08 09 0a 0b 0c 0d 0e 0f) E4(00 01 02 03 04 05) E5(00 01 02 03 04) E6 E7(00 01) E8(01 02 03 04 05 06 07 08) E9 EA(00 01 02) EB(00 01 02 03 04 05 06 07) EC(00 01) EE EF F2 F3(FE) F4(00 01 02 03 04 05) F5 F6 F7 F8(00 02 04 08) F9 FA FB FC(0C1F) FD(7879) FF)mswhql(1)asset_eep(40)mccs_ver(2.5))";

// ============================================================================
// Class A: Total `Capabilities::parse`, `brightness_nits_params`, `step_to_nits`
// ============================================================================

#[test]
fn prop_class_a_caps_parse_and_nits() {
    // Explicit historical counterexamples (BUG-01, BUG-02).
    let pa_plain = Capabilities::parse("(model(PA32QCV)vcp(10 12 EF))");
    assert_eq!(pa_plain.brightness_nits_params(), None);
    assert_eq!(Capabilities::parse("(vcp(10(0A)))").brightness_nits_params(), None);
    assert_eq!(Capabilities::parse("(vcp(10(0A 15E 200)))").brightness_nits_params(), None);
    assert_eq!(Capabilities::parse("(vcp(10(0A 15E)))").brightness_nits_params(), Some((10, 350)));

    let signed = Capabilities::parse("(vcp(+10 -12 14(+05 -06 07) 100(AA BB) 16))");
    assert!(!signed.has(0x10) && !signed.has(0x12) && !signed.has(0xAA) && !signed.has(0xBB));
    assert_eq!(signed.values(0x14), Some(&[0x07][..]));
    assert_eq!(signed.values(0x16), Some(&[][..]));

    // 2,000 randomized + edge-biased capability strings.
    const ALPHABET: &[u8] = b"0123456789ABCDEFabcdef() +-xXvcpVCP\t\n\r!@#";
    check_prop(
        "class_a_caps_parse_total",
        0xA001,
        2_000,
        |rng| {
            if rng.gen_bool(50) {
                let inner = rng.gen_ascii_str(96, ALPHABET);
                format!("(model(TEST)vcp({inner}))")
            } else {
                rng.gen_ascii_str(120, ALPHABET)
            }
        },
        |raw| {
            let caps = Capabilities::parse(raw);
            if caps.raw != *raw {
                return Err("raw mismatch".into());
            }
            let codes: Vec<u8> = caps.codes().collect();
            if codes.len() != caps.len() || caps.is_empty() != codes.is_empty() {
                return Err("len/codes mismatch".into());
            }
            if !codes.windows(2).all(|w| w[0] < w[1]) {
                return Err("codes not strictly ascending".into());
            }
            for c in 0u8..=u8::MAX {
                if caps.has(c) != caps.values(c).is_some() {
                    return Err(format!("has/values disagree on 0x{c:02X}"));
                }
            }
            let expected_nits = caps.values(0x10).and_then(|v| match v {
                &[a, b] => Some((a, b)),
                _ => None,
            });
            if caps.brightness_nits_params() != expected_nits {
                return Err("brightness_nits_params arity violation".into());
            }
            Ok(())
        },
    );

    // 1,000 randomized `step_to_nits` monotonicity & overflow checks.
    #[derive(Clone, Debug)]
    struct NitsCase(u16, u16, u16, u16);
    impl Shrink for NitsCase {
        fn shrink(&self) -> Vec<Self> {
            vec![NitsCase(self.0 / 2, self.1 / 2, self.2 / 2, self.3 / 2)]
        }
    }
    check_prop(
        "class_a_step_to_nits",
        0xA002,
        1_000,
        |rng| NitsCase(rng.edge_u16(), rng.edge_u16(), rng.edge_u16(), rng.edge_u16()),
        |&NitsCase(s1, max_step, min_n, div_n)| {
            let s2 = s1.saturating_add(1);
            let t1 = step_to_nits(s1, max_step, min_n, div_n);
            let t2 = step_to_nits(s2, max_step, min_n, div_n);
            if max_step > 0 && s1 >= max_step && t1 != "Max" {
                return Err(format!("expected Max at step {s1} >= {max_step}, got {t1:?}"));
            }
            if let (Some(a), Some(b)) = (t1.strip_suffix(" nits"), t2.strip_suffix(" nits")) {
                let va: u64 = a.parse().map_err(|_| format!("non-numeric {t1:?}"))?;
                let vb: u64 = b.parse().map_err(|_| format!("non-numeric {t2:?}"))?;
                if vb < va {
                    return Err(format!("nits decreased from {va} to {vb}"));
                }
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class B: Vendor/OLED/Caps Gating Partition & `is_locked_vcp` / RGB Lock
// ============================================================================

#[test]
fn prop_class_b_gating_and_locked_vcp() {
    // Explicit historical counterexamples (BUG-03..09, BUG-13, BUG-14):
    // 1. Usage hours 254h / 510h, firmware MCM254, ProArt brightness 254/400, Hue max==0,
    //    legacy HDR 0xF8 vs New pixel-clean-reminder 0xF8, dock side-view 0x79 vs mcu-firmware 0x79.
    let usage = catalog::lookup_static("XG27ACDMS", true, "usage-hours").unwrap();
    assert!(!Monitor::is_locked_vcp(&usage, Vcp { current: 254, max: 65535 }));
    assert!(!Monitor::is_locked_vcp(&usage, Vcp { current: 510, max: 65535 }));

    let fw = catalog::lookup_static("XG27ACDMS", true, "firmware").unwrap();
    assert!(!Monitor::is_locked_vcp(&fw, Vcp { current: 0x30, max: 254 }));

    let mcu = catalog::lookup_static("PA32UCXR", true, "mcu-firmware").unwrap();
    assert!(!Monitor::is_locked_vcp(&mcu, Vcp { current: 254, max: 254 }));

    let dock_side = catalog::lookup_static("R1_D", true, "side-view").unwrap();
    assert_eq!(dock_side.code, 0x79);
    assert!(Monitor::is_locked_vcp(&dock_side, Vcp { current: 254, max: 254 }));

    let br = catalog::lookup_static("PA32QCV", true, "brightness").unwrap();
    assert!(!Monitor::is_locked_vcp(&br, Vcp { current: 254, max: 400 }));
    assert!(!Monitor::is_locked_vcp(&br, Vcp { current: 0x01FE, max: 400 }));
    assert!(Monitor::is_locked_vcp(&br, Vcp { current: 254, max: 254 }));
    assert!(Monitor::is_locked_vcp(&br, Vcp { current: 50, max: 0 }));

    let hue = catalog::lookup_static("PA32UCXR", true, "hue").unwrap();
    assert!(!Monitor::is_locked_vcp(&hue, Vcp { current: 50, max: 0 }));

    let hdr_new = catalog::lookup_static("XG27ACDMS", true, "hdr").unwrap();
    let hdr_leg = catalog::lookup_static("VG27AQL1A", false, "hdr").unwrap();
    let pcr = catalog::lookup_static("XG27ACDMS", true, "pixel-clean-reminder").unwrap();
    assert!(Monitor::is_locked_vcp(&hdr_new, Vcp { current: 0, max: 0 }));
    assert!(Monitor::is_locked_vcp(&hdr_leg, Vcp { current: 0, max: 0 }));
    assert!(Monitor::is_locked_vcp(&hdr_new, Vcp { current: 0, max: 0x00FE }));
    assert!(!Monitor::is_locked_vcp(&hdr_new, Vcp { current: 0x0101, max: 0x00FE }));
    assert!(Monitor::is_locked_vcp(&hdr_new, Vcp { current: 0x00FE, max: 0x0104 }));
    assert!(!Monitor::is_locked_vcp(&pcr, Vcp { current: 0, max: 0 }));
    assert!(!Monitor::is_locked_vcp(&pcr, Vcp { current: 8, max: 0x00FE }));
    assert!(Monitor::is_locked_vcp(&pcr, Vcp { current: 0x00FE, max: 0x00FE }));

    // Issue #3: PA32QCV 0xFB returns current=0x030B (Brightness + Volume), max=0x00FE.
    // Neither packed slot may lock on max==0x00FE/0xFE00/0xFEFE; only a slot's own 0xFE current byte locks it.
    let s1 = catalog::lookup_static("PA32QCV", true, "osd-shortcut-1").unwrap();
    let s2 = catalog::lookup_static("PA32QCV", true, "osd-shortcut-2").unwrap();
    for max in [0x00FEu16, 0xFE00, 0xFEFE, 0xFFFF, 0x0000] {
        let v = Vcp { current: 0x030B, max };
        assert!(!Monitor::is_locked_vcp(&s1, v), "osd-shortcut-1 falsely locked on {v:?}");
        assert!(!Monitor::is_locked_vcp(&s2, v), "osd-shortcut-2 falsely locked on {v:?}");
    }
    assert!(!Monitor::is_locked_vcp(&s1, Vcp { current: 0x03FE, max: 0x00FE }));
    assert!(Monitor::is_locked_vcp(&s2, Vcp { current: 0x03FE, max: 0x00FE }));
    assert!(Monitor::is_locked_vcp(&s1, Vcp { current: 0xFE0B, max: 0x00FE }));
    assert!(!Monitor::is_locked_vcp(&s2, Vcp { current: 0xFE0B, max: 0x00FE }));
    assert!(Monitor::is_locked_vcp(&s1, Vcp { current: 0xFEFE, max: 0xFEFE }));
    assert!(Monitor::is_locked_vcp(&s2, Vcp { current: 0xFEFE, max: 0xFEFE }));

    // Sibling packed VCPs (0xF5 PIP sources, 0xF6 PIP modes): same pattern, plus single-byte 0x00FE/0x00FE lock.
    for (k_lo, k_hi, valid_cur) in [("pip-source-a", "pip-source-b", 0x0F11u16), ("pip-mode-a", "pip-mode-b", 0x0405u16)] {
        let flo = catalog::lookup_static("XG27ACDMS", true, k_lo).unwrap();
        let fhi = catalog::lookup_static("XG27ACDMS", true, k_hi).unwrap();
        for max in [0x00FEu16, 0xFE00, 0xFEFE, 0x0000, 0xFFFF] {
            assert!(!Monitor::is_locked_vcp(&flo, Vcp { current: valid_cur, max }));
            assert!(!Monitor::is_locked_vcp(&fhi, Vcp { current: valid_cur, max }));
        }
        assert!(Monitor::is_locked_vcp(&flo, Vcp { current: 0x00FE, max: 0x00FE }));
        assert!(Monitor::is_locked_vcp(&fhi, Vcp { current: 0x00FE, max: 0x00FE }));
    }

    // Non-mode-locked enums (ProArt/Gaming mode, input, language, power, rest-reminder, screen-move)
    // must NOT falsely lock when firmware reports max=0x00FE alongside a valid current value.
    for (model, key, valid_cur) in [
        ("PA32QCV", "mode", 0x16FFu16),
        ("XG27ACDMS", "mode", 0x0004u16),
        ("PA32QCV", "input", 0x000Fu16),
        ("PA32QCV", "language", 0x0002u16),
        ("PA32QCV", "power", 0x0001u16),
        ("PA32QCV", "rest-reminder", 0x0006u16),
        ("XG27ACDMS", "screen-move", 0x0003u16),
    ] {
        let f = catalog::lookup_static(model, true, key).unwrap();
        assert!(!Monitor::is_locked_vcp(&f, Vcp { current: valid_cur, max: 0x00FE }), "{model}/{key} falsely locked on max=0x00FE");
        assert!(Monitor::is_locked_vcp(&f, Vcp { current: 0x00FE, max: 0x00FE }), "{model}/{key} missed current=0x00FE lock");
    }

    // Gamma (0x72): live XG27ACDMS (0x7800/0x0096) & max=0x00FE unlocked; Gaming 0x00FE/0x00FE, max=0, ProArt 0xFE00 locked.
    let gamma = catalog::lookup_static("XG27ACDMS", true, "gamma").unwrap();
    assert!(!Monitor::is_locked_vcp(&gamma, Vcp { current: 0x7800, max: 0x0096 }));
    assert!(!Monitor::is_locked_vcp(&gamma, Vcp { current: 0x7800, max: 0x00FE }));
    assert!(Monitor::is_locked_vcp(&gamma, Vcp { current: 0x7800, max: 0x0000 }));
    assert!(Monitor::is_locked_vcp(&gamma, Vcp { current: 0x00FE, max: 0x00FE }));
    assert!(Monitor::is_locked_vcp(&gamma, Vcp { current: 0xFE00, max: 0xA000 }));
    assert!(Monitor::is_locked_vcp(&gamma, Vcp { current: 0x7800, max: 0xFE00 }));

    // Issue #3 end-to-end PA32QCV read/write + compare snapshot / profile capture for 0xFB,
    // and Issue #4 end-to-end usage time formatting (PA32QCV minutes vs XG27ACDMS / VG27AQL1A hours).
    let (mut pa_qcv, _) = make_monitor(
        "PA32QCV",
        "AUS",
        &[
            (0x10, 200, 400),
            (0xC0, 4736, 0),
            (0xE3, 0x16FF, 0x00FE),
            (0xFB, 0x030B, 0x00FE),
            (0xEF, 0xB1, 0x0217),
        ],
        Ok("(vcp(10 C0 E3(01 05 16) EF FB(01 02 03 04 08 09 0A 0B 0C 0E)))"),
        false,
    );
    assert_eq!(pa_qcv.usage_time_unit(), UsageTimeUnit::Minutes);
    let f_u = pa_qcv.feature("usage-hours").unwrap();
    let r_u = pa_qcv.read(&f_u).unwrap();
    assert_eq!((r_u.current, r_u.text.as_str()), (4736, "78h 56m"));
    let f_s1 = pa_qcv.feature("osd-shortcut-1").unwrap();
    let f_s2 = pa_qcv.feature("osd-shortcut-2").unwrap();
    let r_s1 = pa_qcv.read(&f_s1).unwrap();
    let r_s2 = pa_qcv.read(&f_s2).unwrap();
    assert!(!r_s1.unavailable && r_s1.selected.as_deref() == Some("brightness") && r_s1.text == "Brightness");
    assert!(!r_s2.unavailable && r_s2.selected.as_deref() == Some("volume") && r_s2.text == "Volume");
    // Writing shortcut 2 updates low byte and preserves shortcut 1; high-byte numeric input shifts cleanly.
    pa_qcv.write(&f_s2, "input", true).unwrap();
    assert_eq!(pa_qcv.get_vcp(0xFB).unwrap().current, 0x0307);
    pa_qcv.write(&f_s1, "10", false).unwrap();
    assert_eq!(pa_qcv.get_vcp(0xFB).unwrap().current, 0x0A07);
    // Profile capture & compare snapshot include unlocked 0xFB even with max=0x00FE.
    assert_eq!(pa_qcv.capture_compare_snapshot().get(&0xFB), Some(&0x0A07));
    assert_eq!(capture_profile(&mut pa_qcv, "pa").unwrap().vcp_values.get("0xFB"), Some(&0x0A07));
    // Half-locked packed VCP (0x03FE) MUST be excluded from both compare snapshot and profile capture!
    let (mut pa_half, _) = make_monitor(
        "PA32QCV",
        "AUS",
        &[(0x10, 200, 400), (0xFB, 0x03FE, 0x00FE), (0xEF, 0xB1, 0x0217)],
        Ok("(vcp(10 EF FB(03 0B)))"),
        false,
    );
    let half_snap = pa_half.capture_compare_snapshot();
    assert_eq!(half_snap.get(&0x10), Some(&200));
    assert!(!half_snap.contains_key(&0xFB));
    let half_prof = capture_profile(&mut pa_half, "half").unwrap();
    assert_eq!(half_prof.vcp_values.get("0x10"), Some(&200));
    assert!(!half_prof.vcp_values.contains_key("0xFB"));

    // XG27ACDMS with max==0 still reports hours (NOT minutes!).
    let (mut xg_usage, _) = make_monitor(
        "XG27ACDMS",
        "AUS",
        &[(0xC0, 2075, 0), (0xEF, 0xB1, 0x0217)],
        Ok("(vcp(C0 EF))"),
        false,
    );
    assert_eq!(xg_usage.usage_time_unit(), UsageTimeUnit::Hours);
    let f_xg_u = xg_usage.feature("usage-hours").unwrap();
    let r_xg_u = xg_usage.read(&f_xg_u).unwrap();
    assert_eq!((r_xg_u.current, r_xg_u.text.as_str()), (2075, "2075 hours"));

    // Orientation 0xAA high-byte masking.
    let (mut pa_ori, _) = make_monitor(
        "PA32UCXR",
        "AUS",
        &[(0xAA, 0x01F3, 0x0004), (0xEF, 0xB1, 0x0217)],
        Ok("(vcp(AA EF))"),
        false,
    );
    let ori_f = pa_ori.feature("orientation").unwrap();
    assert_eq!(pa_ori.read(&ori_f).unwrap().text, "90°");

    // Non-ProArt RGB gains lock when 0x14 != 0x0B; ProArt RGB gains do NOT lock.
    let (mut xg_rgb, _) = make_monitor(
        "XG27ACDMS",
        "AUS",
        &[(0x14, 0x05, 0x0B), (0x16, 50, 100), (0xEF, 0xB1, 0x0217)],
        Ok(XG27_CAPS),
        false,
    );
    let red_xg = xg_rgb.feature("red").unwrap();
    assert!(xg_rgb.read(&red_xg).unwrap().unavailable);

    let (mut pa_rgb, _) = make_monitor(
        "PA32UCXR",
        "AUS",
        &[(0x14, 0x05, 0x0B), (0x16, 50, 100), (0xEF, 0xB1, 0x0217)],
        Ok("(vcp(14(05) 16 EF))"),
        false,
    );
    let red_pa = pa_rgb.feature("red").unwrap();
    assert!(!pa_rgb.read(&red_pa).unwrap().unavailable);

    // 1,500 randomized vendor/OLED/caps gating + partition + locked checks.
    #[derive(Clone, Debug)]
    struct GateCase {
        model: &'static str,
        ef_cur: u16,
        ef_max: u16,
        fd_mask: u16,
        with_caps: bool,
        sample_cur: u16,
        sample_max: u16,
    }
    impl Shrink for GateCase {}
    const MODELS: [&str; 7] = [
        "XG27ACDMS",
        "VG27AQL1A",
        "PA32UCXR",
        "VA24EHE",
        "MB16AHG",
        "R1_D",
        "DELL27",
    ];
    check_prop(
        "class_b_gating_partition_and_locked",
        0xB001,
        1_500,
        |rng| GateCase {
            model: rng.pick(&MODELS),
            ef_cur: if rng.gen_bool(60) { 0xB1 } else { rng.edge_u16() },
            ef_max: if rng.gen_bool(60) { 0x0217 } else { 0x0100 },
            fd_mask: rng.edge_u16(),
            with_caps: rng.gen_bool(80),
            sample_cur: rng.edge_u16(),
            sample_max: rng.edge_u16(),
        },
        |c| {
            let caps_str = format!(
                "(vcp(10 12 14(05 0B) 16 18 1A 79 90 C0 DC(04 0A) E0 E1(00 01) E2(00 01) E3(05) E6 E8(FE) EF F3(01) F8(00 02) FD({:04X}) FF))",
                c.fd_mask
            );
            let caps_arg = if c.with_caps {
                Ok(caps_str.as_str())
            } else {
                Err("no caps".into())
            };
            let (mut mon, _) = make_monitor(
                c.model,
                "AUS",
                &[(0xEF, c.ef_cur, c.ef_max)],
                caps_arg,
                false,
            );

            let all = mon.features(true);
            let sup = mon.features(false);
            let unsup = mon.unsupported();
            if sup.len() + unsup.len() != all.len() {
                return Err(format!(
                    "partition size mismatch: {} + {} != {}",
                    sup.len(),
                    unsup.len(),
                    all.len()
                ));
            }
            let sup_keys: HashSet<&str> = sup.iter().map(|f| f.key).collect();
            let unsup_keys: HashSet<&str> = unsup.iter().map(|s| s.feature.key).collect();
            if !sup_keys.is_disjoint(&unsup_keys) {
                return Err("supported and unsupported overlap".into());
            }
            let is_asus = catalog::is_asus_vendor(c.ef_cur);
            let is_oled = catalog::is_oled(c.model);
            for f in &sup {
                if catalog::is_private(f.code) && !is_asus {
                    return Err(format!("private feature {} leaked on non-ASUS", f.key));
                }
                if f.hide_oled && is_oled {
                    return Err(format!("hide_oled feature {} leaked on OLED", f.key));
                }
                if c.with_caps && f.kind == Kind::Toggle && (c.fd_mask & f.bit) == 0 {
                    return Err(format!("unadvertised toggle {} leaked", f.key));
                }
            }
            // Invariant checks on is_locked_vcp for every feature in catalog.
            let vcp = Vcp { current: c.sample_cur, max: c.sample_max };
            for f in &all {
                let locked = Monitor::is_locked_vcp(f, vcp);
                if matches!(f.kind, Kind::Toggle | Kind::Info | Kind::Action) && locked {
                    return Err(format!("Toggle/Info/Action '{}' falsely locked on {vcp:?}", f.key));
                }
                // A packed slider owns one byte of a shared code (OSD timeout/transparency in 0xE9): the packed rule below governs it.
                if f.kind == Kind::Continuous && !f.packed && c.sample_max > 254 && locked {
                    return Err(format!("Continuous '{}' with max>254 falsely locked on {vcp:?}", f.key));
                }
                if f.packed {
                    let cur_is_fe = (f.mask == 0x00FF && (c.sample_cur & 0xFF) == 0xFE)
                        || (f.mask == 0xFF00 && (c.sample_cur >> 8) == 0xFE);
                    let whole_lock = c.sample_cur == 0x00FE && c.sample_max == 0x00FE && f.choice_for(c.sample_cur).is_none();
                    if locked != (cur_is_fe || whole_lock) {
                        return Err(format!("packed '{}' lock mismatch on {vcp:?}: got {locked}", f.key));
                    }
                }
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class C: Packed & Toggle RMW, ProArt 0xE3/HLG, sRGB/HDR, Slider Overflow
// ============================================================================

#[test]
fn prop_class_c_rmw_proart_hdr_and_sliders() {
    // 1. Explicit historical counterexamples (BUG-10..12):
    // ProArt HLG two-step vs Gaming crosshair 0xE3 discrimination.
    let (mut pa, pa_log) = make_monitor(
        "PA32UCXR",
        "AUS",
        &[(0xE3, 0x05FF, 0xFFFF), (0xEF, 0xB1, 0x0217)],
        Ok("(vcp(E3(05 11 12) EF))"),
        false,
    );
    let pa_mode = pa.feature("mode").unwrap();
    pa.write(&pa_mode, "hdr-hlg-bt2100", false).unwrap();
    assert_eq!(pa_log.lock().unwrap().sets, vec![(0xE3, 0x1100), (0xE3, 0x11FF)]);
    pa_log.lock().unwrap().sets.clear();
    pa.write(&pa_mode, "hdr-hlg-dci", false).unwrap();
    assert_eq!(pa_log.lock().unwrap().sets, vec![(0xE3, 0x1200), (0xE3, 0x12FF)]);

    // Gaming crosshair on 0xE3 must NOT trigger HLG two-step.
    let (mut xg, xg_log) = make_monitor(
        "XG27ACDMS",
        "AUS",
        &[(0xE3, 0, 15), (0xEF, 0xB1, 0x0217)],
        Ok(XG27_CAPS),
        false,
    );
    let xhair = xg.feature("crosshair").unwrap();
    xg.write(&xhair, "0x11FF", true).unwrap();
    assert_eq!(xg_log.lock().unwrap().sets, vec![(0xE3, 0x11FF)]);

    // 16-bit HDR caps gating: XG27 caps list `E2(0000 0100 00 01 02 03 04)`;
    // `hdr500` (0x0108) & `dolby-bright` (0x0205) must NOT be accepted via high-byte match!
    let (mut xg_hdr, _) = make_monitor(
        "XG27ACDMS",
        "AUS",
        &[(0xE2, 0x0101, 0x0104), (0xDC, 4, 10), (0xEF, 0xB1, 0x0217)],
        Ok(XG27_CAPS),
        false,
    );
    let hdr = xg_hdr.feature("hdr").unwrap();
    assert!(xg_hdr.write(&hdr, "off", false).is_err());
    assert!(xg_hdr.write(&hdr, "hdr500", false).is_err());
    assert!(xg_hdr.write(&hdr, "dolby-bright", false).is_err());
    assert!(xg_hdr.write(&hdr, "hdr400", false).is_ok());

    // sRGB -> 10 remap ONLY on Gaming when 0x0A is declared, NEVER on MainStream/Portable.
    let mode_xg = xg_hdr.feature("mode").unwrap();
    xg_hdr.write(&mode_xg, "srgb", false).unwrap();
    assert_eq!(xg_hdr.get_vcp(0xDC).unwrap().current, 10);

    let (mut va, _) = make_monitor(
        "VA24EHE",
        "AUS",
        &[(0xDC, 4, 10), (0xEF, 0xB1, 0x0217)],
        Ok("(vcp(DC(01 02 03 04 0A) EF))"),
        false,
    );
    let mode_va = va.feature("mode").unwrap();
    va.write(&mode_va, "srgb", false).unwrap();
    assert_eq!(va.get_vcp(0xDC).unwrap().current, 3);

    // Reject `0x-5` and `0x+5` in parse_number & sliders; Hue max==0 allows 0..=100.
    assert_eq!(parse_number("0x-5"), None);
    assert_eq!(parse_number("0x+5"), None);
    let (mut sl_mon, _) = make_monitor(
        "XG27ACDMS",
        "AUS",
        &[(0x10, 50, 100), (0x90, 50, 0), (0xEF, 0xB1, 0x0217)],
        Ok(XG27_CAPS),
        false,
    );
    let br = sl_mon.feature("brightness").unwrap();
    assert!(sl_mon.write(&br, "0x-5", false).is_err());
    assert!(sl_mon.write(&br, "101", false).is_err());
    assert!(sl_mon.write(&br, "+999999999999999999", false).is_ok());
    assert_eq!(sl_mon.get_vcp(0x10).unwrap().current, 100);
    assert!(sl_mon.write(&br, "-999999999999999999", false).is_ok());
    assert_eq!(sl_mon.get_vcp(0x10).unwrap().current, 0);
    let hue = sl_mon.feature("hue").unwrap();
    assert!(sl_mon.write(&hue, "100", false).is_ok());
    assert!(sl_mon.write(&hue, "101", false).is_err());

    // 2. 1,500 randomized packed + toggle RMW + slider saturation property checks.
    #[derive(Clone, Debug)]
    struct RmwCase {
        init_f5: u16,
        init_fd: u16,
        toggle_bit_idx: usize,
        toggle_op: u8,
        batch_mask: u16,
        batch_vals: u16,
        slider_cur: u16,
        slider_max: u16,
        delta: i32,
    }
    impl Shrink for RmwCase {}
    const TOGGLE_KEYS: [&str; 6] = [
        "vrr",
        "screen-saver",
        "auto-logo-brightness",
        "uniform-brightness",
        "taskbar-detection",
        "global-dimming",
    ];
    check_prop(
        "class_c_rmw_and_slider_saturation",
        0xC001,
        1_500,
        |rng| RmwCase {
            init_f5: rng.edge_u16(),
            init_fd: rng.edge_u16(),
            toggle_bit_idx: rng.range_usize(0, TOGGLE_KEYS.len() - 1),
            toggle_op: (rng.next_u64() % 3) as u8,
            batch_mask: rng.edge_u16() & 0x7869,
            batch_vals: rng.edge_u16(),
            slider_cur: rng.edge_u16(),
            slider_max: rng.edge_u16().max(1),
            delta: (rng.next_u64() as i32).clamp(-100_000, 100_000),
        },
        |c| {
            let cur = c.slider_cur.min(c.slider_max);
            let (mut mon, log) = make_monitor(
                "XG27ACDMS",
                "AUS",
                &[
                    (0x10, cur, c.slider_max),
                    (0xF5, c.init_f5, 0xFFFF),
                    (0xFD, c.init_fd, 0x7879),
                    (0xEF, 0xB1, 0x0217),
                ],
                Ok(XG27_CAPS),
                false,
            );

            // Packed low-byte write preserves high byte; high-byte write preserves low byte.
            let pa = mon.feature("pip-source-a").unwrap();
            let pb = mon.feature("pip-source-b").unwrap();
            mon.write(&pa, "hdmi1", false)?;
            let after_a = mon.get_vcp(0xF5)?.current;
            if (after_a & 0xFF00) != (c.init_f5 & 0xFF00) || (after_a & 0x00FF) != 0x11 {
                return Err(format!("pip-source-a corrupted high byte: {:04X} -> {:04X}", c.init_f5, after_a));
            }
            mon.write(&pb, "dp1", false)?;
            let after_b = mon.get_vcp(0xF5)?.current;
            if (after_b & 0x00FF) != 0x11 || (after_b & 0xFF00) != 0x0F00 {
                return Err(format!("pip-source-b corrupted low byte: {:04X} -> {:04X}", after_a, after_b));
            }

            // Single toggle flips ONLY its single bit.
            let tfeat = mon.feature(TOGGLE_KEYS[c.toggle_bit_idx]).unwrap();
            let op_str = match c.toggle_op {
                0 => "off",
                1 => "on",
                _ => "toggle",
            };
            mon.write(&tfeat, op_str, false)?;
            let after_t = mon.get_vcp(TOGGLES)?.current;
            if (after_t ^ c.init_fd) & !tfeat.bit != 0 {
                return Err(format!(
                    "toggle {} clobbered other bits: {:04X} -> {:04X}",
                    tfeat.key, c.init_fd, after_t
                ));
            }
            let expect_on = match c.toggle_op {
                0 => false,
                1 => true,
                _ => (c.init_fd & tfeat.bit) == 0,
            };
            if ((after_t & tfeat.bit) != 0) != expect_on {
                return Err("toggle target bit mismatch".into());
            }

            // Batch toggle coalesces multiple 0xFD bits into <= 1 write.
            let mut batch = Vec::new();
            let mut expected_fd = after_t;
            for bit_i in 0..16u16 {
                let bit = 1u16 << bit_i;
                if (c.batch_mask & bit) != 0 {
                    let on = (c.batch_vals & bit) != 0;
                    batch.push((bit, on));
                    if on {
                        expected_fd |= bit;
                    } else {
                        expected_fd &= !bit;
                    }
                }
            }
            log.lock().unwrap().sets.clear();
            mon.write_toggles_batch(&batch)?;
            let fd_sets = log.lock().unwrap().sets.iter().filter(|&&(code, _)| code == TOGGLES).count();
            if fd_sets > 1 {
                return Err(format!("write_toggles_batch emitted {fd_sets} writes (expected <= 1)"));
            }
            if mon.get_vcp(TOGGLES)?.current != expected_fd {
                return Err("write_toggles_batch resulting bits mismatch".into());
            }

            // Relative slider saturates cleanly into [0, slider_max].
            let br = mon.feature("brightness").unwrap();
            let input = if c.delta >= 0 {
                format!("+{}", c.delta)
            } else {
                format!("{}", c.delta)
            };
            mon.write(&br, &input, false)?;
            let got_br = mon.get_vcp(0x10)?.current;
            let expected_br = (i64::from(cur) + i64::from(c.delta))
                .clamp(0, i64::from(c.slider_max)) as u16;
            if got_br != expected_br {
                return Err(format!("slider mismatch: cur={cur} delta={} max={} got={got_br} exp={expected_br}", c.delta, c.slider_max));
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class D: FW-Keyed Caps Cache State Machine & Bounded `read_cached`
// ============================================================================

#[test]
fn prop_class_d_caps_cache_and_read_cached() {
    // Cache key rejects empty/whitespace/unknown.
    assert_eq!(cache_key("", None), None);
    assert_eq!(cache_key("   ", Some("S1")), None);
    assert_eq!(cache_key("unknown", Some("S1")), None);
    assert_eq!(cache_key("UNKNOWN", None), None);
    assert_eq!(cache_key("XG27ACDMS", Some("S1")), Some("XG27ACDMS::S1".into()));

    // 1,000 randomized FW cache resolution & idempotent capabilities / read_cached equivalence.
    #[derive(Clone, Debug)]
    struct CacheCase {
        is_plain: bool,
        raw_empty: bool,
        cached_fw: Option<u16>,
        live_fw: Option<u16>,
        subset_mask: u16,
    }
    impl Shrink for CacheCase {}
    check_prop(
        "class_d_caps_cache_and_read_cached",
        0xD001,
        1_000,
        |rng| CacheCase {
            is_plain: rng.gen_bool(30),
            raw_empty: rng.gen_bool(20),
            cached_fw: rng.gen_bool(70).then(|| rng.edge_u16()),
            live_fw: rng.gen_bool(70).then(|| rng.edge_u16()),
            subset_mask: rng.edge_u16(),
        },
        |c| {
            let raw = if c.raw_empty { "   ".to_string() } else { "(vcp(10 12))".to_string() };
            let entry = if c.is_plain {
                CachedEntry::Plain(raw.clone())
            } else {
                CachedEntry::WithFw { raw: raw.clone(), firmware: c.cached_fw }
            };
            let got = resolve_cached_entry(&entry, c.live_fw);
            let expected = if c.raw_empty {
                None
            } else if !c.is_plain
                && let (Some(cfw), Some(lfw)) = (c.cached_fw, c.live_fw)
                && cfw != lfw
            {
                None
            } else {
                Some(raw.as_str())
            };
            if got != expected {
                return Err(format!("resolve_cached_entry mismatch: got={got:?} exp={expected:?}"));
            }

            // Idempotent capabilities() + bounded read_cached equivalence.
            let (mut mon, log) = make_monitor(
                "XG27ACDMS",
                "AUS",
                &[
                    (0x10, 70, 100),
                    (0x12, 80, 100),
                    (0x14, 0x06, 0x0B),
                    (0x16, 50, 100),
                    (0x18, 50, 100),
                    (0x1A, 50, 100),
                    (0xDC, 4, 10),
                    (0xEF, 0xB1, 0x0217),
                    (0xF5, 0x110F, 0xFFFF),
                    (0xFD, 0x7869, 0x7879),
                    (0xFF, 0x30, 102),
                ],
                Ok(XG27_CAPS),
                false,
            );
            let _ = mon.capabilities()?;
            let _ = mon.capabilities()?;
            let _ = mon.capabilities()?;
            if log.lock().unwrap().caps_calls != 1 {
                return Err(format!(
                    "capabilities() called DDC {} times (expected 1)",
                    log.lock().unwrap().caps_calls
                ));
            }

            let keys = [
                "brightness",
                "contrast",
                "color-temp",
                "red",
                "green",
                "blue",
                "vrr",
                "uniform-brightness",
                "global-dimming",
                "pip-source-a",
                "pip-source-b",
            ];
            let chosen: Vec<&str> = keys
                .iter()
                .enumerate()
                .filter(|&(i, _)| (c.subset_mask & (1u16 << i)) != 0)
                .map(|(_, &k)| k)
                .collect();

            log.lock().unwrap().gets.clear();
            let mut batch_cache = HashMap::new();
            let mut batch_readings = Vec::new();
            for &k in &chosen {
                let f = mon.feature(k).unwrap();
                batch_readings.push((k, mon.read_cached(&f, &mut batch_cache)?));
            }
            let gets_during_batch = log.lock().unwrap().gets.clone();
            let unique_gets: HashSet<u8> = gets_during_batch.iter().copied().collect();
            if gets_during_batch.len() != unique_gets.len() {
                return Err(format!("read_cached fetched duplicate VCP codes: {gets_during_batch:?}"));
            }
            for (k, r_batch) in batch_readings {
                let f = mon.feature(k).unwrap();
                let r_single = mon.read(&f)?;
                if r_batch != r_single {
                    return Err(format!("read_cached != read for {k}: {r_batch:?} vs {r_single:?}"));
                }
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class E: AppSync Foreground Dominance, Stem Normalization & `.exe` Rejection
// ============================================================================

#[test]
fn prop_class_e_appsync_matching_and_normalization() {
    let mk_rule = |id: &str, m: &str, enabled: bool| AppRule {
        id: id.into(),
        name: id.into(),
        process_match: m.into(),
        target_mode: Some(5),
        target_profile: None,
        monitor: None,
        enabled,
    };

    // Explicit historical counterexamples (BUG-17..19): exe_basename, quoted Exec=, & `.exe` wildcard!
    assert_eq!(exe_basename("/usr/bin/Cyberpunk2077").as_deref(), Some("cyberpunk2077"));
    assert_eq!(
        exe_basename(r"Z:\games\Cyberpunk 2077\bin\x64\Cyberpunk2077.exe").as_deref(),
        Some("cyberpunk2077.exe")
    );
    assert_eq!(exe_basename("   "), None);
    assert_eq!(exe_basename("///"), None);
    assert_eq!(
        parse_desktop_entry("[Desktop Entry]\nName=Blender\nExec=\"/usr/bin/blender\" %f\n")
            .map(|a| (a.name, a.process_match)),
        Some(("Blender".into(), "blender".into()))
    );
    assert_eq!(
        parse_desktop_entry("[Desktop Entry]\nName=Hidden\nNoDisplay=true\nExec=/bin/foo\n"),
        None
    );

    for bad_pattern in ["", "   ", ".exe", " .EXE ", ".ExE"] {
        let cfg = AppSyncConfig {
            enabled: true,
            rules: vec![mk_rule("wild", bad_pattern, true)],
            ..Default::default()
        };
        let procs = vec!["notepad.exe".into(), "firefox".into(), "cs2.exe".into()];
        assert!(
            match_active_rule(&cfg, &procs).is_none(),
            "wildcard pattern {bad_pattern:?} must not match"
        );
        assert!(
            match_active_rule_with_foreground(&cfg, Some("notepad.exe"), &procs).is_none(),
            "wildcard pattern {bad_pattern:?} must not match foreground"
        );
    }

    // 1,500 randomized AppSync configs verifying foreground dominance & reference equivalence.
    const NAMES: [&str; 12] = [
        "cs2",
        "cs2.exe",
        "CS2.EXE",
        "code",
        "Code-Insiders.exe",
        "mpv.exe",
        "mpv",
        "blender",
        "firefox.exe",
        ".exe",
        "   ",
        "cyberpunk2077.exe",
    ];
    #[derive(Clone, Debug)]
    struct AppCase {
        rules: Vec<(String, bool)>,
        fg: Option<String>,
        procs: Vec<String>,
    }
    impl Shrink for AppCase {
        fn shrink(&self) -> Vec<Self> {
            let mut out = Vec::new();
            if self.rules.len() > 1 {
                out.push(Self {
                    rules: self.rules[..self.rules.len() - 1].to_vec(),
                    fg: self.fg.clone(),
                    procs: self.procs.clone(),
                });
            }
            if self.procs.len() > 1 {
                out.push(Self {
                    rules: self.rules.clone(),
                    fg: self.fg.clone(),
                    procs: self.procs[..self.procs.len() - 1].to_vec(),
                });
            }
            out
        }
    }

    let oracle_matches = |pattern: &str, proc_name: &str| -> bool {
        let needle = pattern.trim().to_ascii_lowercase();
        let needle_stem = needle.strip_suffix(".exe").unwrap_or(&needle);
        if needle.is_empty() || needle_stem.is_empty() {
            return false;
        }
        let p = proc_name.trim().to_ascii_lowercase();
        let stem = p.strip_suffix(".exe").unwrap_or(&p);
        if p.is_empty() || stem.is_empty() {
            return false;
        }
        p == needle || stem == needle || stem == needle_stem || p.contains(&needle)
    };

    check_prop(
        "class_e_appsync_foreground_dominance",
        0xE001,
        1_500,
        |rng| {
            let n_rules = rng.range_usize(0, 8);
            let rules = (0..n_rules)
                .map(|_| ((*rng.choose(&NAMES)).to_string(), rng.gen_bool(75)))
                .collect();
            let n_procs = rng.range_usize(0, 8);
            let procs = (0..n_procs)
                .map(|_| (*rng.choose(&NAMES)).to_string())
                .collect();
            let fg = rng.gen_bool(70).then(|| (*rng.choose(&NAMES)).to_string());
            AppCase { rules, fg, procs }
        },
        |c| {
            let cfg = AppSyncConfig {
                enabled: true,
                rules: c
                    .rules
                    .iter()
                    .enumerate()
                    .map(|(i, (m, en))| mk_rule(&format!("r{i}"), m, *en))
                    .collect(),
                ..Default::default()
            };
            let expected_bg = cfg
                .rules
                .iter()
                .filter(|r| r.enabled)
                .find(|r| c.procs.iter().any(|p| oracle_matches(&r.process_match, p)))
                .map(|r| r.id.as_str());
            let got_bg = match_active_rule(&cfg, &c.procs).map(|r| r.id.as_str());
            if got_bg != expected_bg {
                return Err(format!("match_active_rule mismatch: got={got_bg:?} exp={expected_bg:?}"));
            }

            let expected_fg = c
                .fg
                .as_deref()
                .and_then(|fg| {
                    cfg.rules
                        .iter()
                        .filter(|r| r.enabled)
                        .find(|r| oracle_matches(&r.process_match, fg))
                        .map(|r| r.id.as_str())
                })
                .or(expected_bg);
            let got_fg = match_active_rule_with_foreground(&cfg, c.fg.as_deref(), &c.procs)
                .map(|r| r.id.as_str());
            if got_fg != expected_fg {
                return Err(format!("foreground mismatch: got={got_fg:?} exp={expected_fg:?}"));
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class F: Profile Sanitization, Apply Safety/Ordering Trace & DWC Round-Trip
// ============================================================================

#[test]
fn prop_class_f_profiles_safety_ordering_and_dwc() {
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
        "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    for name in RESERVED {
        for variant in [name.to_string(), name.to_ascii_lowercase(), format!(" {name} ")] {
            let clean = sanitize_profile_name(&variant);
            assert!(
                !RESERVED.iter().any(|r| clean.eq_ignore_ascii_case(r)),
                "reserved Windows device name {variant:?} leaked as {clean:?}"
            );
        }
    }

    // Empty vcp_values rejected even on native MonitorProfile fast path (BUG-20).
    let empty_native = r#"{"name":"Bad","model":"XG27ACDMS","vcp_values":{}}"#;
    assert!(parse_imported_profile(empty_native, "fb").is_err());

    // Signed VCP keys rejected.
    let signed_keys = r#"{"+10": 50, "-12": 60}"#;
    assert!(parse_imported_profile(signed_keys, "fb").is_err());

    // DWC nested JSON round-trip.
    let dwc_json = r#"{"ModelName":"PA32UCXR","ProductLine":"ProArt","DisplayMode":"sRGB","vcp":{"E3":"1535","10":"40","E6":"2","1A":"48"}}"#;
    let imported = parse_imported_profile(dwc_json, "fb").unwrap();
    assert_eq!(imported.model, "PA32UCXR");
    assert_eq!(imported.vcp_values.get("0xE3"), Some(&1535));
    assert_eq!(imported.vcp_values.get("0x10"), Some(&40));

    // 1,000 randomized `sanitize_profile_name` checks.
    const NAME_ALPHA: &[u8] = b"abcCONPRNAUXNUL1234567890-_ ./\\:*?\"<>|\t\n";
    check_prop(
        "class_f_sanitize_profile_name",
        0xF001,
        1_000,
        |rng| {
            if rng.gen_bool(20) {
                (*rng.choose(&RESERVED)).to_string()
            } else {
                rng.gen_ascii_str(32, NAME_ALPHA)
            }
        },
        |raw| {
            let s = sanitize_profile_name(raw);
            if s.is_empty() {
                return Err("empty sanitized name".into());
            }
            if !s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ' ')) {
                return Err(format!("unsafe char in {s:?}"));
            }
            if RESERVED.iter().any(|r| s.eq_ignore_ascii_case(r)) {
                return Err(format!("Windows reserved stem leaked: {s:?}"));
            }
            Ok(())
        },
    );

    // 1,000 randomized `apply_profile` & `capture_profile` safety + ordering traces.
    const BLOCKED: [u8; 10] = [0x04, 0x05, 0x06, 0x08, 0x0A, 0xD6, 0xE2, 0xE8, 0xEB, 0xEC];
    const POOL: [u8; 20] = [
        0x04, 0x05, 0x06, 0x08, 0x0A, 0x10, 0x12, 0x14, 0x16, 0x18, 0x1A, 0xD6, 0xDC, 0xE2,
        0xE3, 0xE6, 0xE8, 0xEB, 0xEC, 0xFD,
    ];
    #[derive(Clone, Debug)]
    struct ProfileCase {
        proart: bool,
        legacy: bool,
        entries: Vec<(u8, u16)>,
    }
    impl Shrink for ProfileCase {}
    check_prop(
        "class_f_apply_profile_safety_and_ordering",
        0xF002,
        1_000,
        |rng| {
            let proart = rng.gen_bool(35);
            let legacy = !proart && rng.gen_bool(25);
            let mut entries = Vec::new();
            for &code in &POOL {
                if rng.gen_bool(65) {
                    let val = if proart && code == 0xE3 && rng.gen_bool(40) {
                        *rng.choose(&[0x11FFu16, 0x12FF, 0x05FF])
                    } else if code == 0xFD {
                        rng.edge_u16() | 0x0010 // deliberately set pixel-cleaning bit!
                    } else {
                        rng.edge_u16()
                    };
                    entries.push((code, val));
                }
            }
            if legacy && rng.gen_bool(70) {
                entries.push((0xF8, 0x0101));
            }
            ProfileCase { proart, legacy, entries }
        },
        |c| {
            let model = if c.proart { "PA32UCXR" } else { "XG27ACDMS" };
            let ef_max = if c.legacy { 0x0100 } else { 0x0217 };
            let (mut mon, log) = make_monitor(
                model,
                "AUS",
                &[
                    (0x10, 50, 100),
                    (0x12, 50, 100),
                    (0x14, 0x05, 0x0B),
                    (0x16, 50, 100),
                    (0x18, 50, 100),
                    (0x1A, 50, 100),
                    (0xDC, 9, 10),
                    (0xE3, 0x01FF, 0xFFFF),
                    (0xE6, 0, 4),
                    (0xEF, 0xB1, ef_max),
                    (0xFD, 0x7879, 0x7879),
                ],
                Ok(XG27_CAPS),
                true,
            );
            // Verify capture_profile safety too.
            let captured = capture_profile(&mut mon, "Cap")?;
            for &b in &BLOCKED {
                if captured.vcp_values.contains_key(&format!("0x{b:02X}")) {
                    return Err(format!("capture_profile included blocked 0x{b:02X}"));
                }
            }
            if let Some(&fd) = captured.vcp_values.get("0xFD")
                && (fd & 0x0010) != 0
            {
                return Err("capture_profile kept 0x0010 pixel-cleaning bit".into());
            }

            let vcp_values: BTreeMap<String, u16> = c
                .entries
                .iter()
                .map(|&(k, v)| (format!("0x{k:02X}"), v))
                .collect();
            let prof = MonitorProfile {
                name: "Test".into(),
                model: model.into(),
                vcp_values,
                asus_compat: BTreeMap::new(),
            };

            log.lock().unwrap().sets.clear();
            let count = apply_profile(&mut mon, &prof)?;
            let sets = log.lock().unwrap().sets.clone();

            // 1. No blocked codes (plus legacy 0xF8).
            for &(code, val) in &sets {
                if BLOCKED.contains(&code) {
                    return Err(format!("apply_profile wrote blocked code 0x{code:02X}"));
                }
                if c.legacy && code == 0xF8 {
                    return Err("apply_profile wrote legacy HDR 0xF8".into());
                }
                if code == 0xFD && (val & 0x0010) != 0 {
                    return Err(format!("apply_profile wrote 0x0010 bit in 0xFD: 0x{val:04X}"));
                }
            }

            // 2. Mode written FIRST (index 0) when present in trace.
            let mode_code = if c.proart { 0xE3 } else { 0xDC };
            if let Some(first_mode_pos) = sets.iter().position(|&(code, _)| code == mode_code)
                && first_mode_pos != 0
            {
                return Err(format!("mode 0x{mode_code:02X} written at index {first_mode_pos}, not 0"));
            }

            // 3. Color temp (0x14) written strictly before first RGB gain (0x16/0x18/0x1A).
            if let Some(ct_pos) = sets.iter().position(|&(code, _)| code == 0x14) {
                for rgb in [0x16u8, 0x18, 0x1A] {
                    if let Some(rgb_pos) = sets.iter().position(|&(code, _)| code == rgb)
                        && ct_pos > rgb_pos
                    {
                        return Err(format!("0x14 at {ct_pos} after RGB 0x{rgb:02X} at {rgb_pos}"));
                    }
                }
            }

            // 4. Post-0xE6 re-apply of 0x10 / 0x1A.
            if let Some(blf_pos) = sets.iter().position(|&(code, _)| code == 0xE6) {
                if prof.vcp_values.contains_key("0x10") {
                    let last_10 = sets.iter().rposition(|&(code, _)| code == 0x10);
                    if last_10.is_none_or(|p| p <= blf_pos) {
                        return Err("0x10 not re-applied after 0xE6".into());
                    }
                }
                if prof.vcp_values.contains_key("0x1A") {
                    let last_1a = sets.iter().rposition(|&(code, _)| code == 0x1A);
                    if last_1a.is_none_or(|p| p <= blf_pos) {
                        return Err("0x1A not re-applied after 0xE6".into());
                    }
                }
            }
            if count > sets.len() {
                return Err(format!("reported count {count} > actual writes {}", sets.len()));
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class G: LightBar `white_duty` Conservation & Dual-Channel `off()` Invariant
// ============================================================================

#[test]
fn prop_class_g_lightbar_conservation_and_off() {
    // Explicit off() dual-channel framing check (BUG-22).
    let [front_off, back_off] = off_reports();
    assert_eq!(front_off, white_report(0, 0));
    assert_eq!(back_off, rgb_report(Effect::Static, 0, 0, 0));
    assert_eq!((front_off[0], front_off[1], front_off[2], front_off[9], front_off[10]), (0xEC, 0x35, 0x01, 0, 0));
    assert_eq!(
        (back_off[0], back_off[1], back_off[2], back_off[5], back_off[9], back_off[10], back_off[11]),
        (0xEC, 0x35, 0x00, 0x01, 0, 0, 0)
    );
    assert_ne!(front_off, back_off);

    #[derive(Clone, Debug)]
    struct DutyCase(u8, u16);
    impl Shrink for DutyCase {}
    check_prop(
        "class_g_lightbar_white_duty_conservation",
        0x6001,
        1_000,
        |rng| DutyCase(rng.edge_u8(), rng.edge_u16()),
        |&DutyCase(b, k)| {
            let (c, w) = white_duty(b, k);
            let clamped = white_duty(b.min(100), k.clamp(2700, 6500));
            if (c, w) != clamped {
                return Err(format!("clamping invariance failed: ({c},{w}) != {clamped:?}"));
            }
            let sum = u16::from(c) + u16::from(w);
            let expected = (f64::from(b.min(100)) * 0.7 / 100.0 * 255.0).round() as u16;
            if sum != expected || sum > 179 {
                return Err(format!("conservation/cap violated: sum={sum} expected={expected}"));
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class H: `sanitize_sleep_multiplier`, `schedule`, & `zenscreen` Multi-Step Trace
// ============================================================================

#[test]
fn prop_class_h_sleep_schedule_and_zenscreen_traces() {
    // 1. Sleep multiplier sanitization (BUG-28).
    #[derive(Clone, Debug)]
    struct F64Case(f64);
    impl Shrink for F64Case {}
    check_prop(
        "class_h_sanitize_sleep_multiplier",
        0x8001,
        1_000,
        |rng| F64Case(rng.edge_f64()),
        |&F64Case(x)| {
            let m = sanitize_sleep_multiplier(x);
            if !m.is_finite() || !(0.1..=20.0).contains(&m) {
                return Err(format!("unsafe multiplier {m} for input {x}"));
            }
            if (!x.is_finite() || x <= 0.0) && (m - 1.0).abs() > f64::EPSILON {
                return Err(format!("non-positive/non-finite {x} did not default to 1.0 (got {m})"));
            }
            let dur = Duration::from_secs_f64(40.0 * m / 1000.0);
            if dur.is_zero() {
                return Err("zero duration".into());
            }
            Ok(())
        },
    );

    // 2. Schedule `parse_time` sign rejection & randomized `active_entry` oracle (BUG-29).
    for bad in ["+8:00", "8:+00", "-1:00", "08:-5", "24:00", "12:60", "", ":", "ab:cd"] {
        assert_eq!(parse_time(bad), None, "parse_time must reject {bad:?}");
    }
    #[derive(Clone, Debug)]
    struct SchedCase {
        enabled: bool,
        entries: Vec<(u8, u8, bool)>,
        hour: u8,
        minute: u8,
    }
    impl Shrink for SchedCase {}
    check_prop(
        "class_h_schedule_active_entry",
        0x8002,
        1_000,
        |rng| {
            let n = rng.range_usize(0, 10);
            let mut used = HashSet::new();
            let mut entries = Vec::new();
            for _ in 0..n {
                let h = (rng.next_u64() % 24) as u8;
                let m = (rng.next_u64() % 60) as u8;
                if used.insert((h, m)) {
                    entries.push((h, m, rng.gen_bool(75)));
                }
            }
            SchedCase {
                enabled: rng.gen_bool(85),
                entries,
                hour: (rng.next_u64() % 24) as u8,
                minute: (rng.next_u64() % 60) as u8,
            }
        },
        |c| {
            let cfg = ScheduleConfig {
                enabled: c.enabled,
                target_monitor: None,
                entries: c
                    .entries
                    .iter()
                    .enumerate()
                    .map(|(i, &(h, m, en))| ScheduleEntry {
                        id: format!("e{i}"),
                        name: format!("e{i}"),
                        hour: h,
                        minute: m,
                        target_brightness: Some(50),
                        target_profile: None,
                        enabled: en,
                    })
                    .collect(),
            };
            let got = active_entry(&cfg, c.hour, c.minute).map(|e| e.id.as_str());
            let now = u16::from(c.hour) * 60 + u16::from(c.minute);
            let oracle = if !c.enabled {
                None
            } else {
                cfg.entries
                    .iter()
                    .filter(|e| e.enabled)
                    .min_by_key(|e| (now + 1440 - e.minutes_of_day()) % 1440)
                    .map(|e| e.id.as_str())
            };
            if got != oracle {
                return Err(format!("active_entry mismatch: got={got:?} oracle={oracle:?}"));
            }
            Ok(())
        },
    );

    // 3. ZenScreen `evaluate_battery_step` 1,000 randomized 20-step stateful traces:
    //    no latch leaks on feature disable, and no conflicting SetPdIn in a single step!
    #[derive(Clone, Debug)]
    struct ZenStep {
        battery_mode: bool,
        optimized_charging: bool,
        balanced_laptop: bool,
        stop_pd_out: bool,
        mon_batt: Option<u16>,
        pd_in: Option<u16>,
        brightness: Option<u16>,
        host_ac: bool,
        host_batt: Option<u8>,
    }
    #[derive(Clone, Debug)]
    struct ZenTrace(Vec<ZenStep>);
    impl Shrink for ZenTrace {
        fn shrink(&self) -> Vec<Self> {
            if self.0.len() <= 1 {
                Vec::new()
            } else {
                vec![ZenTrace(self.0[..self.0.len() - 1].to_vec())]
            }
        }
    }
    const CAPS: [u16; 3] = [0x0100, 0x0500, 0x0F00];
    check_prop(
        "class_h_zenscreen_multistep_trace",
        0x8003,
        1_000,
        |rng| {
            let steps = (0..20)
                .map(|_| ZenStep {
                    battery_mode: rng.gen_bool(60),
                    optimized_charging: rng.gen_bool(60),
                    balanced_laptop: rng.gen_bool(60),
                    stop_pd_out: rng.gen_bool(50),
                    mon_batt: rng.gen_bool(85).then(|| *rng.choose(&[5u16, 15, 25, 65, 70, 75, 81, 95])),
                    pd_in: rng.gen_bool(85).then(|| *rng.choose(&[0u16, 0x0100, 0x0500, 0x0F00])),
                    brightness: rng.gen_bool(85).then(|| *rng.choose(&[30u16, 50, 80, 100])),
                    host_ac: rng.gen_bool(50),
                    host_batt: rng.gen_bool(80).then(|| *rng.choose(&[15u8, 30, 45, 50, 80])),
                })
                .collect();
            ZenTrace(steps)
        },
        |trace| {
            let mut rt = ZenScreenRuntime::default();
            for (idx, s) in trace.0.iter().enumerate() {
                let was_batt_active = rt.battery_mode_active;
                let prev_saved_br = rt.saved_brightness;
                let was_opt_paused = rt.optimized_paused_charging;
                let prev_saved_pd = rt.saved_pd_in;

                let cfg = ZenScreenConfig {
                    battery_mode: s.battery_mode,
                    battery_threshold: 25,
                    optimized_charging: s.optimized_charging,
                    balanced_laptop_battery: s.balanced_laptop,
                    stop_pd_out: s.stop_pd_out,
                    stop_pd_out_threshold: 20,
                    auto_dim: false,
                    reduce_refresh_on_battery: false,
                };
                let host = HostPowerStatus { on_ac: s.host_ac, battery_percent: s.host_batt };
                let acts = evaluate_battery_step(
                    &cfg,
                    &mut rt,
                    s.mon_batt,
                    s.pd_in,
                    &CAPS,
                    s.brightness,
                    host,
                );

                // Invariant 1: disabling battery_mode clears latch & restores saved brightness.
                if !cfg.battery_mode {
                    if rt.battery_mode_active || rt.saved_brightness.is_some() {
                        return Err(format!("step {idx}: battery_mode latch leaked when disabled"));
                    }
                    if was_batt_active
                        && let Some(br) = prev_saved_br
                        && !acts.contains(&ZenScreenAction::SetBrightness(br))
                    {
                        return Err(format!("step {idx}: disabled battery_mode failed to restore brightness {br}"));
                    }
                }

                // Invariant 2: disabling optimized_charging clears latch & saved_pd_in.
                if !cfg.optimized_charging {
                    if rt.optimized_paused_charging || rt.saved_pd_in.is_some() {
                        return Err(format!("step {idx}: optimized_charging latch leaked when disabled"));
                    }
                    if was_opt_paused && !cfg.balanced_laptop_battery {
                        let expected_restore = prev_saved_pd.filter(|&v| v > 0).or(Some(0x0F00));
                        if expected_restore != s.pd_in
                            && !acts.contains(&ZenScreenAction::SetPdIn(expected_restore.unwrap()))
                        {
                            return Err(format!("step {idx}: disabled optimized_charging failed to restore PD-in {expected_restore:?}"));
                        }
                    }
                }

                // Invariant 3: never emit conflicting SetPdIn commands in one step.
                let pd_ins: Vec<u16> = acts
                    .iter()
                    .filter_map(|a| match *a {
                        ZenScreenAction::SetPdIn(v) => Some(v),
                        _ => None,
                    })
                    .collect();
                let valid_pd_in = match pd_ins.as_slice() {
                    [] | [_] => true,
                    [min_step, 0] if *min_step == 0x0100 && rt.optimized_paused_charging => true,
                    _ => false,
                };
                if !valid_pd_in {
                    return Err(format!("step {idx}: conflicting SetPdIn sequence {pd_ins:?}"));
                }
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class I: Firmware Monotonicity/Traversal & Daemon IPC Boundedness/Backcompat
// ============================================================================

#[test]
fn prop_class_i_firmware_and_daemon_ipc() {
    // 1. Firmware candidate monotonicity: 195 + 10 MUST NOT wrap to 105! (BUG-33)
    #[derive(Clone, Debug)]
    struct FwCase {
        scalar: u16,
        mcu: Option<u16>,
        proart: bool,
    }
    impl Shrink for FwCase {}
    check_prop(
        "class_i_firmware_monotonic_candidates",
        0x9001,
        1_000,
        |rng| FwCase {
            scalar: if rng.gen_bool(40) {
                *rng.choose(&[0u16, 1, 95, 99, 100, 101, 102, 195, 199, 200, 295, 65530])
            } else {
                rng.edge_u16().min(65520)
            },
            mcu: rng.gen_bool(50).then(|| rng.edge_u16().min(65500)),
            proart: rng.gen_bool(50),
        },
        |c| {
            let line = if c.proart { ProductLine::ProArt } else { ProductLine::Gaming };
            let cands = candidate_urls("PA32UCXR", line, c.scalar, c.mcu);
            let base_scalar = normalize_scalar_version(c.scalar);
            for (cand_s, cand_m, url) in &cands {
                let strictly_newer = *cand_s > base_scalar
                    || (*cand_s == base_scalar
                        && match (c.mcu, *cand_m) {
                            (Some(cur_m), Some(new_m)) => new_m > cur_m,
                            _ => false,
                        });
                if !strictly_newer {
                    return Err(format!(
                        "non-monotonic candidate ({cand_s}, {cand_m:?}) for scalar={} (base {base_scalar}) mcu={:?}",
                        c.scalar, c.mcu
                    ));
                }
                if !url.starts_with("https://dlcdnets.asus.com/") || url.contains(' ') {
                    return Err(format!("malformed firmware URL {url:?}"));
                }
            }
            Ok(())
        },
    );

    // Model percent-encoding & filename traversal rejection.
    let spaced = firmware_url("ROG PG32", 105, None);
    assert!(!spaced.contains(' '), "model spaces must be percent-encoded: {spaced}");
    assert_eq!(
        sanitize_download_filename("https://dlcdnets.asus.com/pub/fw.zip?token=1#frag").unwrap(),
        "fw.zip"
    );
    for bad_url in [
        "https://dlcdnets.asus.com/pub/..%2Fevil.zip",
        "https://dlcdnets.asus.com/pub/..",
        "https://dlcdnets.asus.com/pub/.",
        "https://dlcdnets.asus.com/pub/foo\\bar.zip",
        "https://dlcdnets.asus.com/pub/a%5Cb.zip",
        "https://dlcdnets.asus.com/pub/",
        "https://dlcdnets.asus.com/pub/?q=1",
    ] {
        assert!(
            sanitize_download_filename(bad_url).is_err(),
            "sanitize_download_filename must reject unsafe URL {bad_url:?}"
        );
    }

    // 2. Daemon IPC bounded line reads, loopback-only endpoints, auth, & serde backcompat (BUG-34..35).
    assert!(parse_daemon_endpoint("127.0.0.1:42000 tok").is_some());
    assert!(parse_daemon_endpoint("[::1]:42000 tok").is_some());
    for non_loopback in [
        "0.0.0.0:42000 tok",
        "192.168.1.10:42000 tok",
        "10.0.0.1:42000",
        "8.8.8.8:80",
        "[::]:42000",
    ] {
        assert!(parse_daemon_endpoint(non_loopback).is_none(), "must reject {non_loopback}");
    }
    assert_eq!(strip_auth("AUTH abc123 CLI {}", Some("abc123")), Some("CLI {}"));
    assert_eq!(strip_auth("AUTH abc124 CLI {}", Some("abc123")), None);
    assert_eq!(strip_auth("CLI {}", Some("abc123")), None);
    assert_eq!(strip_auth("CLI {}", None), Some("CLI {}"));

    // Legacy serde backwards compatibility.
    let legacy_reply: DaemonReply = serde_json::from_str(r#"{"ok":true,"items":[]}"#).unwrap();
    assert!(legacy_reply.ok && legacy_reply.monitors.is_empty() && legacy_reply.statuses.is_empty());
    let legacy_req: DaemonRequest =
        serde_json::from_str(r#"{"cmd":"set","display":null,"feature":"brightness","value":"50"}"#)
            .unwrap();
    assert_eq!(
        legacy_req,
        DaemonRequest::Set { display: None, feature: "brightness".into(), value: "50".into(), force: false }
    );
    let legacy_item: DaemonItem = serde_json::from_str(r#"{"model":"XG27","id":"1","text":"50"}"#).unwrap();
    assert_eq!(legacy_item.model, "XG27");

    #[derive(Clone, Debug)]
    struct LineCase {
        len: usize,
        limit: u64,
        has_newline: bool,
    }
    impl Shrink for LineCase {}
    check_prop(
        "class_i_daemon_ipc_bounded_read",
        0x9002,
        1_000,
        |rng| LineCase {
            len: rng.range_usize(0, 256),
            limit: rng.range_usize(1, 128) as u64,
            has_newline: rng.gen_bool(70),
        },
        |c| {
            let mut buf = vec![b'x'; c.len];
            if c.has_newline {
                buf.push(b'\n');
            }
            let total = buf.len() as u64;
            let got = read_bounded_line(buf.as_slice(), c.limit);
            let expect_some = total > 0 && total <= c.limit;
            if got.is_some() != expect_some {
                return Err(format!(
                    "bounded read mismatch: total={total}, limit={}, got_some={}",
                    c.limit,
                    got.is_some()
                ));
            }
            if let Some(s) = got
                && s.len() as u64 > c.limit
            {
                return Err("returned line exceeded limit".into());
            }
            Ok(())
        },
    );
}

// ============================================================================
// Class J: Linux Bus Selection (DP-AUX, Internal Skip, DPDDC) & MQ149CD Dedup
// ============================================================================

#[test]
fn prop_class_j_linux_bus_selection_and_mq149cd() {
    // Explicit historical counterexamples (BUG-30..32):
    assert!(is_gpu_adapter("DPDDC-A"));
    assert!(is_gpu_adapter("dpddc-b"));
    assert!(is_gpu_adapter("NVIDIA i2c adapter 1"));
    assert!(is_gpu_adapter("AMDGPU DM aux hw bus 0"));
    assert!(!is_gpu_adapter("SMBus PIIX4 adapter"));
    assert!(!is_gpu_adapter("NVIDIA SMBus adapter")); // DENY beats ALLOW!
    assert!(!is_gpu_adapter("Synopsys DesignWare I2C"));

    for int_name in ["eDP-1", "EDP-2", "LVDS-1", "lvds-2", "DSI-1", "dsi-0"] {
        assert!(is_internal_connector(int_name), "must treat {int_name} as internal");
    }
    for ext_name in ["DP-1", "HDMI-A-1", "DVI-D-1", "VGA-1"] {
        assert!(!is_internal_connector(ext_name), "must treat {ext_name} as external");
    }

    // MQ149CD ZenScreen Duo `0x02FE` dedup check using production `asusdisplay::dedup_mq149cd`!
    // Low byte 254 (`0x02FE`) and `0x0205` must NOT drop the second panel; active `0x0201` MUST dedup.
    {
        let (m1, _) = make_monitor("MQ149CD", "AUS", &[(0xF2, 0x02FE, 0x02FF)], Ok("(vcp(F2))"), false);
        let (m2, _) = make_monitor("MQ149CD", "AUS", &[(0xF2, 0x02FE, 0x02FF)], Ok("(vcp(F2))"), false);
        let mut list = vec![m1, m2];
        asusdisplay::dedup_mq149cd(&mut list);
        assert_eq!(list.len(), 2, "0x02FE (low byte 254) must NOT trigger dedup");

        let (m3, _) = make_monitor("MQ149CD", "AUS", &[(0xF2, 0x0205, 0x02FF)], Ok("(vcp(F2))"), false);
        let (m4, _) = make_monitor("MQ149CD", "AUS", &[(0xF2, 0x0205, 0x02FF)], Ok("(vcp(F2))"), false);
        let mut list2 = vec![m3, m4];
        asusdisplay::dedup_mq149cd(&mut list2);
        assert_eq!(list2.len(), 2, "0x0205 must NOT trigger dedup");

        let (m5, _) = make_monitor("MQ149CD", "AUS", &[(0xF2, 0x0201, 0x02FF)], Ok("(vcp(F2))"), false);
        let (m6, _) = make_monitor("MQ149CD", "AUS", &[(0xF2, 0x0201, 0x02FF)], Ok("(vcp(F2))"), false);
        let (other, _) = make_monitor("XG27ACDMS", "AUS", &[(0xF2, 0x0201, 0x02FF)], Ok(XG27_CAPS), false);
        let mut list3 = vec![m5, m6, other];
        asusdisplay::dedup_mq149cd(&mut list3);
        assert_eq!(list3.len(), 2, "expanded 0x0201 duplicate MQ149CD must be deduped while preserving other monitors");
    }

    // `Monitor::select_indices` rejects empty `Some("")`.
    let (mon, _) = make_monitor("XG27ACDMS", "AUS", &[(0xEF, 0xB1, 0x0217)], Ok(XG27_CAPS), false);
    assert!(Monitor::select_indices(&[mon], Some("")).is_err());

    // 1,000 randomized Linux DRM + i2c-dev topologies.
    #[derive(Clone, Debug)]
    struct BusCase {
        connectors: Vec<DrmConnector>,
        adapters: Vec<I2cAdapter>,
        explicit_bus: Option<u32>,
    }
    impl Shrink for BusCase {}
    const CONN_NAMES: [&str; 8] = [
        "DP-1", "DP-2", "HDMI-A-1", "HDMI-A-2", "eDP-1", "LVDS-1", "DSI-1", "DVI-D-1",
    ];
    const ADAPTER_NAMES: [&str; 8] = [
        "AMDGPU DM aux hw bus 1",
        "AMDGPU DM i2c hw bus 1",
        "NVIDIA i2c adapter 1 at 1:00.0",
        "DPDDC-B",
        "i915 gmbus dpc",
        "SMBus I801 adapter",
        "Synopsys DesignWare I2C",
        "SPD EEPROM bus",
    ];
    check_prop(
        "class_j_linux_select_buses",
        0x1001,
        1_000,
        |rng| {
            let n_conn = rng.range_usize(0, 6);
            let connectors = (0..n_conn)
                .map(|i| {
                    let cname = (*rng.choose(&CONN_NAMES)).to_string();
                    DrmConnector {
                        sysfs_name: format!("card0-{cname}-{i}"),
                        connector: cname,
                        connected: rng.gen_bool(75),
                        aux_bus: rng.gen_bool(60).then(|| rng.range_usize(0, 15) as u32),
                        ddc_bus: rng.gen_bool(70).then(|| rng.range_usize(0, 15) as u32),
                        edid: None,
                    }
                })
                .collect();
            let n_ad = rng.range_usize(0, 10);
            let adapters = (0..n_ad)
                .map(|_| I2cAdapter {
                    bus: rng.range_usize(0, 15) as u32,
                    name: (*rng.choose(&ADAPTER_NAMES)).to_string(),
                })
                .collect();
            let explicit_bus = rng.gen_bool(10).then(|| rng.range_usize(0, 30) as u32);
            BusCase { connectors, adapters, explicit_bus }
        },
        |c| {
            let selected = select_buses(&c.connectors, &c.adapters, c.explicit_bus);
            if let Some(bus) = c.explicit_bus {
                if selected != vec![SelectedBus { bus, connector: None, edid: None }] {
                    return Err("explicit bus bypass failed".into());
                }
                return Ok(());
            }

            // 1. Strictly unique ascending bus numbers (zero duplicates).
            if !selected.windows(2).all(|w| w[0].bus < w[1].bus) {
                return Err(format!("duplicate or unsorted buses: {selected:?}"));
            }

            // 2. Internal panels never appear as selected connectors.
            for sb in &selected {
                if sb.connector.as_deref().is_some_and(is_internal_connector) {
                    return Err(format!("internal panel selected: {sb:?}"));
                }
            }

            // 3. Collect buses belonging ONLY to internal panels (not also used as external primary).
            let mut external_primary = HashSet::new();
            let mut internal_buses = HashSet::new();
            for conn in &c.connectors {
                if !conn.connected {
                    continue;
                }
                if is_internal_connector(&conn.connector) {
                    if let Some(b) = conn.aux_bus {
                        internal_buses.insert(b);
                    }
                    if let Some(b) = conn.ddc_bus {
                        internal_buses.insert(b);
                    }
                } else if let Some(b) = conn.aux_bus.or(conn.ddc_bus) {
                    external_primary.insert(b);
                }
            }
            for &ib in &internal_buses {
                if !external_primary.contains(&ib) && selected.iter().any(|s| s.bus == ib) {
                    return Err(format!("internal panel bus i2c-{ib} leaked via adapter fallback"));
                }
            }

            // 4. Every connected external connector's preferred bus (aux > ddc) is selected.
            for &eb in &external_primary {
                if !selected.iter().any(|s| s.bus == eb) {
                    return Err(format!("external primary bus i2c-{eb} missing from selection"));
                }
            }
            Ok(())
        },
    );
}
