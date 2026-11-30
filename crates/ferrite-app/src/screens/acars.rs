//! VHF ACARS Flight Tracker UI screen (`MENU 0 3 9`):
//! - Page 0 (Feed): Live frequency + preset bar, RSSI / RX counter, `[SCAN]` / `[MON]` badges,
//!   and scrollable list of decoded aircraft flights & messages (newest first).
//! - Page 1 (Detail): Full ARINC 618 metadata (Flight ID, Tail Reg, Label + meaning, Dir, Freq,
//!   Block/Msg#, RSSI, Age, CRC status) and word-wrapped message body.

use super::shared::*;
use super::{Cx, Hints, View};
use crate::acars::{AcarsEntry, PRESETS};
use crate::chan::ChannelStore;
use crate::keys::{KeyEvent, Press};
use crate::{App, Screen};
use ferrite_core::decoders::uacars;
use ferrite_core::keys::Key;
use ferrite_core::msg::ModeLive;
use ferrite_ui::assets::*;
use ferrite_ui::gfx::*;
use ferrite_ui::panel::{Panel, W};
use ferrite_ui::text::Buf;
use ferrite_ui::widgets as w;
use ufmt::uwrite;

const CARD: u16 = 0x18E5; // dark slate card background (RGB565)
const CARD_SEL: u16 = 0x2968; // selected row background
const PILL_OFF: u16 = 0x2945; // muted gray badge when OFF
const CYAN: u16 = 0x07FF;
const MUTED: u16 = 0x9CF3;
const TOP_Y: i32 = w::SBAR_H;
const FOOT_Y: i32 = 296;
const CONTENT_H: i32 = FOOT_Y - TOP_Y;

const PAGE_FEED: u8 = 0;
const PAGE_DETAIL: u8 = 1;
const VISIBLE_ROWS: usize = 5;

const R_HDR: usize = 0;
const R_RSSI: usize = 1;
const R_SUB: usize = 2;
const R_BODY: usize = 3;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub struct AcarsScr {
    page: u8,
    sel: u8,
}

pub fn open(_app: &mut App) -> Screen {
    Screen::Acars(AcarsScr { page: PAGE_FEED, sel: 0 })
}

