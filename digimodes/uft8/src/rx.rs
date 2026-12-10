//! Streaming `no_std` FT8 receiver (`24 kHz -> 6.4 kHz` exact rational polyphase decimator,
//! 1024-pt Hann-windowed real FFT = 6.25 Hz/bin, 3-bit packed `174 x 296` half-symbol waterfall,
//! Costas sync search, and LDPC(174, 91) + CRC-14 decoding).
//!
//! Strictly `<= 21,864 B` so it fits inside Ferrite's shared `Decoder` union with zero extra RAM.

use core::mem::ManuallyDrop;
use crate::ldpc::{decode_bp, BpScratch, N_BITS, N_SYMBOLS};
use crate::tables::{COSTAS, POLY_24K_TO_6K4};
use udsp::fft::{cfft, real_power};
use udsp::log::log2_q8;

pub const INPUT_RATE_HZ: u32 = 24_000;
pub const SAMPLE_RATE_HZ: u32 = 6_400;
pub const FFT_M: usize = 512; // 1024-pt real FFT -> exact 6.25 Hz/bin
pub const FFT_N: usize = FFT_M * 2;
pub const HALF_SYM: usize = FFT_N / 2; // 512 samples = 80 ms

/// First bin: `48 * 6.25 Hz = 300.0 Hz`.
pub const FIRST_BIN: usize = 48;
/// Number of `6.25 Hz` bins: `256 * 6.25 Hz = 1,600 Hz` (`300..1,900 Hz` passband).
pub const N_BINS: usize = 256;
/// Number of `80 ms` half-symbol rows (`170 * 80 ms = 13.60 s`, `14` start positions covering `1.12 s` DT).
pub const N_ROWS: usize = 170;
const WF_CELLS: usize = N_ROWS * N_BINS; // 43,520 cells
const WF_BYTES: usize = (WF_CELLS * 3).div_ceil(8); // 16,320 bytes

pub const MAX_DECODED: usize = 8;

/// One decoded FT8 frame from a 15-second UTC slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Decoded {
    /// Raw 77-bit MSB-first FT8 payload (`payload[0..10]`).
    pub payload: [u8; 10],
    /// Base tone frequency in Hz above USB dial (`300..2,100 Hz`).
    pub audio_hz: u16,
    /// Estimated time offset relative to nominal `+0.50 s` FT8 start, in tenths of a second (`-5..+10`).
    pub dt_ds: i8,
    /// Estimated SNR in dB (`-24..+10`, 2500 Hz reference).
    pub snr_db: i8,
}

impl Decoded {
    pub const EMPTY: Self = Self {
        payload: [0; 10],
        audio_hz: 0,
        dt_ds: 0,
        snr_db: -24,
    };
}

/// Exact `24,000 Hz -> 6,400 Hz` (`x4 / 15`) polyphase lowpass decimator.
struct PolyResampler {
    hist: [i16; 15],
    pos: u8,
    step: u8, // 0..15 input counter
}

impl PolyResampler {
    const fn new() -> Self {
        Self { hist: [0; 15], pos: 0, step: 0 }
    }

    fn reset(&mut self) {
        self.hist = [0; 15];
        self.pos = 0;
        self.step = 0;
    }

    #[inline]
    fn push(&mut self, s: i16) -> Option<i16> {
        self.hist[self.pos as usize] = s;
        let phase = match self.step {
            0 => Some(0usize),
            3 => Some(3usize),
            7 => Some(2usize),
            11 => Some(1usize),
            _ => None,
        };
        let out = phase.map(|ph| {
            let taps = &POLY_24K_TO_6K4[ph];
            let mut acc: i32 = 0;
            let mut idx = self.pos as usize;
            for &c in taps {
                acc += self.hist[idx] as i32 * c as i32;
                idx = if idx == 0 { 14 } else { idx - 1 };
            }
            ((acc + (1 << 14)) >> 15).clamp(i16::MIN as i32, i16::MAX as i32) as i16
        });
        self.pos = if self.pos == 14 { 0 } else { self.pos + 1 };
        self.step = if self.step == 14 { 0 } else { self.step + 1 };
        out
    }
}

/// Scratch space shared between streaming `on_half_symbol` FFT (`2,048 B`) and end-of-slot
/// `finish_slot` LDPC belief propagation (`~1.4 KB`), keeping both functions' stack frames `< 300 B`.
union Ft8Scratch {
    fft_z: [i16; FFT_N],
    bp: ManuallyDrop<BpScratch>,
}

