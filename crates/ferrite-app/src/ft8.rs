//! Clean-room FT8 QSO sequencer, band table, TX frequency/mantissa planner, and decoded activity ring.

use ferrite_core::freq::Freq10;
use ferrite_core::uft8::{encode_tones, pack_free_text, pack_standard, unpack, Decoded, Ft8Msg, N_SYMBOLS};
use crate::rad950::GridAward;

/// Standard worldwide FT8 USB dial frequencies (10 Hz units) matching Ferrite's 6 HF bands.
pub const FT8_DIALS: [Freq10; 6] = [
    2_807_400, // 10m: 28.074 MHz (TX allowed)
    2_491_500, // 12m: 24.915 MHz (TX allowed)
    2_107_400, // 15m: 21.074 MHz (TX allowed)
    1_810_000, // 17m: 18.100 MHz (TX allowed)
    1_407_400, // 20m: 14.074 MHz (RX-only on RT-950 Pro)
    707_400,   // 40m:  7.074 MHz (RX-only on RT-950 Pro)
];

pub const FT8_ACTIVITY_CAP: usize = 8;
const MAX_TRIES: u8 = 8;

/// One decoded FT8 line shown in Band Activity.
#[derive(Clone, Copy)]
pub struct Ft8Row {
    pub text: [u8; 28],
    pub text_len: u8,
    pub peer: [u8; 11],
    pub peer_len: u8,
    pub peer_grid: [u8; 4],
    pub audio_hz: u16,
    pub dt_ds: i8,
    pub snr_db: i8,
    pub slot: u32,
    pub is_cq: bool,
    pub to_me: bool,
    pub worked: bool,
    pub award: GridAward,
}

impl Ft8Row {
    pub const EMPTY: Self = Self {
        text: [0; 28],
        text_len: 0,
        peer: [0; 11],
        peer_len: 0,
        peer_grid: *b"----",
        audio_hz: 0,
        dt_ds: 0,
        snr_db: -24,
        slot: 0,
        is_cq: false,
        to_me: false,
        worked: false,
        award: GridAward::None,
    };

    pub fn text_bytes(&self) -> &[u8] {
        &self.text[..self.text_len as usize]
    }

