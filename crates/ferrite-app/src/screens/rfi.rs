//! RFI Hunter UI screen (`MENU 0 3 10`):
//! - Automatically scans the selected HF/VHF range and ranks culprits strongest-first.
//! - Zero-In Foxhunt View:
//!   - `LEFT` (`<`) / `RIGHT` (`>`): step between ranked culprits (`#1` strongest -> `#2` -> `#3`...)
//!   - `UP` (`^`) / `DOWN` (`v`): hop harmonics (`1x` -> `2x` -> `3x` -> ... up to 64 MHz)
//!   - `1`: rescan current range
//!   - `#`: cycle scan range (`Wide 2-18M`, `HF Ham`, `40m`, `20m`, `10m-6m`) & rescan
//!   - `*`: toggle AM / USB audio monitor (below 18 MHz)
//!   - `OK` (`MENU`): reset peak-hold & sparkline
//!   - `Knob`: fine-tune ±1 kHz

use super::shared::*;
use super::{Cx, Hints, View};
use crate::chan::ChannelStore;
use crate::keys::{KeyEvent, Press};
use crate::rfi::{RfiKind, RfiState, HIST_LEN};
use crate::{App, Screen};
use ferrite_core::freq::Freq10;
use ferrite_core::keys::Key;
use ferrite_ui::assets::*;
use ferrite_ui::gfx::*;
use ferrite_ui::panel::{Panel, W};
use ferrite_ui::text::Buf;
use ferrite_ui::widgets as w;
use ufmt::uwrite;

const CARD: u16 = 0x18E5;
const CYAN: u16 = 0x07FF;
const MUTED: u16 = 0x9CF3;
const BAR_BG: u16 = 0x1082;
const GREEN_BAR: u16 = 0x2688;
const YELLOW_BAR: u16 = 0xFE40;
const ORANGE_BAR: u16 = 0xFC60;
const RED_BAR: u16 = 0xF945;

const TOP_Y: i32 = w::SBAR_H;
const FOOT_Y: i32 = 296;

const R_HDR: usize = 0;
const R_FREQ: usize = 1;
const R_METER: usize = 2;
const R_SPARK: usize = 3;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct RfiScr;

pub fn open(_app: &mut App) -> Screen {
    Screen::Rfi(RfiScr)
}

fn fmt_mhz(f: Freq10, out: &mut Buf<20>) {
    let mhz = f / 100_000;
    let khz = (f % 100_000) / 100;
    let _ = uwrite!(out, "{}.", mhz);
    if khz < 100 {
        let _ = uwrite!(out, "0");
    }
    if khz < 10 {
        let _ = uwrite!(out, "0");
    }
    let _ = uwrite!(out, "{}", khz);
}

fn fmt_s_units(dbm: i16, out: &mut Buf<12>) {
    if dbm <= -125 {
        out.set(b"S0");
    } else if dbm < -73 {
        let s = ((dbm + 127) / 6).clamp(1, 9);
        let _ = uwrite!(out, "S{}", s);
    } else {
        let over = ((dbm + 73) / 10) * 10;
        if over <= 0 {
            out.set(b"S9");
        } else {
            let _ = uwrite!(out, "S9+{}", over.min(60));
        }
    }
}

fn rssi_to_px(dbm: i16, max_w: i32) -> i32 {
    // Map -120 dBm..=-40 dBm (80 dB span) to 0..=max_w
    let clamped = (dbm as i32).clamp(-120, -40);
    ((clamped + 120) * max_w) / 80
}

fn fmt_kind(kind: RfiKind, out: &mut Buf<24>) {
    match kind {
        RfiKind::Smps(df) => {
            let _ = uwrite!(out, "SMPS ~{} kHz", df);
        }
        other => out.set(other.short_label().as_bytes()),
    }
}