pub struct Ft8Receiver {
    resamp: PolyResampler,
    pcm_ring: [i16; FFT_N],
    pcm_pos: u16,
    sample_count: u32,
    rows: u16,
    wf_col: [u8; 12],
    wf_ready: bool,
    cur: [u8; N_BINS],
    llr: [i8; N_BITS],
    scratch: Ft8Scratch,
    /// Packed 3-bit unsigned waterfall (`N_ROWS * N_BINS` cells, `0..=7`, `16,320 B`).
    wf: [u8; WF_BYTES],
}

const _: () = assert!(core::mem::size_of::<Ft8Receiver>() <= 21_864);

impl Ft8Receiver {
    pub const fn new() -> Self {
        Self {
            resamp: PolyResampler::new(),
            pcm_ring: [0; FFT_N],
            pcm_pos: 0,
            sample_count: 0,
            rows: 0,
            wf_col: [0; 12],
            wf_ready: false,
            cur: [0; N_BINS],
            llr: [0; N_BITS],
            scratch: Ft8Scratch { fft_z: [0; FFT_N] },
            wf: [0; WF_BYTES],
        }
    }

    /// Zero-initialize in-place without a large stack temporary.
    ///
    /// # Safety
    /// `dst` must be valid for writes and properly aligned for `Ft8Receiver`.
    pub unsafe fn init_in_place(dst: *mut Self) {
        core::ptr::write_bytes(dst, 0, 1);
    }

    pub fn reset(&mut self) {
        self.resamp.reset();
        self.pcm_ring.fill(0);
        self.pcm_pos = 0;
        self.sample_count = 0;
        self.rows = 0;
        self.wf_ready = false;
        self.wf.fill(0);
    }

    pub fn take_wf_col(&mut self) -> Option<[u8; 12]> {
        if self.wf_ready {
            self.wf_ready = false;
            Some(self.wf_col)
        } else {
            None
        }
    }

    pub fn rows_captured(&self) -> u16 {
        self.rows
    }

    #[inline]
    fn get_cell(&self, row: usize, bin: usize) -> u8 {
        let bit_pos = (row * N_BINS + bin) * 3;
        let byte_i = bit_pos >> 3;
        let shift = bit_pos & 7;
        let lo = (self.wf[byte_i] as u16) >> shift;
        let hi = if shift > 5 && byte_i + 1 < WF_BYTES {
            (self.wf[byte_i + 1] as u16) << (8 - shift)
        } else {
            0
        };
        ((lo | hi) & 0x07) as u8
    }

    #[inline]
    fn set_cell(&mut self, row: usize, bin: usize, val: u8) {
        let v = (val & 0x07) as u16;
        let bit_pos = (row * N_BINS + bin) * 3;
        let byte_i = bit_pos >> 3;
        let shift = bit_pos & 7;
        let mask0 = (0x07u16 << shift) & 0xFF;
        self.wf[byte_i] = (self.wf[byte_i] & !(mask0 as u8)) | (((v << shift) & 0xFF) as u8);
        if shift > 5 && byte_i + 1 < WF_BYTES {
            let mask1 = 0x07u16 >> (8 - shift);
            self.wf[byte_i + 1] = (self.wf[byte_i + 1] & !(mask1 as u8)) | ((v >> (8 - shift)) as u8);
        }
    }

    /// Push a chunk of `24,000 Hz` signed 16-bit audio samples.
    pub fn push_samples(&mut self, samples: &[i16]) {
        for &s in samples {
            if let Some(y) = self.resamp.push(s) {
                self.pcm_ring[self.pcm_pos as usize] = y;
                self.pcm_pos = if self.pcm_pos as usize + 1 == FFT_N {
                    0
                } else {
                    self.pcm_pos + 1
                };
                self.sample_count = self.sample_count.wrapping_add(1);
                if self.sample_count >= FFT_N as u32
                    && (self.sample_count - FFT_N as u32) % (HALF_SYM as u32) == 0
                {
                    let row = self.rows as usize;
                    if row < N_ROWS {
                        self.on_half_symbol(row);
                        self.rows += 1;
                    }
                }
            }
        }
    }

