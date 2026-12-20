//! Exhaustive & algebraic formal proofs (P1..P16) for pure protocol, geometry,
//! scheduling, crypto, framing, URL parsing, and rendering invariants.

use std::collections::{BTreeMap, HashSet};

use asusdisplay::automation::hotkeys::{
    HotkeyAction, HotkeyConfig, KeyCombo, default_bindings, normalize_key,
};
use asusdisplay::automation::multiframe::{layout_name, layout_zones};
use asusdisplay::automation::schedule::{ScheduleConfig, ScheduleEntry, active_entry};
use asusdisplay::device::color_report::{
    FactoryColorReport, SRGB_PRIMARIES, gamut_coverage_ratio, parse_report_json, render_html_report,
};
use asusdisplay::device::dial::{DialEvent, DialMode, parse_input_report};
use asusdisplay::device::lightbar::{
    Effect, LightBarScheduleSlot, duty_to_brightness_kelvin, rgb_report, white_duty, white_report,
};
use asusdisplay::platform::os_controls::{ScreenRect, vcp_aa_to_degrees};
use asusdisplay::protocol::caps::{Capabilities, fallback, step_to_nits};
use asusdisplay::protocol::catalog::{
    self, Kind, ProductLine, TOGGLES, Table, UsageTimeUnit, all_for_table, format_usage_time,
    is_asus_vendor, is_private, usage_time_unit,
};
use asusdisplay::protocol::ddc_wire::{
    self, Reply, build_caps_req, build_get_vcp, build_set_vcp, packet, parse_vcp_reply, payload,
};
use asusdisplay::protocol::edid::Edid;
use asusdisplay::transport::http::{parse_url, validate_headers};
use asusdisplay::update::{Sha256, is_allowed_release_url, is_newer, sha256_hex};

/// P1: Exhaustive 65,536-state `is_asus_vendor(u16)` & 256-state `is_private(u8)` spec partition.
#[test]
fn p01_exhaustive_vendor_and_private_codes() {
    let mut vendor_true = 0usize;
    for code in 0u16..=u16::MAX {
        let expected = matches!(
            code,
            0x1A | 0x55..=0x58
                | 0x66..=0x69
                | 0x77..=0x7A
                | 0x88..=0x8B
                | 0x99..=0x9C
                | 0xA0..=0xA3
                | 0xB1..=0xB4
                | 0xC2..=0xC5
                | 0xD3..=0xD6
                | 0xE4..=0xE7
                | 0xF5..=0xF8
        );
        let actual = is_asus_vendor(code);
        assert_eq!(actual, expected, "is_asus_vendor(0x{code:04X}) mismatch");
        if actual {
            assert!(code <= 0xFF, "vendor code must be single-byte: 0x{code:04X}");
            vendor_true += 1;
        }
    }
    assert_eq!(vendor_true, 1 + 11 * 4, "exact ASUS vendor set cardinality");

    let mut private_true = 0usize;
    for code in 0u8..=u8::MAX {
        let expected = code == 0xDC || (0xE0..=0xFD).contains(&code);
        let actual = is_private(code);
        assert_eq!(actual, expected, "is_private(0x{code:02X}) mismatch");
        if actual {
            private_true += 1;
        }
    }
    assert_eq!(private_true, 1 + 30, "exact ASUS private VCP cardinality");
    for standard in [0x10u8, 0x12, 0x14, 0x16, 0x18, 0x1A, 0x60, 0x62, 0xCC, 0xD6, 0xFE, 0xFF] {
        assert!(!is_private(standard), "0x{standard:02X} must not be private");
    }
}

/// P2: Exhaustive 20-archetype `(model x Table)` catalog invariant proof.
#[test]
fn p02_exhaustive_catalog_invariants_20_archetypes() {
    let models = [
        "XG27ACDMS",
        "VG27AQL1A",
        "PA32UCXR",
        "VA24EHE",
        "MB16AHG",
        "MQ149CD",
        "R1_D",
        "XG27ACDMS_D",
        "Dell",
        "",
    ];
    let mut archetype_count = 0usize;

    for model in models {
        let line = ProductLine::from_model(model);
        let is_dock = catalog::is_dock(model);
        for new_table in [true, false] {
            archetype_count += 1;
            let feats = all_for_table(model, new_table);
            assert!(!feats.is_empty(), "{model} new={new_table} empty catalog");

            // 1. Unique non-empty keys.
            let mut seen_keys = HashSet::new();
            for f in &feats {
                assert!(!f.key.is_empty(), "empty key in {model}");
                assert!(
                    seen_keys.insert(f.key),
                    "duplicate key '{}' in {model} (new_table={new_table})",
                    f.key
                );

                // 2. Valid group_rank() < 11.
                assert!(
                    f.group_rank() < 11,
                    "invalid group '{}' (rank {}) for '{}' in {model}",
                    f.group,
                    f.group_rank(),
                    f.key
                );

                // 3. Choices iff Enum or Action; unique names & raw&mask.
                let expects_choices = matches!(f.kind, Kind::Enum | Kind::Action);
                assert_eq!(
                    !f.choices.is_empty(),
                    expects_choices,
                    "choices presence mismatch for '{}' ({:?}) in {model}",
                    f.key,
                    f.kind
                );
                if expects_choices {
                    let mut names = HashSet::new();
                    let mut raws = HashSet::new();
                    for c in f.choices.iter() {
                        assert!(!c.name.is_empty() && !c.label.is_empty());
                        assert!(
                            names.insert(c.name.to_ascii_lowercase()),
                            "duplicate choice name '{}' on '{}' in {model}",
                            c.name,
                            f.key
                        );
                        assert!(
                            raws.insert(c.raw & f.mask),
                            "duplicate choice raw 0x{:04X} on '{}' in {model}",
                            c.raw,
                            f.key
                        );
                        if f.packed {
                            assert_eq!(
                                c.raw & !f.mask,
                                0,
                                "packed choice '{}' raw 0x{:04X} escapes mask 0x{:04X} on '{}'",
                                c.name,
                                c.raw,
                                f.mask,
                                f.key
                            );
                        }
                    }
                }

                // 4. Forced features carry explanatory note >= 20 chars.
                if f.force {
                    let note = f.note.unwrap_or("");
                    assert!(
                        note.len() >= 20,
                        "forced feature '{}' has short/missing note ({:?}) in {model}",
                        f.key,
                        f.note
                    );
                }

                // 5. ProArt excludes GamePlus; dock excludes mcu-firmware on 0x79.
                if line == ProductLine::ProArt {
                    assert_ne!(f.group, "GamePlus", "ProArt must not expose GamePlus '{}'", f.key);
                }
            }

            // 6. Complementary packed masks: every packed code has a disjoint pair covering 0xFFFF.
            let mut packed_by_code: BTreeMap<u8, Vec<u16>> = BTreeMap::new();
            for f in feats.iter().filter(|f| f.packed) {
                packed_by_code.entry(f.code).or_default().push(f.mask);
            }
            for (code, masks) in packed_by_code {
                assert_eq!(
                    masks.len(),
                    2,
                    "packed VCP 0x{code:02X} in {model} must have exactly 2 features, got {masks:?}"
                );
                assert_eq!(
                    masks[0] & masks[1],
                    0,
                    "packed VCP 0x{code:02X} masks overlap: {:04X} & {:04X}",
                    masks[0],
                    masks[1]
                );
                assert_eq!(
                    masks[0] | masks[1],
                    0xFFFF,
                    "packed VCP 0x{code:02X} masks not complementary: {:04X} | {:04X}",
                    masks[0],
                    masks[1]
                );
            }

            // 7. Every Toggle has a single bit, code 0xFD (OLED/gaming toggles) or 0xFC (ROG System Setup switches),
            //    Table::New, and bits that are pairwise disjoint within each code.
            let (mut seen_bits, mut seen_fc) = (0u16, 0u16);
            for f in feats.iter().filter(|f| f.kind == Kind::Toggle) {
                assert!(
                    f.bit.is_power_of_two(),
                    "toggle '{}' bit 0x{:04X} is not a single bit",
                    f.key,
                    f.bit
                );
                assert!(f.code == TOGGLES || f.code == 0xFC, "toggle '{}' must use 0xFD or 0xFC", f.key);
                assert_eq!(f.table, Table::New, "toggle '{}' must be Table::New", f.key);
                if f.code == 0xFC {
                    assert_eq!(seen_fc & f.bit, 0, "0xFC switch '{}' bit 0x{:04X} collides in {model}", f.key, f.bit);
                    seen_fc |= f.bit;
                    continue;
                }
                assert_eq!(
                    seen_bits & f.bit,
                    0,
                    "toggle '{}' bit 0x{:04X} collides in {model} (new_table={new_table})",
                    f.key,
                    f.bit
                );
                seen_bits |= f.bit;
            }
            if !new_table {
                assert_eq!(seen_bits | seen_fc, 0, "Legacy table must not emit 0xFD/0xFC toggles in {model}");
            }

            // 8. VCP 0x79 must never appear twice (mcu-firmware vs dock side-view).
            let vcp79_count = feats.iter().filter(|f| f.code == 0x79).count();
            assert_eq!(
                vcp79_count, 1,
                "expected exactly 1 feature on VCP 0x79 for {model} (is_dock={is_dock})"
            );
        }
    }
    assert_eq!(archetype_count, 20, "must test exactly 20 (model x Table) archetypes");
}

