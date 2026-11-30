//! Optional Kenwood TS-480 (`ID020;`) ASCII CAT interface over the USB programming cable.
//!
//! Designed for N1MM+, Hamlib (`rigctld -m 2028`), WSJT-X, FLRig, and CW contest loggers:
//! - VFO frequency read/set (`FA;`, `FB;`, `IF;`) with automatic HF band switching in RTCW
//! - Direct onboard CW keying (`KY <text>;`) and Esc abort (`KY ;` / `RX;`)
//! - Live CW speed sync (`KS;` / `KSnnn;`)
//! - Mode (`MD;`), filter BW (`FW;`), TX power (`PC;`), S-meter (`SM0;`), power state (`PS;`), ID (`ID020;`)
//! - Zero heap allocation, ~150 B static state inside [`crate::ports::Ports`], 0 B stack frame overhead.

use crate::rtcw::CW_BW_HZ;
use crate::term::Sink;
use crate::App;
use ferrite_core::msg::{LiveAll, ModeLive};
use ferrite_core::urtcw::CW_BANDS;

const RX_CAP: usize = 48;
const TX_CAP: usize = 96;

pub struct Cat {
    rx: [u8; RX_CAP],
    rx_len: u8,
    tx: [u8; TX_CAP],
    tx_len: u8,
}

impl Default for Cat {
    fn default() -> Self {
        Self::new()
    }
}

impl Cat {
    pub const fn new() -> Self {
        Self {
            rx: [0; RX_CAP],
            rx_len: 0,
            tx: [0; TX_CAP],
            tx_len: 0,
        }
    }

    /// Feed one byte from the USB cable while `app.rtcw.usb_cat` is enabled.
    pub fn feed(&mut self, app: &mut App, live: &LiveAll, b: u8) {
        if b == b'\r' || b == b'\n' {
            return;
        }
        if b == b';' {
            let n = self.rx_len as usize;
            let mut cmd = [0u8; RX_CAP];
            cmd[..n].copy_from_slice(&self.rx[..n]);
            self.rx_len = 0;
            if n >= 2 {
                self.handle(app, live, &cmd[..n]);
            }
            return;
        }
        if (self.rx_len as usize) < RX_CAP {
            self.rx[self.rx_len as usize] = b;
            self.rx_len += 1;
        } else {
            // Overlong garbage frame: reset until next `;`
            self.rx_len = 0;
        }
    }

    /// Flush any queued CAT reply bytes to the cable sink.
    pub fn drain(&mut self, out: &mut impl Sink) {
        if self.tx_len > 0 {
            out.put(&self.tx[..self.tx_len as usize]);
            self.tx_len = 0;
        }
    }

    fn push_bytes(&mut self, s: &[u8]) {
        for &b in s {
            if (self.tx_len as usize) < TX_CAP {
                self.tx[self.tx_len as usize] = b;
                self.tx_len += 1;
            }
        }
    }

    fn push_uint(&mut self, mut val: u64, width: usize) {
        let mut buf = [b'0'; 16];
        let w = width.min(buf.len());
        for i in (0..w).rev() {
            buf[i] = b'0' + (val % 10) as u8;
            val /= 10;
        }
        self.push_bytes(&buf[..w]);
    }

    fn current_freq_hz(app: &App) -> u64 {
        if app.rtcw_open() {
            app.rtcw.vfo.tx_freq10 as u64 * 10
        } else {
            app.slots[app.active as usize].vfo as u64 * 10
        }
    }

    fn set_freq_hz(app: &mut App, hz: u64) {
        let freq10 = (hz / 10) as u32;
        if freq10 == 0 {
            return;
        }
        if app.rtcw_open() {
            // Auto-switch RTCW band if target frequency falls inside one of the calibrated HF CW bands.
            for (i, b) in CW_BANDS.iter().enumerate() {
                if freq10 >= b.min_freq10 && freq10 <= b.max_freq10 {
                    app.rtcw.vfo.band_idx = i as u8;
                    break;
                }
            }
            app.rtcw.vfo.tx_freq10 = freq10;
            app.rtcw_retune();
        } else {
            let s = app.active as usize;
            app.slots[s].vfo = freq10;
            app.slots[s].vfo_mode = true;
        }
    }

    fn current_mode_digit(app: &App) -> u8 {
        if app.rtcw_open() {
            b'3' // CW
        } else {
            b'4' // FM
        }
    }

    fn current_tx(app: &App, live: &LiveAll) -> bool {
        if app.rtcw_open() {
            app.rtcw.tx_hold || app.rtcw.rf_key_down
        } else {
            live.tx.keyed
        }
    }

    fn current_smeter(live: &LiveAll) -> u32 {
        let rssi = match live.mode {
            ModeLive::Rtcw { rssi, .. } => rssi,
            _ => -127,
        };
        // Map -127..-67 dBm to Kenwood SM0 range 0..30
        ((rssi as i32 + 127).clamp(0, 60) / 2) as u32
    }