    pub fn peer_bytes(&self) -> &[u8] {
        &self.peer[..self.peer_len as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ft8Stage {
    Idle,
    Cq,      // Tx6: CQ MYCALL MYGRID
    Call,    // Tx1: PEER MYCALL MYGRID
    Report,  // Tx2: PEER MYCALL -dd
    RReport, // Tx3: PEER MYCALL R-dd
    Rr73,     // Tx4: PEER MYCALL RR73
    Send73,   // Tx5: PEER MYCALL 73
    FreeText, // 13-char FT8 free text / SOS beacon (WSJT-X compatible)
}

/// Completed FT8 QSO record ready for logging.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ft8QsoLog {
    pub peer: [u8; 11],
    pub peer_len: u8,
    pub peer_grid: [u8; 4],
    pub rx_snr_db: i8,
    pub tx_snr_db: i8,
    pub dial: Freq10,
}

/// BK4829 -> Si4732 automatic leakage self-calibration state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelfCalPhase {
    Idle,
    /// Waiting one UI tick for DSP to switch to `DecoderKind::ToneCal` before keying low-drive pulse.
    ArmDsp,
    /// Radio task is keying the 900 ms low-drive `PA = 0x40` leakage pulse.
    Pulsing,
    /// Waiting for `DspCmd::ToneCalFinish` result from DSP task.
    Measuring,
}

/// Compute BK4829 base PLL frequency (`10 Hz` units) and exact `REG_40` (`exp = 2`) base mantissa `m0`
/// for CDCSS all-ones (gain 64) FT8 TX at `dial + audio_hz`:
/// measured `f_off(m) = 91.1 + 0.3612 * m` Hz (`91.1..183.2 Hz`), so `m0` in `27..=55` cancels
/// 10 Hz PLL quantization to `±0.18 Hz` and all 8 FT8 tones (`43.75 Hz` = `121.1 LSB`) fit cleanly
/// inside `m0..=m0+121 <= 176 <= 255`.
pub fn plan_tx_pll_m0(dial: Freq10, audio_hz: u16) -> (Freq10, u8) {
    let target_dhz: u64 = (dial as u64) * 100 + (audio_hz as u64) * 10;
    let pll_10hz = target_dhz.saturating_sub(1_010) / 100;
    let rem_dhz = target_dhz.saturating_sub(pll_10hz * 100); // 1010..=1109 dHz (101.0..110.9 Hz)
    // m0 = round((rem_dhz - 911) / 3.6118) = ((rem_dhz - 911) * 256 + 462) / 925
    let m0 = ((rem_dhz.saturating_sub(911) * 256 + 462) / 925).min(130) as u8;
    (pll_10hz as Freq10, m0)
}

/// Format signed FT8 signal report (`-24`..`+15`, optional leading `R`) into `out`.
fn fmt_report(snr: i8, roger: bool, out: &mut [u8; 6]) -> usize {
    let mut n = 0usize;
    if roger {
        out[n] = b'R';
        n += 1;
    }
    let clamped = snr.clamp(-30, 30);
    out[n] = if clamped < 0 { b'-' } else { b'+' };
    let mag = clamped.unsigned_abs();
    out[n + 1] = b'0' + (mag / 10);
    out[n + 2] = b'0' + (mag % 10);
    n + 3
}

/// Complete FT8 operating & QSO state (lives inside `Rad950Host`, ~700 B total).
pub struct Ft8State {
    pub dial_idx: u8,
    pub tx_audio_hz: u16,
    pub tx_parity: u8, // 0 = even 15s slots (:00/:30), 1 = odd (:15/:45)
    pub stage: Ft8Stage,
    pub peer: [u8; 11],
    pub peer_len: u8,
    pub peer_grid: [u8; 4],
    pub rx_snr_db: i8,
    pub tx_snr_db: i8,
    pub tries: u8,
    pub logged_current: bool,
    pub rows: [Ft8Row; FT8_ACTIVITY_CAP],
    pub row_count: u8,
    pub last_slot: u32,
    pub finish_sent_slot: u32,
    pub tx_slot: u32,
    pub last_tx_text: [u8; 28],
    pub last_tx_len: u8,
    /// Staged 13-character FT8 free-text / SOS emergency message (`i3=0, n3=0`).
    pub free_text: [u8; 13],
    pub free_text_len: u8,
    pub finish_due: bool,
    pub reset_due: bool,
    pub pending_tx: Option<(Freq10, u8, u8, [u8; N_SYMBOLS])>, // (pll_10hz, power, m0, tones)
    pub pending_log: Option<Ft8QsoLog>,
    /// Automatic BK4829 -> Si4732 leakage self-calibration state.
    pub cal_phase: SelfCalPhase,
    pub cal_dial: Freq10,
    /// Per-dial calibrated BFO correction `(dial, corr_hz)` applied automatically on that band.
    pub cal_corr: Option<(Freq10, i16)>,
    pub cal_last_snr: i8,
}

impl Ft8State {
    pub const fn new() -> Self {
        Self {
            dial_idx: 0,
            tx_audio_hz: 900,
            tx_parity: 0,
            stage: Ft8Stage::Idle,
            peer: [0; 11],
            peer_len: 0,
            peer_grid: *b"----",
            rx_snr_db: 0,
            tx_snr_db: 0,
            tries: 0,
            logged_current: false,
            rows: [Ft8Row::EMPTY; FT8_ACTIVITY_CAP],
            row_count: 0,
            last_slot: u32::MAX,
            finish_sent_slot: u32::MAX,
            tx_slot: u32::MAX,
            last_tx_text: [0; 28],
            last_tx_len: 0,
            free_text: [0; 13],
            free_text_len: 0,
            finish_due: false,
            reset_due: false,
            pending_tx: None,
            pending_log: None,
            cal_phase: SelfCalPhase::Idle,
            cal_dial: 0,
            cal_corr: None,
            cal_last_snr: 0,
        }
    }