/// P3: Exhaustive 23,040-state `display_scale` proof (`>= 1`, no `u32` overflow).
#[test]
fn p03_exhaustive_display_scale_23040_states() {
    let lines = [
        ProductLine::Gaming,
        ProductLine::MainStream,
        ProductLine::Portable,
        ProductLine::ProArt,
        ProductLine::Unknown,
    ];
    let max_samples = [0u16, 1, 5, 6, 10, 11, 99, 100, u16::MAX];
    let base_feat = catalog::lookup_static("XG27ACDMS", true, "brightness").unwrap();
    let mut states = 0usize;

    for line in lines {
        for new_table in [false, true] {
            for code in 0u8..=u8::MAX {
                let mut f = base_feat.clone();
                f.code = code;
                for max in max_samples {
                    states += 1;
                    let scale = f.display_scale(line, new_table, max);
                    assert!(
                        scale >= 1,
                        "display_scale must be >= 1 for ({line:?}, {new_table}, 0x{code:02X}, {max})"
                    );
                    assert!(
                        u32::from(max).checked_mul(u32::from(scale)).is_some(),
                        "u32 overflow for max={max}, scale={scale}"
                    );
                    assert!(
                        matches!(scale, 1 | 10 | 20),
                        "unexpected display_scale {scale}"
                    );
                }
            }
        }
    }
    assert_eq!(states, 23_040);
}

/// P4: Exhaustive 65,536-state `duty_to_brightness_kelvin` + 383,901-state `white_duty` proof.
#[test]
fn p04_exhaustive_lightbar_white_duty_and_inverse() {
    // Part A: All 65,536 (cool, warm) hardware states.
    for cool in 0u8..=u8::MAX {
        for warm in 0u8..=u8::MAX {
            let (on, b, k) = duty_to_brightness_kelvin(cool, warm);
            if cool == 0 && warm == 0 {
                assert_eq!((on, b, k), (false, 0, 4600));
            } else {
                assert!(on, "non-zero duty ({cool},{warm}) must report on=true");
                assert!((1..=100).contains(&b), "brightness {b} out of 1..=100");
                assert!((2700..=6500).contains(&k), "kelvin {k} out of 2700..=6500");
                if cool == 0 {
                    assert_eq!(k, 2700);
                } else if warm == 0 {
                    assert_eq!(k, 6500);
                } else if cool == warm {
                    assert_eq!(k, 4600);
                }
            }
        }
    }

    // Part B: Full 101 * 3801 = 383,901-state (brightness, kelvin) domain.
    let mut prev_total = 0u16;
    let mut count = 0usize;
    for b in 0u8..=100 {
        let expected_total = (f64::from(b) * 0.7 / 100.0 * 255.0).round() as u16;
        assert!(expected_total >= prev_total, "total duty must be monotonic in brightness");
        assert!(expected_total <= 179, "hardware cap <= 179 exceeded at b={b}");
        prev_total = expected_total;

        let mut prev_cool = 0u8;
        let mut prev_warm = u8::MAX;
        for k in 2700u16..=6500 {
            count += 1;
            let (cool, warm) = white_duty(b, k);
            let sum = u16::from(cool) + u16::from(warm);
            assert_eq!(sum, expected_total, "conservation failed at ({b}, {k})");
            assert!(sum <= 179, "cap <= 179 violated at ({b}, {k})");
            assert!(cool >= prev_cool, "cool not monotonic in k at ({b}, {k})");
            assert!(warm <= prev_warm, "warm not anti-monotonic in k at ({b}, {k})");
            prev_cool = cool;
            prev_warm = warm;

            let (on, b2, k2) = duty_to_brightness_kelvin(cool, warm);
            if b == 0 {
                assert_eq!((cool, warm), (0, 0));
                assert!(!on);
            } else {
                assert!(on);
                assert!(
                    b2.abs_diff(b) <= 1,
                    "brightness round-trip drift > 1 at ({b}, {k}): got {b2}"
                );
                // Quantization bound on cool/(cool+warm) * 3800: at most ceil(3800 / (2 * sum)) + 1.
                let bound = (3800.0 / (2.0 * f64::from(sum))).ceil() as u16 + 1;
                assert!(
                    k2.abs_diff(k) <= bound,
                    "kelvin round-trip drift {} > {bound} at ({b}, {k}) -> ({cool}, {warm}) -> {k2}",
                    k2.abs_diff(k)
                );
            }
        }
    }
    assert_eq!(count, 383_901);

    // Clamping outside nominal domain.
    assert_eq!(white_duty(255, 6500), white_duty(100, 6500));
    assert_eq!(white_duty(50, 0), white_duty(50, 2700));
    assert_eq!(white_duty(50, 10000), white_duty(50, 6500));
}

