//! ASUS DDC/CI feature catalog using static `Cow<'static, ...>` tables (0 alloc for choices).

use std::borrow::Cow;
use serde::Serialize;

macro_rules! vcp_consts { ($($name:ident = $val:expr),* $(,)?) => { $(pub const $name: u8 = $val;)* }; }
vcp_consts!(
    BRIGHTNESS = 0x10, CONTRAST = 0x12, COLOR_TEMP = 0x14, RED_GAIN = 0x16, GREEN_GAIN = 0x18,
    BLUE_GAIN = 0x1A, INPUT_SOURCE = 0x60, VOLUME = 0x62, GAMMA = 0x72, MCU_FIRMWARE = 0x79,
    SHARPNESS = 0x87, SATURATION = 0x8A, HUE = 0x90, ORIENTATION = 0xAA, USAGE_HOURS = 0xC0,
    OSD_LANGUAGE = 0xCC, BATTERY = 0xD5, POWER_MODE = 0xD6, PD_IN = 0xD8, PD_OUT = 0xD9,
    MODE = 0xDC, HDR = 0xE2, PROART_PRESET = 0xE3, BLUE_LIGHT = 0xE6, OSD_OPERATE = 0xEB,
    RESET_MODE = 0xEC, VERSION = 0xEF, TABLE_VERSION = 0xEF, HDR_LEGACY = 0xF8, TOGGLES = 0xFD, FIRMWARE = 0xFF,
);

#[inline] fn contains_ascii_ci(h: &[u8], n: &[u8]) -> bool { !n.is_empty() && h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n)) }
#[inline] fn ascii_prefix2(s: &str) -> Option<[u8; 2]> { let b = s.trim().as_bytes(); (b.len() >= 2).then(|| [b[0].to_ascii_lowercase(), b[1].to_ascii_lowercase()]) }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ProductLine { Gaming, MainStream, Portable, ProArt, Unknown }
impl ProductLine {
    pub fn from_model(model: &str) -> ProductLine {
        let b = model.trim().as_bytes();
        if b.len() < 5 { return ProductLine::Unknown; }
        if contains_ascii_ci(b, b"_d") { return ProductLine::Gaming; }
        match [b[0].to_ascii_lowercase(), b[1].to_ascii_lowercase()] {
            [b'v', b'g'] | [b'p', b'g'] | [b'x', b'g'] => ProductLine::Gaming,
            [b'v', b'x' | b'p' | b'y' | b'z' | b'u' | b'a' | b't'] | [b'b', b'e'] => ProductLine::MainStream,
            [b'm', b'b' | b'q'] => ProductLine::Portable,
            [b'p', b'a' | b'q'] => ProductLine::ProArt,
            _ => ProductLine::Unknown,
        }
    }
}

pub fn is_oled(model: &str) -> bool {
    let b = model.trim().as_bytes();
    contains_ascii_ci(b, b"mq") || (matches!(ascii_prefix2(model), Some([b'v', b'g'] | [b'p', b'g'] | [b'x', b'g'])) && matches!(b.get(6).map(u8::to_ascii_lowercase), Some(b'd' | b'w')))
}
pub fn is_dock(model: &str) -> bool { contains_ascii_ci(model.trim().as_bytes(), b"_d") }
pub fn is_self_calibration(model: &str) -> bool { ["pa32dc", "pa24us", "pa32ucxr", "pa32uce", "pa27ucge"].iter().any(|&t| model.trim().eq_ignore_ascii_case(t)) }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UsageTimeUnit { Hours, Minutes }

pub fn usage_time_unit(model: &str) -> UsageTimeUnit {
    if ["pa32qcv"].iter().any(|&t| model.trim().eq_ignore_ascii_case(t)) { UsageTimeUnit::Minutes } else { UsageTimeUnit::Hours }
}

