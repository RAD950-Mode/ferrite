//! WSPR-2 (Weak Signal Propagation Reporter) beacon & spotter state machine inside Ferrite.
//!
//! 2-minute UTC slots (`:00, :02, :04, ...`), `110.592 s` 4-FSK TX (`1.46484375 Hz` spacing) via
//! BK4829 sub-Hz modulator (`plan_tx_pll_m0`), and streaming `24 kHz -> 375 Hz` Si4732 USB RX via `uwspr`.

use crate::ft8::plan_tx_pll_m0;
use crate::rad950::GridAward;
use ferrite_core::freq::Freq10;
use ferrite_core::uwspr::{encode_wspr, Decoded, N_SYMBOLS};

/// Standard WSPR-2 USB dial frequencies (in 10 Hz units):
/// TX-allowed HF bands (`10m, 12m, 15m, 17m`) + RX-only bands (`20m, 30m, 40m, 80m`).
pub const WSPR_DIALS: [Freq10; 8] = [
    2_812_460, // 10m: 28.1246 MHz (TX allowed)
    2_492_460, // 12m: 24.9246 MHz (TX allowed)
    2_109_460, // 15m: 21.0946 MHz (TX allowed)
    1_810_460, // 17m: 18.1046 MHz (TX allowed)
    1_409_560, // 20m: 14.0956 MHz (RX only)
    1_013_870, // 30m: 10.1387 MHz (RX only)
      703_860, // 40m:  7.0386 MHz (RX only)
      356_860, // 80m:  3.5686 MHz (RX only)
];

pub const WSPR_DBM_STEPS: [u8; 5] = [20, 23, 27, 30, 33];
pub const WSPR_SPOTS_CAP: usize = 16;

/// WSPR TX beacon duty cycle (politeness & PA thermal management).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WsprDuty {
    Pct20,  // 1 in 5 slots (every 10 min)
    Pct33,  // 1 in 3 slots (every 6 min)
    Pct50,  // 1 in 2 slots (every 4 min)
    Pct100, // every 2 min slot
}

impl WsprDuty {
    pub fn next(self) -> Self {
        match self {
            Self::Pct20 => Self::Pct33,
            Self::Pct33 => Self::Pct50,
            Self::Pct50 => Self::Pct100,
            Self::Pct100 => Self::Pct20,
        }
    }