/// P5: `rgb_report` & `white_report` 65-byte framing, channel separation & injectivity proof.
#[test]
fn p05_lightbar_report_framing_and_injectivity() {
    // Exhaustive injectivity & framing check over all 65,536 (cool, warm) white reports.
    for cool in 0u8..=u8::MAX {
        for warm in 0u8..=u8::MAX {
            let w = white_report(cool, warm);
            assert_eq!(w.len(), 65);
            assert_eq!((w[0], w[1], w[2], w[5], w[8]), (0xEC, 0x35, 0x01, 0x01, 0x01));
            assert_eq!((w[9], w[10]), (cool, warm));
            assert!(w[3..5].iter().all(|&b| b == 0));
            assert!(w[6..8].iter().all(|&b| b == 0));
            assert!(w[11..].iter().all(|&b| b == 0));
        }
    }

    // Framing, injectivity, and channel disjointness for rgb_report.
    let effects = [
        Effect::Static,
        Effect::Breath,
        Effect::Strobe,
        Effect::Cycle,
        Effect::Rainbow,
    ];
    let samples = [0u8, 1, 17, 127, 128, 254, 255];
    let mut seen_rgb = HashSet::new();
    for eff in effects {
        for r in samples {
            for g in samples {
                for b in samples {
                    let pkt = rgb_report(eff, r, g, b);
                    assert_eq!(pkt.len(), 65);
                    assert_eq!(
                        (pkt[0], pkt[1], pkt[2], pkt[5], pkt[8]),
                        (0xEC, 0x35, 0x00, eff as u8, 0x01)
                    );
                    assert_eq!((pkt[9], pkt[10], pkt[11]), (r, g, b));
                    assert!(pkt[3..5].iter().all(|&x| x == 0));
                    assert!(pkt[6..8].iter().all(|&x| x == 0));
                    assert!(pkt[12..].iter().all(|&x| x == 0));
                    // Disjoint from white channel (byte 2 is 0x00 vs 0x01).
                    assert_ne!(pkt, white_report(r, g));
                    assert!(seen_rgb.insert(pkt), "rgb_report collision for ({eff:?},{r},{g},{b})");
                }
            }
        }
    }
}

/// P6: Exhaustive 65,536-state `vcp_aa_to_degrees(u16)` bijection & high-byte invariance proof.
#[test]
fn p06_exhaustive_vcp_aa_to_degrees_65536() {
    let mut some_count = 0usize;
    for raw in 0u16..=u16::MAX {
        let got = vcp_aa_to_degrees(raw);
        // High-byte invariance.
        assert_eq!(got, vcp_aa_to_degrees(raw & 0xFF), "high byte affected 0x{raw:04X}");
        let expected = match raw & 0xFF {
            1 | 0xF1 => Some(0),
            2 | 0xF3 => Some(90),
            3 | 0xF2 => Some(180),
            4 | 0xF0 => Some(270),
            _ => None,
        };
        assert_eq!(got, expected, "vcp_aa_to_degrees(0x{raw:04X}) mismatch");
        if got.is_some() {
            some_count += 1;
        }
    }
    assert_eq!(some_count, 8 * 256, "exact valid code count across 65,536 states");
}

/// P7: Exhaustive 256-state `DialMode::from_raw`, slice totality `0..=64`, & valid `0xEB` opcodes.
#[test]
fn p07_exhaustive_dial_mode_and_input_report() {
    for raw in 0u8..=u8::MAX {
        let expected = match raw {
            1 => Some(DialMode::MicrosoftRadial),
            2 => Some(DialMode::AsusRadial),
            3 => Some(DialMode::CaliContrO),
            4 => Some(DialMode::Calibration),
            _ => None,
        };
        let got = DialMode::from_raw(raw);
        assert_eq!(got, expected, "DialMode::from_raw({raw})");
        if let Some(m) = got {
            assert_eq!(m as u8, raw);
        }
    }

    // Slice-length totality 0..=64 (with and without 0x0B report id).
    for len in 0..=64 {
        for fill in [0x00u8, 0x0B, 0xFF, 0x5A] {
            let mut buf = vec![fill; len];
            let evs = parse_input_report(&buf);
            if len < 4 {
                assert!(evs.is_empty(), "len={len} must emit zero events");
            }
            if len > 0 {
                buf[0] = 0x0B;
                let evs2 = parse_input_report(&buf);
                if len < 4 {
                    assert!(evs2.is_empty());
                }
            }
        }
    }

    // Exhaustive dpad (256) x btns (256) x rotary sign cases: every opcode strictly valid VCP 0xEB.
    let valid_ops = [0u16, 2, 3, 4, 5, 6, 8, 10, 11];
    for rotary in [i16::MIN, -1, 0, 1, i16::MAX] {
        let [rl, rh] = rotary.to_le_bytes();
        for dpad in 0u8..=u8::MAX {
            for btns in 0u8..=u8::MAX {
                let expected_count = (dpad & 0x1F).count_ones() as usize
                    + usize::from(rotary != 0)
                    + (btns & 0x1E).count_ones() as usize;
                let with_id = [0x0B, dpad, rl, rh, btns];
                let evs = parse_input_report(&with_id);
                assert_eq!(evs.len(), expected_count);
                for DialEvent::OsdOperate(op) in &evs {
                    assert!(valid_ops.contains(op), "invalid 0xEB opcode {op}");
                }
                // Matches unprefixed 4-byte payload identically (except when dpad == 0x0B at len 4, still unprefixed because len < 5).
                assert_eq!(evs, parse_input_report(&[dpad, rl, rh, btns]));
            }
        }
    }
}

