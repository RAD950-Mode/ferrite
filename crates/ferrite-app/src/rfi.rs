//! HF/VHF RFI Hunter (`MENU 0 3 10`):
//! - Sweeps selectable HF/VHF ranges via `RadioCmd::Hf` (SI4732 below 18 MHz, BK4829 18..64 MHz).
//! - Ranks the top 16 strongest RFI peaks strongest-first (`#1`..`#16`) above the median band floor.
//! - Runs a comb-spacing detector (`15..200 kHz`) and live SNR/jitter classifier to identify
//!   switching power supplies (`SMPS ~61 kHz`), narrowband clocks/carriers, arcing/impulsive noise,
//!   or broadband hash.
//! - Supports `<` / `>` culprit stepping and `^` / `v` harmonic hopping (`1x`, `2x`, `3x`, ... up to 64 MHz)
//!   with a giant signal meter, peak-hold, and scrolling RSSI sparkline for physical foxhunting.

use crate::App;
use ferrite_core::freq::{mhz, Freq10};
use ferrite_core::msg::{LiveAll, ModeLive, RadioCmd};

#[inline]
const fn khz(k: u32) -> Freq10 {
    k * 100
}

/// Maximum number of ranked RFI culprits retained from a scan.
pub const MAX_CULPRITS: usize = 16;
/// Maximum frequency points in a single scan sweep.
pub const MAX_SCAN_PTS: usize = 170;
/// Length of the live scrolling RSSI sparkline in Zero-In view.
pub const HIST_LEN: usize = 48;
/// Maximum harmonic frequency supported by the HF/BK4829 receiver path (64 MHz).
pub const MAX_HARM_FREQ: Freq10 = mhz(64);
/// Minimum settle time (ms) per scan step once `ModeLive::Hf` echoes the target freq
/// (`hf()` already waits for SI4732/BK4829 tune completion before calling `hf_poll()`).
const SCAN_SETTLE_MS: u32 = 0;
/// Maximum wait (ms) per scan step if `ModeLive::Hf` hasn't echoed the exact freq yet.
const SCAN_TIMEOUT_MS: u32 = 180;
/// HF mode numbers matching `firmware/src/tasks/radio/hf.rs`.
const MODE_AM: u8 = 0;
const MODE_USB: u8 = 3;

/// Classified RFI signature type.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RfiKind {
    /// Periodic harmonic comb from a switching power supply (fundamental spacing in kHz).
    Smps(u16),
    /// Steady narrowband clock, oscillator, or carrier (high SNR).
    NarrowCarrier,
    /// Impulsive / arcing / motor noise (rapid RSSI jitter).
    Impulsive,
    /// Elevated broadband switching/digital hash (low SNR, wide floor).
    Broadband,
    /// AM-modulated / hum / dimmer / broadcast-like interference.
    Modulated,
}

impl RfiKind {
    pub fn short_label(self) -> &'static str {
        match self {
            Self::Smps(_) => "SMPS Switcher",
            Self::NarrowCarrier => "Clock / Carrier",
            Self::Impulsive => "Arc / Motor",
            Self::Broadband => "Broadband Hash",
            Self::Modulated => "AM / Dimmer",
        }
    }
}

/// Selectable scan ranges (`#` cycles through them).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RfiRange {
    /// Wide 2..18 MHz SI4732 sweep (100 kHz steps, 161 pts) — finds SMPS combs & strongest HF RFI fast.
    WideSw = 0,
    /// Representative frequencies across all HF ham bands (160m..10m, ~90 pts).
    HfHam = 1,
    /// Fine 40m ham band sweep (7.000..7.300 MHz, 5 kHz steps, 61 pts).
    Band40m = 2,
    /// Fine 20m ham band sweep (14.000..14.350 MHz, 5 kHz steps, 71 pts).
    Band20m = 3,
    /// 10m..6m VHF-low sweep on BK4829 (28.0..54.0 MHz, 400 kHz steps, 66 pts).
    VhfLow = 4,
}

impl RfiRange {
    pub const ALL: [Self; 5] = [Self::WideSw, Self::HfHam, Self::Band40m, Self::Band20m, Self::VhfLow];

