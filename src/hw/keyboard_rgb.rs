#![allow(dead_code)]

use crate::hw::wmi_bios::{opcode, BiosCmd, HpWmiBios, KeyboardLightingType};
use thiserror::Error;

/// HP Inc. & Darfon ODM USB Vendor IDs scanned for diagnostics / allowlisted per-key RGB.
pub const HP_USB_VID: u16 = 0x03F0;
pub const DARFON_USB_VID: u16 = 0x0D62;

/// Confirmed HP OMEN per-key USB HID keyboard `(VID, PID)` allowlist (OmenCore / OpenRGB verified).
/// Unconfirmed PIDs (such as Darfon 0x0D62:0x54BF) are logged only, never blindly written.
pub const KNOWN_PER_KEY_PIDS: &[(u16, u16, &str)] = &[
    (HP_USB_VID, 0x0538, "OMEN 16 (2023) Per-Key Keyboard"),
    (HP_USB_VID, 0x053A, "OMEN Sequoia / External Keyboard"),
    (HP_USB_VID, 0x0547, "OMEN 16 (2024) Per-Key Keyboard"),
    (HP_USB_VID, 0x0549, "OMEN 17 (2024) Per-Key Keyboard"),
];

pub const HID_PACKET_SIZE: usize = 65;
const HID_REPORT_ID: u8 = 0x00;
const HID_CMD_BYTE: u8 = 0x0F;
const HID_SUB_ENTER_EFFECT: u8 = 0x42;
const HID_SUB_SET_COLORS: u8 = 0x52;
const HID_SUB_COMMIT: u8 = 0x50;
const HID_STATIC_MODE_ID: u8 = 0x03;
const HID_KEYS_PER_SEGMENT: usize = 20;
const HID_TOTAL_KEYS: usize = 104;