/// P8: Exhaustive `ddc_wire::packet`/`payload` len `1..=127` round-trip & 100% single-bit-flip detection.
#[test]
fn p08_exhaustive_ddc_wire_checksum_and_single_bit_flip() {
    // 1. Request packets (len 0..=5) + typed builders + single-bit corruption check.
    for len in 0..=5usize {
        let data: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(37).wrapping_add(1)).collect();
        let pkt = packet(&data);
        let sl = pkt.as_slice();
        assert_eq!(sl.len(), len + 3);
        assert_eq!(sl[0], ddc_wire::HOST_ADDRESS);
        assert_eq!(sl[1], 0x80 | (len as u8));
        assert_eq!(&sl[2..2 + len], data.as_slice());
        let xor_all = sl.iter().fold(0x6Eu8, |acc, &b| acc ^ b);
        assert_eq!(xor_all, 0, "valid request packet XOR must cancel to 0");
        // Every single-bit flip breaks the XOR checksum.
        for byte_idx in 0..sl.len() {
            for bit in 0..8u8 {
                let mut bad = sl.to_vec();
                bad[byte_idx] ^= 1 << bit;
                assert_ne!(
                    bad.iter().fold(0x6Eu8, |acc, &b| acc ^ b),
                    0,
                    "request single-bit flip undetected at byte {byte_idx} bit {bit}"
                );
            }
        }
    }
    for code in 0u8..=u8::MAX {
        assert_eq!(build_get_vcp(code).as_slice(), packet(&[0x01, code]).as_slice());
    }
    assert_eq!(build_set_vcp(0x10, 0x1234).as_slice(), packet(&[0x03, 0x10, 0x12, 0x34]).as_slice());
    assert_eq!(build_caps_req(0x0040).as_slice(), packet(&[0xF3, 0x00, 0x40]).as_slice());

    // 2. Reply payload framing across ALL lengths 1..=127 + 100% single-bit-flip detection on EVERY byte & bit.
    for len in 1..=127usize {
        // 7-bit payload guarantees bit 7 of prefix XOR (0x50^0x6E^0x80 == 0xBE) stays 1,
        // proving even length-shortening flips on byte 1 can never collide with a truncated checksum.
        let body: Vec<u8> = (0..len).map(|i| ((i * 17 + 1) & 0x7F) as u8).collect();
        let mut frame = Vec::with_capacity(len + 3);
        frame.push(0x6E);
        frame.push(0x80 | (len as u8));
        frame.extend_from_slice(&body);
        let chk = frame.iter().fold(0x50u8, |acc, &b| acc ^ b);
        frame.push(chk);

        assert_eq!(payload(&frame), Some(body.as_slice()), "round-trip failed for len={len}");

        for byte_idx in 0..frame.len() {
            for bit in 0..8u8 {
                let mut corrupted = frame.clone();
                corrupted[byte_idx] ^= 1 << bit;
                assert!(
                    payload(&corrupted).is_none(),
                    "single-bit flip undetected: len={len}, byte={byte_idx}, bit={bit}"
                );
            }
        }
    }

    // 3. Fixed-length VCP reply: 100% single-bit-flip detection across all 88 bits even with full 8-bit data.
    let mut vcp_frame = vec![0x6E, 0x88, 0x02, 0x00, 0x10, 0x00, 0xFF, 0xFE, 0x80, 0xAA];
    vcp_frame.push(vcp_frame.iter().fold(0x50u8, |acc, &b| acc ^ b));
    assert!(matches!(parse_vcp_reply(&vcp_frame, 0x10), Reply::Ok(_)));
    for byte_idx in 0..vcp_frame.len() {
        for bit in 0..8u8 {
            let mut bad = vcp_frame.clone();
            bad[byte_idx] ^= 1 << bit;
            assert_eq!(
                parse_vcp_reply(&bad, 0x10),
                Reply::Retry,
                "VCP reply bit flip undetected at byte {byte_idx} bit {bit}"
            );
        }
    }
}