    fn parse_uint(s: &[u8]) -> Option<u64> {
        if s.is_empty() {
            return None;
        }
        let mut v = 0u64;
        for &b in s {
            if !b.is_ascii_digit() {
                return None;
            }
            v = v.saturating_mul(10).saturating_add((b - b'0') as u64);
        }
        Some(v)
    }

    fn handle(&mut self, app: &mut App, live: &LiveAll, cmd: &[u8]) {
        let p0 = cmd[0].to_ascii_uppercase();
        let p1 = cmd[1].to_ascii_uppercase();
        let arg = &cmd[2..];

        match (p0, p1) {
            // Rig ID: Kenwood TS-480 = 020
            (b'I', b'D') => self.push_bytes(b"ID020;"),
            // Power state: On
            (b'P', b'S') => {
                if arg.is_empty() {
                    self.push_bytes(b"PS1;");
                }
            }
            // Auto-info: off
            (b'A', b'I') => {
                if arg.is_empty() {
                    self.push_bytes(b"AI0;");
                }
            }
            // VFO A / VFO B frequency (11-digit Hz)
            (b'F', b'A') | (b'F', b'B') => {
                if arg.is_empty() {
                    self.push_bytes(&[b'F', p1]);
                    self.push_uint(Self::current_freq_hz(app), 11);
                    self.push_bytes(b";");
                } else if arg.len() >= 8 {
                    if let Some(hz) = Self::parse_uint(arg) {
                        Self::set_freq_hz(app, hz);
                    }
                }
            }
            // RX / TX VFO select (always VFO A = 0)
            (b'F', b'R') => {
                if arg.is_empty() {
                    self.push_bytes(b"FR0;");
                }
            }
            (b'F', b'T') => {
                if arg.is_empty() {
                    self.push_bytes(b"FT0;");
                }
            }
            // 38-byte Kenwood TS-480 IF status frame (N1MM+ primary poll)
            (b'I', b'F') => {
                self.push_bytes(b"IF");
                self.push_uint(Self::current_freq_hz(app), 11); // P1: 11-digit Hz
                self.push_bytes(b"     "); // P2: 5 spaces
                self.push_bytes(b"+0000"); // P3: RIT/XIT offset
                self.push_bytes(b"00"); // P4: RIT off, P5: XIT off
                self.push_bytes(b"000"); // P6: mem channel
                self.push_bytes(&[if Self::current_tx(app, live) { b'1' } else { b'0' }]); // P7: TX/RX
                self.push_bytes(&[Self::current_mode_digit(app)]); // P8: Mode (3=CW)
                self.push_bytes(b"000000 ;"); // P9..P14 + ';'
            }
            // Operating mode (3 = CW)
            (b'M', b'D') => {
                if arg.is_empty() {
                    self.push_bytes(&[b'M', b'D', Self::current_mode_digit(app), b';']);
                }
            }
            // Keyer speed in WPM (KS005..KS045)
            (b'K', b'S') => {
                if arg.is_empty() {
                    self.push_bytes(b"KS");
                    self.push_uint(app.rtcw.keyer.cfg.wpm as u64, 3);
                    self.push_bytes(b";");
                } else if let Some(wpm) = Self::parse_uint(arg) {
                    app.rtcw.keyer.cfg.wpm = (wpm as u8).clamp(5, 45);
                }
            }
            // Direct CW text keying (KY <text>; or KY ; to abort)
            (b'K', b'Y') => {
                if arg.is_empty() {
                    let busy = if app.rtcw.keyer.macro_active() { b'1' } else { b'0' };
                    self.push_bytes(&[b'K', b'Y', busy, b';']);
                } else {
                    // Kenwood syntax: `KY <24-char message>;` (first byte after KY is space or '0')
                    let body = if arg[0] == b' ' { &arg[1..] } else { arg };
                    let mut end = body.len();
                    while end > 0 && body[end - 1] == b' ' {
                        end -= 1;
                    }
                    let trimmed = &body[..end];
                    if trimmed.is_empty() || trimmed == b"0" {
                        app.rtcw.keyer.abort_macro();
                    } else {
                        app.rtcw.keyer.send_text(trimmed);
                    }
                }
            }
            // RX: abort CW macro / release TX
            (b'R', b'X') => {
                app.rtcw.keyer.abort_macro();
                app.rtcw_set_tx_hold(false);
            }
            // TX: no-op unless needed (N1MM uses KY for CW keying)
            (b'T', b'X') => {}
            // S-meter (SM0 -> SM00000..SM00030)
            (b'S', b'M') => {
                self.push_bytes(b"SM0");
                self.push_uint(Self::current_smeter(live) as u64, 4);
                self.push_bytes(b";");
            }
            // Filter width (FW0500..FW4000)
            (b'F', b'W') => {
                if arg.is_empty() {
                    self.push_bytes(b"FW");
                    self.push_uint(app.rtcw.bw_hz() as u64, 4);
                    self.push_bytes(b";");
                } else if let Some(hz) = Self::parse_uint(arg) {
                    let mut best = 0u8;
                    let mut best_diff = u32::MAX;
                    for (i, &w) in CW_BW_HZ.iter().enumerate() {
                        let d = (w as i32 - hz as i32).unsigned_abs();
                        if d < best_diff {
                            best_diff = d;
                            best = i as u8;
                        }
                    }
                    app.rtcw.bw_idx = best;
                    app.rtcw_retune();
                }
            }
            // TX power (PC001..PC005)
            (b'P', b'C') => {
                if arg.is_empty() {
                    let w = match app.rtcw.tx_power {
                        0 => 1,
                        1 => 3,
                        _ => 5,
                    };
                    self.push_bytes(b"PC");
                    self.push_uint(w, 3);
                    self.push_bytes(b";");
                } else if let Some(w) = Self::parse_uint(arg) {
                    app.rtcw.tx_power = if w <= 1 { 0 } else if w <= 3 { 1 } else { 2 };
                }
            }
            // Filter low/high cut queries (keep Hamlib/N1MM happy)
            (b'S', b'L') => {
                if arg.is_empty() {
                    self.push_bytes(b"SL00;");
                }
            }
            (b'S', b'H') => {
                if arg.is_empty() {
                    self.push_bytes(b"SH00;");
                }
            }
            // Unknown command: standard Kenwood reply
            _ => self.push_bytes(b"?;"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::rtcw as rtcw_scr;
    use std::string::String;
    use std::vec::Vec;

    struct VecSink(Vec<u8>);
    impl Sink for VecSink {
        fn put(&mut self, b: &[u8]) {
            self.0.extend_from_slice(b);
        }
        fn room(&self) -> usize {
            4096
        }
    }

    fn run_cat(cat: &mut Cat, app: &mut App, cmd: &[u8]) -> String {
        let live = LiveAll::default();
        for &b in cmd {
            cat.feed(app, &live, b);
        }
        let mut sink = VecSink(Vec::new());
        cat.drain(&mut sink);
        String::from_utf8(sink.0).unwrap()
    }

    #[test]
    fn ts480_id_freq_wpm_ky_and_if_frame() {
        let mut app = App::new(crate::tests::set(), crate::tests::alert());
        app.screen = rtcw_scr::open(&mut app);
        let mut cat = Cat::new();

        assert_eq!(run_cat(&mut cat, &mut app, b"ID;"), "ID020;");
        assert_eq!(run_cat(&mut cat, &mut app, b"FA;"), "FA00018086000;");
        assert_eq!(run_cat(&mut cat, &mut app, b"MD;"), "MD3;");

        // Tune to 15m CW via FA (TX+RX band, index 7)
        assert_eq!(run_cat(&mut cat, &mut app, b"FA00021025000;"), "");
        assert_eq!(app.rtcw.vfo.band_idx, 7); // 15m
        assert!(app.rtcw.vfo.band().tx_ok);
        assert_eq!(run_cat(&mut cat, &mut app, b"FA;"), "FA00021025000;");

        // Tune to 40m CW via FA (RX-only band, index 3)
        assert_eq!(run_cat(&mut cat, &mut app, b"FA00007030000;"), "");
        assert_eq!(app.rtcw.vfo.band_idx, 3); // 40m
        assert!(!app.rtcw.vfo.band().tx_ok);
        assert_eq!(run_cat(&mut cat, &mut app, b"FA;"), "FA00007030000;");

        // Tune back to 15m for IF test
        assert_eq!(run_cat(&mut cat, &mut app, b"FA00021025000;"), "");

        // 38-byte Kenwood IF frame
        let if_resp = run_cat(&mut cat, &mut app, b"IF;");
        assert_eq!(if_resp.len(), 38, "IF frame must be 38 bytes, got {:?}", if_resp);
        assert!(if_resp.starts_with("IF00021025000"));
        assert!(if_resp.ends_with(';'));

        // Keyer speed KS
        assert_eq!(run_cat(&mut cat, &mut app, b"KS026;"), "");
        assert_eq!(run_cat(&mut cat, &mut app, b"KS;"), "KS026;");
        assert_eq!(app.rtcw.keyer.cfg.wpm, 26);

        // Direct CW keying KY + abort
        assert_eq!(run_cat(&mut cat, &mut app, b"KY CQ TEST NQ6N;"), "");
        assert!(app.rtcw.keyer.macro_active());
        assert_eq!(run_cat(&mut cat, &mut app, b"KY;"), "KY1;");
        assert_eq!(run_cat(&mut cat, &mut app, b"KY ;"), "");
        assert!(!app.rtcw.keyer.macro_active());
        assert_eq!(run_cat(&mut cat, &mut app, b"KY;"), "KY0;");
    }
}
