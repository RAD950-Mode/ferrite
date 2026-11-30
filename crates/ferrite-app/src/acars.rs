//! VHF ACARS (ARINC 618) host state and radio-command glue.
//!
//! Pure `#![no_std]` state owned by [`crate::App`] so both the firmware UI task and host tests can
//! drive frequency presets, auto-scan, speaker monitor, and the decoded message ring buffer.

use ferrite_core::decoders::uacars;
use ferrite_core::freq::Freq10;
use ferrite_core::msg::RadioCmd;

/// Number of decoded ACARS messages kept in RAM (newest first).
pub const MAX_MSGS: usize = 8;

/// Dwell time per channel during auto-scan when idle (seconds).
const SCAN_IDLE_S: u32 = 5;
/// Extended dwell time after receiving a valid frame on the current channel (seconds).
const SCAN_HIT_S: u32 = 12;
/// Number of US/North America presets included in auto-scan (`0..US_SCAN_LEN`).
const US_SCAN_LEN: usize = 5;

/// Common VHF ACARS AM frequencies (`Freq10` = 10 Hz units).
pub const PRESETS: [(Freq10, &str); 9] = [
    (13_155_000, "US Pri"),
    (13_002_500, "US Sec"),
    (13_045_000, "US/CA"),
    (13_112_500, "US 4"),
    (13_685_000, "SITA"),
    (13_172_500, "EU Pri"),
    (13_152_500, "EU Sec"),
    (13_147_500, "AirCan"),
    (13_145_000, "JP/AP"),
];

/// One received ACARS message with capture metadata.
#[derive(Clone, Copy)]
pub struct AcarsEntry {
    pub msg: uacars::Message,
    pub freq: Freq10,
    pub rx_s: u32,
    pub rssi: i16,
}

impl AcarsEntry {
    pub const fn empty() -> Self {
        Self {
            msg: uacars::Message::empty(),
            freq: 0,
            rx_s: 0,
            rssi: -130,
        }
    }
}

/// Host state for the VHF ACARS Flight Tracker mode.
pub struct AcarsHost {
    pub preset: u8,
    pub scan: bool,
    pub monitor: bool,
    pub total_rx: u32,
    pub now_s: u32,
    pub dwell_until_s: u32,
    pub count: u8,
    pub entries: [AcarsEntry; MAX_MSGS],
}

impl AcarsHost {
    pub const fn new() -> Self {
        Self {
            preset: 0, // 131.550 MHz US Primary
            scan: false,
            monitor: false,
            total_rx: 0,
            now_s: 0,
            dwell_until_s: 0,
            count: 0,
            entries: [AcarsEntry::empty(); MAX_MSGS],
        }
    }

    pub fn freq(&self) -> Freq10 {
        PRESETS[(self.preset as usize).min(PRESETS.len() - 1)].0
    }

    pub fn preset_name(&self) -> &'static str {
        PRESETS[(self.preset as usize).min(PRESETS.len() - 1)].1
    }

    /// Packed `flags` byte for `RadioCmd::AcarsRx`: bit 0 = on, bit 1 = speaker monitor.
    pub fn rx_flags(&self, on: bool) -> u8 {
        (if on { 1 } else { 0 }) | (if self.monitor { 2 } else { 0 })
    }

    pub fn step_preset(&mut self, delta: i32) {
        let n = PRESETS.len() as i32;
        self.preset = (self.preset as i32 + delta).rem_euclid(n) as u8;
        self.dwell_until_s = self.now_s.saturating_add(SCAN_IDLE_S);
    }

    pub fn toggle_scan(&mut self) {
        self.scan = !self.scan;
        if self.scan {
            if (self.preset as usize) >= US_SCAN_LEN {
                self.preset = 0;
            }
            self.dwell_until_s = self.now_s.saturating_add(SCAN_IDLE_S);
        }
    }

    pub fn toggle_monitor(&mut self) {
        self.monitor = !self.monitor;
    }

    pub fn clear(&mut self) {
        self.count = 0;
        self.total_rx = 0;
    }

    /// Record a newly decoded ACARS message at index 0 (newest first).
    pub fn push_msg(&mut self, msg: uacars::Message, rssi: i16) {
        let len = (self.count as usize).min(MAX_MSGS - 1);
        for i in (0..len).rev() {
            self.entries[i + 1] = self.entries[i];
        }
        self.entries[0] = AcarsEntry {
            msg,
            freq: self.freq(),
            rx_s: self.now_s,
            rssi,
        };
        if (self.count as usize) < MAX_MSGS {
            self.count += 1;
        }
        self.total_rx = self.total_rx.wrapping_add(1);
        if self.scan {
            self.dwell_until_s = self.now_s.saturating_add(SCAN_HIT_S);
        }
    }

    /// Advance wall clock; returns `true` if auto-scan stepped to a new frequency.
    pub fn tick(&mut self, now_s: u32) -> bool {
        self.now_s = now_s;
        if !self.scan {
            return false;
        }
        if self.dwell_until_s == 0 {
            self.dwell_until_s = now_s.saturating_add(SCAN_IDLE_S);
            return false;
        }
        if now_s >= self.dwell_until_s {
            self.preset = ((self.preset as usize + 1) % US_SCAN_LEN) as u8;
            self.dwell_until_s = now_s.saturating_add(SCAN_IDLE_S);
            return true;
        }
        false
    }
}