impl View for RfiScr {
    fn name(self) -> &'static str {
        "RFI Hunter"
    }

    fn title(self, _app: &App, b: &mut Buf<10>) {
        b.set(b"RFI HUNT");
    }

    fn own_arrows(self) -> bool {
        true
    }

    fn hints(self, app: &App) -> Hints {
        let scanning = app.rfi_host().is_some_and(|h| h.state == RfiState::Scanning);
        if scanning {
            Hints::new(&[("EXIT", "Stop"), ("#", "Band")])
        } else {
            Hints::new(&[("<>", "Next"), ("^v", "Harm"), ("#", "Band")])
        }
    }

    fn key(self, app: &mut App, ev: KeyEvent, _store: &impl ChannelStore) {
        if !matches!(ev.press, Press::Short | Press::Repeat) {
            return;
        }
        let now = app.now;
        match ev.key {
            Key::Exit => {
                app.back();
                return;
            }
            Key::Right => {
                if app.rfi_host_mut().is_some_and(|h| h.state == RfiState::Hunting && h.next_culprit()) {
                    app.rfi_tune_current();
                }
            }
            Key::Left => {
                if app.rfi_host_mut().is_some_and(|h| h.state == RfiState::Hunting && h.prev_culprit()) {
                    app.rfi_tune_current();
                }
            }
            Key::Up => {
                let moved = app.rfi_host_mut().is_some_and(|h| h.state == RfiState::Hunting && h.harmonic_up());
                if moved {
                    app.rfi_tune_current();
                } else if app.rfi_host().is_some_and(|h| h.state == RfiState::Hunting) {
                    app.show_toast(b"Harmonic", b"At 64 MHz max", false);
                }
            }
            Key::Down => {
                if app.rfi_host_mut().is_some_and(|h| h.state == RfiState::Hunting && h.harmonic_down()) {
                    app.rfi_tune_current();
                }
            }
            Key::Digit(1) => {
                if let Some(h) = app.rfi_host_mut() {
                    h.start_scan(now);
                }
                app.rfi_tune_current();
            }
            Key::Hash => {
                let label = if let Some(h) = app.rfi_host_mut() {
                    h.range = h.range.next();
                    h.start_scan(now);
                    Some(h.range.label())
                } else {
                    None
                };
                app.rfi_tune_current();
                if let Some(l) = label {
                    app.show_toast(b"RFI Range", l.as_bytes(), false);
                }
            }
            Key::Star => {
                let on = if let Some(h) = app.rfi_host_mut() {
                    h.usb_audio = !h.usb_audio;
                    Some(h.usb_audio)
                } else {
                    None
                };
                app.rfi_tune_current();
                if let Some(usb) = on {
                    app.show_toast(b"Demod", if usb { b"USB (carrier tone)" } else { b"AM (buzz/hum)" }, false);
                }
            }
            Key::Menu => {
                if let Some(h) = app.rfi_host_mut() {
                    if h.state == RfiState::Hunting {
                        h.reset_meter();
                        app.show_toast(b"Peak Hold", b"Reset", false);
                    }
                }
            }
            _ => {}
        }
        app.screen = Screen::Rfi(self);
    }

    fn knob(self, app: &mut App, dir: i32, _store: &impl ChannelStore) {
        if let Some(h) = app.rfi_host_mut() {
            if h.state == RfiState::Hunting {
                h.fine_step(dir.clamp(-10, 10) as i16);
                app.rfi_tune_current();
            }
        }
        app.screen = Screen::Rfi(self);
    }

    fn ptt(self, app: &mut App, down: bool) {
        if down {
            app.show_toast(b"RFI Hunter", b"Receive-only mode", false);
        }
        app.screen = Screen::Rfi(self);
    }

    fn render(self, app: &mut App, lcd: &mut impl Panel, _cx: &Cx<impl ChannelStore>) {
        let Some(h) = app.rfi_host() else {
            if app.dirty(R_HDR, 1) {
                lcd.fill(0, TOP_Y, W, FOOT_Y - TOP_Y, BG);
                lcd.text4(8, TOP_Y + 24, b"RFI Hunter", &UI_14, CYAN, BG);
            }
            return;
        };
        let state = h.state;
        let range = h.range;
        let scan_idx = h.scan_idx;
        let scan_len = h.scan_len;
        let count = h.count;
        let idx = h.idx;
        let harmonic = h.harmonic;
        let fine_khz = h.fine_khz;
        let usb_audio = h.usb_audio;
        let target_f = h.target_freq();
        let base_f = h.current_culprit().map_or(target_f, |c| c.freq);
        let floor_dbm = h.floor_dbm;
        let live_rssi = h.live_rssi;
        let peak_rssi = h.peak_rssi;
        let live_si4732 = h.live_si4732;
        let kind = h.live_kind();
        let hist_len = h.hist_len;
        let history = h.history;

        if state == RfiState::Scanning {
            // Clean single-region scanning display
            let sh = Mix::new()
                .n(1)
                .n(range as u32)
                .n(scan_idx as u32)
                .n(target_f)
                .n((live_rssi as i32 + 200) as u32)
                .get();
            if app.dirty(R_HDR, sh) {
                lcd.fill(0, TOP_Y, W, FOOT_Y - TOP_Y, BG);
                let mut tbuf = Buf::<28>::new();
                let _ = uwrite!(tbuf, "SCANNING: {}", range.label());
                lcd.text4(10, TOP_Y + 26, tbuf.as_bytes(), &UI_14, CYAN, BG);

                let mut fbuf = Buf::<20>::new();
                fmt_mhz(target_f, &mut fbuf);
                let _ = uwrite!(fbuf, " MHz");
                lcd.text4(10, TOP_Y + 62, fbuf.as_bytes(), &NAME_22, TEXT, BG);

                // Progress bar
                let bar_x = 10;
                let bar_y = TOP_Y + 86;
                let bar_w = W - 20;
                let bar_h = 20;
                lcd.fill(bar_x, bar_y, bar_w, bar_h, BAR_BG);
                let fill_w = if scan_len > 0 { (scan_idx as i32 * bar_w) / scan_len as i32 } else { 0 };
                if fill_w > 0 {
                    lcd.fill(bar_x, bar_y, fill_w.min(bar_w), bar_h, CYAN);
                }

                let mut pbuf = Buf::<24>::new();
                let _ = uwrite!(pbuf, "{} / {} pts   {} dBm", scan_idx, scan_len, live_rssi);
                lcd.text4(10, bar_y + 38, pbuf.as_bytes(), &UI_12, MUTED, BG);

                // Live RSSI bar during scan
                let rb_y = bar_y + 56;
                lcd.fill(bar_x, rb_y, bar_w, 16, BAR_BG);
                let rw = rssi_to_px(live_rssi, bar_w);
                if rw > 0 {
                    lcd.fill(bar_x, rb_y, rw, 16, AMBER);
                }
            }
            return;
        }

        // Region 0: Top rank + harmonic + chip/mode header
        let hdr_y = TOP_Y;
        let hdr_h = Mix::new()
            .n(2)
            .n(idx as u32)
            .n(count as u32)
            .n(harmonic as u32)
            .n(live_si4732 as u32)
            .n(usb_audio as u32)
            .n(range as u32)
            .get();
        if app.dirty(R_HDR, hdr_h) {
            lcd.fill(0, hdr_y, W, 26, CARD);
            let mut rbuf = Buf::<20>::new();
            let _ = uwrite!(rbuf, "#{}/{} {}", idx + 1, count.max(1), range.label());
            lcd.text4(6, hdr_y + 18, rbuf.as_bytes(), &UI_12, TEXT, CARD);

            // Harmonic pill (amber when > 1x)
            let mut hbuf = Buf::<8>::new();
            let _ = uwrite!(hbuf, "{}x", harmonic);
            let hbg = if harmonic > 1 { AMBER } else { BAR_BG };
            let hfg = if harmonic > 1 { BG } else { CYAN };
            let hw = text4_width(hbuf.as_bytes(), &UI_12) + 10;
            let hx = W - hw - 52;
            lcd.fill(hx, hdr_y + 4, hw, 18, hbg);
            lcd.text4(hx + 5, hdr_y + 17, hbuf.as_bytes(), &UI_12, hfg, hbg);

            // Chip/Mode badge
            let mb: &[u8] = if live_si4732 {
                if usb_audio { b"SI USB" } else { b"SI AM" }
            } else {
                b"BK AM"
            };
            let mw = text4_width(mb, &UI_12);
            lcd.text4(W - mw - 6, hdr_y + 17, mb, &UI_12, MUTED, CARD);
        }

        // Region 1: Big Frequency + Classification pill
        let freq_y = hdr_y + 26;
        let kind_tag = match kind {
            RfiKind::Smps(df) => 1000u32 + df as u32,
            RfiKind::NarrowCarrier => 1,
            RfiKind::Impulsive => 2,
            RfiKind::Broadband => 3,
            RfiKind::Modulated => 4,
        };
        let freq_h = Mix::new()
            .n(target_f)
            .n(base_f)
            .n(harmonic as u32)
            .n((fine_khz as i32 + 500) as u32)
            .n(kind_tag)
            .get();
        if app.dirty(R_FREQ, freq_h) {
            lcd.fill(0, freq_y, W, 62, BG);
            let mut fbuf = Buf::<20>::new();
            fmt_mhz(target_f, &mut fbuf);
            let _ = uwrite!(fbuf, " MHz");
            lcd.text4(8, freq_y + 28, fbuf.as_bytes(), &NAME_22, CYAN, BG);

            // Classification pill
            let mut kbuf = Buf::<24>::new();
            fmt_kind(kind, &mut kbuf);
            let kbg = match kind {
                RfiKind::Smps(_) => RED_BAR,
                RfiKind::Impulsive => ORANGE_BAR,
                RfiKind::NarrowCarrier => AMBER,
                _ => CARD,
            };
            let kfg = match kind {
                RfiKind::Broadband | RfiKind::Modulated => TEXT,
                _ => BG,
            };
            let kw = text4_width(kbuf.as_bytes(), &UI_12) + 12;
            lcd.fill(8, freq_y + 36, kw, 20, kbg);
            lcd.text4(14, freq_y + 50, kbuf.as_bytes(), &UI_12, kfg, kbg);

            // Show fundamental when on harmonic > 1x
            if harmonic > 1 {
                let mut bbuf = Buf::<20>::new();
                bbuf.set(b"1x:");
                fmt_mhz(base_f, &mut bbuf);
                let bw = text4_width(bbuf.as_bytes(), &UI_12);
                lcd.text4(W - bw - 8, freq_y + 50, bbuf.as_bytes(), &UI_12, MUTED, BG);
            }
        }

        // Region 2: GIANT Signal Meter + numeric dBm / S-unit / +dB above floor
        let meter_y = freq_y + 62;
        let meter_h = Mix::new()
            .n((live_rssi as i32 + 200) as u32)
            .n((peak_rssi as i32 + 200) as u32)
            .n((floor_dbm as i32 + 200) as u32)
            .get();
        if app.dirty(R_METER, meter_h) {
            lcd.fill(0, meter_y, W, 106, BG);

            // Big numeric dBm + S-units + above-floor delta
            let mut sbuf = Buf::<12>::new();
            fmt_s_units(live_rssi, &mut sbuf);
            lcd.text4(8, meter_y + 28, sbuf.as_bytes(), &NAME_22, TEXT, BG);

            let mut dbuf = Buf::<16>::new();
            let _ = uwrite!(dbuf, "{} dBm", live_rssi);
            let dw = text4_width(dbuf.as_bytes(), &UI_15B);
            lcd.text4(W - dw - 8, meter_y + 24, dbuf.as_bytes(), &UI_15B, AMBER, BG);

            // Giant 46px full-width color-graded bar
            let bx = 8;
            let by = meter_y + 38;
            let bw = W - 16;
            let bh = 44;
            lcd.fill(bx, by, bw, bh, BAR_BG);

            let fill = rssi_to_px(live_rssi, bw);
            if fill > 0 {
                let z1 = (bw * 35) / 100; // green
                let z2 = (bw * 60) / 100; // yellow
                let z3 = (bw * 80) / 100; // orange
                let w1 = fill.min(z1);
                if w1 > 0 {
                    lcd.fill(bx, by, w1, bh, GREEN_BAR);
                }
                if fill > z1 {
                    let w2 = (fill - z1).min(z2 - z1);
                    lcd.fill(bx + z1, by, w2, bh, YELLOW_BAR);
                }
                if fill > z2 {
                    let w3 = (fill - z2).min(z3 - z2);
                    lcd.fill(bx + z2, by, w3, bh, ORANGE_BAR);
                }
                if fill > z3 {
                    lcd.fill(bx + z3, by, fill - z3, bh, RED_BAR);
                }
            }

            // Bright white Peak-Hold vertical marker
            if peak_rssi > -125 {
                let px = bx + rssi_to_px(peak_rssi, bw).clamp(0, bw - 3);
                lcd.fill(px, by - 2, 3, bh + 4, TEXT);
            }

            // Sub-row: Peak hold + delta above floor
            let mut pbuf = Buf::<32>::new();
            let delta = live_rssi.saturating_sub(floor_dbm);
            if delta >= 0 {
                let _ = uwrite!(pbuf, "Pk:{}dBm  +{}dB vs flr", peak_rssi, delta);
            } else {
                let _ = uwrite!(pbuf, "Pk:{}dBm  {}dB vs flr", peak_rssi, delta);
            }
            lcd.text4(8, by + bh + 16, pbuf.as_bytes(), &UI_12, MUTED, BG);
        }

        // Region 3: Scrolling RSSI Sparkline (last 48 samples)
        let spark_y = meter_y + 108;
        let spark_h = FOOT_Y - spark_y - 4;
        let last_v = if hist_len > 0 { history[hist_len - 1] } else { -127 };
        let sh = Mix::new()
            .n(hist_len as u32)
            .n((last_v as i32 + 200) as u32)
            .n(idx as u32)
            .n(harmonic as u32)
            .get();
        if app.dirty(R_SPARK, sh) && spark_h >= 20 {
            let sx = 8;
            let sw = W - 16;
            lcd.fill(sx, spark_y, sw, spark_h, CARD);
            let col_w = (sw / HIST_LEN as i32).max(2);
            for i in 0..hist_len {
                let h_px = rssi_to_px(history[i], spark_h - 4).max(1);
                let cx = sx + i as i32 * col_w;
                let col = if history[i] >= -65 {
                    RED_BAR
                } else if history[i] >= -80 {
                    ORANGE_BAR
                } else {
                    CYAN
                };
                lcd.fill(cx, spark_y + spark_h - h_px - 2, (col_w - 1).max(1), h_px, col);
            }
        }
    }
}