pub fn format_usage_time(raw: u16, unit: UsageTimeUnit) -> String {
    match unit {
        UsageTimeUnit::Hours => if raw == 1 { "1 hour".into() } else { format!("{raw} hours") },
        UsageTimeUnit::Minutes => match (raw / 60, raw % 60) {
            (0, m) => format!("{m} min"),
            (1, 0) => "1 hour".into(),
            (h, 0) => format!("{h} hours"),
            (h, m) => format!("{h}h {m}m"),
        },
    }
}
pub fn is_asus_vendor(c: u16) -> bool {
    matches!(c, 0x1A | 0x55..=0x58 | 0x66..=0x69 | 0x77..=0x7A | 0x88..=0x8B | 0x99..=0x9C | 0xA0..=0xA3 | 0xB1..=0xB4 | 0xC2..=0xC5 | 0xD3..=0xD6 | 0xE4..=0xE7 | 0xF5..=0xF8)
}
pub fn is_private(code: u8) -> bool { code == MODE || (0xE0..=0xFD).contains(&code) }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind { Continuous, Enum, Toggle, Action, Info }
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Table { Any, New, Legacy }

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Choice { pub raw: u16, pub name: Cow<'static, str>, pub label: Cow<'static, str> }
impl Choice { pub const fn borrowed(raw: u16, name: &'static str, label: &'static str) -> Self { Self { raw, name: Cow::Borrowed(name), label: Cow::Borrowed(label) } } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Feature {
    pub key: &'static str, pub label: &'static str, pub code: u8, pub kind: Kind, pub group: &'static str,
    pub choices: Cow<'static, [Choice]>,
    #[serde(skip)] pub mask: u16, #[serde(skip)] pub bit: u16, #[serde(skip)] pub table: Table, #[serde(skip)] pub packed: bool,
    #[serde(skip)] pub need: &'static [u16], #[serde(skip)] pub avoid: &'static [u16], #[serde(skip)] pub hide_oled: bool,
    pub force: bool, pub note: Option<&'static str>,
}

impl Feature {
    fn new(key: &'static str, label: &'static str, code: u8, kind: Kind, group: &'static str) -> Self {
        Self { key, label, code, kind, group, choices: Cow::Borrowed(&[]), mask: 0xFFFF, bit: 0, table: Table::Any, packed: false, need: &[], avoid: &[], hide_oled: false, force: false, note: None }
    }
    fn slider(k: &'static str, l: &'static str, c: u8, g: &'static str) -> Self { Self::new(k, l, c, Kind::Continuous, g) }
    fn choose(k: &'static str, l: &'static str, c: u8, g: &'static str, ch: &'static [Choice]) -> Self { Self { choices: Cow::Borrowed(ch), ..Self::new(k, l, c, Kind::Enum, g) } }
    fn toggle(k: &'static str, l: &'static str, bit: u16, g: &'static str) -> Self { Self { bit, table: Table::New, ..Self::new(k, l, TOGGLES, Kind::Toggle, g) } }
    fn action(k: &'static str, l: &'static str, c: u8, g: &'static str, ch: &'static [Choice]) -> Self { Self { choices: Cow::Borrowed(ch), ..Self::new(k, l, c, Kind::Action, g) } }
    fn info(k: &'static str, l: &'static str, c: u8, g: &'static str) -> Self { Self::new(k, l, c, Kind::Info, g) }
    fn mask(self, mask: u16) -> Self { Self { mask, ..self } }
    fn only(self, table: Table) -> Self { Self { table, ..self } }
    fn forced(self, note: &'static str) -> Self { Self { force: true, note: Some(note), ..self } }
    fn note(self, note: &'static str) -> Self { Self { note: Some(note), ..self } }
    fn need(self, need: &'static [u16]) -> Self { Self { need, ..self } }
    fn avoid(self, avoid: &'static [u16]) -> Self { Self { avoid, ..self } }
    fn oled_hidden(self) -> Self { Self { hide_oled: true, ..self } }
    fn packed(self, mask: u16) -> Self { Self { packed: true, mask, ..self } }
    /// A toggle bit on a code other than the 0xFD OLED/gaming toggles.
    fn on_code(self, code: u8) -> Self { Self { code, ..self } }

    #[inline]
    pub fn group_rank(&self) -> usize {
        match self.group { "Picture" => 0, "Color" => 1, "HDR" => 2, "Gaming" => 3, "GamePlus" => 4, "OLED Care" => 5, "Spatial" => 6, "System" => 7, "PIP" => 8, "OSD" => 9, "Info" => 10, _ => 11 }
    }
    pub fn choice_for(&self, value: u16) -> Option<&Choice> {
        self.choices.iter().find(|c| c.raw & self.mask == value & self.mask)
            .or_else(|| (self.code == PROART_PRESET && self.key == "mode").then(|| self.choices.iter().find(|c| (c.raw >> 8) == (value >> 8))).flatten())
    }
    pub fn display_scale(&self, line: ProductLine, new_table: bool, max: u16) -> u16 {
        match (line, self.code) {
            (ProductLine::MainStream, 0x59 | 0x5A | 0x5B | 0x5D) | (ProductLine::ProArt, SHARPNESS) if max <= 10 => 10,
            (ProductLine::ProArt | ProductLine::MainStream, 0xE0) if max <= 5 => 20,
            (_, 0xE0) if !new_table && max <= 5 => 20,
            (ProductLine::ProArt, 0xF2) if max > 0 && max < 100 => 10,
            _ => 1,
        }
    }
}

macro_rules! choices { ($(($r:expr, $n:expr, $l:expr)),* $(,)?) => { &[$(Choice::borrowed($r, $n, $l)),*] }; }
macro_rules! packed_choices {
    ($lo:ident, $hi:ident, [$(($r:expr, $n:expr, $l:expr)),* $(,)?]) => {
        const $lo: &[Choice] = &[$(Choice::borrowed($r, $n, $l)),*];
        const $hi: &[Choice] = &[$(Choice::borrowed(($r) << 8, $n, $l)),*];
    };
}

const OFF_ON: &[Choice] = choices![(0, "off", "Off"), (1, "on", "On")];
/// MCCS 0x8D Audio Mute: 1 = muted, 2 = not muted.
const MUTE: &[Choice] = choices![(2, "off", "Off"), (1, "on", "On")];
/// ROG new-table System Setup switches, one bit each in 0xFC (probed on an XG27AQDMES, firmware 103).
const SYSTEM_SWITCHES: u8 = 0xFC;
const POWER_CHOICES: &[Choice] = choices![(1, "on", "On"), (4, "standby", "Standby"), (5, "off", "Off")];
const RESET_CHOICES: &[Choice] = choices![(1, "reset", "Reset to defaults")];
/// ROG new-table Display Color Space, the high byte of 0xDC; GameVisual mode is the low byte (probed on an XG27AQDMES).
const COLOR_SPACES: &[Choice] = choices![(0x0000, "wide-gamut", "Wide Gamut"), (0x0100, "srgb", "sRGB"), (0x0200, "dci-p3", "DCI-P3")];
const GAMMA_CHOICES: &[Choice] = choices![(0x5000, "1.8", "1.8"), (0x6400, "2.0", "2.0"), (0x7800, "2.2", "2.2"), (0x8C00, "2.4", "2.4"), (0x9600, "2.5", "2.5"), (0xA000, "2.6", "2.6")];
const CT_PROART: &[Choice] = choices![(0x04, "5000k", "5000K"), (0x0E, "5500k", "5500K"), (0x05, "6500k", "6500K"), (0x06, "7500k", "7500K"), (0x08, "9300k", "9300K"), (0x10, "12000k", "12000K"), (0x0F, "p3-theater", "P3-Theater"), (0x11, "m-model", "M Model")];
const CT_WARM: &[Choice] = choices![(0x05, "warm", "Warm"), (0x06, "normal", "Normal"), (0x08, "cool", "Cool"), (0x0B, "user", "User")];
const CT_GAMING: &[Choice] = choices![(0x03, "4000k", "4000K"), (0x04, "5000k", "5000K"), (0x05, "6500k", "6500K"), (0x06, "7500k", "7500K"), (0x07, "8200k", "8200K"), (0x08, "9300k", "9300K"), (0x09, "10000k", "10000K"), (0x0B, "user", "User"), (0x0E, "5500k", "5500K"), (0x0F, "6000k", "6000K"), (0x10, "7000k", "7000K"), (0x11, "8000k", "8000K")];
const PROART_PRESETS: &[Choice] = choices![
    (0x01FF, "native", "Native"), (0x05FF, "srgb", "sRGB"), (0x08FF, "adobe-rgb", "Adobe RGB"), (0x09FF, "bt2020", "BT.2020"), (0x0AFF, "dci-p3", "DCI-P3"), (0x0BFF, "dicom", "DICOM"),
    (0x0EFF, "rec709", "Rec.709"), (0x16FF, "user1", "User 1"), (0x17FF, "user2", "User 2"), (0x1EFF, "user3", "User 3"), (0x1FFF, "display-p3", "Display P3"), (0x20FF, "m-model-p3", "M Model P3"),
    (0x18FF, "dicom-0", "DICOM 0 cd/m²"), (0x19FF, "dicom-100", "DICOM 100 cd/m²"), (0x1AFF, "dicom-300", "DICOM 300 cd/m²"), (0x1BFF, "dicom-500", "DICOM 500 cd/m²"),
    (0x1CFF, "dicom-50", "DICOM 50 cd/m²"), (0x1DFF, "dicom-auto", "DICOM Auto"), (0x0F00, "hdr-pq-dci", "HDR PQ DCI Optimized"), (0x0F01, "hdr-pq-dci-clip", "HDR PQ DCI Clip"),
    (0x0F02, "hdr-pq-dci-basic", "HDR PQ DCI Basic"), (0x1000, "hdr-pq-bt2020", "HDR PQ BT.2020 Optimized"), (0x1001, "hdr-pq-bt2020-clip", "HDR PQ BT.2020 Clip"),
    (0x1002, "hdr-pq-bt2020-basic", "HDR PQ BT.2020 Basic"), (0x1400, "hdr-pq", "HDR PQ Optimized"), (0x1401, "hdr-pq-clip", "HDR PQ Clip"), (0x1402, "hdr-pq-basic", "HDR PQ Basic"),
    (0x1303, "dolby-dark", "Dolby Vision Dark"), (0x1304, "dolby-bright", "Dolby Vision Bright"), (0x11FF, "hdr-hlg-bt2100", "HDR HLG BT.2100"), (0x12FF, "hdr-hlg-dci", "HDR HLG DCI"),
];
const HDR_MODES: &[Choice] = choices![
    (0x0000, "off", "Off / no HDR signal"), (0x0101, "cinema", "Cinema HDR"), (0x0102, "gaming", "Gaming HDR"), (0x0103, "console", "Console HDR"), (0x0104, "hdr400", "DisplayHDR 400 True Black"),
    (0x0108, "hdr500", "DisplayHDR 500 True Black"), (0x0205, "dolby-bright", "Dolby Vision Bright"), (0x0206, "dolby-dark", "Dolby Vision Dark"), (0x0207, "dolby-gaming", "Dolby Vision Gaming"), (0x0208, "dolby-software", "Dolby Vision Software"),
];
const LANGUAGES: &[Choice] = choices![
    (1, "zh-tw", "Chinese (traditional)"), (2, "en", "English"), (3, "fr", "French"), (4, "de", "German"), (5, "it", "Italian"), (6, "ja", "Japanese"), (7, "ko", "Korean"),
    (8, "pt-pt", "Portuguese (Portugal)"), (9, "ru", "Russian"), (10, "es", "Spanish"), (11, "sv", "Swedish"), (12, "tr", "Turkish"), (13, "zh-cn", "Chinese (simplified)"), (14, "pt-br", "Portuguese (Brazil)"),
    (15, "ar", "Arabic"), (16, "bg", "Bulgarian"), (17, "hr", "Croatian"), (18, "cs", "Czech"), (19, "da", "Danish"), (20, "nl", "Dutch"), (21, "et", "Estonian"), (22, "fi", "Finnish"),
    (23, "el", "Greek"), (24, "he", "Hebrew"), (25, "hi", "Hindi"), (26, "hu", "Hungarian"), (27, "lv", "Latvian"), (28, "lt", "Lithuanian"), (29, "no", "Norwegian"), (30, "pl", "Polish"),
    (31, "ro", "Romanian"), (32, "sr", "Serbian"), (33, "sk", "Slovak"), (34, "sl", "Slovenian"), (35, "th", "Thai"), (36, "uk", "Ukrainian"), (37, "vi", "Vietnamese"), (38, "fa", "Persian"), (39, "id", "Indonesian"),
];
packed_choices!(INPUTS_LO, INPUTS_HI, [
    (0x01, "vga1", "VGA 1"), (0x02, "vga2", "VGA 2"), (0x03, "dvi1", "DVI 1"), (0x04, "dvi2", "DVI 2"), (0x05, "comp1", "Composite 1"), (0x06, "comp2", "Composite 2"),
    (0x07, "svideo1", "S-Video 1"), (0x08, "svideo2", "S-Video 2"), (0x09, "tuner1", "Tuner 1"), (0x0A, "tuner2", "Tuner 2"), (0x0B, "tuner3", "Tuner 3"),
    (0x0C, "comp-video1", "Component 1"), (0x0D, "comp-video2", "Component 2"), (0x0E, "comp-video3", "Component 3"), (0x0F, "dp1", "DisplayPort 1"), (0x10, "dp2", "DisplayPort 2"),
    (0x11, "hdmi1", "HDMI 1"), (0x12, "hdmi2", "HDMI 2"), (0x13, "hdmi3", "HDMI 3"), (0x14, "hdmi4", "HDMI 4"), (0x15, "tb1", "Thunderbolt 1"), (0x16, "tb2", "Thunderbolt 2"),
    (0x17, "tb3", "Thunderbolt 3"), (0x18, "tb4", "Thunderbolt 4"), (0x1A, "usbc1", "USB-C 1"), (0x1B, "usbc2", "USB-C 2"), (0x1C, "usbc3", "USB-C 3"), (0x1D, "usbc4", "USB-C 4"), (0x1E, "sdi1", "SDI 1"), (0x1F, "sdi2", "SDI 2"),
]);
packed_choices!(GAMING_MODES_LO, GAMING_MODES_HI, [(1, "cinema", "Cinema"), (2, "scenery", "Scenery"), (3, "srgb", "sRGB"), (4, "user", "User"), (5, "racing", "Racing"), (6, "rts", "RTS/RPG"), (7, "fps", "FPS"), (8, "moba", "MOBA"), (9, "night-vision", "Night Vision"), (10, "srgb-cal", "sRGB Cal")]);
packed_choices!(PORTABLE_MODES_LO, PORTABLE_MODES_HI, [(1, "theater", "Theater"), (2, "scenery", "Scenery"), (3, "srgb", "sRGB"), (4, "standard", "Standard"), (5, "game", "Game"), (6, "night", "Night View"), (7, "reading", "Reading"), (8, "darkroom", "Darkroom"), (9, "user", "User")]);
packed_choices!(SPLENDID_MODES_LO, SPLENDID_MODES_HI, [(1, "theater", "Theater"), (2, "scenery", "Scenery"), (3, "srgb", "sRGB"), (4, "standard", "Standard"), (5, "game", "Game"), (6, "night", "Night View"), (7, "reading", "Reading"), (8, "darkroom", "Darkroom"), (9, "night-vision", "Night Vision")]);
packed_choices!(SHORTCUTS_GAMING_LO, SHORTCUTS_GAMING_HI, [
    (0, "none", "None"), (1, "gameplus", "GamePlus"), (2, "gamevisual", "GameVisual"), (3, "brightness", "Brightness"), (4, "mute", "Mute"), (5, "shadow-boost", "Shadow Boost"),
    (6, "contrast", "Contrast"), (7, "input", "Input"), (8, "hdr", "HDR"), (9, "blue-light", "Blue Light Filter"), (10, "color-temp", "Color Temp"), (11, "volume", "Volume"),
    (12, "kvm", "KVM"), (13, "smart-kvm", "Smart KVM"), (14, "frame-boost", "Frame-rate Boost"), (15, "pixel-cleaning", "Pixel Cleaning"), (16, "custom1", "Customized Settings 1"), (17, "custom2", "Customized Settings 2"),
]);
packed_choices!(SHORTCUTS_PROART_LO, SHORTCUTS_PROART_HI, [
    (0, "none", "None"), (1, "user1", "User Mode 1"), (2, "user2", "User Mode 2"), (3, "brightness", "Brightness"), (4, "power-saving", "Power Saving"), (5, "motion-sync", "Motion Sync"),
    (6, "contrast", "Contrast"), (7, "input", "Input"), (8, "hdr", "HDR"), (9, "blue-light", "Blue Light Filter"), (10, "color-temp", "Color Temp"), (11, "volume", "Volume"), (12, "preset", "Preset"), (14, "pip", "PIP"), (15, "user3", "User Mode 3"),
]);
packed_choices!(SHORTCUTS_MAINSTREAM_LO, SHORTCUTS_MAINSTREAM_HI, [
    (0, "none", "None"), (1, "quickfit", "QuickFit"), (2, "splendid", "Splendid"), (3, "brightness", "Brightness"), (4, "power-saving", "Power Saving"), (5, "rest-reminder", "Rest Reminder"),
    (6, "contrast", "Contrast"), (7, "input", "Input"), (9, "blue-light", "Blue Light Filter"), (10, "color-temp", "Color Temp"), (11, "volume", "Volume"), (12, "color-aug", "Color Augmentation"),
]);
packed_choices!(SHORTCUTS_PORTABLE_LO, SHORTCUTS_PORTABLE_HI, [
    (0, "none", "None"), (1, "auto-rotate", "Auto Rotation"), (2, "splendid", "Splendid"), (3, "brightness", "Brightness"), (5, "display-settings", "Display Settings"),
    (6, "contrast", "Contrast"), (7, "input", "Input"), (9, "blue-light", "Blue Light Filter"), (10, "color-temp", "Color Temp"), (11, "volume", "Volume"),
]);
const CROSSHAIRS: &[Choice] = choices![
    (0, "off", "Off"), (1, "red-dot", "Red Dot"), (2, "green-dot", "Green Dot"), (3, "red-bullseye", "Red Bullseye"), (4, "green-bullseye", "Green Bullseye"), (5, "red-rangefinder", "Red Rangefinder"),
    (6, "green-rangefinder", "Green Rangefinder"), (7, "blue-dot", "Blue Dot"), (8, "green-dot-2", "Green Dot (2)"), (9, "blue-mini-duplex", "Blue Mini Duplex"),
    (10, "green-mini-duplex", "Green Mini Duplex"), (11, "blue-heavy-duplex", "Blue Heavy Duplex"), (12, "green-heavy-duplex", "Green Heavy Duplex"),
];
const TIMER: &[Choice] = choices![(0, "off", "Off"), (1, "30", "30 min"), (2, "40", "40 min"), (3, "50", "50 min"), (4, "60", "60 min"), (5, "90", "90 min")];
const DYNAMIC_DIMMING: &[Choice] = choices![(0, "off", "Off"), (1, "level1", "Level 1"), (2, "level2", "Level 2"), (3, "level3", "Level 3"), (4, "level4", "Level 4"), (5, "level5", "Level 5")];
const SHADOW_BOOST: &[Choice] = choices![(0, "off", "Off"), (1, "level1", "Level 1"), (2, "level2", "Level 2"), (3, "level3", "Level 3"), (4, "dynamic", "Dynamic Adjustment")];
const GAMEPLUS_POS: &[Choice] = choices![(1, "up", "Up"), (2, "down", "Down"), (3, "right", "Right"), (4, "left", "Left")];
const FPS_COUNTER: &[Choice] = choices![(0, "off", "Off"), (1, "number", "Number"), (2, "graph", "Bar Graph")];
const OSD_KEYS_PROART: &[Choice] = choices![
    (1, "show", "Show"), (0, "close", "Close"), (2, "up", "Up"), (3, "down", "Down"), (5, "left", "Left"), (4, "right", "Right"),
    (6, "enter", "Enter"), (7, "back", "Back"), (8, "input", "Input"), (9, "quickfit", "QuickFit"), (10, "shortcut1", "Shortcut 1"), (11, "shortcut2", "Shortcut 2"), (12, "self-calibration", "Self Calibration"),
];
const OSD_KEYS: &[Choice] = OSD_KEYS_PROART.split_at(12).0;
const REST_REMINDER: &[Choice] = choices![
    (0, "off", "Off"), (1, "5min", "5 min"), (2, "10min", "10 min"), (3, "15min", "15 min"), (4, "20min", "20 min"), (5, "25min", "25 min"), (6, "30min", "30 min"),
    (7, "35min", "35 min"), (8, "40min", "40 min"), (9, "45min", "45 min"), (10, "50min", "50 min"), (11, "55min", "55 min"), (12, "60min", "60 min"),
];
/// Neo Proximity Sensor (ROG OLED Care Pro), packed into 0xED: low byte = detection distance, high byte = screen-off minutes.
/// Monitors with the sensor advertise the minute values (0x0500/0x0A00/0x0F00) in their capabilities; older models keep 0xED as Rest Reminder.
const PROXIMITY_DISTANCE: &[Choice] = choices![(0x00, "off", "Off"), (0x01, "120cm", "Up to 120 cm"), (0x02, "90cm", "Up to 90 cm"), (0x03, "60cm", "Up to 60 cm"), (0xFF, "tailored", "Tailored")];
const PROXIMITY_TIMER: &[Choice] = choices![(0x0500, "5min", "5 minutes"), (0x0A00, "10min", "10 minutes"), (0x0F00, "15min", "15 minutes")];
const PROXIMITY_VALUES: &[u16] = &[0x0500, 0x0A00, 0x0F00];
const KVM_CHOICES: &[Choice] = choices![(1, "smart", "Smart KVM"), (2, "usb-b", "USB-B Upstream"), (3, "usb-c", "USB-C Upstream"), (4, "auto", "Auto KVM")];
const PIP_MODES: &[Choice] = choices![(0, "off", "Off"), (1, "pip-tr", "PIP top-right"), (2, "pip-tl", "PIP top-left"), (3, "pip-br", "PIP bottom-right"), (4, "pip-bl", "PIP bottom-left"), (5, "pbp", "PBP 50/50"), (6, "pbp-wide-a", "PBP wide A"), (7, "pbp-wide-b", "PBP wide B")];
const OLED_REMINDER: &[Choice] = choices![(0, "off", "Off"), (2, "2h", "Every 2 hours"), (4, "4h", "Every 4 hours"), (8, "8h", "Every 8 hours")];
const SCREEN_MOVE: &[Choice] = choices![(0, "off", "Off"), (1, "light", "Light"), (2, "middle", "Middle"), (3, "strong", "Strong")];
const POWER_SAVING_GAMING: &[Choice] = choices![(0, "standard", "Standard"), (1, "power-saving", "Power Saving")];
const POWER_SAVING_OTHER: &[Choice] = choices![(0, "normal", "Normal Level"), (1, "deep", "Deep Level")];
const INPUT_RANGE: &[Choice] = choices![(0, "auto", "Auto"), (1, "full", "Full"), (2, "limited-235", "Limited 16-235"), (3, "limited-254", "Limited 16-254"), (4, "sdi-full", "SDI Full")];
const BACKLIGHT: &[Choice] = choices![(0, "normal", "Normal"), (1, "deep", "Deep")];
const AIRVISION_SIDE_VIEW: &[Choice] = choices![(0, "off", "Off"), (1, "right", "Right Side"), (2, "left", "Left Side")];
const AIRVISION_3D_MODE: &[Choice] = choices![(0, "off", "Off"), (1, "half-sbs", "Half SBS"), (2, "full-sbs", "Full SBS"), (3, "instant-3d", "Instant 3D")];
const AIRVISION_3D_EFFECT: &[Choice] = choices![(0, "off", "Off"), (1, "soft", "Soft"), (2, "natural", "Natural"), (3, "enhanced", "Enhanced"), (4, "extreme", "Extreme")];
const AIRVISION_ASPECT: &[Choice] = choices![(1, "1-1", "1:1"), (3, "4-3", "4:3"), (4, "5-4", "5:4"), (5, "16-9", "16:9"), (7, "21-9", "21:9"), (8, "32-9", "32:9"), (21, "9-16", "9:16"), (25, "16-18", "16:18")];

fn modes_choices(l: ProductLine, hi: bool) -> &'static [Choice] {
    match (l, hi) { (ProductLine::Gaming, false) => GAMING_MODES_LO, (ProductLine::Gaming, true) => GAMING_MODES_HI, (ProductLine::Portable, false) => PORTABLE_MODES_LO, (ProductLine::Portable, true) => PORTABLE_MODES_HI, (_, false) => SPLENDID_MODES_LO, (_, true) => SPLENDID_MODES_HI }
}
fn shortcut_choices(l: ProductLine, hi: bool) -> &'static [Choice] {
    match (l, hi) { (ProductLine::ProArt, false) => SHORTCUTS_PROART_LO, (ProductLine::ProArt, true) => SHORTCUTS_PROART_HI, (ProductLine::MainStream, false) => SHORTCUTS_MAINSTREAM_LO, (ProductLine::MainStream, true) => SHORTCUTS_MAINSTREAM_HI, (ProductLine::Portable, false) => SHORTCUTS_PORTABLE_LO, (ProductLine::Portable, true) => SHORTCUTS_PORTABLE_HI, (_, false) => SHORTCUTS_GAMING_LO, (_, true) => SHORTCUTS_GAMING_HI }
}
fn color_temps(model: &str, line: ProductLine) -> &'static [Choice] {
    if line == ProductLine::ProArt { CT_PROART }
    else if matches!(ascii_prefix2(model), Some([b'v', b'x' | b'p' | b'y' | b'z' | b'u' | b'a' | b't' | b'g'] | [b'b', b'e'] | [b'm', b'b'])) { CT_WARM }
    else { CT_GAMING }
}

pub fn dock_features() -> Vec<Feature> {
    let (s, c, t) = (Feature::slider, Feature::choose, Feature::toggle);
    vec![
        s("electrochromic", "Electrochromic Dimming", 0x83, "Spatial"), s("screen-size", "Virtual Screen Size", 0x7C, "Spatial"),
        s("screen-distance", "Screen Distance", 0x7D, "Spatial"), s("level-roll", "Screen Leveling Roll", 0x67, "Spatial"),
        s("level-yaw", "Screen Leveling Yaw", 0x68, "Spatial"), s("level-pitch", "Screen Leveling Pitch", 0x69, "Spatial"),
        s("text-opt", "Text Optimization", 0x81, "Spatial"), c("side-view", "Side View", MCU_FIRMWARE, "Spatial", AIRVISION_SIDE_VIEW),
        c("3d-mode", "3D Mode", 0x7A, "Spatial", AIRVISION_3D_MODE), c("3d-effect", "3D Effect", 0x85, "Spatial", AIRVISION_3D_EFFECT),
        c("aspect-ratio", "Aspect Ratio", 0xD3, "Spatial", AIRVISION_ASPECT), t("spatial-auto-transparency", "Auto Transparency", 0x0020, "Spatial"),
        t("spatial-overclocking", "Overclocking", 0x0040, "Spatial"), t("spatial-stabilizer", "Spatial Stabilizer", 0x0080, "Spatial"),
        t("spatial-lock", "Spatial Lock", 0x0400, "Spatial"), t("spatial-frame-boost", "Frame-rate Boost", 0x0800, "Spatial"),
    ]
}

fn build_features(model: &str, filter_table: Option<Table>) -> Vec<Feature> {
    use Table::{Legacy, New};
    let (s, c, t, a, i) = (Feature::slider, Feature::choose, Feature::toggle, Feature::action, Feature::info);
    let line = ProductLine::from_model(model);
    let (proart, dock) = (line == ProductLine::ProArt, is_dock(model));
    let gaming_mon = line == ProductLine::Gaming && !dock;
    let hdr_note = "Only applies while the monitor receives an HDR signal.";
    let ps = if line == ProductLine::Gaming { POWER_SAVING_GAMING } else { POWER_SAVING_OTHER };
    let mut out = Vec::with_capacity(72);
    let mut push = |f: Feature| { if (proart && f.group == "GamePlus") || filter_table.is_some_and(|tb| f.table != Table::Any && f.table != tb) { return; } out.push(f); };
    let pd = |k, l, code| if line == ProductLine::Portable { s(k, l, code, "System") } else { i(k, l, code, "System") };

    for f in [
        s("brightness", "Brightness", BRIGHTNESS, "Picture"), s("contrast", "Contrast", CONTRAST, "Picture"),
        c("color-temp", "Color Temperature", COLOR_TEMP, "Picture", color_temps(model, line)).mask(0x00FF),
        s("red", "Red Gain", RED_GAIN, "Color"), s("green", "Green Gain", GREEN_GAIN, "Color"), s("blue", "Blue Gain", BLUE_GAIN, "Color"),
        s("sat-red", "Saturation: Red", 0x59, "Color"), s("sat-yellow", "Saturation: Yellow", 0x5A, "Color"), s("sat-green", "Saturation: Green", 0x5B, "Color"),
        s("sat-cyan", "Saturation: Cyan", 0x5C, "Color"), s("sat-blue", "Saturation: Blue", 0x5D, "Color"), s("sat-magenta", "Saturation: Magenta", 0x5E, "Color"),
        s("volume", "Volume", VOLUME, "System"), c("input", "Input Source", INPUT_SOURCE, "System", INPUTS_LO).mask(0x00FF),
        c("gamma", "Gamma", GAMMA, "Picture", GAMMA_CHOICES).mask(0xFF00), s("sharpness", "Sharpness", SHARPNESS, "Picture"),
        s("saturation", "Saturation", SATURATION, "Picture"), s("hue", "Hue", HUE, "Picture"),
        i("orientation", "Orientation", ORIENTATION, "System"), i("usage-hours", "Usage Time", USAGE_HOURS, "Info"),
        c("language", "OSD Language", OSD_LANGUAGE, "System", LANGUAGES).mask(0x00FF),
        c("power", "Power", POWER_MODE, "System", POWER_CHOICES).forced("The monitor may stop answering until you press its power button."),
        i("battery", "Battery (%)", BATTERY, "System"), pd("pd-in", "USB-C Power In", PD_IN), pd("pd-out", "USB-C Power Out", PD_OUT),
        if proart { c("mode", "Preset", PROART_PRESET, "Picture", PROART_PRESETS) }
        // New-table gaming monitors keep Display Color Space in 0xDC's high byte: write only the mode byte so a GameVisual change keeps it.
        else if gaming_mon { c("mode", "GameVisual", MODE, "Picture", modes_choices(line, false)).packed(0x00FF).only(New) }
        else { c("mode", if line == ProductLine::Gaming { "GameVisual" } else { "Splendid" }, MODE, "Picture", modes_choices(line, false)).mask(0x00FF) },
        s("od", "Variable OD", 0xE0, "Gaming").oled_hidden(),
        c("power-saving", "Power Saving", 0xE1, "System", ps).only(New), c("power-saving", "Power Saving", 0xEE, "System", ps).only(Legacy),
        c("ascr", "ASCR", 0xE1, "Picture", OFF_ON).only(Legacy).oled_hidden(),
        c("hdr", "HDR Mode", HDR, "HDR", HDR_MODES).only(New).note(hdr_note), c("hdr", "HDR Mode", HDR_LEGACY, "HDR", HDR_MODES).only(Legacy).note(hdr_note),
        c("crosshair", "Crosshair", 0xE3, "GamePlus", CROSSHAIRS), c("timer", "Timer", 0xE4, "GamePlus", TIMER),
        if proart { c("dynamic-dimming", "Dynamic Dimming", 0xE5, "Picture", DYNAMIC_DIMMING) } else { c("shadow-boost", "Shadow Boost", 0xE5, "Picture", SHADOW_BOOST) },
        s("blue-light", "Blue Light Filter", BLUE_LIGHT, "Picture"), c("display-alignment", "Display Alignment", 0xE7, "GamePlus", OFF_ON),
        a("gameplus-position", "GamePlus Position", 0xE8, "GamePlus", GAMEPLUS_POS).avoid(&[0xFE]), c("fps-counter", "FPS Counter", 0xEA, "GamePlus", FPS_COUNTER),
        a("osd", "OSD Keys", OSD_OPERATE, "OSD", if proart { OSD_KEYS_PROART } else { OSD_KEYS }),
        a("reset", "Reset Mode", RESET_MODE, "System", RESET_CHOICES).forced("Resets every setting of the current picture mode to factory defaults."),
        c("rest-reminder", "Rest Reminder", 0xED, "System", REST_REMINDER).avoid(PROXIMITY_VALUES), c("kvm", "KVM", 0xF3, "System", KVM_CHOICES).need(&[1, 2, 3, 4]),
        c("proximity-distance", "Proximity Sensor Distance", 0xED, "OLED Care", PROXIMITY_DISTANCE).packed(0x00FF).need(PROXIMITY_VALUES)
            .note("Neo Proximity Sensor: the screen goes black when you're away for the screen-off time."),
        c("proximity-timer", "Proximity Screen-off Time", 0xED, "OLED Care", PROXIMITY_TIMER).packed(0xFF00).need(PROXIMITY_VALUES)
            .note("Used while a detection distance is set."),
        c("pip-mode", "PIP/PBP Layout", 0xF4, "PIP", PIP_MODES),
        c("pip-source-a", "PIP Window A Source", 0xF5, "PIP", INPUTS_LO).packed(0x00FF), c("pip-source-b", "PIP Window B Source", 0xF5, "PIP", INPUTS_HI).packed(0xFF00),
        c("pip-mode-a", "PIP Window A Mode", 0xF6, "PIP", modes_choices(line, false)).packed(0x00FF), c("pip-mode-b", "PIP Window B Mode", 0xF6, "PIP", modes_choices(line, true)).packed(0xFF00),
        c("pixel-clean-reminder", "Pixel Cleaning Reminder", 0xF8, "OLED Care", OLED_REMINDER).only(New), c("screen-move", "Screen Move", 0xF9, "OLED Care", SCREEN_MOVE).only(New),
        c("osd-shortcut-1", "OSD Shortcut 1", 0xFB, "OSD", shortcut_choices(line, true)).packed(0xFF00), c("osd-shortcut-2", "OSD Shortcut 2", 0xFB, "OSD", shortcut_choices(line, false)).packed(0x00FF),
        if proart { t("hdr-preview", "HDR Preview", 0x0001, "HDR") } else { t("vrr", "Adaptive-Sync / VRR", 0x0001, "Gaming") },
        t("ascr", "ASCR", 0x0002, "Picture").oled_hidden(),
    ] { push(f); }
    if gaming_mon { push(t("sniper", "Sniper", 0x0004, "GamePlus")); }
    if gaming_mon {
        // Legacy-table GameVisual: 0xDC holds the mode alone, written whole as before.
        push(c("mode", "GameVisual", MODE, "Picture", modes_choices(line, false)).mask(0x00FF).only(Legacy));
    }
    if gaming_mon {
        push(c("color-space", "Display Color Space", MODE, "Color", COLOR_SPACES).packed(0xFF00).only(New).need(&[0x0100, 0x0200]));
        push(c("elmb", "ELMB", 0xEE, "Gaming", OFF_ON).only(New).note("Extreme Low Motion Blur. Only works at 120 Hz; turning it on switches Adaptive-Sync off."));
    }
    if proart { push(t("preset-lock", "Preset Lock", 0x0004, "Picture")); }
    push(t("screen-saver", "Screen Dimming", 0x0008, "OLED Care"));
    push(t("pixel-cleaning", "Pixel Cleaning", 0x0010, "OLED Care").forced("Starts the 6 minute pixel cleaning cycle. The screen goes dark."));
    if !dock { push(t("auto-logo-brightness", "Logo Detection", 0x0020, "OLED Care")); push(t("uniform-brightness", "Uniform Brightness", 0x0040, "OLED Care")); }
    if gaming_mon || proart { push(t("uniformity-compensation", "Uniformity Compensation", 0x0100, "Picture")); }
    if !dock { push(t("taskbar-detection", "Taskbar Detection", 0x0800, "OLED Care")); }
    for f in [t("boundary-detection", "Boundary Detection", 0x1000, "OLED Care"), t("outer-dimming", "Outer Dimming Control", 0x2000, "OLED Care"), t("global-dimming", "Global Dimming Control", 0x4000, "OLED Care")] { push(f); }
    push(c("mute", "Mute", 0x8D, "System", MUTE));
    if gaming_mon {
        for f in [
            t("power-indicator", "Power Indicator", 0x0001, "System").on_code(SYSTEM_SWITCHES),
            t("power-key-lock", "Power Key Lock", 0x0002, "System").on_code(SYSTEM_SWITCHES).note("Stops the power button from turning the monitor off."),
            t("key-lock", "Key Lock", 0x0004, "System").on_code(SYSTEM_SWITCHES).note("Locks the monitor's joystick and buttons. Turn it off here, or with the monitor's buttons."),
            t("auto-input", "Auto Input Detection", 0x0010, "System").on_code(SYSTEM_SWITCHES),
            s("osd-timeout", "OSD Timeout (seconds)", 0xE9, "OSD").packed(0x00FF).only(New),
            s("osd-transparency", "OSD Transparency", 0xE9, "OSD").packed(0xFF00).only(New),
        ] { push(f); }
    }
    if !dock { push(i("mcu-firmware", "MCU Firmware", MCU_FIRMWARE, "Info")); }
    push(i("vcp-version", "ASUS VCP Table", VERSION, "Info"));
    push(i("firmware", "Firmware", FIRMWARE, "Info"));
    if proart {
        for f in [
            c("input-range", "Input Range", 0xE4, "Color", INPUT_RANGE), c("backlight", "Backlight", 0x6B, "Picture", BACKLIGHT),
            s("signal", "Black Level Signal", 0xF2, "Picture"), s("offset-red", "Red Offset", 0x6C, "Color"), s("offset-green", "Green Offset", 0x6E, "Color"), s("offset-blue", "Blue Offset", 0x70, "Color"),
        ] { push(f); }
    }
    if dock { for f in dock_features() { push(f); } }
    out
}

pub fn all(model: &str) -> Vec<Feature> { build_features(model, None) }
pub fn all_for_table(model: &str, new_table: bool) -> Vec<Feature> { build_features(model, Some(if new_table { Table::New } else { Table::Legacy })) }
pub fn lookup_static(model: &str, new_table: bool, key: &str) -> Option<Feature> { all_for_table(model, new_table).into_iter().find(|f| f.key.eq_ignore_ascii_case(key)) }