    pub fn next(self) -> Self {
        Self::ALL[(self as usize + 1) % Self::ALL.len()]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::WideSw => "Wide 2-18M",
            Self::HfHam => "HF Ham",
            Self::Band40m => "40m Band",
            Self::Band20m => "20m Band",
            Self::VhfLow => "10m-6m",
        }
    }

    /// Fill `out` with the frequencies (`Freq10`) to scan for this range, returning the count.
    pub fn fill_freqs(self, out: &mut [Freq10; MAX_SCAN_PTS]) -> usize {
        let mut n = 0usize;
        let mut push_range = |start_khz: u32, end_khz: u32, step_khz: u32| {
            let mut f = start_khz;
            while f <= end_khz && n < MAX_SCAN_PTS {
                out[n] = khz(f);
                n += 1;
                f += step_khz;
            }
        };
        match self {
            Self::WideSw => push_range(2_000, 18_000, 100),
            Self::HfHam => {
                push_range(1_800, 2_000, 40); // 160m (6)
                push_range(3_500, 4_000, 50); // 80m (11)
                push_range(7_000, 7_300, 20); // 40m (16)
                push_range(10_100, 10_150, 25); // 30m (3)
                push_range(14_000, 14_350, 25); // 20m (15)
                push_range(18_068, 18_168, 25); // 17m (5)
                push_range(21_000, 21_450, 45); // 15m (11)
                push_range(24_890, 24_990, 50); // 12m (3)
                push_range(28_000, 29_700, 100); // 10m (18)
            }
            Self::Band40m => push_range(7_000, 7_300, 5),
            Self::Band20m => push_range(14_000, 14_350, 5),
            Self::VhfLow => push_range(28_000, 54_000, 400),
        }
        n
    }
}

/// One detected RFI peak from a scan.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RfiCulprit {
    pub freq: Freq10,
    pub rssi: i16,
    pub above_floor: i16,
    pub snr: u8,
    pub kind: RfiKind,
}