/// P9: Exhaustive 65,536-state `Edid::parse` PNP ID + header rejection + length totality proof.
#[test]
fn p09_exhaustive_edid_pnp_id_and_totality() {
    let mut base = [0u8; 128];
    base[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);

    // Exhaustive 65,536 PNP ID encodings.
    for id in 0u16..=u16::MAX {
        base[8..10].copy_from_slice(&id.to_be_bytes());
        let edid = Edid::parse(&base).expect("valid header must parse");
        assert_eq!(edid.manufacturer.len(), 3);
        let expected = [
            b'@' + ((id >> 10) & 0x1F) as u8,
            b'@' + ((id >> 5) & 0x1F) as u8,
            b'@' + (id & 0x1F) as u8,
        ];
        assert_eq!(edid.manufacturer.as_bytes(), &expected);
        assert!(edid.manufacturer.bytes().all(|b| (b'@'..=b'_').contains(&b)));
    }

    // Header rejection: every single bit flip in bytes 0..8 yields None.
    base[8..10].copy_from_slice(&((1u16 << 10) | (21 << 5) | 19).to_be_bytes());
    assert_eq!(Edid::parse(&base).unwrap().manufacturer, "AUS");
    for byte_idx in 0..8 {
        for bit in 0..8u8 {
            let mut bad = base;
            bad[byte_idx] ^= 1 << bit;
            assert!(
                Edid::parse(&bad).is_none(),
                "header bit flip undetected at byte {byte_idx} bit {bit}"
            );
        }
    }

    // Arbitrary-length totality 0..=256 (incl. non-UTF-8 descriptors).
    for len in 0..=256 {
        let mut buf = vec![0xFFu8; len];
        if len >= 8 {
            buf[..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        }
        if len >= 72 {
            buf[54..58].copy_from_slice(&[0, 0, 0, 0xFC]);
            buf[59..72].copy_from_slice(&[0xFF, 0xFE, 0x80, b'X', b'\n', 0, 0, 0, 0, 0, 0, 0, 0]);
        }
        let parsed = Edid::parse(&buf);
        if len < 128 {
            assert!(parsed.is_none(), "len={len} < 128 must return None");
        } else {
            assert!(parsed.is_some(), "len={len} >= 128 with valid header must parse");
        }
    }
}

/// P10: Exhaustive small-grid `(5..=50) x (3..=30)` across all 13 `multiframe::layout_zones`
/// exact pixel-for-pixel disjoint partition + `i32::MAX` overflow immunity.
#[test]
fn p10_exhaustive_multiframe_partition_and_overflow_immunity() {
    let assert_exact_partition = |layout: u8, wa: ScreenRect| {
        let zones = layout_zones(layout, wa);
        assert!(!zones.is_empty(), "layout {layout} produced 0 zones for {wa:?}");
        let wa_x2 = i64::from(wa.x) + i64::from(wa.width);
        let wa_y2 = i64::from(wa.y) + i64::from(wa.height);
        let mut area_sum = 0i64;

        for (i, z) in zones.iter().enumerate() {
            assert!(z.width >= 1 && z.height >= 1, "non-positive zone {z:?} in layout {layout}");
            let zx1 = i64::from(z.x);
            let zy1 = i64::from(z.y);
            let zx2 = zx1 + i64::from(z.width);
            let zy2 = zy1 + i64::from(z.height);
            assert!(
                zx1 >= i64::from(wa.x) && zy1 >= i64::from(wa.y) && zx2 <= wa_x2 && zy2 <= wa_y2,
                "zone {z:?} escapes work area {wa:?} in layout {layout}"
            );
            area_sum += i64::from(z.width) * i64::from(z.height);

            for other in &zones[i + 1..] {
                let ox1 = i64::from(other.x);
                let oy1 = i64::from(other.y);
                let ox2 = ox1 + i64::from(other.width);
                let oy2 = oy1 + i64::from(other.height);
                let disjoint = zx2 <= ox1 || ox2 <= zx1 || zy2 <= oy1 || oy2 <= zy1;
                assert!(
                    disjoint,
                    "overlapping zones {z:?} and {other:?} in layout {layout} for {wa:?}"
                );
            }
        }
        assert_eq!(
            area_sum,
            i64::from(wa.width) * i64::from(wa.height),
            "area sum mismatch in layout {layout} for {wa:?}"
        );
    };

    // Exhaustive small grid (5..=50) x (3..=30) across all 13 layouts + fallback 0/255.
    for w in 5..=50 {
        for h in 3..=30 {
            let wa = ScreenRect { x: -1920, y: 120, width: w, height: h };
            for layout in 1..=13 {
                assert_exact_partition(layout, wa);
                assert!(!layout_name(layout).is_empty());
            }
            assert_exact_partition(0, wa);
            assert_exact_partition(255, wa);
        }
    }

    // Standard & ultrawide resolutions (16:9, 21:9, 32:9).
    for (w, h) in [(1920, 1080), (2560, 1440), (3440, 1440), (5120, 1440), (3840, 2160)] {
        let wa = ScreenRect { x: 0, y: 0, width: w, height: h };
        for layout in 1..=13 {
            assert_exact_partition(layout, wa);
        }
    }

    // Degenerate tiny / negative dimensions & i32::MAX overflow immunity.
    let extreme_rects = [
        ScreenRect { x: 0, y: 0, width: 0, height: 0 },
        ScreenRect { x: 0, y: 0, width: 4, height: 2 },
        ScreenRect { x: -50, y: -50, width: -10, height: -10 },
        ScreenRect { x: 0, y: 0, width: i32::MAX, height: i32::MAX },
        ScreenRect { x: i32::MAX - 10, y: i32::MAX - 10, width: i32::MAX, height: i32::MAX },
        ScreenRect { x: i32::MIN, y: i32::MIN, width: i32::MAX, height: i32::MAX },
    ];
    for wa in extreme_rects {
        for layout in 0..=14 {
            let zones = layout_zones(layout, wa);
            assert!(!zones.is_empty());
            for z in zones {
                assert!(z.width >= 1 && z.height >= 1);
            }
        }
    }
}

/// P11: Exhaustive 1,440-minute-of-day `schedule::active_entry` cyclic-predecessor optimality
/// + `LightBarScheduleSlot::contains_minute` boundary proof.
#[test]
fn p11_exhaustive_1440_minute_schedule_and_lightbar_slot() {
    let mk = |id: &str, h: u8, m: u8, enabled: bool| ScheduleEntry {
        id: id.into(),
        name: id.into(),
        hour: h,
        minute: m,
        target_brightness: Some(50),
        target_profile: None,
        enabled,
    };

    let schedules = [
        // Canonical multi-entry with disabled entries.
        ScheduleConfig {
            enabled: true,
            target_monitor: None,
            entries: vec![
                mk("night", 22, 45, true),
                mk("morning", 7, 30, true),
                mk("disabled", 15, 0, false),
                mk("noon", 12, 0, true),
                mk("evening", 18, 15, true),
            ],
        },
        // Midnight-wrap single late entry.
        ScheduleConfig {
            enabled: true,
            target_monitor: None,
            entries: vec![mk("late", 23, 59, true)],
        },
        // Exact midnight + 23:59 boundaries.
        ScheduleConfig {
            enabled: true,
            target_monitor: None,
            entries: vec![mk("midnight", 0, 0, true), mk("before_midnight", 23, 59, true)],
        },
        // Late-only wrap.
        ScheduleConfig {
            enabled: true,
            target_monitor: None,
            entries: vec![mk("a", 21, 0, true), mk("b", 23, 30, true)],
        },
        // All disabled.
        ScheduleConfig {
            enabled: true,
            target_monitor: None,
            entries: vec![mk("off", 9, 0, false)],
        },
        // Master disabled.
        ScheduleConfig {
            enabled: false,
            target_monitor: None,
            entries: vec![mk("on", 9, 0, true)],
        },
    ];

    for cfg in &schedules {
        for minute_of_day in 0u16..1440 {
            let h = (minute_of_day / 60) as u8;
            let m = (minute_of_day % 60) as u8;
            let got = active_entry(cfg, h, m).map(|e| e.id.as_str());

            // Mathematical cyclic-predecessor oracle: minimize backward distance mod 1440.
            let oracle = if !cfg.enabled {
                None
            } else {
                cfg.entries
                    .iter()
                    .filter(|e| e.enabled)
                    .min_by_key(|e| (minute_of_day + 1440 - e.minutes_of_day()) % 1440)
                    .map(|e| e.id.as_str())
            };
            assert_eq!(got, oracle, "cyclic-predecessor mismatch at {h:02}:{m:02}");
        }
    }

    // LightBarScheduleSlot::contains_minute boundary proof across 0..=1500.
    let day = LightBarScheduleSlot {
        start_hour: 8,
        start_min: 0,
        end_hour: 17,
        end_min: 30,
        preset_name: "Day".into(),
        enabled: true,
    };
    let night = LightBarScheduleSlot {
        start_hour: 17,
        start_min: 30,
        end_hour: 8,
        end_min: 0,
        preset_name: "Night".into(),
        enabled: true,
    };
    let empty = LightBarScheduleSlot {
        start_hour: 12,
        start_min: 0,
        end_hour: 12,
        end_min: 0,
        preset_name: "Empty".into(),
        enabled: true,
    };
    let clamped = LightBarScheduleSlot {
        start_hour: 25,
        start_min: 99,
        end_hour: 0,
        end_min: 10,
        preset_name: "Clamped".into(),
        enabled: true,
    };

    let mut day_count = 0usize;
    let mut night_count = 0usize;
    for m in 0u16..=1500 {
        assert!(!empty.contains_minute(m));
        if m >= 1440 {
            assert!(!day.contains_minute(m), "m={m} >= 1440 must be false");
            assert!(!night.contains_minute(m), "m={m} >= 1440 must be false");
            assert!(!clamped.contains_minute(m), "m={m} >= 1440 must be false");
        } else {
            let in_day = day.contains_minute(m);
            let in_night = night.contains_minute(m);
            assert_eq!(in_day, (480..1050).contains(&m));
            assert_eq!(in_night, !(480..1050).contains(&m));
            assert_ne!(in_day, in_night, "complementary slots must partition minute {m}");
            day_count += usize::from(in_day);
            night_count += usize::from(in_night);
        }
    }
    assert_eq!(day_count, 570);
    assert_eq!(night_count, 870);
    assert_eq!(day_count + night_count, 1440);
    assert!(clamped.contains_minute(23 * 60 + 59));
    assert!(clamped.contains_minute(0));
    assert!(!clamped.contains_minute(10));
}

/// P12: `updater::sha256_hex` NIST FIPS 180-4 vectors + exhaustive 30-version lattice strict weak order.
#[test]
fn p12_sha256_nist_fips_180_4_and_semver_strict_weak_order() {
    // Classic NIST FIPS 180-4 vectors.
    let classic = [
        (b"".as_slice(), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
        (b"abc".as_slice(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".as_slice(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu".as_slice(),
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
        ),
    ];
    for (input, expected) in classic {
        assert_eq!(sha256_hex(input), expected);
    }

    // Exact padding-boundary & million-byte vectors (`'a' * n`).
    let boundary_vectors = [
        (0usize, "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"),
        (3, "9834876dcfb05cb167a5c24953eba58c4ac89b1adf57f28f2f9d09af107ee8f0"),
        (55, "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318"),
        (56, "b35439a4ac6f0948b6d6f9e3c6af0f5f590ce20f1bde7090ef7970686ec6738a"),
        (63, "7d3e74a05d7db15bce4ad9ec0658ea98e3f06eeecf16b4c6fff2da457ddc2f34"),
        (64, "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb"),
        (112, "f54353008a2553262ecdc4a34749563ba0950e8b0fc8652780b0a614b99683c1"),
        (128, "6836cf13bac400e9105071cd6af47084dfacad4e5e302c94bfed24e013afb73e"),
        (1_000_000, "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"),
    ];
    for (len, expected) in boundary_vectors {
        let data = vec![b'a'; len];
        assert_eq!(sha256_hex(&data), expected, "oneshot mismatch at len={len}");

        // Verify streaming Sha256 matches across awkward chunk boundaries.
        let step = if len <= 128 { 7 } else { 4093 };
        let mut hasher = Sha256::new();
        for chunk in data.chunks(step) {
            hasher.update(chunk);
        }
        assert_eq!(hasher.finalize_hex(), expected, "streaming mismatch at len={len}");
    }

    // Exhaustive 30-version lattice strict weak order proof for `is_newer`.
    let versions: [&str; 30] = [
        "0.0.1",
        "0.1.0-alpha",
        "0.1.0-alpha.1",
        "0.1.0-alpha.beta",
        "0.1.0-beta",
        "0.1.0-beta.2",
        "0.1.0-beta.11",
        "0.1.0-rc.1",
        "0.1.0",
        "v0.1.0",
        "0.1",
        "0.1.0+build.1",
        "0.1.1",
        "0.2.0",
        "0.3.3",
        "0.3.4-rc.1",
        "0.3.4",
        "V0.3.4+git.abc",
        "0.3.5",
        "0.10.0",
        "1.0.0-0",
        "1.0.0-1",
        "1.0.0-10",
        "1.0.0-a",
        "1.0.0-a.1",
        "1.0.0-a.b",
        "1.0.0-b",
        "1.0.0",
        "1.0.1",
        "2.0.0",
    ];

    // Irreflexivity & asymmetry across all 900 pairs.
    for &a in &versions {
        assert!(!is_newer(a, a), "irreflexivity violated for {a}");
        for &b in &versions {
            if is_newer(a, b) {
                assert!(!is_newer(b, a), "asymmetry violated for ({a}, {b})");
            }
        }
    }
    // Transitivity & transitivity of equivalence across all 27,000 triples.
    let eq = |x: &str, y: &str| !is_newer(x, y) && !is_newer(y, x);
    for &a in &versions {
        for &b in &versions {
            for &c in &versions {
                if is_newer(a, b) && is_newer(b, c) {
                    assert!(is_newer(a, c), "transitivity violated for ({a}, {b}, {c})");
                }
                if eq(a, b) && eq(b, c) {
                    assert!(eq(a, c), "incomparability transitivity violated for ({a}, {b}, {c})");
                }
            }
        }
    }
}

/// P13: Exhaustive check of all 6 built-in `caps::fallback` strings + `step_to_nits` monotonicity.
#[test]
fn p13_exhaustive_fallback_caps_and_step_to_nits() {
    let models_with_fallback = [
        "PG49WCD",
        "PG34WCDM",
        "PG32UCDM",
        "XG27ACDNG",
        "PA279CV",  // ProArt with V
        "PA32UCDM", // ProArt without V
    ];
    let mut distinct_strings = HashSet::new();
    for model in models_with_fallback {
        let raw = fallback(model).unwrap_or_else(|| panic!("missing fallback for {model}"));
        assert_eq!(fallback(&model.to_ascii_lowercase()), Some(raw));
        distinct_strings.insert(raw);

        let caps = Capabilities::parse(raw);
        assert_eq!(caps.raw, raw);
        assert!(caps.len() >= 30, "{model} fallback parsed too few VCPs: {}", caps.len());
        for core in [0x10u8, 0x12, 0x14, 0x60, 0xFD, 0xFF] {
            assert!(caps.has(core), "{model} fallback missing core VCP 0x{core:02X}");
        }
        let fd_vals = caps.values(0xFD).unwrap();
        assert_eq!(fd_vals.len(), 1, "{model} fallback 0xFD should have 1 mask");
        assert_ne!(fd_vals[0], 0);
    }
    assert_eq!(distinct_strings.len(), 6, "expected 6 distinct built-in fallback strings");

    for no_fb in ["XG27ACDMS", "VG27AQL1A", "Dell", ""] {
        assert!(fallback(no_fb).is_none(), "unexpected fallback for {no_fb:?}");
    }

    // `step_to_nits` monotonicity & "Max" reachability.
    let configs = [
        (10u16, 350u16, 350u16),
        (10, 350, 100),
        (50, 50, 100),
        (100, 50, 200), // inverted div_nits < min_nits
        (0, 400, 400),
        (0, 100, 0),    // max_step == 0
    ];
    for (min_nits, div_nits, max_step) in configs {
        let limit = if max_step == 0 { 150 } else { max_step };
        let mut prev_val = 0u64;
        for step in 0..limit {
            let label = step_to_nits(step, max_step, min_nits, div_nits);
            let num: u64 = label
                .strip_suffix(" nits")
                .unwrap_or_else(|| panic!("expected '<n> nits', got {label:?}"))
                .parse()
                .expect("numeric nits");
            assert!(
                num >= prev_val,
                "non-monotonic nits at step={step} ({min_nits},{div_nits},{max_step}): {num} < {prev_val}"
            );
            prev_val = num;
        }
        if max_step > 0 {
            assert_eq!(step_to_nits(max_step, max_step, min_nits, div_nits), "Max");
            assert_eq!(step_to_nits(max_step.saturating_add(5), max_step, min_nits, div_nits), "Max");
        }
    }
    // Extreme u16 bounds never overflow.
    assert_eq!(step_to_nits(u16::MAX, u16::MAX, u16::MAX, u16::MAX), "Max");
    assert!(step_to_nits(u16::MAX, 0, u16::MAX, 0).ends_with(" nits"));
}

/// P14: Exhaustive check of all 21 `HotkeyAction::ALL`, `default_bindings()` uniqueness,
/// zero conflicts, and `PageUp`/`PageDown` normalization.
#[test]
fn p14_exhaustive_hotkeys_21_actions_and_normalization() {
    assert_eq!(HotkeyAction::ALL.len(), 21);
    let mut actions = HashSet::new();
    let mut labels = HashSet::new();
    for action in HotkeyAction::ALL {
        assert!(actions.insert(action), "duplicate action in ALL: {action:?}");
        let lbl = action.label();
        assert!(!lbl.is_empty());
        assert!(labels.insert(lbl), "duplicate label {lbl:?}");
    }

    let defaults = default_bindings();
    assert_eq!(defaults.len(), 21);
    let mut covered = HashSet::new();
    for b in &defaults {
        assert!(covered.insert(b.action), "duplicate default binding {:?}", b.action);
        assert!(b.combo.is_valid(), "invalid default combo for {:?}", b.action);
        assert_ne!(b.combo.format_label(), "Unassigned");
        assert_eq!(
            b.combo.key,
            normalize_key(&b.combo.key),
            "default key {:?} not normalized",
            b.combo.key
        );
    }
    assert_eq!(covered, actions);

    // Even with ALL 21 default bindings enabled simultaneously, zero conflicts exist.
    let mut all_enabled = HotkeyConfig::default();
    for b in &mut all_enabled.bindings {
        b.enabled = true;
    }
    for b in &all_enabled.bindings {
        assert_eq!(
            all_enabled.find_conflict(b.action, &b.combo),
            None,
            "default hotkey conflict on {:?} ({})",
            b.action,
            b.combo.format_label()
        );
    }

    // PageUp / PageDown & alias normalization + idempotence.
    for (raw, expected) in [
        ("pageup", "PageUp"),
        ("PageUp", "PageUp"),
        ("PAGEUP", "PageUp"),
        ("prior", "PageUp"),
        ("Prior", "PageUp"),
        ("pagedown", "PageDown"),
        ("PageDown", "PageDown"),
        ("PAGEDOWN", "PageDown"),
        ("next", "PageDown"),
        ("Next", "PageDown"),
        ("arrowup", "Up"),
        ("arrowdown", "Down"),
        ("arrowleft", "Left"),
        ("arrowright", "Right"),
        ("return", "Enter"),
        ("back", "Backspace"),
        ("f12", "F12"),
        ("a", "A"),
    ] {
        let norm = normalize_key(raw);
        assert_eq!(norm, expected, "normalize_key({raw:?})");
        assert_eq!(normalize_key(&norm), norm, "normalize_key not idempotent for {raw:?}");
    }
    assert_eq!(KeyCombo::new(true, true, false, "prior").format_label(), "Ctrl+Alt+PageUp");
    assert_eq!(KeyCombo::new(true, true, false, "next").format_label(), "Ctrl+Alt+PageDown");
}

/// P15: `http::parse_url` RFC 3986 IPv6/empty-host/port-0/query-in-host/CRLF/origin allowlist proof.
#[test]
fn p15_http_parse_url_rfc3986_and_headers_security() {
    // Valid IPv6, IPv4, host, query, fragment handling.
    let v6 = parse_url("https://[::1]:8443/v1?x=1#sec").unwrap();
    assert_eq!((v6.https, v6.host.as_str(), v6.port, v6.path.as_str()), (true, "::1", 8443, "/v1?x=1"));

    let v6_def = parse_url("http://[2001:db8::1]/").unwrap();
    assert_eq!((v6_def.https, v6_def.host.as_str(), v6_def.port), (false, "2001:db8::1", 80));

    let q_in_host = parse_url("https://github.com?foo=bar#baz").unwrap();
    assert_eq!(q_in_host.host, "github.com");
    assert_eq!(q_in_host.path, "/?foo=bar");

    let frag_in_host = parse_url("https://github.com#frag").unwrap();
    assert_eq!(frag_in_host.host, "github.com");
    assert_eq!(frag_in_host.path, "/");

    // Malformed / injection URLs must all be rejected.
    let bad_urls = [
        "",
        "ftp://github.com/a",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "//github.com/a",
        "https://",
        "https:///",
        "https://:443/",
        "https://?a=1",
        "https://#frag",
        "https://[]/",
        "https://[::1]:0/",
        "https://example.com:0/x",
        "https://example.com:65536/x",
        "https://example.com:+443/x",
        "https://example.com:-443/x",
        "https://example.com:/x",
        "https://github.com@evil.com/x",
        "https://user:pass@github.com/x",
        "https://[::1/a",
        "https://::1]/a",
        "https://[::1]evil/a",
        "https://[bad!]/a",
        "https://example.com/a b",
        "https://example.com/\r\nX-Inject: 1",
        "https://example.com/\nX-Inject: 1",
        "https://example.com/\0null",
        "https://example.com/\tpath",
        "https://example.com/\u{00A0}nb",
    ];
    for bad in bad_urls {
        assert!(parse_url(bad).is_err(), "parse_url must reject {bad:?}");
    }

    // CRLF / NUL header injection rejection.
    assert!(validate_headers(&[("Accept", "application/json")]).is_ok());
    for bad_hdr in [
        ("", "v"),
        ("Bad:Name", "v"),
        ("Bad Name", "v"),
        ("Key\r\n", "v"),
        ("Key", "val\r\nEvil: 1"),
        ("Key", "val\nEvil: 1"),
        ("Key", "val\0"),
    ] {
        assert!(validate_headers(&[bad_hdr]).is_err(), "validate_headers must reject {bad_hdr:?}");
    }

    // Trusted update origin allowlist (production `is_allowed_release_url`: HTTPS port 443 + GitHub hosts).
    assert!(is_allowed_release_url("https://github.com/KharalDipendra/AsusDisplay/releases/download/v0.3.4/a.zip"));
    assert!(is_allowed_release_url("https://objects.githubusercontent.com/asset"));
    assert!(is_allowed_release_url("https://release-assets.githubusercontent.com/asset"));
    assert!(!is_allowed_release_url("http://github.com/a.zip"));
    assert!(!is_allowed_release_url("https://github.com:8443/a.zip"));
    assert!(!is_allowed_release_url("https://evil-github.com/a.zip"));
    assert!(!is_allowed_release_url("https://github.com.evil.com/a.zip"));
    assert!(!is_allowed_release_url("https://github.com@evil.com/a.zip"));
}

/// P16: `color_report` NaN/XSS immunity & SVG bar overflow algebraic bound (`forall n in 1..=200`).
#[test]
fn p16_color_report_nan_xss_and_svg_bar_overflow_bound() {
    // 1. NaN / Inf immunity in gamut math & JSON parsing.
    let nan_tri = [(f64::NAN, 0.3), (0.3, f64::INFINITY), (0.15, f64::NEG_INFINITY)];
    let ratio = gamut_coverage_ratio(&SRGB_PRIMARIES, &nan_tri);
    assert!(ratio.is_finite() && (0.0..=1.0).contains(&ratio), "non-finite ratio: {ratio}");

    let nasty_json = r#"[{
        "model": "<script>alert(1)</script>",
        "ssn_color_calibration": "S\"&'<>1",
        "color_meter_model": null,
        "start_time": "2026-01-01<img src=x>",
        "sdr_gamma": "NaN",
        "srgb_calibrated_gamma": "inf",
        "srgb_cct": "NaN,inf,-5,6500",
        "srgb_delta_e": "NaN,inf,-inf,0.5,1.2",
        "srgb_color_11_x": "NaN", "srgb_color_11_y": 0.21, "srgb_color_11_z": 0.02,
        "srgb_color_15_x": 0.35, "srgb_color_15_y": 0.71, "srgb_color_15_z": 0.12,
        "srgb_color_19_x": 0.18, "srgb_color_19_y": 0.07, "srgb_color_19_z": 0.95
    }]"#;
    let parsed = parse_report_json(nasty_json).expect("must handle NaN/null gracefully");
    assert_eq!(parsed.color_meter, "", "JSON null must become empty string");
    assert!(parsed.srgb_gamma.is_finite() && parsed.sdr_gamma.is_finite());
    assert!(parsed.srgb_coverage_pct.is_finite());
    assert!(parsed.delta_e_avg.is_finite() && parsed.delta_e_max.is_finite());
    assert!(parsed.delta_e_values.iter().all(|v| v.is_finite()));

    // 2. XSS escaping & NaN-free HTML output even when struct has NaN directly.
    let mut xss_report = parsed;
    xss_report.srgb_gamma = f64::NAN;
    xss_report.delta_e_avg = f64::INFINITY;
    xss_report.delta_e_values = vec![f64::NAN, f64::INFINITY, -1.0, 2.5];
    let html = render_html_report(&xss_report);
    assert!(!html.contains("<script>"), "unescaped <script> XSS in HTML");
    assert!(!html.contains("<img src=x>"), "unescaped <img> XSS in HTML");
    assert!(html.contains("&lt;script&gt;"), "expected HTML-escaped model");
    assert!(!html.contains("NaN"), "HTML must never contain NaN");
    assert!(!html.contains("inf"), "HTML must never contain inf");

    // 3. Algebraic SVG bar overflow bound: forall n in 1..=200, every <rect> fits x + width <= 560.0!
    fn extract_attr(tag: &str, name: &str) -> f64 {
        let needle = format!("{name}=\"");
        let start = tag.find(&needle).expect("missing SVG attr") + needle.len();
        let end = tag[start..].find('"').expect("unterminated attr") + start;
        tag[start..end].parse::<f64>().expect("numeric SVG attr")
    }

    for n in 1..=200usize {
        let report = FactoryColorReport {
            model: "PA32UCXR".into(),
            serial: "S0001".into(),
            date: "2026-01-01".into(),
            color_meter: "CA-410".into(),
            srgb_gamma: 2.2,
            sdr_gamma: 2.2,
            srgb_cct: 6500,
            srgb_coverage_pct: 99.8,
            srgb_primaries: SRGB_PRIMARIES,
            delta_e_values: (0..n).map(|i| (i % 5) as f64 * 0.9 + 0.2).collect(),
            delta_e_avg: 1.0,
            delta_e_max: 3.8,
            gray_cct: vec![6500],
            gamut_pass: true,
            cct_pass: true,
            gamma_pass: true,
        };
        let doc = render_html_report(&report);
        let mut rect_count = 0usize;
        for chunk in doc.split("<rect ").skip(1) {
            let tag = chunk.split("/>").next().unwrap_or(chunk);
            let x = extract_attr(tag, "x");
            let y = extract_attr(tag, "y");
            let w = extract_attr(tag, "width");
            let h = extract_attr(tag, "height");
            assert!(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite());
            assert!(w > 0.0, "zero/negative bar width at n={n}: {tag}");
            assert!(x >= 20.0 - 0.05, "bar starts left of margin at n={n}: x={x}");
            assert!(
                x + w <= 560.0 + 1e-6,
                "SVG bar overflow at n={n}: x={x} + w={w} = {} > 560.0",
                x + w
            );
            assert!(y >= 19.9 && y + h <= 160.1, "bar y out of chart bounds at n={n}");
            rect_count += 1;
        }
        assert_eq!(rect_count, n, "expected exactly {n} bars, got {rect_count}");
    }
}

/// P17: Exhaustive 65,536-state `format_usage_time` & `usage_time_unit` invariant proof.
#[test]
fn p17_exhaustive_usage_time_formatting() {
    assert_eq!(usage_time_unit("PA32QCV"), UsageTimeUnit::Minutes);
    assert_eq!(usage_time_unit(" pa32qcv "), UsageTimeUnit::Minutes);
    for m in ["XG27ACDMS", "VG27AQL1A", "PA32UCXR", "PA27JCV", ""] {
        assert_eq!(usage_time_unit(m), UsageTimeUnit::Hours);
    }

    assert_eq!(format_usage_time(0, UsageTimeUnit::Hours), "0 hours");
    assert_eq!(format_usage_time(1, UsageTimeUnit::Hours), "1 hour");
    assert_eq!(format_usage_time(2075, UsageTimeUnit::Hours), "2075 hours");
    assert_eq!(format_usage_time(0, UsageTimeUnit::Minutes), "0 min");
    assert_eq!(format_usage_time(59, UsageTimeUnit::Minutes), "59 min");
    assert_eq!(format_usage_time(60, UsageTimeUnit::Minutes), "1 hour");
    assert_eq!(format_usage_time(120, UsageTimeUnit::Minutes), "2 hours");
    assert_eq!(format_usage_time(4736, UsageTimeUnit::Minutes), "78h 56m");

    for raw in 0u16..=u16::MAX {
        let h_txt = format_usage_time(raw, UsageTimeUnit::Hours);
        assert!(h_txt.ends_with("hour") || h_txt.ends_with("hours"));
        assert!(!h_txt.contains("hours hours"));

        let m_txt = format_usage_time(raw, UsageTimeUnit::Minutes);
        let (h, m) = (raw / 60, raw % 60);
        let parsed_total: u16 = if let Some(s) = m_txt.strip_suffix(" min") {
            let mv: u16 = s.parse().expect("valid min");
            assert_eq!((h, mv), (0, m));
            mv
        } else if let Some(s) = m_txt.strip_suffix(" hour").or_else(|| m_txt.strip_suffix(" hours")) {
            let hv: u16 = s.parse().expect("valid hours");
            assert_eq!((hv, m), (h, 0));
            hv * 60
        } else {
            let (hs, ms) = m_txt.split_once("h ").and_then(|(a, b)| Some((a, b.strip_suffix('m')?))).expect("valid Xh Ym");
            let (hv, mv): (u16, u16) = (hs.parse().expect("h"), ms.parse().expect("m"));
            assert!(hv > 0 && mv > 0 && mv < 60);
            hv * 60 + mv
        };
        assert_eq!(parsed_total, raw, "lossy usage-time formatting for {raw} -> {m_txt}");
    }
}