    pub fn dial(&self) -> Freq10 {
        FT8_DIALS[self.dial_idx as usize % FT8_DIALS.len()]
    }

    pub fn peer_bytes(&self) -> &[u8] {
        &self.peer[..self.peer_len as usize]
    }

    pub fn last_tx_bytes(&self) -> &[u8] {
        &self.last_tx_text[..self.last_tx_len as usize]
    }

    pub fn stop(&mut self) {
        self.stage = Ft8Stage::Idle;
        self.pending_tx = None;
        self.tries = 0;
        self.last_tx_len = 0;
        if self.cal_phase == SelfCalPhase::ArmDsp {
            self.cal_phase = SelfCalPhase::Idle;
        }
    }

    /// Pick the clearest 50 Hz TX audio offset in `650..=1,250 Hz` maximizing minimum frequency
    /// distance from all recently heard stations in Band Activity (QRM avoidance).
    pub fn pick_clear_tx_hz(&mut self) -> u16 {
        let n = self.row_count as usize;
        if n == 0 {
            return self.tx_audio_hz;
        }
        let mut best_hz = self.tx_audio_hz.clamp(650, 1_250);
        let mut best_gap = 0u16;
        let mut cand = 650u16;
        while cand <= 1_250 {
            let mut min_gap = u16::MAX;
            for r in &self.rows[..n] {
                if r.audio_hz != 0 {
                    min_gap = min_gap.min(r.audio_hz.abs_diff(cand));
                }
            }
            if min_gap > best_gap {
                best_gap = min_gap;
                best_hz = cand;
            }
            cand += 50;
        }
        self.tx_audio_hz = best_hz;
        best_hz
    }

    pub fn start_cq(&mut self, cur_slot: u32) {
        // Auto-dodge occupied frequencies if a recently heard station sits within ±75 Hz of our TX offset
        let cur = self.tx_audio_hz;
        if self.rows[..self.row_count as usize]
            .iter()
            .any(|r| r.audio_hz != 0 && r.audio_hz.abs_diff(cur) < 75)
        {
            self.pick_clear_tx_hz();
        }
        self.stage = Ft8Stage::Cq;
        self.peer_len = 0;
        self.peer_grid = *b"----";
        self.tries = 0;
        self.logged_current = false;
        self.tx_parity = (cur_slot.wrapping_add(1) & 1) as u8;
    }

    pub fn is_sos(&self) -> bool {
        self.free_text_len >= 4 && self.free_text.starts_with(b"SOS ")
    }

    /// Stage a 13-character standard FT8 free-text transmission (`i3=0, n3=0`, WSJT-X compatible).
    /// Returns `false` if no valid FT8 free-text characters remained after filtering.
    pub fn start_free_text(&mut self, text: &[u8], cur_slot: u32) -> bool {
        self.free_text = [0; 13];
        let mut n = 0usize;
        for &b in text {
            if n >= 13 {
                break;
            }
            let c = b.to_ascii_uppercase();
            if b" 0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ+-./?".contains(&c) {
                self.free_text[n] = c;
                n += 1;
            }
        }
        if n == 0 {
            return false;
        }
        self.free_text_len = n as u8;
        self.peer_len = 0;
        self.tries = 0;
        self.logged_current = false;
        self.tx_parity = (cur_slot.wrapping_add(1) & 1) as u8;
        self.stage = Ft8Stage::FreeText;
        true
    }