impl RfiCulprit {
    pub const fn empty() -> Self {
        Self { freq: 0, rssi: -127, above_floor: 0, snr: 0, kind: RfiKind::Broadband }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RfiState {
    Scanning,
    Hunting,
}

/// Platform-owned static RFI Hunter runtime (0 B stack).
pub struct RfiHost {
    pub state: RfiState,
    pub range: RfiRange,
    pub scan_freqs: [Freq10; MAX_SCAN_PTS],
    pub scan_rssi: [i16; MAX_SCAN_PTS],
    pub scan_snr: [u8; MAX_SCAN_PTS],
    pub scan_len: usize,
    pub scan_idx: usize,
    pub step_at_ms: u32,
    pub floor_dbm: i16,

    pub culprits: [RfiCulprit; MAX_CULPRITS],
    pub count: usize,
    pub idx: usize,
    pub harmonic: u8,
    pub fine_khz: i16,
    pub usb_audio: bool,

    pub live_freq: Freq10,
    pub live_rssi: i16,
    pub live_snr: u8,
    pub live_si4732: bool,
    pub peak_rssi: i16,
    pub history: [i16; HIST_LEN],
    pub hist_len: usize,
    pub last_hist_ms: u32,
    pub jitter_acc: u16,
}

impl RfiHost {
    pub const fn new() -> Self {
        Self {
            state: RfiState::Scanning,
            range: RfiRange::WideSw,
            scan_freqs: [0; MAX_SCAN_PTS],
            scan_rssi: [-127; MAX_SCAN_PTS],
            scan_snr: [0; MAX_SCAN_PTS],
            scan_len: 0,
            scan_idx: 0,
            step_at_ms: 0,
            floor_dbm: -110,
            culprits: [RfiCulprit::empty(); MAX_CULPRITS],
            count: 0,
            idx: 0,
            harmonic: 1,
            fine_khz: 0,
            usb_audio: false,
            live_freq: mhz(7),
            live_rssi: -127,
            live_snr: 0,
            live_si4732: true,
            peak_rssi: -127,
            history: [-127; HIST_LEN],
            hist_len: 0,
            last_hist_ms: 0,
            jitter_acc: 0,
        }
    }

    /// Begin a fresh scan of `self.range`.
    pub fn start_scan(&mut self, now_ms: u32) -> Freq10 {
        self.scan_len = self.range.fill_freqs(&mut self.scan_freqs);
        self.scan_idx = 0;
        self.count = 0;
        self.idx = 0;
        self.harmonic = 1;
        self.fine_khz = 0;
        self.state = RfiState::Scanning;
        self.step_at_ms = now_ms;
        self.reset_meter();
        let f = if self.scan_len > 0 { self.scan_freqs[0] } else { mhz(7) };
        self.live_freq = f;
        f
    }

    pub fn reset_meter(&mut self) {
        self.peak_rssi = -127;
        self.hist_len = 0;
        self.jitter_acc = 0;
    }

    /// Current tuned frequency (`base_freq * harmonic + fine_khz`), clamped to `150 kHz..=64 MHz`.
    pub fn target_freq(&self) -> Freq10 {
        if self.state == RfiState::Scanning {
            return if self.scan_idx < self.scan_len { self.scan_freqs[self.scan_idx] } else { self.live_freq };
        }
        let base = if self.count > 0 { self.culprits[self.idx].freq } else { mhz(7) };
        let h_freq = (base as u64).saturating_mul(self.harmonic.max(1) as u64);
        let fine = self.fine_khz as i64 * 100; // Freq10 is 10 Hz units -> 1 kHz = 100
        let f = (h_freq as i64 + fine).clamp(khz(150) as i64, MAX_HARM_FREQ as i64);
        f as Freq10
    }

    pub fn current_culprit(&self) -> Option<&RfiCulprit> {
        (self.count > 0 && self.idx < self.count).then(|| &self.culprits[self.idx])
    }

    /// Live refined classification for the currently selected culprit.
    pub fn live_kind(&self) -> RfiKind {
        let Some(c) = self.current_culprit() else {
            return RfiKind::Broadband;
        };
        if matches!(c.kind, RfiKind::Smps(_)) {
            return c.kind;
        }
        if self.jitter_acc >= 35 {
            RfiKind::Impulsive
        } else if self.live_snr >= 10 {
            RfiKind::NarrowCarrier
        } else {
            c.kind
        }
    }

    /// Next strongest culprit (`>`).
    pub fn next_culprit(&mut self) -> bool {
        if self.count == 0 {
            return false;
        }
        self.idx = (self.idx + 1) % self.count;
        self.harmonic = 1;
        self.fine_khz = 0;
        self.reset_meter();
        true
    }

    /// Previous stronger culprit (`<`).
    pub fn prev_culprit(&mut self) -> bool {
        if self.count == 0 {
            return false;
        }
        self.idx = (self.idx + self.count - 1) % self.count;
        self.harmonic = 1;
        self.fine_khz = 0;
        self.reset_meter();
        true
    }

    /// Step up to next harmonic (`^`: 2nd, 3rd, 4th... up to 64 MHz).
    pub fn harmonic_up(&mut self) -> bool {
        let Some(c) = self.current_culprit() else {
            return false;
        };
        let next = self.harmonic.saturating_add(1);
        if next > 12 {
            return false;
        }
        if (c.freq as u64).saturating_mul(next as u64) > MAX_HARM_FREQ as u64 {
            return false;
        }
        self.harmonic = next;
        self.fine_khz = 0;
        self.reset_meter();
        true
    }

    /// Step down harmonic (`v`: 3rd -> 2nd -> 1x).
    pub fn harmonic_down(&mut self) -> bool {
        if self.harmonic <= 1 {
            return false;
        }
        self.harmonic -= 1;
        self.fine_khz = 0;
        self.reset_meter();
        true
    }

    pub fn fine_step(&mut self, delta_khz: i16) {
        self.fine_khz = (self.fine_khz + delta_khz).clamp(-200, 200);
        self.reset_meter();
    }

    /// Record a live RSSI sample into the scrolling sparkline & peak hold.
    pub fn push_live(&mut self, rssi: i16, snr: u8, si4732: bool, now_ms: u32) {
        let prev = self.live_rssi;
        self.live_rssi = rssi;
        self.live_snr = snr;
        self.live_si4732 = si4732;
        if rssi > self.peak_rssi && rssi > -126 {
            self.peak_rssi = rssi;
        }
        if now_ms.wrapping_sub(self.last_hist_ms) >= 120 {
            self.last_hist_ms = now_ms;
            if self.hist_len > 0 && prev > -126 && rssi > -126 {
                let d = (rssi - prev).unsigned_abs();
                self.jitter_acc = (self.jitter_acc * 3 / 4).saturating_add(d * 4);
            }
            if self.hist_len < HIST_LEN {
                self.history[self.hist_len] = rssi;
                self.hist_len += 1;
            } else {
                self.history.copy_within(1..HIST_LEN, 0);
                self.history[HIST_LEN - 1] = rssi;
            }
        }
    }

    /// Analyze completed scan arrays: compute median floor, extract top 16 peaks strongest-first,
    /// and detect SMPS harmonic combs (`15..200 kHz`).
    pub fn finalize_scan(&mut self) {
        let n = self.scan_len;
        if n == 0 {
            self.count = 0;
            self.state = RfiState::Hunting;
            return;
        }

        // 1. Median noise floor (simple insertion sort on stack copy)
        let mut sorted = [-127i16; MAX_SCAN_PTS];
        sorted[..n].copy_from_slice(&self.scan_rssi[..n]);
        for i in 1..n {
            let v = sorted[i];
            let mut j = i;
            while j > 0 && sorted[j - 1] > v {
                sorted[j] = sorted[j - 1];
                j -= 1;
            }
            sorted[j] = v;
        }
        let floor = sorted[n / 2];
        self.floor_dbm = floor;

        // 2. Collect candidate indices sorted by RSSI descending
        let mut order = [0u16; MAX_SCAN_PTS];
        for i in 0..n {
            order[i] = i as u16;
        }
        for i in 1..n {
            let idx = order[i];
            let v = self.scan_rssi[idx as usize];
            let mut j = i;
            while j > 0 && self.scan_rssi[order[j - 1] as usize] < v {
                order[j] = order[j - 1];
                j -= 1;
            }
            order[j] = idx;
        }

        // 3. Pick top MAX_CULPRITS distinct peaks (at least 15 kHz apart unless step >= 100 kHz)
        let min_sep = if matches!(self.range, RfiRange::WideSw | RfiRange::VhfLow) { khz(150) } else { khz(15) };
        let mut out_n = 0usize;
        for &oi in &order[..n] {
            let i = oi as usize;
            let f = self.scan_freqs[i];
            let rssi = self.scan_rssi[i];
            let snr = self.scan_snr[i];
            if rssi <= -126 {
                continue;
            }
            // Prefer local maxima if we have neighbors and haven't fallen back yet
            let is_local_max = (i == 0 || rssi >= self.scan_rssi[i - 1])
                && (i + 1 == n || rssi >= self.scan_rssi[i + 1]);
            if !is_local_max && out_n > 0 {
                continue;
            }
            let too_close = self.culprits[..out_n].iter().any(|c| c.freq.abs_diff(f) < min_sep);
            if too_close {
                continue;
            }
            let above = rssi.saturating_sub(floor);
            if above < 2 && out_n > 0 {
                continue;
            }
            let kind = if snr >= 10 {
                RfiKind::NarrowCarrier
            } else if snr >= 4 {
                RfiKind::Modulated
            } else {
                RfiKind::Broadband
            };
            self.culprits[out_n] = RfiCulprit { freq: f, rssi, above_floor: above, snr, kind };
            out_n += 1;
            if out_n >= MAX_CULPRITS {
                break;
            }
        }
        // Fallback: if local-max filter left 0 culprits, take strongest single point
        if out_n == 0 {
            let i = order[0] as usize;
            let rssi = self.scan_rssi[i];
            self.culprits[0] = RfiCulprit {
                freq: self.scan_freqs[i],
                rssi,
                above_floor: rssi.saturating_sub(floor),
                snr: self.scan_snr[i],
                kind: RfiKind::Broadband,
            };
            out_n = 1;
        }
        self.count = out_n;

        // 4. Detect SMPS harmonic comb spacing (15..200 kHz) across top peaks
        if let Some(df_khz) = detect_smps_comb(&self.culprits[..out_n]) {
            let step10 = khz(df_khz as u32) as i64;
            let tol10 = khz(4) as i64;
            // Tag every culprit that sits on the same comb lattice as at least 2 other culprits
            let mut is_comb = [false; MAX_CULPRITS];
            for i in 0..out_n {
                let mut matches = 0u8;
                for j in 0..out_n {
                    if i == j {
                        continue;
                    }
                    let diff = (self.culprits[i].freq as i64 - self.culprits[j].freq as i64).abs();
                    let rem = diff % step10;
                    if rem <= tol10 || (step10 - rem) <= tol10 {
                        matches += 1;
                    }
                }
                if matches >= 2 {
                    is_comb[i] = true;
                }
            }
            for i in 0..out_n {
                if is_comb[i] {
                    self.culprits[i].kind = RfiKind::Smps(df_khz);
                }
            }
        }

        self.idx = 0;
        self.harmonic = 1;
        self.fine_khz = 0;
        self.state = RfiState::Hunting;
        self.reset_meter();
    }
}

/// Look for a repeating switching-supply comb spacing `Δf` in `15..=200 kHz`
/// shared by at least 3 of the detected culprits.
pub fn detect_smps_comb(culprits: &[RfiCulprit]) -> Option<u16> {
    if culprits.len() < 3 {
        return None;
    }
    let mut best_df: u16 = 0;
    let mut best_hits: u8 = 0;
    let tol = khz(3) as i64;

    for i in 0..culprits.len() {
        for j in (i + 1)..culprits.len() {
            let raw_diff = (culprits[i].freq as i64 - culprits[j].freq as i64).abs();
            // Try dividing raw_diff by k = 1..=4 to find fundamental spacing in 15..=200 kHz
            for k in 1..=4i64 {
                let cand = raw_diff / k;
                let cand_khz = (cand / 100) as i64;
                if !(15..=200).contains(&cand_khz) {
                    continue;
                }
                let mut hits = 0u8;
                for c in culprits {
                    let d = (c.freq as i64 - culprits[i].freq as i64).abs();
                    let rem = d % cand;
                    if rem <= tol || (cand - rem) <= tol {
                        hits += 1;
                    }
                }
                if hits >= 3 && (hits > best_hits || (hits == best_hits && cand_khz as u16 > best_df)) {
                    best_hits = hits;
                    best_df = cand_khz as u16;
                }
            }
        }
    }
    (best_hits >= 3).then_some(best_df)
}

impl Default for RfiHost {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn rfi_attach(&mut self, host: &'static mut RfiHost) {
        self.rfid = Some(host);
    }

    pub fn rfi_host(&self) -> Option<&RfiHost> {
        self.rfid.as_deref()
    }

    pub fn rfi_host_mut(&mut self) -> Option<&mut RfiHost> {
        self.rfid.as_deref_mut()
    }

    pub(crate) fn rfi_start(&mut self) {
        let now = self.now;
        let (freq, mode) = if let Some(h) = self.rfid.as_deref_mut() {
            let f = h.start_scan(now);
            (f, MODE_AM)
        } else {
            (mhz(7), MODE_AM)
        };
        self.out.push(RadioCmd::Hf { freq, mode, on: true });
    }

    pub(crate) fn rfi_stop(&mut self) {
        self.out.push(RadioCmd::Hf { freq: 0, mode: 0, on: false });
    }

    /// Retune the HF/BK4829 receiver to `RfiHost`'s current target frequency & demod mode.
    pub(crate) fn rfi_tune_current(&mut self) {
        let (freq, mode) = if let Some(h) = self.rfid.as_deref() {
            let f = h.target_freq();
            let m = if h.state == RfiState::Hunting && h.usb_audio && f < mhz(18) { MODE_USB } else { MODE_AM };
            (f, m)
        } else {
            return;
        };
        if let Some(h) = self.rfid.as_deref_mut() {
            h.live_freq = freq;
        }
        self.out.push(RadioCmd::Hf { freq, mode, on: true });
    }

    /// Periodic UI-task tick (~20 Hz): advances scan steps and updates the live Zero-In meter.
    pub fn rfi_tick(&mut self, live: &LiveAll) {
        if !matches!(self.screen, crate::screens::Screen::Rfi(_)) {
            return;
        }
        let ModeLive::Hf { freq, rssi, snr, si4732, loading } = live.mode else {
            return;
        };
        if loading != 255 {
            return; // SSB patch still loading
        }
        let now = self.now;
        let mut need_retune: Option<(Freq10, u8)> = None;

        if let Some(h) = self.rfid.as_deref_mut() {
            match h.state {
                RfiState::Scanning => {
                    h.live_rssi = rssi;
                    h.live_snr = snr;
                    h.live_si4732 = si4732;
                    let target = if h.scan_idx < h.scan_len { h.scan_freqs[h.scan_idx] } else { 0 };
                    let elapsed = now.wrapping_sub(h.step_at_ms);
                    let settled = (freq == target && elapsed >= SCAN_SETTLE_MS) || elapsed >= SCAN_TIMEOUT_MS;
                    if settled && h.scan_idx < h.scan_len {
                        h.scan_rssi[h.scan_idx] = rssi;
                        h.scan_snr[h.scan_idx] = snr;
                        h.scan_idx += 1;
                        if h.scan_idx < h.scan_len {
                            let next_f = h.scan_freqs[h.scan_idx];
                            h.live_freq = next_f;
                            h.step_at_ms = now;
                            need_retune = Some((next_f, MODE_AM));
                        } else {
                            h.finalize_scan();
                            let f = h.target_freq();
                            h.live_freq = f;
                            let m = if h.usb_audio && f < mhz(18) { MODE_USB } else { MODE_AM };
                            need_retune = Some((f, m));
                        }
                    }
                }
                RfiState::Hunting => {
                    h.push_live(rssi, snr, si4732, now);
                }
            }
        }

        if let Some((f, m)) = need_retune {
            self.out.push(RadioCmd::Hf { freq: f, mode: m, on: true });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_strongest_first_and_detects_61khz_smps_comb() {
        let mut h = RfiHost::new();
        h.range = RfiRange::Band40m;
        h.scan_len = h.range.fill_freqs(&mut h.scan_freqs);
        for i in 0..h.scan_len {
            h.scan_rssi[i] = -100;
            h.scan_snr[i] = 0;
        }
        // Inject a 60 kHz SMPS comb (7.060, 7.120, 7.180, 7.240 MHz) with different strengths
        let set_peak = |h: &mut RfiHost, f_khz: u32, rssi: i16| {
            let pos = h.scan_freqs[..h.scan_len].iter().position(|&f| f == khz(f_khz)).unwrap();
            h.scan_rssi[pos] = rssi;
        };
        set_peak(&mut h, 7_060, -68);
        set_peak(&mut h, 7_120, -55); // strongest!
        set_peak(&mut h, 7_180, -62);
        set_peak(&mut h, 7_240, -70);

        h.finalize_scan();
        assert_eq!(h.state, RfiState::Hunting);
        assert!(h.count >= 4);
        assert_eq!(h.culprits[0].freq, khz(7_120)); // #1 strongest
        assert_eq!(h.culprits[1].freq, khz(7_180)); // #2 next strongest
        assert_eq!(h.culprits[2].freq, khz(7_060)); // #3
        assert_eq!(h.culprits[0].kind, RfiKind::Smps(60));

        // Navigation: > next, < prev, ^ 2nd/3rd harmonic
        assert_eq!(h.target_freq(), khz(7_120));
        assert!(h.harmonic_up());
        assert_eq!(h.harmonic, 2);
        assert_eq!(h.target_freq(), khz(14_240));
        assert!(h.harmonic_up());
        assert_eq!(h.harmonic, 3);
        assert_eq!(h.target_freq(), khz(21_360));
        assert!(h.next_culprit());
        assert_eq!(h.idx, 1);
        assert_eq!(h.harmonic, 1);
        assert_eq!(h.target_freq(), khz(7_180));
        assert!(h.prev_culprit());
        assert_eq!(h.idx, 0);
        assert_eq!(h.target_freq(), khz(7_120));
    }
}
