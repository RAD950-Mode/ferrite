//! Clean-room `no_std` WSPR-2 (Weak Signal Propagation Reporter) encoder & streaming receiver.
//!
//! Zero heap allocation, zero GPL code, fits inside Ferrite's `21,864 B` shared `Decoder` union.

#![no_std]

pub mod fano;
pub mod rx;

pub use fano::N_SYMBOLS;
pub use rx::{Decoded, WsprReceiver, BASEBAND_RATE_HZ, INPUT_RATE_HZ, MAX_DECODED};

/// Standard 162-bit WSPR-2 pseudo-random synchronization vector.
pub const SYNC: [u8; N_SYMBOLS] = [
    1, 1, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1, 1, 1, 0, 0, 0, 1, 0, 0, 1, 0, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 1, 0, 0,
    0, 0, 0, 0, 1, 0, 1, 1, 0, 0, 1, 1, 0, 1, 0, 0, 0, 1, 1, 0, 1, 0, 0, 0, 0, 1, 1, 0, 1, 0, 1, 0, 1, 0, 1, 0, 0, 1, 0, 0, 1, 0,
    1, 1, 0, 0, 0, 1, 1, 0, 1, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 1, 1, 1, 0, 1, 1, 0, 0, 1, 1, 0, 1, 0, 0, 0, 1,
    1, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 1, 0, 1, 1, 0, 0, 0, 1, 1, 0, 0, 0,
];

/// Valid WSPR-2 reported power levels in dBm (`0..=60`, ending in `0`, `3`, or `7`).
pub const VALID_DBM: [u8; 19] = [0, 3, 7, 10, 13, 17, 20, 23, 27, 30, 33, 37, 40, 43, 47, 50, 53, 57, 60];

/// Decoded standard WSPR-2 message (`callsign + 4-char grid + power dBm`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WsprMsg {
    pub call: [u8; 6],
    pub call_len: u8,
    pub grid: [u8; 4],
    pub dbm: u8,
}

impl WsprMsg {
    pub const EMPTY: Self = Self {
        call: [0; 6],
        call_len: 0,
        grid: *b"----",
        dbm: 0,
    };

    pub fn call_bytes(&self) -> &[u8] {
        &self.call[..self.call_len as usize]
    }
}

/// Snap any dBm value to the nearest valid WSPR-2 power level (`0, 3, 7, 10, ..., 60`).
pub fn snap_dbm(dbm: u8) -> u8 {
    let mut best = VALID_DBM[0];
    let mut best_d = u8::MAX;
    for &v in &VALID_DBM {
        let d = v.abs_diff(dbm);
        if d < best_d {
            best_d = d;
            best = v;
        }
    }
    best
}

fn enc_alnum(c: u8) -> Option<u32> {
    match c.to_ascii_uppercase() {
        b'0'..=b'9' => Some((c - b'0') as u32),
        b'A'..=b'Z' => Some((c.to_ascii_uppercase() - b'A') as u32 + 10),
        b' ' => Some(36),
        _ => None,
    }
}

fn enc_alpha(c: u8) -> Option<u32> {
    match c.to_ascii_uppercase() {
        b'A'..=b'Z' => Some((c.to_ascii_uppercase() - b'A') as u32),
        b' ' => Some(26),
        _ => None,
    }
}

fn dec_alnum(v: u32) -> Option<u8> {
    match v {
        0..=9 => Some(b'0' + v as u8),
        10..=35 => Some(b'A' + (v - 10) as u8),
        36 => Some(b' '),
        _ => None,
    }
}

fn dec_alpha(v: u32) -> Option<u8> {
    match v {
        0..=25 => Some(b'A' + v as u8),
        26 => Some(b' '),
        _ => None,
    }
}