    /// Format a standard 13-char FT8 SOS emergency beacon (`SOS <CALL> <GRID>` or `SOS <CALL>`).
    pub fn format_sos(my_call: &[u8], grid: &[u8; 4], buf: &mut [u8; 13]) -> usize {
        *buf = [0; 13];
        let mut n = 0usize;
        for &b in b"SOS " {
            buf[n] = b;
            n += 1;
        }
        let valid_grid = (b'A'..=b'R').contains(&grid[0].to_ascii_uppercase())
            && (b'A'..=b'R').contains(&grid[1].to_ascii_uppercase())
            && grid[2].is_ascii_digit()
            && grid[3].is_ascii_digit();
        let reserve_grid = if valid_grid { 5 } else { 0 };
        for &b in my_call {
            if n + reserve_grid >= 13 {
                break;
            }
            buf[n] = b.to_ascii_uppercase();
            n += 1;
        }
        if valid_grid && n + 5 <= 13 {
            buf[n] = b' ';
            n += 1;
            for &b in grid {
                buf[n] = b.to_ascii_uppercase();
                n += 1;
            }
        }
        n
    }

    /// Format and arm a standard 13-char FT8 SOS emergency beacon (`SOS <CALL> <GRID>` or `SOS <CALL>`).
    pub fn start_sos(&mut self, my_call: &[u8], grid: &[u8; 4], cur_slot: u32) {
        let mut buf = [0u8; 13];
        let n = Self::format_sos(my_call, grid, &mut buf);
        self.start_free_text(&buf[..n], cur_slot);
    }

    /// Answer a decoded Band Activity row (sets opposite parity to the row's slot and enters Tx1/Tx2).
    pub fn answer_row(&mut self, idx: usize) -> bool {
        if idx >= self.row_count as usize {
            return false;
        }
        let r = self.rows[idx];
        if r.peer_len == 0 {
            return false;
        }
        self.peer = r.peer;
        self.peer_len = r.peer_len;
        self.peer_grid = r.peer_grid;
        self.rx_snr_db = r.snr_db;
        self.tx_snr_db = 0;
        self.tries = 0;
        self.logged_current = false;
        self.tx_parity = (r.slot.wrapping_add(1) & 1) as u8;
        self.stage = if r.to_me { Ft8Stage::Report } else { Ft8Stage::Call };
        true
    }