impl View for AcarsScr {
    fn name(self) -> &'static str {
        "ACARS"
    }

    fn title(self, _app: &App, b: &mut Buf<10>) {
        if self.page == PAGE_DETAIL {
            b.set(b"ACARS MSG");
        } else {
            b.set(b"ACARS");
        }
    }

    fn own_arrows(self) -> bool {
        true
    }

    fn hints(self, _app: &App) -> Hints {
        if self.page == PAGE_DETAIL {
            Hints::new(&[("EXIT", "Back"), ("Up/Dn", "Msg"), ("#", "Mon")])
        } else {
            Hints::new(&[("MENU", "Open"), ("*", "Scan"), ("#", "Mon")])
        }
    }

    fn key(mut self, app: &mut App, ev: KeyEvent, _store: &impl ChannelStore) {
        if !matches!(ev.press, Press::Short | Press::Repeat) {
            return;
        }
        if self.page == PAGE_DETAIL {
            let count = app.acars_host().map_or(0, |h| h.count);
            match ev.key {
                Key::Exit => {
                    self.page = PAGE_FEED;
                    app.redraw_all();
                }
                Key::Up => {
                    if self.sel > 0 {
                        self.sel -= 1;
                    }
                }
                Key::Down => {
                    if (self.sel as usize) + 1 < count as usize {
                        self.sel += 1;
                    }
                }
                Key::Hash if ev.press == Press::Short => {
                    let on = if let Some(h) = app.acars_host_mut() {
                        h.toggle_monitor();
                        h.monitor
                    } else {
                        false
                    };
                    app.acars_retune();
                    app.show_toast(b"ACARS Audio", if on { b"Monitor ON" } else { b"Monitor OFF" }, false);
                }
                _ => {}
            }
            app.screen = Screen::Acars(self);
            return;
        }

        // PAGE_FEED
        let count = app.acars_host().map_or(0, |h| h.count);
        match ev.key {
            Key::Exit if ev.press == Press::Short => {
                app.back();
                return;
            }
            Key::Menu if ev.press == Press::Short => {
                if count > 0 {
                    if self.sel >= count {
                        self.sel = count - 1;
                    }
                    self.page = PAGE_DETAIL;
                    app.redraw_all();
                } else {
                    app.show_toast(b"ACARS", b"No messages yet", false);
                }
            }
            Key::Up => {
                if self.sel > 0 {
                    self.sel -= 1;
                }
            }
            Key::Down => {
                if (self.sel as usize) + 1 < count as usize {
                    self.sel += 1;
                }
            }
            Key::Left => {
                if let Some(h) = app.acars_host_mut() {
                    h.scan = false;
                    h.step_preset(-1);
                }
                app.acars_retune();
            }
            Key::Right => {
                if let Some(h) = app.acars_host_mut() {
                    h.scan = false;
                    h.step_preset(1);
                }
                app.acars_retune();
            }
            Key::Star if ev.press == Press::Short => {
                let on = if let Some(h) = app.acars_host_mut() {
                    h.toggle_scan();
                    h.scan
                } else {
                    false
                };
                app.acars_retune();
                app.show_toast(b"ACARS Scan", if on { b"Scanning US freqs" } else { b"Scan OFF" }, false);
            }
            Key::Hash if ev.press == Press::Short => {
                let on = if let Some(h) = app.acars_host_mut() {
                    h.toggle_monitor();
                    h.monitor
                } else {
                    false
                };
                app.acars_retune();
                app.show_toast(b"ACARS Audio", if on { b"Monitor ON" } else { b"Monitor OFF" }, false);
            }
            Key::Digit(0) if ev.press == Press::Short => {
                if let Some(h) = app.acars_host_mut() {
                    h.clear();
                }
                self.sel = 0;
                app.show_toast(b"ACARS", b"Feed cleared", false);
            }
            Key::Digit(d) if ev.press == Press::Short && (1..=9).contains(&d) => {
                let idx = (d - 1) as usize;
                if idx < PRESETS.len() {
                    if let Some(h) = app.acars_host_mut() {
                        h.scan = false;
                        h.preset = idx as u8;
                    }
                    app.acars_retune();
                }
            }
            _ => {}
        }
        app.screen = Screen::Acars(self);
    }

    fn knob(mut self, app: &mut App, delta: i32, _store: &impl ChannelStore) {
        if delta == 0 {
            return;
        }
        let count = app.acars_host().map_or(0, |h| h.count);
        if count > 0 {
            let max = count as i32 - 1;
            self.sel = (self.sel as i32 + delta).clamp(0, max) as u8;
        } else {
            if let Some(h) = app.acars_host_mut() {
                h.scan = false;
                h.step_preset(if delta > 0 { 1 } else { -1 });
            }
            app.acars_retune();
        }
        app.screen = Screen::Acars(self);
    }

    fn ptt(self, app: &mut App, down: bool) {
        if down {
            app.show_toast(b"ACARS", b"Receive-only mode", false);
        }
        app.screen = Screen::Acars(self);
    }

    fn render(self, app: &mut App, lcd: &mut impl Panel, cx: &Cx<impl ChannelStore>) {
        let rssi = match cx.live.mode {
            ModeLive::Acars { rssi, .. } => rssi,
            _ => -127,
        };
        if self.page == PAGE_DETAIL {
            let (count, now_s, total) = match app.acars_host() {
                Some(h) => (h.count, h.now_s, h.total_rx),
                None => (0, 0, 0),
            };
            let dh = Mix::new()
                .n(PAGE_DETAIL as u32)
                .n(self.sel as u32)
                .n(count as u32)
                .n(total)
                .n(now_s / 5) // refresh age every 5s
                .get();
            if app.dirty(R_BODY, dh) {
                self.draw_detail(app, lcd);
            }
            return;
        }

        let (preset, freq, pname, scan, mon, total, count, now_s) = match app.acars_host() {
            Some(h) => (h.preset, h.freq(), h.preset_name(), h.scan, h.monitor, h.total_rx, h.count, h.now_s),
            None => (0, PRESETS[0].0, PRESETS[0].1, false, false, 0, 0, 0),
        };

        // Region 0: Left header (frequency + AM) — only repaints when frequency changes
        let hdr_y = TOP_Y;
        let hdr_h = Mix::new().n(PAGE_FEED as u32).n(freq).get();
        if app.dirty(R_HDR, hdr_h) {
            lcd.fill(0, hdr_y, 130, 24, CARD);
            let mut fbuf = Buf::<24>::new();
            let mhz = freq / 100_000;
            let khz = (freq % 100_000) / 100;
            let _ = uwrite!(fbuf, "{}.", mhz);
            if khz < 100 {
                let _ = uwrite!(fbuf, "0");
            }
            if khz < 10 {
                let _ = uwrite!(fbuf, "0");
            }
            let _ = uwrite!(fbuf, "{} AM", khz);
            lcd.text4(6, hdr_y + 17, fbuf.as_bytes(), &UI_14, CYAN, CARD);
        }

        // Region 1: Right header (RSSI quantized to 2 dB + RX count) — tiny 110x24 box, zero flicker
        let rssi_q = (rssi / 2) * 2;
        let rssi_h = Mix::new().n(PAGE_FEED as u32).n((rssi_q as i32 + 200) as u32).n(total).get();
        if app.dirty(R_RSSI, rssi_h) {
            lcd.fill(130, hdr_y, W - 130, 24, CARD);
            let mut sbuf = Buf::<20>::new();
            let _ = uwrite!(sbuf, "{}dBm RX:{}", rssi_q, total);
            let sw = text4_width(sbuf.as_bytes(), &UI_12);
            lcd.text4(W - sw - 6, hdr_y + 16, sbuf.as_bytes(), &UI_12, TEXT, CARD);
        }

        // Region 2: Preset name + always-visible SCAN & MON status pills
        let sub_y = hdr_y + 24;
        let sub_h = Mix::new()
            .n(PAGE_FEED as u32)
            .n(preset as u32)
            .n(scan as u32)
            .n(mon as u32)
            .get();
        if app.dirty(R_SUB, sub_h) {
            lcd.fill(0, sub_y, W, 21, BG);
            let mut pbuf = Buf::<28>::new();
            let _ = uwrite!(pbuf, "< {} {}/{} >", pname, preset + 1, PRESETS.len());
            lcd.text4(6, sub_y + 15, pbuf.as_bytes(), &UI_12, AMBER, BG);

            let mon_w = text4_width(b"MON", &UI_12) + 8;
            let scan_w = text4_width(b"SCAN", &UI_12) + 8;
            let mon_x = W - mon_w - 4;
            let scan_x = mon_x - scan_w - 4;

            let (sbg, sfg) = if scan { (AMBER, BG) } else { (PILL_OFF, MUTED) };
            lcd.fill(scan_x, sub_y + 3, scan_w, 15, sbg);
            lcd.text4(scan_x + 4, sub_y + 15, b"SCAN", &UI_12, sfg, sbg);

            let (mbg, mfg) = if mon { (GREEN, BG) } else { (PILL_OFF, MUTED) };
            lcd.fill(mon_x, sub_y + 3, mon_w, 15, mbg);
            lcd.text4(mon_x + 4, sub_y + 15, b"MON", &UI_12, mfg, mbg);

            lcd.fill(0, sub_y + 20, W, 1, 0x3186);
        }

        // Region 3: Feed body (only repaints when messages/selection change, or every 5s when non-empty)
        let body_y = sub_y + 21;
        let age_bucket = if count > 0 { now_s / 5 } else { 0 };
        let body_h = Mix::new()
            .n(PAGE_FEED as u32)
            .n(self.sel as u32)
            .n(count as u32)
            .n(total)
            .n(age_bucket)
            .get();
        if app.dirty(R_BODY, body_h) {
            self.draw_feed_body(app, lcd, body_y);
        }
    }
}