#[derive(Debug, Error)]
pub enum KeyboardRgbError {
    #[error("Keyboard lighting not supported on this hardware")]
    Unsupported,
    #[error("WMI error: {0}")]
    Wmi(String),
    #[error("USB HID error: {0}")]
    Hid(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardEffect {
    Static,
    Breathing,
    ColorCycle,
    Off,
}

impl KeyboardEffect {
    pub fn from_ui_index(idx: i32) -> Self {
        match idx {
            0 => Self::Static,
            1 => Self::Breathing,
            2 => Self::ColorCycle,
            _ => Self::Off,
        }
    }

    pub fn wmi_animation_mode_byte(self) -> u8 {
        match self {
            Self::Static => 0,
            Self::Breathing => 1,
            Self::ColorCycle => 2,
            Self::Off => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveRgbBackend {
    None,
    WmiOneZone,
    WmiFourZone,
    UsbHidPerKey,
}

#[derive(Debug, Clone)]
pub struct KeyboardRgbState {
    pub enabled: bool,
    pub brightness_pct: u8,
    pub effect: KeyboardEffect,
    pub zone_colors: [[u8; 3]; 4],
}

impl Default for KeyboardRgbState {
    fn default() -> Self {
        let crimson = [225, 29, 72];
        Self {
            enabled: true,
            brightness_pct: 100,
            effect: KeyboardEffect::Static,
            zone_colors: [crimson; 4],
        }
    }
}

/// Builds a 65-byte HP OMEN USB HID per-key enter-static/brightness packet.
pub fn build_hid_enter_static_packet(brightness_pct: u8) -> [u8; HID_PACKET_SIZE] {
    let mut pkt = [0u8; HID_PACKET_SIZE];
    pkt[0] = HID_REPORT_ID;
    pkt[1] = HID_CMD_BYTE;
    pkt[2] = HID_SUB_ENTER_EFFECT;
    pkt[3] = HID_STATIC_MODE_ID;
    pkt[4] = brightness_pct.min(100);
    pkt
}

/// Builds 65-byte segment packets mapping 4 zone colors linearly across 104 keys.
pub fn build_hid_zone_packets(zone_colors: &[[u8; 3]; 4]) -> Vec<[u8; HID_PACKET_SIZE]> {
    let mut keys = [[0u8; 3]; HID_TOTAL_KEYS];
    let keys_per_zone = HID_TOTAL_KEYS / 4;
    for (i, slot) in keys.iter_mut().enumerate() {
        let z = (i / keys_per_zone).min(3);
        *slot = zone_colors[z];
    }

    let segment_count = HID_TOTAL_KEYS.div_ceil(HID_KEYS_PER_SEGMENT);
    let mut packets = Vec::with_capacity(segment_count + 1);
    for seg in 0..segment_count {
        let mut pkt = [0u8; HID_PACKET_SIZE];
        pkt[0] = HID_REPORT_ID;
        pkt[1] = HID_CMD_BYTE;
        pkt[2] = HID_SUB_SET_COLORS;
        pkt[3] = seg as u8;
        let start = seg * HID_KEYS_PER_SEGMENT;
        let end = (start + HID_KEYS_PER_SEGMENT).min(HID_TOTAL_KEYS);
        for (idx, k) in (start..end).enumerate() {
            let off = 4 + idx * 3;
            if off + 2 < HID_PACKET_SIZE {
                pkt[off] = keys[k][0];
                pkt[off + 1] = keys[k][1];
                pkt[off + 2] = keys[k][2];
            }
        }
        packets.push(pkt);
    }

    let mut commit = [0u8; HID_PACKET_SIZE];
    commit[0] = HID_REPORT_ID;
    commit[1] = HID_CMD_BYTE;
    commit[2] = HID_SUB_COMMIT;
    packets.push(commit);
    packets
}

/// Builds a WMI LED animation payload for `Keyboard (0x20009) / 0x07`.
pub fn build_wmi_animation_payload(
    zone: u8,
    effect: KeyboardEffect,
    brightness_pct: u8,
    speed: u16,
    primary_rgb: [u8; 3],
) -> Vec<u8> {
    let [sp_lo, sp_hi] = speed.to_le_bytes();
    vec![
        zone,
        effect.wmi_animation_mode_byte(),
        sp_lo,
        sp_hi,
        brightness_pct.min(100),
        1, // color count
        primary_rgb[0],
        primary_rgb[1],
        primary_rgb[2],
    ]
}

/// Maps 0..=100% brightness into HP WMI `0x05` raw brightness byte (`0x64` off, `50` dim, `0xE4` bright).
pub fn brightness_pct_to_wmi_byte(enabled: bool, pct: u8) -> u8 {
    if !enabled || pct == 0 {
        0x64
    } else if pct <= 50 {
        50
    } else {
        0xE4
    }
}

pub struct KeyboardRgbController {
    backend: ActiveRgbBackend,
    hid_vid_pid: Option<(u16, u16)>,
    state: KeyboardRgbState,
}

impl KeyboardRgbController {
    pub fn probe(wmi: &HpWmiBios) -> Self {
        let mut backend = ActiveRgbBackend::None;
        let mut hid_vid_pid = None;

        // 1. Check confirmed USB HID per-key keyboard first (zero driver, native hid.dll)
        if let Some((vid, pid)) = find_confirmed_hid_keyboard() {
            backend = ActiveRgbBackend::UsbHidPerKey;
            hid_vid_pid = Some((vid, pid));
        } else if wmi.is_available() {
            let caps = wmi.capabilities();
            match caps.keyboard_lighting {
                Some(t) if t.is_one_zone() => backend = ActiveRgbBackend::WmiOneZone,
                Some(t) if t.is_four_zone() => backend = ActiveRgbBackend::WmiFourZone,
                Some(KeyboardLightingType::RgbPerKey) => {
                    if caps.supports_kbd_color_table || caps.supports_kbd_brightness {
                        backend = ActiveRgbBackend::WmiFourZone;
                    }
                }
                _ => {
                    if caps.supports_kbd_color_table {
                        backend = if caps.quirks.one_zone_color_after_count {
                            ActiveRgbBackend::WmiOneZone
                        } else {
                            ActiveRgbBackend::WmiFourZone
                        };
                    } else if caps.supports_kbd_brightness {
                        backend = ActiveRgbBackend::WmiOneZone;
                    }
                }
            }
        }

        Self {
            backend,
            hid_vid_pid,
            state: KeyboardRgbState::default(),
        }
    }

    pub fn backend(&self) -> ActiveRgbBackend {
        self.backend
    }

    pub fn state(&self) -> &KeyboardRgbState {
        &self.state
    }

    pub fn load_state(&mut self, state: KeyboardRgbState) {
        self.state = state;
    }

    pub fn is_supported(&self) -> bool {
        self.backend != ActiveRgbBackend::None
    }

    pub fn set_enabled(&mut self, wmi: &HpWmiBios, enabled: bool) -> Result<(), KeyboardRgbError> {
        self.state.enabled = enabled;
        self.apply_current(wmi)
    }

    pub fn set_zone_color(
        &mut self,
        wmi: &HpWmiBios,
        zone: usize,
        rgb: [u8; 3],
        enabled: bool,
        brightness_pct: u8,
        effect: KeyboardEffect,
    ) -> Result<(), KeyboardRgbError> {
        self.state.enabled = enabled;
        self.state.brightness_pct = brightness_pct.min(100);
        self.state.effect = effect;
        if self.backend == ActiveRgbBackend::WmiOneZone || zone >= 4 {
            self.state.zone_colors = [rgb; 4];
        } else {
            self.state.zone_colors[zone] = rgb;
        }
        self.apply_current(wmi)
    }

    /// Re-applies cached lighting state (used after sleep/hibernate wake recovery).
    pub fn apply_current(&self, wmi: &HpWmiBios) -> Result<(), KeyboardRgbError> {
        match self.backend {
            ActiveRgbBackend::None => Err(KeyboardRgbError::Unsupported),
            ActiveRgbBackend::UsbHidPerKey => self.apply_usb_hid(),
            ActiveRgbBackend::WmiOneZone | ActiveRgbBackend::WmiFourZone => self.apply_wmi(wmi),
        }
    }

    fn apply_wmi(&self, wmi: &HpWmiBios) -> Result<(), KeyboardRgbError> {
        if !self.state.enabled || self.state.effect == KeyboardEffect::Off {
            wmi.set_keyboard_backlight(false)
                .map_err(|e| KeyboardRgbError::Wmi(e.to_string()))?;
            return Ok(());
        }

        let br = brightness_pct_to_wmi_byte(true, self.state.brightness_pct);
        let _ = wmi.set_keyboard_brightness(br);
        std::thread::sleep(std::time::Duration::from_millis(30));

        match self.state.effect {
            KeyboardEffect::Static => {
                wmi.set_keyboard_colors(&self.state.zone_colors, false)
                    .map_err(|e| KeyboardRgbError::Wmi(e.to_string()))
            }
            KeyboardEffect::Breathing | KeyboardEffect::ColorCycle => {
                let payload = build_wmi_animation_payload(
                    0,
                    self.state.effect,
                    self.state.brightness_pct,
                    200,
                    self.state.zone_colors[0],
                );
                // Graceful fallback to static color table if firmware rejects animation opcode 0x07.
                if wmi
                    .send_ok(BiosCmd::Keyboard, opcode::KBD_ANIMATION_SET, Some(&payload), 0)
                    .is_err()
                {
                    wmi.set_keyboard_colors(&self.state.zone_colors, false)
                        .map_err(|e| KeyboardRgbError::Wmi(e.to_string()))?;
                }
                Ok(())
            }
            KeyboardEffect::Off => Ok(()),
        }
    }

    fn apply_usb_hid(&self) -> Result<(), KeyboardRgbError> {
        let Some((vid, pid)) = self.hid_vid_pid else {
            return Err(KeyboardRgbError::Unsupported);
        };
        let api = hidapi::HidApi::new().map_err(|e| KeyboardRgbError::Hid(e.to_string()))?;
        let dev = api
            .open(vid, pid)
            .map_err(|e| KeyboardRgbError::Hid(format!("open {vid:04X}:{pid:04X}: {e}")))?;

        if !self.state.enabled || self.state.effect == KeyboardEffect::Off {
            let off = [[0u8; 3]; 4];
            for pkt in build_hid_zone_packets(&off) {
                dev.write(&pkt)
                    .map_err(|e| KeyboardRgbError::Hid(e.to_string()))?;
            }
            return Ok(());
        }

        let enter = build_hid_enter_static_packet(self.state.brightness_pct);
        dev.write(&enter)
            .map_err(|e| KeyboardRgbError::Hid(e.to_string()))?;

        for pkt in build_hid_zone_packets(&self.state.zone_colors) {
            dev.write(&pkt)
                .map_err(|e| KeyboardRgbError::Hid(e.to_string()))?;
        }
        Ok(())
    }
}

fn find_confirmed_hid_keyboard() -> Option<(u16, u16)> {
    let api = hidapi::HidApi::new().ok()?;
    for dev in api.device_list() {
        let vid = dev.vendor_id();
        let pid = dev.product_id();
        if KNOWN_PER_KEY_PIDS
            .iter()
            .any(|&(v, p, _)| v == vid && p == pid)
        {
            return Some((vid, pid));
        }
    }
    None
}

/// Read-only diagnostic summary of candidate HP/Darfon USB HID interfaces (never writes).
pub fn describe_hid_candidates() -> Vec<String> {
    let Ok(api) = hidapi::HidApi::new() else {
        return Vec::new();
    };
    api.device_list()
        .filter(|d| d.vendor_id() == HP_USB_VID || d.vendor_id() == DARFON_USB_VID)
        .map(|d| {
            let prod = d.product_string().unwrap_or("unknown");
            format!(
                "{:04X}:{:04X} usage_page=0x{:04X} '{}'",
                d.vendor_id(),
                d.product_id(),
                d.usage_page(),
                prod
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hid_per_key_packet_framing_matches_spec() {
        let enter = build_hid_enter_static_packet(80);
        assert_eq!(enter.len(), 65);
        assert_eq!(&enter[0..5], &[0x00, 0x0F, 0x42, 0x03, 80]);

        let zones = [[10, 20, 30], [40, 50, 60], [70, 80, 90], [100, 110, 120]];
        let pkts = build_hid_zone_packets(&zones);
        // 104 keys / 20 per segment = 6 segments + 1 commit packet = 7 packets
        assert_eq!(pkts.len(), 7);
        assert_eq!(&pkts[0][0..7], &[0x00, 0x0F, 0x52, 0x00, 10, 20, 30]);
        assert_eq!(&pkts[6][0..3], &[0x00, 0x0F, 0x50]);
    }

    #[test]
    fn wmi_brightness_and_animation_payload() {
        assert_eq!(brightness_pct_to_wmi_byte(false, 100), 0x64);
        assert_eq!(brightness_pct_to_wmi_byte(true, 40), 50);
        assert_eq!(brightness_pct_to_wmi_byte(true, 100), 0xE4);

        let anim = build_wmi_animation_payload(0, KeyboardEffect::Breathing, 85, 200, [255, 0, 128]);
        assert_eq!(anim, vec![0, 1, 200, 0, 85, 1, 255, 0, 128]);
    }
}