    /// Process a decoded FT8 frame from `uft8::Ft8Receiver`, update Band Activity, and advance any active QSO.
    pub fn on_rx(&mut self, d: Decoded, my_call: &[u8]) {
        let msg = unpack(&d.payload);
        let mut text = [0u8; 28];
        let text_len = msg.format(&mut text) as u8;
        let slot = if self.last_slot == u32::MAX { 0 } else { self.last_slot };

        let mut peer = [0u8; 11];
        let mut peer_len = 0u8;
        let mut peer_grid = *b"----";
        let mut is_cq = false;
        let mut to_me = false;
        let mut rx_rpt: Option<i8> = None;
        let mut is_roger = false;
        let mut extra_is_73 = false;
        let mut extra_is_rr73 = false;

        if let Ft8Msg::Standard { to, to_len, de, de_len, extra, extra_len, is_cq: cq, snr_report, is_roger: rog } = msg {
            is_cq = cq;
            let to_s = &to[..to_len as usize];
            let de_s = &de[..de_len as usize];
            let ex_s = &extra[..extra_len as usize];
            to_me = !my_call.is_empty() && to_s.eq_ignore_ascii_case(my_call);
            peer_len = de_len;
            peer[..de_len as usize].copy_from_slice(de_s);
            if extra_len == 4
                && (b'A'..=b'R').contains(&ex_s[0])
                && (b'A'..=b'R').contains(&ex_s[1])
                && ex_s[2].is_ascii_digit()
                && ex_s[3].is_ascii_digit()
            {
                peer_grid.copy_from_slice(ex_s);
            }
            rx_rpt = snr_report;
            is_roger = rog;
            extra_is_73 = ex_s == b"73";
            extra_is_rr73 = ex_s == b"RR73" || ex_s == b"RRR";
        }

        let row = Ft8Row {
            text,
            text_len,
            peer,
            peer_len,
            peer_grid,
            audio_hz: d.audio_hz,
            dt_ds: d.dt_ds,
            snr_db: d.snr_db,
            slot,
            is_cq,
            to_me,
            worked: false,
            award: GridAward::None,
        };
        // Insert newest at index 0
        for i in (1..FT8_ACTIVITY_CAP).rev() {
            self.rows[i] = self.rows[i - 1];
        }
        self.rows[0] = row;
        if (self.row_count as usize) < FT8_ACTIVITY_CAP {
            self.row_count += 1;
        }

        // Advance active QSO state machine if this message is addressed to us!
        if !to_me || peer_len == 0 {
            return;
        }
        let from_active_peer =
            self.peer_len > 0 && peer[..peer_len as usize].eq_ignore_ascii_case(self.peer_bytes());

        // If we are calling CQ and someone answers us, lock onto them and send Report (Tx2) or RReport (Tx3)!
        if self.stage == Ft8Stage::Cq {
            self.peer = peer;
            self.peer_len = peer_len;
            if peer_grid != *b"----" {
                self.peer_grid = peer_grid;
            }
            self.rx_snr_db = d.snr_db;
            self.tries = 0;
            self.logged_current = false;
            self.tx_parity = (slot.wrapping_add(1) & 1) as u8;
            if let Some(snr) = rx_rpt {
                self.tx_snr_db = snr;
                self.stage = Ft8Stage::RReport;
            } else {
                self.stage = Ft8Stage::Report;
            }
            return;
        }

        if !from_active_peer {
            return;
        }
        self.rx_snr_db = d.snr_db;
        if peer_grid != *b"----" {
            self.peer_grid = peer_grid;
        }
        self.tries = 0;
        if extra_is_73 {
            // Peer sent 73 -> QSO complete!
            self.queue_log_once();
            self.stage = Ft8Stage::Idle;
        } else if extra_is_rr73 {
            // Peer sent RR73/RRR -> reply with 73 (Tx5) and log QSO!
            self.queue_log_once();
            self.stage = Ft8Stage::Send73;
        } else if let Some(snr) = rx_rpt {
            self.tx_snr_db = snr;
            if is_roger {
                // Peer sent R+report -> reply with RR73 (Tx4) and log QSO!
                self.queue_log_once();
                self.stage = Ft8Stage::Rr73;
            } else {
                // Peer sent report -> reply with R+report (Tx3)!
                self.stage = Ft8Stage::RReport;
            }
        }
    }

    fn queue_log_once(&mut self) {
        if self.logged_current || self.peer_len == 0 {
            return;
        }
        self.logged_current = true;
        self.pending_log = Some(Ft8QsoLog {
            peer: self.peer,
            peer_len: self.peer_len,
            peer_grid: self.peer_grid,
            rx_snr_db: self.rx_snr_db,
            tx_snr_db: self.tx_snr_db,
            dial: self.dial(),
        });
    }

    /// Drive 15-second FT8 slot boundaries (`:00, :15, :30, :45`) and stage `Ft8Finish`, `Ft8Reset`, or `pending_tx`.
    pub fn on_clock(
        &mut self,
        utc_sec: u32,
        ms_in_sec: u16,
        utc_ok: bool,
        tx_in_flight: bool,
        tx_allowed: bool,
        tx_power: u8,
        my_call: &[u8],
        my_grid: &[u8; 4],
    ) {
        if utc_sec == 0 || self.cal_phase != SelfCalPhase::Idle {
            return;
        }
        let slot = utc_sec / 15;
        let sec_in_slot = utc_sec % 15;
        // Finish RX decode at +13.80 s (all 170 half-symbols finish by +13.76 s, leaving ~1.2 s before :00)
        if sec_in_slot == 13 && ms_in_sec >= 800 && self.finish_sent_slot != slot {
            self.finish_sent_slot = slot;
            if !tx_in_flight {
                self.finish_due = true;
            }
        }
        if slot == self.last_slot {
            return;
        }
        if self.last_slot != u32::MAX {
            // Reset FT8 capture cleanly at every :00/:15/:30/:45 boundary so rows 0..170 align to 0.00..13.76 s.
            self.reset_due = true;
        }
        self.last_slot = slot;

        if self.stage == Ft8Stage::Idle || !utc_ok || !tx_allowed || tx_in_flight || my_call.is_empty() {
            return;
        }
        if (slot & 1) as u8 != self.tx_parity {
            return;
        }
        if self.tries >= MAX_TRIES {
            self.stop();
            return;
        }
        let Some(payload) = self.build_tx_payload(my_call, my_grid) else {
            return;
        };
        let tones = encode_tones(&payload);
        let msg = unpack(&payload);
        let n = msg.format(&mut self.last_tx_text);
        self.last_tx_len = n as u8;
        let (pll_10hz, m0) = plan_tx_pll_m0(self.dial(), self.tx_audio_hz);
        self.pending_tx = Some((pll_10hz, tx_power, m0, tones));
        self.finish_sent_slot = slot;
        self.tx_slot = slot;
        self.tries = self.tries.saturating_add(1);
    }