    #[inline(never)]
    fn on_half_symbol(&mut self, row: usize) {
        // 1024-point Hann-windowed real FFT (`6.25 Hz/bin`) inside `self.scratch.fft_z` (zero stack array!)
        let z = unsafe { &mut self.scratch.fft_z };
        let mut idx = self.pcm_pos as usize;
        for i in 0..FFT_N {
            // Hann window: 0.5 * (1 - cos(2*pi*i / 1024)), trig index = i * 4
            let (c, _) = udsp::trig::cos_sin(i * 4);
            let w = (32768 - c) >> 1;
            z[i] = ((self.pcm_ring[idx] as i32 * w) >> 15) as i16;
            idx = if idx + 1 == FFT_N { 0 } else { idx + 1 };
        }
        let shift = cfft(z, FFT_M);

        let cur = &mut self.cur;
        let mut out_i = 0usize;
        let mut hist = [0u16; 32];
        real_power(z, FFT_M, FIRST_BIN, 1, N_BINS, |_, pwr| {
            // `log2_q8(pwr) >> 5` gives ~0.376 dB/LSB (8 units = 3.01 dB)
            let lp = (log2_q8(pwr.max(1)) + ((2 * shift as i32 - 14) << 8)) >> 5;
            let v = lp.clamp(0, 255) as u8;
            cur[out_i] = v;
            hist[(v >> 3) as usize] += 1;
            out_i += 1;
        });

        // Estimate noise floor as 55th percentile of passband bins
        let target_lo = (N_BINS * 55) / 100;
        let mut seen = 0usize;
        let mut floor = 0i32;
        for (b, &cnt) in hist.iter().enumerate() {
            seen += cnt as usize;
            if seen >= target_lo {
                floor = (b * 8 + 4) as i32;
                break;
            }
        }
        // Quantize excess power into 3 bits (`0..=7`): ~2.25 dB/step -> ~16 dB above noise median
        for b in 0..N_BINS {
            let lp = self.cur[b];
            let q = ((lp as i32 - floor).max(0) / 6).clamp(0, 7) as u8;
            self.set_cell(row, b, q);
        }

        // Emit a 24-bin panafall column every 3 half-symbols (~240 ms)
        if row % 3 == 0 {
            let mut col = [0u8; 12];
            for r in 0..24usize {
                let lo = r * N_BINS / 24;
                let hi = ((r + 1) * N_BINS / 24).max(lo + 1);
                let mut pk = 0u8;
                for &v in &self.cur[lo..hi] {
                    if v > pk {
                        pk = v;
                    }
                }
                let lvl = (((pk as i32 - floor + 2).max(0) * 15) / 48).clamp(0, 15) as u8;
                if (r & 1) == 0 {
                    col[r >> 1] = lvl;
                } else {
                    col[r >> 1] |= lvl << 4;
                }
            }
            self.wf_col = col;
            self.wf_ready = true;
        }
    }

    /// Costas 3x7 sync score at `(start_row, f0_bin)`.
    /// Compares the expected Costas tone against non-adjacent tones (`|dt| >= 2`) and `±1` symbol in time
    /// so signals up to `±3.1 Hz` off-bin (Hann mainlobe spillover into `t±1`) still peak cleanly!
    fn costas_score(&self, start_row: usize, f0: usize) -> i32 {
        let mut score = 0i32;
        for &blk in &[0usize, 36, 72] {
            for (k, &tone) in COSTAS.iter().enumerate() {
                let r = start_row + (blk + k) * 2;
                if r >= N_ROWS {
                    return i32::MIN;
                }
                let t = tone as usize;
                let sig = self.get_cell(r, f0 + t) as i32;
                let mut bg = 0i32;
                let mut cnt = 0i32;
                for dt in 0..8usize {
                    if dt.abs_diff(t) >= 2 {
                        bg += self.get_cell(r, f0 + dt) as i32;
                        cnt += 1;
                    }
                }
                if r >= 2 {
                    bg += self.get_cell(r - 2, f0 + t) as i32;
                    cnt += 1;
                }
                if r + 2 < N_ROWS {
                    bg += self.get_cell(r + 2, f0 + t) as i32;
                    cnt += 1;
                }
                score += sig * cnt - bg;
            }
        }
        score
    }

    /// Extract normalized 174-bit soft LLRs (`positive => bit 0`, `negative => bit 1`) into `self.llr`
    /// for candidate `(start_row, f0)` with optional `+0.5` bin (`+3.125 Hz`) interpolation.
    fn extract_llrs(&mut self, start_row: usize, f0: usize, half_bin: bool) {
        let mut max_abs = 1i32;
        let mut data_sym = 0usize;

        for k in 0..N_SYMBOLS {
            if k < 7 || (36..43).contains(&k) || k >= 72 {
                continue;
            }
            let r = start_row + k * 2;
            let mut s = [0i32; 8];
            for t in 0..8 {
                let a = self.get_cell(r, f0 + t) as i32;
                s[t] = if half_bin && f0 + t + 1 < N_BINS {
                    a + self.get_cell(r, f0 + t + 1) as i32
                } else {
                    a * 2
                };
            }
            // Gray map: 000->0, 001->1, 010->3, 011->2, 100->5, 101->6, 110->4, 111->7
            let b0 = s[0].max(s[1]).max(s[3]).max(s[2]) - s[5].max(s[6]).max(s[4]).max(s[7]);
            let b1 = s[0].max(s[1]).max(s[5]).max(s[6]) - s[3].max(s[2]).max(s[4]).max(s[7]);
            let b2 = s[0].max(s[3]).max(s[5]).max(s[4]) - s[1].max(s[2]).max(s[6]).max(s[7]);
            let base = data_sym * 3;
            // Raw scores are bounded in [-14..+14], so they fit directly in i8 before scaling!
            self.llr[base] = b0 as i8;
            self.llr[base + 1] = b1 as i8;
            self.llr[base + 2] = b2 as i8;
            max_abs = max_abs.max(b0.abs()).max(b1.abs()).max(b2.abs());
            data_sym += 1;
        }

        for i in 0..N_BITS {
            self.llr[i] = ((self.llr[i] as i32 * 60) / max_abs).clamp(-100, 100) as i8;
        }
    }