    pub fn gap(self) -> u8 {
        match self {
            Self::Pct20 => 4,
            Self::Pct33 => 2,
            Self::Pct50 => 1,
            Self::Pct100 => 0,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Pct20 => "20%",
            Self::Pct33 => "33%",
            Self::Pct50 => "50%",
            Self::Pct100 => "100%",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WsprRow {
    pub call: [u8; 6],
    pub call_len: u8,
    pub grid: [u8; 4],
    pub dbm: u8,
    pub audio_dhz: u16,
    pub snr_db: i8,
    pub dt_ds: i8,
    pub drift_hz: i8,
    pub slot: u32,
    pub award: GridAward,
}

impl WsprRow {
    pub const EMPTY: Self = Self {
        call: [0; 6],
        call_len: 0,
        grid: *b"----",
        dbm: 0,
        audio_dhz: 15_000,
        snr_db: -30,
        dt_ds: 0,
        drift_hz: 0,
        slot: 0,
        award: GridAward::None,
    };

    pub fn call_bytes(&self) -> &[u8] {
        &self.call[..self.call_len as usize]
    }
}

pub struct WsprState {
    pub dial_idx: u8,
    pub tx_audio_hz: u16,
    pub tx_dbm: u8,
    pub duty: WsprDuty,
    pub beacon_on: bool,
    pub slots_until_tx: u8,
    pub tx_count: u16,
    pub rows: [WsprRow; WSPR_SPOTS_CAP],
    pub row_count: u8,
    pub last_slot: u32,
    pub finish_sent_slot: u32,
    pub tx_slot: u32,
    pub finish_due: bool,
    pub reset_due: bool,
    pub pending_tx: Option<(Freq10, u8, u8, [u8; N_SYMBOLS])>,
}

impl WsprState {
    pub const fn new() -> Self {
        Self {
            dial_idx: 0,
            tx_audio_hz: 1_500,
            tx_dbm: 27,
            duty: WsprDuty::Pct50,
            beacon_on: false,
            slots_until_tx: 0,
            tx_count: 0,
            rows: [WsprRow::EMPTY; WSPR_SPOTS_CAP],
            row_count: 0,
            last_slot: u32::MAX,
            finish_sent_slot: u32::MAX,
            tx_slot: u32::MAX,
            finish_due: false,
            reset_due: false,
            pending_tx: None,
        }
    }

    pub fn dial(&self) -> Freq10 {
        WSPR_DIALS[self.dial_idx as usize % WSPR_DIALS.len()]
    }

    pub fn stop(&mut self) {
        self.beacon_on = false;
        self.pending_tx = None;
        self.slots_until_tx = 0;
    }

    pub fn cycle_dbm(&mut self) -> u8 {
        let idx = WSPR_DBM_STEPS.iter().position(|&d| d == self.tx_dbm).unwrap_or(2);
        self.tx_dbm = WSPR_DBM_STEPS[(idx + 1) % WSPR_DBM_STEPS.len()];
        self.tx_dbm
    }

    /// Pick the clearest 10 Hz TX offset inside the standard WSPR `1,420..=1,580 Hz` subband.
    pub fn pick_clear_tx_hz(&mut self) -> u16 {
        let n = self.row_count as usize;
        if n == 0 {
            return self.tx_audio_hz;
        }
        let mut best_hz = self.tx_audio_hz.clamp(1_420, 1_580);
        let mut best_gap = 0u16;
        let mut cand = 1_420u16;
        while cand <= 1_580 {
            let mut min_gap = u16::MAX;
            for r in &self.rows[..n] {
                let rhz = (r.audio_dhz / 10) as u16;
                min_gap = min_gap.min(rhz.abs_diff(cand));
            }
            if min_gap > best_gap {
                best_gap = min_gap;
                best_hz = cand;
            }
            cand += 10;
        }
        self.tx_audio_hz = best_hz;
        best_hz
    }

    /// Arm WSPR TX beacon (auto-dodges if a heard spot sits within ±12 Hz; transmits on the very next even UTC minute).
    pub fn start_beacon(&mut self) {
        let cur = self.tx_audio_hz;
        if self.rows[..self.row_count as usize]
            .iter()
            .any(|r| ((r.audio_dhz / 10) as u16).abs_diff(cur) < 12)
        {
            self.pick_clear_tx_hz();
        }
        self.beacon_on = true;
        self.slots_until_tx = 0;
    }

    pub fn on_rx(&mut self, d: Decoded, award: GridAward) {
        let slot = if self.last_slot == u32::MAX { 0 } else { self.last_slot };
        let row = WsprRow {
            call: d.msg.call,
            call_len: d.msg.call_len,
            grid: d.msg.grid,
            dbm: d.msg.dbm,
            audio_dhz: d.audio_dhz,
            snr_db: d.snr_db,
            dt_ds: d.dt_ds,
            drift_hz: d.drift_hz,
            slot,
            award,
        };
        for i in (1..WSPR_SPOTS_CAP).rev() {
            self.rows[i] = self.rows[i - 1];
        }
        self.rows[0] = row;
        if (self.row_count as usize) < WSPR_SPOTS_CAP {
            self.row_count += 1;
        }
    }

    /// Drive 2-minute WSPR UTC slot boundaries (`:00, :02, :04, ...`) and stage `WsprFinish`, `WsprReset`, or `pending_tx`.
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
        cal_idle: bool,
    ) {
        if utc_sec == 0 || !cal_idle {
            return;
        }
        let slot = utc_sec / 120;
        let sec_in_slot = utc_sec % 120;
        // Finish RX decode at +115.5 s (all 336 half-symbols finish by +114.69 s, leaving 4.5 s before next even min!)
        if sec_in_slot == 115 && ms_in_sec >= 500 && self.finish_sent_slot != slot {
            self.finish_sent_slot = slot;
            if !tx_in_flight {
                self.finish_due = true;
            }
        }
        if slot == self.last_slot {
            return;
        }
        if self.last_slot != u32::MAX {
            self.reset_due = true;
        }
        self.last_slot = slot;

        if !self.beacon_on || !utc_ok || !tx_allowed || tx_in_flight || my_call.is_empty() {
            return;
        }
        if self.slots_until_tx > 0 {
            self.slots_until_tx -= 1;
            return;
        }
        let Some(tones) = encode_wspr(my_call, my_grid, self.tx_dbm) else {
            return;
        };
        let (pll_10hz, m0) = plan_tx_pll_m0(self.dial(), self.tx_audio_hz);
        self.pending_tx = Some((pll_10hz, tx_power, m0, tones));
        self.finish_sent_slot = slot;
        self.tx_slot = slot;
        self.slots_until_tx = self.duty.gap();
    }

    pub fn on_tx_done(&mut self, ok: bool) {
        if ok {
            self.tx_count = self.tx_count.saturating_add(1);
        }
    }
}