    fn build_tx_payload(&self, my_call: &[u8], my_grid: &[u8; 4]) -> Option<[u8; 10]> {
        let mut rpt_buf = [0u8; 6];
        let grid: &[u8] = if (b'A'..=b'R').contains(&my_grid[0].to_ascii_uppercase())
            && (b'A'..=b'R').contains(&my_grid[1].to_ascii_uppercase())
            && my_grid[2].is_ascii_digit()
            && my_grid[3].is_ascii_digit()
        {
            my_grid
        } else {
            b""
        };
        match self.stage {
            Ft8Stage::Idle => None,
            Ft8Stage::Cq => pack_standard(b"CQ", my_call, grid),
            Ft8Stage::Call => pack_standard(self.peer_bytes(), my_call, grid),
            Ft8Stage::Report => {
                let n = fmt_report(self.rx_snr_db, false, &mut rpt_buf);
                pack_standard(self.peer_bytes(), my_call, &rpt_buf[..n])
            }
            Ft8Stage::RReport => {
                let n = fmt_report(self.rx_snr_db, true, &mut rpt_buf);
                pack_standard(self.peer_bytes(), my_call, &rpt_buf[..n])
            }
            Ft8Stage::Rr73 => pack_standard(self.peer_bytes(), my_call, b"RR73"),
            Ft8Stage::Send73 => pack_standard(self.peer_bytes(), my_call, b"73"),
            Ft8Stage::FreeText if self.free_text_len > 0 => {
                Some(pack_free_text(&self.free_text[..self.free_text_len as usize]))
            }
            Ft8Stage::FreeText => None,
        }
    }