/// Pack a standard WSPR-2 message (`callsign`, 4-char `grid`, `dbm`) into a 50-bit payload.
pub fn pack_wspr(call: &[u8], grid: &[u8; 4], dbm: u8) -> Option<u64> {
    // Normalize callsign into 6 chars where index 2 is ALWAYS a digit (`0..=9`).
    let mut trimmed = [0u8; 6];
    let mut len = 0usize;
    for &b in call {
        let c = b.to_ascii_uppercase();
        if c.is_ascii_alphanumeric() {
            if len >= 6 {
                return None;
            }
            trimmed[len] = c;
            len += 1;
        }
    }
    if len < 3 {
        return None;
    }
    let mut padded = [b' '; 6];
    if trimmed[1].is_ascii_digit() {
        // e.g. `K1ABC`, `N6RO`, `W1AW` -> shift right by 1 so digit lands at index 2
        if len > 5 {
            return None;
        }
        padded[1..1 + len].copy_from_slice(&trimmed[..len]);
    } else if trimmed[2].is_ascii_digit() {
        // e.g. `WP2Z`, `KA1ABC`, `VE3XYZ` -> digit already at index 2
        padded[..len].copy_from_slice(&trimmed[..len]);
    } else {
        return None;
    }

    let c0 = enc_alnum(padded[0])?;
    let c1 = enc_alnum(padded[1])?;
    if c1 >= 36 {
        return None;
    }
    let c2 = padded[2].checked_sub(b'0')? as u32;
    if c2 >= 10 {
        return None;
    }
    let c3 = enc_alpha(padded[3])?;
    let c4 = enc_alpha(padded[4])?;
    let c5 = enc_alpha(padded[5])?;
    let n = (((((c0 * 36 + c1) * 10 + c2) * 27 + c3) * 27 + c4) * 27 + c5) as u64;

    let g0 = grid[0].to_ascii_uppercase();
    let g1 = grid[1].to_ascii_uppercase();
    let g2 = grid[2];
    let g3 = grid[3];
    if !(b'A'..=b'R').contains(&g0) || !(b'A'..=b'R').contains(&g1) || !g2.is_ascii_digit() || !g3.is_ascii_digit() {
        return None;
    }
    let m1 = (179 - 10 * (g0 - b'A') as u32 - (g2 - b'0') as u32) * 180
        + 10 * (g1 - b'A') as u32
        + (g3 - b'0') as u32;
    let pwr = snap_dbm(dbm) as u32;
    let m = (m1 * 128 + pwr + 64) as u64;

    Some((n << 22) | m)
}

/// Unpack a 50-bit WSPR-2 payload, rejecting illegal callsigns, grids, or power levels.
pub fn unpack_wspr(bits50: u64) -> Option<WsprMsg> {
    let mut n = ((bits50 >> 22) & ((1 << 28) - 1)) as u32;
    let m = (bits50 & ((1 << 22) - 1)) as u32;

    if n >= 262_177_560 {
        return None;
    }
    let c5 = dec_alpha(n % 27)?;
    n /= 27;
    let c4 = dec_alpha(n % 27)?;
    n /= 27;
    let c3 = dec_alpha(n % 27)?;
    n /= 27;
    let c2 = b'0' + (n % 10) as u8;
    n /= 10;
    let c1 = dec_alnum(n % 36)?;
    n /= 36;
    let c0 = dec_alnum(n)?;

    let raw = [c0, c1, c2, c3, c4, c5];
    let mut call = [0u8; 6];
    let mut call_len = 0usize;
    let mut seen_non_space = false;
    let mut ended = false;
    for &ch in &raw {
        if ch == b' ' {
            if seen_non_space {
                ended = true;
            }
        } else {
            if ended {
                return None; // internal space -> invalid callsign
            }
            seen_non_space = true;
            call[call_len] = ch;
            call_len += 1;
        }
    }
    if call_len < 3 {
        return None;
    }
    // Legal WSPR callsigns have at least 1 letter before the digit and 1 letter after
    if !call[..call_len].iter().any(|b| b.is_ascii_alphabetic()) {
        return None;
    }

    let pwr_raw = m & 127;
    if pwr_raw < 64 || pwr_raw > 124 {
        return None;
    }
    let dbm = (pwr_raw - 64) as u8;
    if !VALID_DBM.contains(&dbm) {
        return None;
    }

    let m1 = m >> 7;
    if m1 >= 32_400 {
        return None;
    }
    let lon_idx = m1 / 180;
    let lat_idx = m1 % 180;
    let lon_val = 179u32.checked_sub(lon_idx)?;
    let g0 = b'A' + (lon_val / 10) as u8;
    let g2 = b'0' + (lon_val % 10) as u8;
    let g1 = b'A' + (lat_idx / 10) as u8;
    let g3 = b'0' + (lat_idx % 10) as u8;
    if !(b'A'..=b'R').contains(&g0) || !(b'A'..=b'R').contains(&g1) {
        return None;
    }

    Some(WsprMsg {
        call,
        call_len: call_len as u8,
        grid: [g0, g1, g2, g3],
        dbm,
    })
}

/// Bit-reversal interleaver (`162` bits).
pub fn interleave(conv: &[u8; N_SYMBOLS]) -> [u8; N_SYMBOLS] {
    let mut out = [0u8; N_SYMBOLS];
    let mut p = 0usize;
    for i in 0..256usize {
        let j = (i as u8).reverse_bits() as usize;
        if j < N_SYMBOLS {
            out[j] = conv[p];
            p += 1;
        }
    }
    out
}