impl AcarsScr {
    fn draw_feed_body(self, app: &App, lcd: &mut impl Panel, list_y: i32) {
        lcd.fill(0, list_y, W, FOOT_Y - list_y, BG);
        let Some(h) = app.acars_host() else {
            lcd.text4(12, list_y + 30, b"ACARS", &UI_14, CYAN, BG);
            return;
        };
        let count = h.count as usize;
        let now_s = h.now_s;
        let sel = (self.sel as usize).min(count.saturating_sub(1));

        if count == 0 {
            lcd.fill(8, list_y + 18, W - 16, 114, CARD);
            lcd.text4(18, list_y + 42, b"VHF ACARS DECODER", &UI_14, CYAN, CARD);
            lcd.text4(18, list_y + 64, b"2400 bps MSK / ARINC 618", &UI_12, TEXT, CARD);
            lcd.text4(18, list_y + 84, b"Waiting for aircraft bursts...", &UI_12, MUTED, CARD);
            lcd.text4(18, list_y + 108, b"<>:Freq  *:Scan  #:Audio", &UI_12, AMBER, CARD);
            return;
        }

        let scroll = if sel >= VISIBLE_ROWS { sel + 1 - VISIBLE_ROWS } else { 0 };
        for row in 0..VISIBLE_ROWS {
            let idx = scroll + row;
            if idx >= count {
                break;
            }
            let e = &h.entries[idx];
            let ry = list_y + 2 + (row as i32) * 38;
            let is_sel = idx == sel;
            let bg = if is_sel { CARD_SEL } else if row & 1 == 0 { CARD } else { BG };
            lcd.fill(2, ry, W - 4, 36, bg);
            if is_sel {
                lcd.fill(2, ry, 3, 36, CYAN);
            }

            // Row line 1: Flight (or Reg) + Reg + [Label] + Age
            let flight = e.msg.flight_trimmed();
            let reg = e.msg.reg_trimmed();
            let mut hbuf = Buf::<24>::new();
            if !flight.is_empty() {
                push_bytes(&mut hbuf, flight);
                let _ = uwrite!(hbuf, " ");
                push_bytes(&mut hbuf, reg);
            } else if !reg.is_empty() {
                push_bytes(&mut hbuf, reg);
            } else {
                hbuf.set(b"AIRCRAFT");
            }
            lcd.text4(8, ry + 14, hbuf.as_bytes(), &UI_12, AMBER, bg);

            // Right side: [LBL] + age
            let mut abuf = Buf::<14>::new();
            let _ = uwrite!(abuf, "[");
            push_byte(&mut abuf, e.msg.label[0]);
            push_byte(&mut abuf, e.msg.label[1]);
            let _ = uwrite!(abuf, "] ");
            fmt_age(&mut abuf, now_s.saturating_sub(e.rx_s));
            let aw = text4_width(abuf.as_bytes(), &UI_12);
            lcd.text4(W - aw - 6, ry + 14, abuf.as_bytes(), &UI_12, CYAN, bg);

            // Row line 2: Message text preview (or label description)
            let mut prev = Buf::<36>::new();
            let txt = e.msg.text_bytes();
            if !txt.is_empty() {
                for &c in txt.iter().take(34) {
                    push_byte(&mut prev, if c == b'\r' || c == b'\n' { b' ' } else { c });
                }
            } else {
                push_bytes(&mut prev, uacars::label_desc(e.msg.label).as_bytes());
            }
            lcd.text4(8, ry + 31, prev.as_bytes(), &UI_12, TEXT, bg);
        }
    }