    /// Called when an FT8 TX burst finishes (`ok = true`) or aborts (`ok = false`).
    pub fn on_tx_done(&mut self, ok: bool) {
        if ok && matches!(self.stage, Ft8Stage::Rr73 | Ft8Stage::Send73) {
            // Final 73 / RR73 transmitted -> return cleanly to Idle (user can press 1 for next CQ).
            self.stage = Ft8Stage::Idle;
        } else if ok && self.stage == Ft8Stage::FreeText && !self.free_text.starts_with(b"SOS ") {
            // Regular 13-char free text sends once; SOS beacons repeat up to MAX_TRIES (or until 0=Stop).
            self.stage = Ft8Stage::Idle;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_tx_pll_m0_stays_in_valid_mantissa_range_for_all_hz() {
        for off in 400..=1900u16 {
            let (pll, m0) = plan_tx_pll_m0(2_807_400, off);
            let f_base = (pll as f64) * 10.0 + 91.1 + (m0 as f64) * 0.36118;
            let target = 28_074_000.0 + (off as f64);
            assert!((f_base - target).abs() <= 0.3, "off={off}: f_base={f_base} vs target={target}");
            assert!((m0 as u32) + 122 <= 255, "off={off}: m0={m0} overflows 255 for tone 7");
        }
    }

    #[test]
    fn full_two_station_ft8_qso_sequencer() {
        let mut a = Ft8State::new();
        let mut b = Ft8State::new();
        a.on_clock(14, 0, true, false, true, 0, b"N6RO", b"CM87");
        b.on_clock(14, 0, true, false, true, 0, b"WP2Z", b"FK77");
        a.start_cq(0); // parity = 1 (slot 1, t=15s)

        // Slot 1: A sends CQ N6RO CM87
        a.on_clock(15, 0, true, false, true, 0, b"N6RO", b"CM87");
        b.on_clock(15, 0, true, false, true, 0, b"WP2Z", b"FK77");
        assert!(a.pending_tx.take().is_some());
        assert_eq!(a.last_tx_bytes(), b"CQ N6RO CM87");
        let cq_p = pack_standard(b"CQ", b"N6RO", b"CM87").unwrap();
        b.on_rx(Decoded { payload: cq_p, audio_hz: 1200, dt_ds: 0, snr_db: -8 }, b"WP2Z");
        assert!(b.answer_row(0));
        assert_eq!(b.stage, Ft8Stage::Call);

        // Slot 2: B sends N6RO WP2Z FK77
        a.on_clock(30, 0, true, false, true, 0, b"N6RO", b"CM87");
        b.on_clock(30, 0, true, false, true, 0, b"WP2Z", b"FK77");
        assert!(b.pending_tx.take().is_some());
        assert_eq!(b.last_tx_bytes(), b"N6RO WP2Z FK77");
        let p = pack_standard(b"N6RO", b"WP2Z", b"FK77").unwrap();
        a.on_rx(Decoded { payload: p, audio_hz: 1200, dt_ds: 0, snr_db: -6 }, b"N6RO");
        assert_eq!(a.stage, Ft8Stage::Report);

        // Slot 3: A sends WP2Z N6RO -06
        a.on_clock(45, 0, true, false, true, 0, b"N6RO", b"CM87");
        b.on_clock(45, 0, true, false, true, 0, b"WP2Z", b"FK77");
        assert!(a.pending_tx.take().is_some());
        assert_eq!(a.last_tx_bytes(), b"WP2Z N6RO -06");
        let p = pack_standard(b"WP2Z", b"N6RO", b"-06").unwrap();
        b.on_rx(Decoded { payload: p, audio_hz: 1200, dt_ds: 0, snr_db: -9 }, b"WP2Z");
        assert_eq!(b.stage, Ft8Stage::RReport);

        // Slot 4: B sends N6RO WP2Z R-09
        a.on_clock(60, 0, true, false, true, 0, b"N6RO", b"CM87");
        b.on_clock(60, 0, true, false, true, 0, b"WP2Z", b"FK77");
        assert!(b.pending_tx.take().is_some());
        assert_eq!(b.last_tx_bytes(), b"N6RO WP2Z R-09");
        let p = pack_standard(b"N6RO", b"WP2Z", b"R-09").unwrap();
        a.on_rx(Decoded { payload: p, audio_hz: 1200, dt_ds: 0, snr_db: -7 }, b"N6RO");
        assert_eq!(a.stage, Ft8Stage::Rr73);
        assert!(a.pending_log.take().is_some(), "A should log QSO on R-report");

        // Slot 5: A sends WP2Z N6RO RR73 -> B logs & sends 73
        a.on_clock(75, 0, true, false, true, 0, b"N6RO", b"CM87");
        b.on_clock(75, 0, true, false, true, 0, b"WP2Z", b"FK77");
        assert!(a.pending_tx.take().is_some());
        assert_eq!(a.last_tx_bytes(), b"WP2Z N6RO RR73");
        a.on_tx_done(true);
        assert_eq!(a.stage, Ft8Stage::Idle);
        let p = pack_standard(b"WP2Z", b"N6RO", b"RR73").unwrap();
        b.on_rx(Decoded { payload: p, audio_hz: 1200, dt_ds: 0, snr_db: -5 }, b"WP2Z");
        assert_eq!(b.stage, Ft8Stage::Send73);
        assert!(b.pending_log.take().is_some(), "B should log QSO on RR73");
    }
}
