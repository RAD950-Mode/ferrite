//! Clean-room `no_std` FT8 implementation (`uft8`) + BK4829/Si4732 leakage tone calibrator.
//!
//! Zero heap allocation, fits inside Ferrite's existing `21.8 KB` shared decoder union.

#![no_std]

pub mod cal;
pub mod crc;
pub mod ldpc;
pub mod msg;
pub mod rx;
pub mod tables;

pub use cal::{CalResult, ToneCal};
pub use ldpc::{encode_tones, N_SYMBOLS};
pub use msg::{pack_free_text, pack_standard, unpack, Ft8Msg};
pub use rx::{Decoded, Ft8Receiver, MAX_DECODED};
pub use tables::{COSTAS, GFSK_PULSE, GRAY_MAP};

/// Compute the BT=2.0 GFSK smoothed tone value (in Q16, `0 ..= 7 * 65535`) at 2 ms update index `j`
/// (`0 .. 79 * 80 = 6320`), extending the first and last symbols smoothly at message boundaries.
#[inline]
pub fn gfsk_tone_q16(tones: &[u8; N_SYMBOLS], j: usize) -> u32 {
    const UPD_PER: usize = 80;
    let s = (j / UPD_PER) as i32;
    let r = j % UPD_PER;
    let mut acc: u32 = 0;
    for d in -1..=1i32 {
        let k = (s + d).clamp(0, (N_SYMBOLS - 1) as i32) as usize;
        let pi = r + ((1 - d) as usize) * UPD_PER;
        acc += tones[k] as u32 * GFSK_PULSE[pi] as u32;
    }
    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::vec::Vec;

    struct Rng(u64);
    impl Rng {
        fn next_u32(&mut self) -> u32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 32) as u32
        }
        fn normal(&mut self) -> f64 {
            let mut sum = 0.0;
            for _ in 0..12 {
                sum += (self.next_u32() as f64) / (u32::MAX as f64);
            }
            sum - 6.0
        }
    }

    fn synth_ft8_24k(tones: &[u8; N_SYMBOLS], base_hz: f64, start_s: f64, amp: f64, out: &mut [f64]) {
        let fs = 24_000.0;
        let sym_n = (0.160 * fs) as usize; // 3840 samples/symbol
        let start_idx = (start_s * fs) as usize;
        let mut phase = 0.0f64;
        for (k, &t) in tones.iter().enumerate() {
            let f = base_hz + (t as f64) * 6.25;
            let dphi = 2.0 * core::f64::consts::PI * f / fs;
            for n in 0..sym_n {
                let i = start_idx + k * sym_n + n;
                if i < out.len() {
                    out[i] += amp * phase.sin();
                }
                phase += dphi;
            }
        }
    }

    #[test]
    fn pack_unpack_standard_and_free_text_roundtrip() {
        let cases: &[(&[u8], &[u8], &[u8], &str)] = &[
            (b"CQ", b"N6RO", b"CM87", "CQ N6RO CM87"),
            (b"CQ DX", b"WP2Z", b"FK77", "CQ DX WP2Z FK77"),
            (b"CQ POTA", b"K1ABC", b"FN42", "CQ POTA K1ABC FN42"),
            (b"N6RO", b"WP2Z", b"-08", "N6RO WP2Z -08"),
            (b"WP2Z", b"N6RO", b"R+02", "WP2Z N6RO R+02"),
            (b"N6RO", b"WP2Z", b"RR73", "N6RO WP2Z RR73"),
            (b"WP2Z", b"N6RO", b"73", "WP2Z N6RO 73"),
            (b"N6RO", b"K1ABC/R", b"RRR", "N6RO K1ABC/R RRR"),
            (b"N6RO", b"DL1ABC/P", b"JO52", "N6RO DL1ABC/P JO52"),
        ];
        for &(to, de, ex, expected) in cases {
            let p = msg::pack_standard(to, de, ex).expect("pack_standard");
            let u = msg::unpack(&p);
            let mut buf = [0u8; 32];
            let n = u.format(&mut buf);
            assert_eq!(core::str::from_utf8(&buf[..n]).unwrap(), expected);
        }

        let ft = msg::pack_free_text(b"TNX 73 DE N6R");
        let u = msg::unpack(&ft);
        let mut buf = [0u8; 32];
        let n = u.format(&mut buf);
        assert_eq!(core::str::from_utf8(&buf[..n]).unwrap(), "TNX 73 DE N6R");
    }

    #[test]
    fn ldpc_crc_and_end_to_end_awgn_decode() {
        assert!(core::mem::size_of::<Ft8Receiver>() <= 21_864);

        let p1 = msg::pack_standard(b"CQ", b"N6RO", b"CM87").unwrap();
        let p2 = msg::pack_standard(b"N6RO", b"WP2Z", b"-12").unwrap();
        let t1 = encode_tones(&p1);
        let t2 = encode_tones(&p2);

        // Two simultaneous FT8 signals at -15 dB and -17 dB SNR (2500 Hz ref) with fractional Hz and DT offsets!
        let n_samp = 24_000 * 15;
        let mut buf = std::vec![0.0f64; n_samp];
        let mut rng = Rng(0x5EED_F780);
        // Noise sigma in 12 kHz bandwidth -> 2500 Hz noise power = sigma^2 * (2500 / 12000)
        // Signal power = amp^2 / 2 -> SNR_2500 = (amp^2 / 2) / (sigma^2 * 2500/12000)
        let sigma = 2500.0;
        for x in &mut buf {
            *x = rng.normal() * sigma;
        }
        let amp_for_snr = |snr_db: f64| -> f64 {
            let snr_lin = 10.0f64.powf(snr_db / 10.0);
            (2.0 * snr_lin * sigma * sigma * (2500.0 / 12_000.0)).sqrt()
        };
        // Signal 1: -15 dB at 1002.5 Hz (+2.5 Hz off-bin!), DT = +0.50 s
        synth_ft8_24k(&t1, 1002.5, 0.50, amp_for_snr(-15.0), &mut buf);
        // Signal 2: -17 dB at 1500.0 Hz, DT = +0.72 s (+0.22 s late!)
        synth_ft8_24k(&t2, 1500.0, 0.72, amp_for_snr(-17.0), &mut buf);

        let pcm: Vec<i16> = buf.iter().map(|&v| v.clamp(-32767.0, 32767.0) as i16).collect();
        let mut rx = Ft8Receiver::new();
        for chunk in pcm.chunks(480) {
            rx.push_samples(chunk);
        }
        let mut out = [Decoded::EMPTY; MAX_DECODED];
        let n = rx.finish_slot(&mut out);
        assert!(n >= 2, "expected both FT8 signals decoded, got {n}");
        assert!(out[..n].iter().any(|d| d.payload == p1), "missing CQ N6RO CM87");
        assert!(out[..n].iter().any(|d| d.payload == p2), "missing N6RO WP2Z -12");
    }

    #[test]
    fn tone_cal_measures_leakage_within_half_hz() {
        let mut cal = ToneCal::new();
        let fs = 24_000.0;
        let target_hz = 1387.4;
        let mut rng = Rng(42);
        let mut pcm = [0i16; 480];
        let mut idx = 0usize;
        // Feed 1.0 second of 24 kHz audio (1387.4 Hz tone + noise)
        for _ in 0..50 {
            for s in &mut pcm {
                let t = idx as f64 / fs;
                let v = 4000.0 * (2.0 * core::f64::consts::PI * target_hz * t).sin() + rng.normal() * 400.0;
                *s = v.clamp(-32767.0, 32767.0) as i16;
                idx += 1;
            }
            cal.push_samples(&pcm);
        }
        let res = cal.finish().expect("ToneCal result");
        let err_dhz = (res.freq_dhz as i32 - 13874).abs();
        assert!(err_dhz <= 5, "ToneCal error too large: got {} dHz (expected 13874)", res.freq_dhz);
        assert!(res.snr_db >= 15, "expected high SNR, got {} dB", res.snr_db);
    }

    #[test]
    #[ignore]
    fn awgn_sensitivity_curve() {
        let p = msg::pack_standard(b"CQ", b"N6RO", b"CM87").unwrap();
        let tones = encode_tones(&p);
        let sigma = 2500.0;
        let amp_for_snr = |snr_db: f64| -> f64 {
            let snr_lin = 10.0f64.powf(snr_db / 10.0);
            (2.0 * snr_lin * sigma * sigma * (2500.0 / 12_000.0)).sqrt()
        };
        let n_samp = 24_000 * 14;
        let mut buf = std::vec![0.0f64; n_samp];
        let mut pcm = std::vec![0i16; n_samp];
        let mut rng = Rng(0xA11C_E501);
        let mut rx = Ft8Receiver::new();
        let trials = 40usize;
        std::eprintln!("Ft8Receiver size = {} B", core::mem::size_of::<Ft8Receiver>());
        for snr in [-14, -15, -16, -17, -18, -19, -20, -21] {
            let mut hits = 0usize;
            for tr in 0..trials {
                for x in &mut buf {
                    *x = rng.normal() * sigma;
                }
                // Randomize fractional frequency (0..6.25 Hz) and DT (0.32..0.76 s)
                let f_off = (tr as f64 / trials as f64) * 6.25;
                let dt = 0.32 + ((tr * 7 % trials) as f64 / trials as f64) * 0.44;
                synth_ft8_24k(&tones, 1000.0 + f_off, dt, amp_for_snr(snr as f64), &mut buf);
                for (d, &v) in pcm.iter_mut().zip(&buf) {
                    *d = v.clamp(-32767.0, 32767.0) as i16;
                }
                rx.reset();
                for chunk in pcm.chunks(480) {
                    rx.push_samples(chunk);
                }
                let mut out = [Decoded::EMPTY; MAX_DECODED];
                let n = rx.finish_slot(&mut out);
                if out[..n].iter().any(|d| d.payload == p) {
                    hits += 1;
                } else if snr == -14 {
                    std::eprintln!("  MISS @ -14: tr={tr} f_off={f_off:.2}Hz dt={dt:.3}s n={n}");
                }
            }
            std::eprintln!("SNR {:3} dB: {:2}/{} ({:5.1}%)", snr, hits, trials, 100.0 * hits as f64 / trials as f64);
        }
        // Pure-noise false-alarm test (40 empty noise slots)
        let mut false_alarms = 0usize;
        for _ in 0..40 {
            for (d, x) in pcm.iter_mut().zip(buf.iter_mut()) {
                *x = rng.normal() * sigma;
                *d = x.clamp(-32767.0, 32767.0) as i16;
            }
            rx.reset();
            for chunk in pcm.chunks(480) {
                rx.push_samples(chunk);
            }
            let mut out = [Decoded::EMPTY; MAX_DECODED];
            false_alarms += rx.finish_slot(&mut out);
        }
        std::eprintln!("Pure-noise false alarms: {false_alarms}/40 slots");
        assert_eq!(false_alarms, 0, "OSD/BP produced false alarms on pure noise!");
    }
}