    fn draw_detail(self, app: &App, lcd: &mut impl Panel) {
        lcd.fill(0, TOP_Y, W, CONTENT_H, BG);
        let Some(h) = app.acars_host() else {
            lcd.text4(12, TOP_Y + 30, b"No messages", &UI_14, MUTED, BG);
            return;
        };
        if h.count == 0 {
            lcd.text4(12, TOP_Y + 30, b"No messages", &UI_14, MUTED, BG);
            return;
        }
        let idx = (self.sel as usize).min(h.count as usize - 1);
        let e: AcarsEntry = h.entries[idx];
        let age = h.now_s.saturating_sub(e.rx_s);

        // Top flight/reg banner
        let y0 = TOP_Y;
        lcd.fill(0, y0, W, 26, CARD);
        let mut tbuf = Buf::<26>::new();
        let fl = e.msg.flight_trimmed();
        let rg = e.msg.reg_trimmed();
        if !fl.is_empty() {
            push_bytes(&mut tbuf, fl);
            let _ = uwrite!(tbuf, " / ");
        }
        push_bytes(&mut tbuf, if rg.is_empty() { b"UNKNOWN" } else { rg });
        lcd.text4(8, y0 + 18, tbuf.as_bytes(), &UI_14, AMBER, CARD);

        let mut ibuf = Buf::<10>::new();
        let _ = uwrite!(ibuf, "{}/{}", idx + 1, h.count);
        let iw = text4_width(ibuf.as_bytes(), &UI_12);
        lcd.text4(W - iw - 6, y0 + 17, ibuf.as_bytes(), &UI_12, MUTED, CARD);

        // Metadata lines
        let mut y = y0 + 42;
        let mut l1 = Buf::<36>::new();
        let _ = uwrite!(l1, "LBL:");
        push_byte(&mut l1, e.msg.label[0]);
        push_byte(&mut l1, e.msg.label[1]);
        let _ = uwrite!(l1, " ");
        push_bytes(&mut l1, uacars::label_desc(e.msg.label).as_bytes());
        lcd.text4(8, y, l1.as_bytes(), &UI_12, CYAN, BG);
        y += 16;

        let mut l2 = Buf::<38>::new();
        let dir = if e.msg.is_downlink() { "AIR->GND" } else { "GND->AIR" };
        let mhz = e.freq / 100_000;
        let khz = (e.freq % 100_000) / 100;
        let _ = uwrite!(l2, "{} {}.", dir, mhz);
        if khz < 100 {
            let _ = uwrite!(l2, "0");
        }
        if khz < 10 {
            let _ = uwrite!(l2, "0");
        }
        let _ = uwrite!(l2, "{} {}dBm ", khz, e.rssi);
        fmt_age(&mut l2, age);
        lcd.text4(8, y, l2.as_bytes(), &UI_12, MUTED, BG);
        y += 16;

        let mut l3 = Buf::<36>::new();
        let _ = uwrite!(l3, "BLK:");
        push_byte(&mut l3, e.msg.block_id);
        let _ = uwrite!(l3, " MSG:");
        push_bytes(&mut l3, &e.msg.msg_no);
        let _ = uwrite!(l3, " {}", if e.msg.errors > 0 { "1-BIT FIX" } else { "CRC OK" });
        lcd.text4(8, y, l3.as_bytes(), &UI_12, GREEN, BG);
        y += 8;

        lcd.fill(6, y, W - 12, 1, 0x3186);
        y += 16;

        // Word-wrapped body text (up to 10 lines of 32 chars)
        let body = e.msg.text_bytes();
        if body.is_empty() {
            lcd.text4(8, y, b"(No text body / ACK frame)", &UI_12, MUTED, BG);
            return;
        }
        let mut line = Buf::<34>::new();
        let mut lines = 0usize;
        for &ch in body {
            if ch == b'\r' {
                continue;
            }
            if ch == b'\n' || line.as_bytes().len() >= 32 {
                lcd.text4(8, y, line.as_bytes(), &UI_12, TEXT, BG);
                line = Buf::new();
                y += 16;
                lines += 1;
                if lines >= 10 || y > FOOT_Y - 4 {
                    break;
                }
                if ch == b'\n' {
                    continue;
                }
            }
            push_byte(&mut line, ch);
        }
        if !line.as_bytes().is_empty() && lines < 10 && y <= FOOT_Y - 4 {
            lcd.text4(8, y, line.as_bytes(), &UI_12, TEXT, BG);
        }
    }
}

fn push_byte<const N: usize>(b: &mut Buf<N>, c: u8) {
    let ch = if (0x20..=0x7E).contains(&c) { c as char } else { ' ' };
    let _ = uwrite!(b, "{}", ch);
}

fn push_bytes<const N: usize>(b: &mut Buf<N>, s: &[u8]) {
    for &c in s {
        push_byte(b, c);
    }
}

fn fmt_age<const N: usize>(b: &mut Buf<N>, s: u32) {
    if s < 60 {
        let _ = uwrite!(b, "{}s", s);
    } else if s < 3600 {
        let _ = uwrite!(b, "{}m", s / 60);
    } else {
        let _ = uwrite!(b, "{}h", s / 3600);
    }
}