    /// Run end-of-slot Costas sync acquisition and LDPC(174, 91) + CRC-14 decoding, writing up to
    /// `MAX_DECODED` unique messages into `out` and returning the count.
    #[inline(never)]
    pub fn finish_slot(&mut self, out: &mut [Decoded; MAX_DECODED]) -> usize {
        let captured = self.rows as usize;
        // Need at least 78 full symbols + last symbol = 157 half-symbol rows
        if captured < 157 {
            return 0;
        }
        let max_start = captured - 157;
        const MAX_CAND: usize = 12;
        let mut best: [(i32, u8, u16); MAX_CAND] = [(i32::MIN, 0, 0); MAX_CAND];
        let mut n_best = 0usize;

        for start_row in 0..=max_start {
            for f0 in 0..=(N_BINS - 8) {
                let score = self.costas_score(start_row, f0);
                if score <= 0 || (n_best == MAX_CAND && score <= best[MAX_CAND - 1].0) {
                    continue;
                }
                let mut dup = None;
                for (i, item) in best.iter().enumerate().take(n_best) {
                    if item.1.abs_diff(start_row as u8) <= 2 && item.2.abs_diff(f0 as u16) <= 2 {
                        dup = Some(i);
                        break;
                    }
                }
                if let Some(di) = dup {
                    if score > best[di].0 {
                        best[di] = (score, start_row as u8, f0 as u16);
                    } else {
                        continue;
                    }
                } else if n_best < MAX_CAND {
                    best[n_best] = (score, start_row as u8, f0 as u16);
                    n_best += 1;
                } else {
                    best[MAX_CAND - 1] = (score, start_row as u8, f0 as u16);
                }
                // Insertion sort descending by score
                for i in 1..n_best {
                    let mut j = i;
                    while j > 0 && best[j].0 > best[j - 1].0 {
                        best.swap(j, j - 1);
                        j -= 1;
                    }
                }
            }
        }

        let mut n_out = 0usize;
        for (cand_i, &(score, start_row, f0)) in best.iter().take(n_best).enumerate() {
            if n_out >= MAX_DECODED {
                break;
            }
            let mut decoded_a91 = None;
            let mut half_hit = false;
            self.extract_llrs(start_row as usize, f0 as usize, false);
            let a91_0 = {
                let llr = &self.llr;
                let bp = unsafe { &mut *self.scratch.bp };
                decode_bp(llr, bp, 20)
            };
            if let Some(a91) = a91_0 {
                decoded_a91 = Some(a91);
            } else if cand_i < 6 {
                self.extract_llrs(start_row as usize, f0 as usize, true);
                let llr = &self.llr;
                let bp = unsafe { &mut *self.scratch.bp };
                if let Some(a91) = decode_bp(llr, bp, 20) {
                    decoded_a91 = Some(a91);
                    half_hit = true;
                }
            }
            if let Some(a91) = decoded_a91 {
                let mut payload = [0u8; 10];
                payload.copy_from_slice(&a91[..10]);
                payload[9] &= 0xF8;
                if out[..n_out].iter().any(|d| d.payload == payload) {
                    continue;
                }
                // Nominal start is row 6 (+0.48 s); each row is 0.08 s -> dt_ds = (start_row - 6) * 8 / 10
                let dt_ds = (((start_row as i32 - 6) * 8) / 10).clamp(-15, 25) as i8;
                let audio_hz = (((FIRST_BIN + f0 as usize) * 25) / 4 + if half_hit { 3 } else { 0 }) as u16;
                // Empirical SNR mapping from Costas contrast score
                let snr_db = (-24 + (score / 42)).clamp(-24, 15) as i8;
                out[n_out] = Decoded { payload, audio_hz, dt_ds, snr_db };
                n_out += 1;
            }
        }
        n_out
    }
}