impl Default for AcarsHost {
    fn default() -> Self {
        Self::new()
    }
}

impl crate::App {
    /// Attach platform-owned static ACARS host (zero stack usage on MCU).
    pub fn acars_attach(&mut self, host: &'static mut AcarsHost) {
        self.acarsd = Some(host);
    }

    pub fn acars_host(&self) -> Option<&AcarsHost> {
        self.acarsd.as_deref()
    }

    pub fn acars_host_mut(&mut self) -> Option<&mut AcarsHost> {
        self.acarsd.as_deref_mut()
    }

    /// True while an ACARS screen is open (active or stacked).
    pub fn acars_open(&self) -> bool {
        matches!(self.screen, crate::screens::Screen::Acars(_))
            || self.back.iter().flatten().any(|s| matches!(s, crate::screens::Screen::Acars(_)))
    }

    /// Called by `activity::start_cmds(Mode::Acars)`.
    pub(crate) fn acars_start(&mut self) {
        let (freq, flags) = self
            .acars_host()
            .map_or((PRESETS[0].0, 1), |h| (h.freq(), h.rx_flags(true)));
        self.out.push(RadioCmd::AcarsRx { freq, flags });
    }

    /// Called by `activity::stop_mode(Mode::Acars)`.
    pub(crate) fn acars_stop(&mut self) {
        self.out.push(RadioCmd::AcarsRx { freq: 0, flags: 0 });
    }

    /// Retune or update monitor state while ACARS mode is active.
    pub fn acars_retune(&mut self) {
        if self.radio.mode == crate::screens::activity::Mode::Acars {
            let (freq, flags) = self
                .acars_host()
                .map_or((PRESETS[0].0, 1), |h| (h.freq(), h.rx_flags(true)));
            self.out.push(RadioCmd::AcarsRx { freq, flags });
        }
    }

    /// Deliver a decoded ACARS message from the DSP task into the UI state.
    pub fn acars_on_msg(&mut self, msg: uacars::Message, rssi: i16) {
        if let Some(h) = self.acars_host_mut() {
            h.push_msg(msg, rssi);
        }
        if self.acars_open() {
            self.redraw_all();
        }
    }

    /// Periodic 1 Hz tick while ACARS is open.
    pub fn acars_tick(&mut self, now_s: u32) {
        let stepped = self.acars_host_mut().is_some_and(|h| h.tick(now_s));
        if stepped {
            self.acars_retune();
            if self.acars_open() {
                self.redraw_all();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_wrap_and_scan_dwell() {
        let mut h = AcarsHost::new();
        assert_eq!(h.freq(), 13_155_000);
        h.step_preset(-1);
        assert_eq!(h.preset as usize, PRESETS.len() - 1);
        h.step_preset(1);
        assert_eq!(h.preset, 0);

        h.toggle_scan();
        assert!(h.scan);
        assert!(!h.tick(4));
        assert!(h.tick(5));
        assert_eq!(h.preset, 1);

        // Hit extends dwell
        h.push_msg(uacars::Message::empty(), -80);
        assert_eq!(h.count, 1);
        assert_eq!(h.total_rx, 1);
        assert!(!h.tick(16));
        assert!(h.tick(17));
        assert_eq!(h.preset, 2);
    }
}
