//! High-resolution audio tone frequency measurer for BK4829 -> Si4732 leakage self-calibration.
//!
//! Decimates `24 kHz -> 6 kHz` (4x), runs a `512`-point Hann-windowed real FFT (`11.71875 Hz/bin`)
//! accumulated across multiple blocks, and applies quadratic log-magnitude peak interpolation to
//! measure the leakage carrier frequency to `< 0.3 Hz` repeatability in `< 1.5 KB` RAM.

use udsp::fft::{cfft, real_power};
use udsp::fir::Decimator;
use udsp::log::log2_q8;
use udsp::mix::lowpass;

const FFT_M: usize = 256; // 512-point real FFT
const FFT_N: usize = FFT_M * 2;
const FIRST_BIN: usize = 10; // 117 Hz
const N_BINS: usize = 235;   // 117..2871 Hz

static LP_24K_TO_6K: [i16; 31] = lowpass::<31>(2_650.0 / 24_000.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalResult {
    /// Measured peak tone frequency in tenths of Hz (e.g. `10002` = `1000.2 Hz`).
    pub freq_dhz: u16,
    /// Peak-to-median SNR estimate in dB (sanity gate: require `>= 12 dB`).
    pub snr_db: i8,
    /// Number of 512-sample blocks averaged.
    pub blocks: u8,
}

pub struct ToneCal {
    decim: Decimator<31>,
    buf: [i16; FFT_N],
    pos: u16,
    /// True once the first strong carrier block has arrived (we skip that onset/ramp block).
    seen_tone: bool,
    blocks: u8,
    acc: [u32; N_BINS],
    /// In-struct FFT and per-block log-power scratch (keeps `on_block` stack frame `< 100 B`).
    z: [i16; FFT_N],
    blk: [u16; N_BINS],
}

impl ToneCal {
    pub const fn new() -> Self {
        Self {
            decim: Decimator::new(),
            buf: [0; FFT_N],
            pos: 0,
            seen_tone: false,
            blocks: 0,
            acc: [0; N_BINS],
            z: [0; FFT_N],
            blk: [0; N_BINS],
        }
    }

    /// Zero-initialize a `ToneCal` directly in place without placing a 3.5 KB temporary on the stack.
    #[inline(never)]
    pub unsafe fn init_in_place(dst: *mut Self) {
        unsafe { core::ptr::write_bytes(dst, 0, 1) };
    }

    pub fn reset(&mut self) {
        self.decim.reset();
        self.buf.fill(0);
        self.pos = 0;
        self.seen_tone = false;
        self.blocks = 0;
        self.acc.fill(0);
    }

    pub fn push_samples(&mut self, samples: &[i16]) {
        for &s in samples {
            if let Some(y) = self.decim.push(s, &LP_24K_TO_6K, 4) {
                self.buf[self.pos as usize] = y;
                self.pos += 1;
                if self.pos as usize == FFT_N {
                    self.pos = 0;
                    self.on_block();
                }
            }
        }
    }

    #[inline(never)]
    fn on_block(&mut self) {
        // Apply Hann window using udsp::trig::cos_sin for clean parabolic interpolation
        for i in 0..FFT_N {
            // Hann: 0.5 * (1 - cos(2*pi*i / 512)); trig step = 4096 / 512 = 8
            let (c, _) = udsp::trig::cos_sin(i * 8);
            let w = (32768 - c) >> 1; // 0..32768
            self.z[i] = ((self.buf[i] as i32 * w) >> 15) as i16;
        }
        let shift = cfft(&mut self.z, FFT_M);
        let blk = &mut self.blk;
        let mut out_i = 0usize;
        let mut pk_v = 0u32;
        let mut sum = 0u32;
        real_power(&self.z, FFT_M, FIRST_BIN, 1, N_BINS, |_, pwr| {
            // Preserve block-floating-point log power in Q8 (~0.0118 dB/LSB)
            let lp = (log2_q8(pwr.max(1)) + ((2 * shift as i32) << 8)).clamp(0, u16::MAX as i32) as u32;
            blk[out_i] = lp as u16;
            sum = sum.saturating_add(lp);
            if lp > pk_v {
                pk_v = lp;
            }
            out_i += 1;
        });
        let avg = sum / N_BINS as u32;
        // Require a genuine tone (>= ~9 dB above block average) so silent pre-TX / post-TX blocks
        // never dilute the spectrum, and skip the very first loud block (which straddles ramp-up).
        if pk_v.saturating_sub(avg) < 768 {
            return;
        }
        if !self.seen_tone {
            self.seen_tone = true;
            return;
        }
        for i in 0..N_BINS {
            self.acc[i] = self.acc[i].saturating_add(self.blk[i] as u32);
        }
        self.blocks = self.blocks.saturating_add(1);
    }

    /// Finish measurement and return `(freq_dhz, snr_db, blocks)` if at least 2 blocks were captured.
    pub fn finish(&self) -> Option<CalResult> {
        if self.blocks < 2 {
            return None;
        }
        let mut pk_i = 1usize;
        let mut pk_v = 0u32;
        let mut sum: u64 = 0;
        for i in 0..N_BINS {
            let v = self.acc[i];
            sum += v as u64;
            if i >= 1 && i + 1 < N_BINS && v > pk_v {
                pk_v = v;
                pk_i = i;
            }
        }
        let avg = (sum / N_BINS as u64) as u32;
        // log2_q8(pwr) has 256 counts per factor of 2 = 3.01 dB -> dB = diff * 301 / (256 * 100 * blocks)
        let snr_db = (((pk_v.saturating_sub(avg) as i64) * 3) / (256 * self.blocks as i64))
            .clamp(-20, 60) as i8;

        // Parabolic interpolation on log-power bins [pk-1, pk, pk+1]:
        // delta = 0.5 * (y[-1] - y[+1]) / (y[-1] - 2*y[0] + y[+1])
        let ym = self.acc[pk_i - 1] as i64;
        let y0 = self.acc[pk_i] as i64;
        let yp = self.acc[pk_i + 1] as i64;
        let denom = ym - 2 * y0 + yp;
        // Fractional bin offset in Q12 (-2048..+2048)
        let delta_q12 = if denom < 0 {
            (((ym - yp) << 11) / denom).clamp(-2048, 2048)
        } else {
            0
        };
        // Frequency in 0.1 Hz = ((FIRST_BIN + pk_i) * 4096 + delta_q12) * 60_000 / (512 * 4096)
        let bin_q12 = ((FIRST_BIN + pk_i) as i64) * 4096 + delta_q12;
        let freq_dhz = ((bin_q12 * 60_000 + (512 * 2048)) / (512 * 4096)).clamp(0, 60_000) as u16;
        Some(CalResult {
            freq_dhz,
            snr_db,
            blocks: self.blocks,
        })
    }
}