/// Inverse of the WSPR-2 bit-reversal interleaver (`162` soft LLRs).
pub fn deinterleave(interleaved: &[i8; N_SYMBOLS], out: &mut [i8; N_SYMBOLS]) {
    let mut p = 0usize;
    for i in 0..256usize {
        let j = (i as u8).reverse_bits() as usize;
        if j < N_SYMBOLS {
            out[p] = interleaved[j];
            p += 1;
        }
    }
}

/// Encode a 50-bit WSPR-2 payload into 162 4-FSK channel symbols (`0..=3`).
pub fn encode_tones(bits50: u64) -> [u8; N_SYMBOLS] {
    let conv = fano::conv_encode(bits50);
    let inter = interleave(&conv);
    let mut tones = [0u8; N_SYMBOLS];
    for i in 0..N_SYMBOLS {
        tones[i] = SYNC[i] + 2 * inter[i];
    }
    tones
}

/// Convenience helper: pack & encode `(call, grid, dbm)` directly into 162 4-FSK tones.
pub fn encode_wspr(call: &[u8], grid: &[u8; 4], dbm: u8) -> Option<[u8; N_SYMBOLS]> {
    Some(encode_tones(pack_wspr(call, grid, dbm)?))
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;

    #[test]
    fn pack_matches_published_k1abc_fn42_37_vector() {
        let bits50 = pack_wspr(b"K1ABC", b"FN42", 37).unwrap();
        let b56 = bits50 << 6;
        let bytes = [
            ((b56 >> 48) & 0xFF) as u8,
            ((b56 >> 40) & 0xFF) as u8,
            ((b56 >> 32) & 0xFF) as u8,
            ((b56 >> 24) & 0xFF) as u8,
            ((b56 >> 16) & 0xFF) as u8,
            ((b56 >> 8) & 0xFF) as u8,
            (b56 & 0xFF) as u8,
        ];
        assert_eq!(bytes, [0xF7, 0x0C, 0x23, 0x8B, 0x0D, 0x19, 0x40]);
        let m = unpack_wspr(bits50).unwrap();
        assert_eq!(m.call_bytes(), b"K1ABC");
        assert_eq!(&m.grid, b"FN42");
        assert_eq!(m.dbm, 37);
    }

    #[test]
    fn roundtrip_various_callsigns_and_fano_decode() {
        let mut scratch = fano::FanoScratch::new();
        for &(call, grid, dbm) in &[
            (b"N6RO".as_slice(), b"CM87", 27u8),
            (b"WP2Z".as_slice(), b"FK77", 30u8),
            (b"W1AW".as_slice(), b"FN31", 37u8),
            (b"KA1ABC".as_slice(), b"EN52", 20u8),
        ] {
            let bits50 = pack_wspr(call, grid, dbm).unwrap();
            let conv = fano::conv_encode(bits50);
            let mut llr = [0i8; N_SYMBOLS];
            for i in 0..N_SYMBOLS {
                llr[i] = if conv[i] != 0 { 28 } else { -28 };
            }
            let (dec, _) = fano::decode_fano(&llr, &mut scratch, 20, 12, 12_000).unwrap();
            assert_eq!(dec, bits50);
            let msg = unpack_wspr(dec).unwrap();
            assert_eq!(msg.call_bytes(), call);
            assert_eq!(&msg.grid, grid);
            assert_eq!(msg.dbm, dbm);
        }
    }

    #[test]
    fn end_to_end_24khz_tx_to_rx_with_awgn_and_drift() {
        let bits50 = pack_wspr(b"WP2Z", b"FK77", 27).unwrap();
        let tones = encode_tones(bits50);
        let mut rx = std::boxed::Box::new(WsprReceiver::new());

        // Synthesize 116 seconds of 24 kHz audio: 1.0 s lead-in + 110.592 s WSPR at 1,512.3 Hz + 1.2 Hz drift + AWGN
        let fs = 24_000.0f64;
        let sym_samps = 16_384usize; // exact 24000 * 8192 / 12000 = 16,384 samples/symbol!
        let lead_samps = 24_000usize; // +1.00 s start
        let total_samps = 115 * 24_000;
        let mut phase = 0.0f64;
        let mut rng = 0x1234_5678_9ABC_DEF0u64;
        let next_gauss = |st: &mut u64| -> f64 {
            let mut sum = 0.0f64;
            for _ in 0..12 {
                *st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                sum += ((*st >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
            }
            sum - 6.0
        };

        // -20 dB SNR in 2500 Hz bandwidth: sigma_tone / sigma_noise
        // P_sig / P_noise_2500 = 10^(-20/10) = 0.01; in 12 kHz Nyquist BW, P_noise_12k = P_noise_2500 * (12000/2500) = 4.8 * P_noise_2500
        // So A^2/2 = 0.01 * sigma^2 / 4.8 -> A = sigma * sqrt(2 * 0.01 / 4.8) = 0.0645 * sigma
        let sigma = 2400.0f64;
        let amp = sigma * (2.0 * 10.0f64.powf(-20.0 / 10.0) / 4.8).sqrt();

        let mut blk = [0i16; 480];
        let mut n = 0usize;
        while n < total_samps {
            let m = blk.len().min(total_samps - n);
            for i in 0..m {
                let idx = n + i;
                let mut v = next_gauss(&mut rng) * sigma;
                if idx >= lead_samps {
                    let sym = (idx - lead_samps) / sym_samps;
                    if sym < N_SYMBOLS {
                        let t_frac = (idx - lead_samps) as f64 / (N_SYMBOLS * sym_samps) as f64;
                        let f = 1512.3 + (tones[sym] as f64) * (12000.0 / 8192.0) + 1.2 * (t_frac - 0.5);
                        phase += core::f64::consts::TAU * f / fs;
                        if phase > core::f64::consts::TAU {
                            phase -= core::f64::consts::TAU;
                        }
                        v += amp * phase.sin();
                    }
                }
                blk[i] = v.clamp(-32767.0, 32767.0) as i16;
            }
            rx.push_24k(&blk[..m]);
            n += m;
        }

        let mut out = [Decoded::EMPTY; MAX_DECODED];
        let got = rx.finish_slot(&mut out);
        assert_eq!(got, 1, "expected 1 decoded WSPR spot at -20 dB with +1.2 Hz drift");
        assert_eq!(out[0].msg.call_bytes(), b"WP2Z");
        assert_eq!(&out[0].msg.grid, b"FK77");
        assert_eq!(out[0].msg.dbm, 27);
        assert!((out[0].audio_dhz as i32 - 15123).abs() <= 20, "audio_dhz={}", out[0].audio_dhz);
    }

    #[test]
    fn high_snr_with_6hz_drift_plus_simultaneous_weak_dx_signal() {
        // Exact bench model: strong +35 dB close-range HT with +5.8 Hz thermal drift PLUS a simultaneous -22 dB DX spot!
        let tones_hi = encode_wspr(b"WP2Z", b"FK77", 27).unwrap();
        let tones_lo = encode_wspr(b"W1AW", b"FN31", 37).unwrap();
        let mut rx = std::boxed::Box::new(WsprReceiver::new());

        let fs = 24_000.0f64;
        let sym_samps = 16_384usize;
        let lead_samps = 24_000usize;
        let total_samps = 115 * 24_000;
        let mut ph_hi = 0.0f64;
        let mut ph_lo = 0.0f64;
        let mut rng = 0x5150_7777_1234_9999u64;
        let next_gauss = |st: &mut u64| -> f64 {
            let mut sum = 0.0f64;
            for _ in 0..12 {
                *st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                sum += ((*st >> 11) as f64) * (1.0 / ((1u64 << 53) as f64));
            }
            sum - 6.0
        };

        let sigma = 200.0f64;
        let amp_hi = 15_000.0f64; // ~+38 dB SNR in 2500 Hz BW (matches live RT-950 Pro RMS ~11,400!)
        let amp_lo = sigma * (2.0 * 10.0f64.powf(-22.0 / 10.0) / 4.8).sqrt();

        let mut blk = [0i16; 960];
        let mut n = 0usize;
        while n < total_samps {
            let m = blk.len().min(total_samps - n);
            for i in 0..m {
                let idx = n + i;
                let mut v = next_gauss(&mut rng) * sigma;
                if idx >= lead_samps {
                    let sym = (idx - lead_samps) / sym_samps;
                    if sym < N_SYMBOLS {
                        let t_frac = (idx - lead_samps) as f64 / (N_SYMBOLS * sym_samps) as f64;
                        // Strong local HT drifting +5.8 Hz over 110.6 s starting at 1505.5 Hz
                        let f_hi = 1505.5 + (tones_hi[sym] as f64) * (12000.0 / 8192.0) + 5.8 * t_frac;
                        ph_hi += core::f64::consts::TAU * f_hi / fs;
                        if ph_hi > core::f64::consts::TAU {
                            ph_hi -= core::f64::consts::TAU;
                        }
                        v += amp_hi * ph_hi.sin();

                        // Weak -22 dB DX spot at 1445.0 Hz
                        let f_lo = 1445.0 + (tones_lo[sym] as f64) * (12000.0 / 8192.0);
                        ph_lo += core::f64::consts::TAU * f_lo / fs;
                        if ph_lo > core::f64::consts::TAU {
                            ph_lo -= core::f64::consts::TAU;
                        }
                        v += amp_lo * ph_lo.sin();
                    }
                }
                blk[i] = v.clamp(-32767.0, 32767.0) as i16;
            }
            rx.push_24k(&blk[..m]);
            n += m;
        }

        let mut out = [Decoded::EMPTY; MAX_DECODED];
        let got = rx.finish_slot(&mut out);
        assert!(got >= 2, "expected BOTH +38dB/+5.8Hz-drift WP2Z and -22dB W1AW, got {got}: {:?}", &out[..got]);
        assert!(out[..got].iter().any(|d| d.msg.call_bytes() == b"WP2Z"), "missing WP2Z");
        assert!(out[..got].iter().any(|d| d.msg.call_bytes() == b"W1AW"), "missing W1AW");
    }

    #[test]
    #[ignore]
    fn awgn_wspr_sensitivity_curve() {
        std::println!("WsprReceiver size = {} B", core::mem::size_of::<WsprReceiver>());
        let bits50 = pack_wspr(b"WP2Z", b"FK77", 27).unwrap();
        let tones = encode_tones(bits50);
        let mut rx = std::boxed::Box::new(WsprReceiver::new());
        let fs = 24_000.0f64;
        let sym_samps = 16_384usize;
        let total_samps = 115 * 24_000;
        let mut rng = 0xCAFE_BABE_1234_5678u64;
        let next_u = |st: &mut u64| -> f64 {
            *st = st.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((*st >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
        };
        let next_gauss = |st: &mut u64| -> f64 {
            let mut sum = 0.0f64;
            for _ in 0..12 {
                sum += next_u(st);
            }
            sum - 6.0
        };
        let mut blk = [0i16; 960];

        for snr_db in [-18, -20, -22, -24, -25, -26, -27, -28] {
            let trials = 20usize;
            let mut ok = 0usize;
            let sigma = 2400.0f64;
            let amp = sigma * (2.0 * 10.0f64.powf(snr_db as f64 / 10.0) / 4.8).sqrt();
            for _ in 0..trials {
                rx.reset();
                let f_base = 1420.0 + next_u(&mut rng) * 160.0;
                let lead_samps = (0.5 * fs + next_u(&mut rng) * 1.5 * fs) as usize;
                let mut phase = 0.0f64;
                let mut n = 0usize;
                while n < total_samps {
                    let m = blk.len().min(total_samps - n);
                    for i in 0..m {
                        let idx = n + i;
                        let mut v = next_gauss(&mut rng) * sigma;
                        if idx >= lead_samps {
                            let sym = (idx - lead_samps) / sym_samps;
                            if sym < N_SYMBOLS {
                                let f = f_base + (tones[sym] as f64) * (12000.0 / 8192.0);
                                phase += core::f64::consts::TAU * f / fs;
                                if phase > core::f64::consts::TAU {
                                    phase -= core::f64::consts::TAU;
                                }
                                v += amp * phase.sin();
                            }
                        }
                        blk[i] = v.clamp(-32767.0, 32767.0) as i16;
                    }
                    rx.push_24k(&blk[..m]);
                    n += m;
                }
                let mut out = [Decoded::EMPTY; MAX_DECODED];
                let got = rx.finish_slot(&mut out);
                if got > 0 && out[..got].iter().any(|d| d.msg.call_bytes() == b"WP2Z") {
                    ok += 1;
                }
            }
            std::println!("WSPR SNR {:3} dB: {:2}/{} ({:5.1}%)", snr_db, ok, trials, 100.0 * ok as f64 / trials as f64);
        }

        // Pure noise false-alarm test (20 empty slots)
        let mut fa = 0usize;
        for _ in 0..20 {
            rx.reset();
            let mut n = 0usize;
            while n < total_samps {
                let m = blk.len().min(total_samps - n);
                for i in 0..m {
                    blk[i] = (next_gauss(&mut rng) * 2400.0).clamp(-32767.0, 32767.0) as i16;
                }
                rx.push_24k(&blk[..m]);
                n += m;
            }
            let mut out = [Decoded::EMPTY; MAX_DECODED];
            if rx.finish_slot(&mut out) > 0 {
                fa += 1;
            }
        }
        std::println!("Pure-noise false alarms: {}/20 slots", fa);
        assert_eq!(fa, 0);
    }
}
