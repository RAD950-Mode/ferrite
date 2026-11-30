//! Zero-heap `#![no_std]` VHF ACARS (ARINC 618) 2400 bps MSK demodulator and frame decoder.
//!
//! Designed for 24 kHz AM audio (10 samples per 2400-baud bit) on Cortex-M4F microcontrollers:
//! - Coherent OQPSK-form MSK demodulator on an 1800 Hz nominal carrier (`1200 Hz` / `2400 Hz` tones)
//! - Half-sine matched filter (`21` taps, `8×` fractional polyphase interpolation)
//! - First-order phase/frequency PLL tracking `±60 Hz` carrier & bit-clock drift
//! - ARINC 618 framing (`SYN SYN SOH ... STX ... ETX/ETB CRC16`) with odd-parity + CRC-16-CCITT
//!   (Kermit, poly `0x8408`) verification and single-bit error correction.

#![no_std]

#[cfg(test)]
extern crate std;

use core::f32::consts::PI;

/// Nominal audio sample rate (Hz): exact 10× multiple of 2400 baud.
pub const RATE_HZ: u32 = 24_000;
/// Maximum payload text length stored in a decoded [`Message`].
pub const MAX_TEXT: usize = 120;

const SYN: u8 = 0x16;
const SOH: u8 = 0x01;
const STX: u8 = 0x02;
const ETX_P: u8 = 0x83; // 0x03 with odd parity bit
const ETB_P: u8 = 0x97; // 0x17 with odd parity bit

const FLEN: usize = (RATE_HZ as usize / 1200) + 1; // 21 samples
const MFLTOVER: usize = 8;
const FLENO: usize = FLEN * MFLTOVER + 1; // 169 entries

const NOMINAL_STEP: f32 = 2.0 * PI * 1800.0 / (RATE_HZ as f32);
const MAX_DF: f32 = 2.0 * PI * 60.0 / (RATE_HZ as f32);
const PLLG: f32 = 38e-4;
const PLLC: f32 = 0.52;

/// Decoded VHF ACARS (ARINC 618) message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message {
    /// Mode character (e.g. `b'2'`).
    pub mode: u8,
    /// 7-byte aircraft registration (e.g. `b".N12345"`).
    pub reg: [u8; 7],
    /// Technical acknowledgement byte (`b'\x15'` = NAK, or `b'0'..=b'9'` / `b'A'..=b'Z'`).
    pub ack: u8,
    /// 2-byte ARINC message label (e.g. `b"H1"`, `b"Q0"`, `b"SA"`, `b"5U"`).
    pub label: [u8; 2],
    /// Block ID (`b'0'..=b'9'` = aircraft downlink, `b'A'..=b'Z'` = ground uplink).
    pub block_id: u8,
    /// Downlink message number (`4` bytes, e.g. `b"M01A"`), spaces if absent.
    pub msg_no: [u8; 4],
    /// Downlink flight number (`6` bytes, e.g. `b"UA1234"`), spaces if absent.
    pub flight: [u8; 6],
    /// True if this block ended with `ETB` (more blocks follow), false for `ETX`.
    pub more: bool,
    /// Number of single-bit errors corrected (`0` or `1`).
    pub errors: u8,
    /// Valid bytes in [`Self::text`].
    pub text_len: u8,
    /// Decoded 7-bit ASCII message body.
    pub text: [u8; MAX_TEXT],
}

impl Message {
    pub const fn empty() -> Self {
        Self {
            mode: b' ',
            reg: [b' '; 7],
            ack: b' ',
            label: [b' '; 2],
            block_id: b' ',
            msg_no: [b' '; 4],
            flight: [b' '; 6],
            more: false,
            errors: 0,
            text_len: 0,
            text: [0; MAX_TEXT],
        }
    }

    /// True if this message is an aircraft-to-ground downlink (`block_id` `'0'..='9'`).
    pub fn is_downlink(&self) -> bool {
        self.block_id.is_ascii_digit()
    }

    /// Aircraft registration with leading filler dots (`.`) and spaces trimmed.
    pub fn reg_trimmed(&self) -> &[u8] {
        let mut s = 0;
        while s < self.reg.len() && (self.reg[s] == b'.' || self.reg[s] == b' ') {
            s += 1;
        }
        let mut e = self.reg.len();
        while e > s && self.reg[e - 1] == b' ' {
            e -= 1;
        }
        &self.reg[s..e]
    }

    /// Flight identifier with leading/trailing spaces trimmed (empty for uplinks or ack-only frames).
    pub fn flight_trimmed(&self) -> &[u8] {
        let mut s = 0;
        while s < self.flight.len() && self.flight[s] == b' ' {
            s += 1;
        }
        let mut e = self.flight.len();
        while e > s && self.flight[e - 1] == b' ' {
            e -= 1;
        }
        &self.flight[s..e]
    }

    /// Decoded ASCII text payload slice.
    pub fn text_bytes(&self) -> &[u8] {
        &self.text[..self.text_len as usize]
    }
}

/// Human-readable description for common ARINC 618/620 ACARS labels.
pub fn label_desc(label: [u8; 2]) -> &'static str {
    match &label {
        b"_d" | b"_\x7f" => "Ack / General Response",
        b"Q0" => "Link Test",
        b"Q1" => "Departure / Arrival",
        b"Q2" => "ETA Report",
        b"Q5" => "Unable to Deliver",
        b"Q6" => "Voice-to-ACARS Change",
        b"QA" => "Out/Aero Event",
        b"QB" => "Off Event",
        b"QC" => "On Event",
        b"QD" => "In Event",
        b"QH" => "Out Report",
        b"SA" => "Media Advisory",
        b"SQ" => "Ground Squitter",
        b"H1" => "Message to/from Terminal",
        b"H2" => "Meteorological Report",
        b"10" | b"11" | b"12" | b"13" | b"14" | b"15" | b"16" => "Airline Defined / OOOI",
        b"20" | b"21" | b"22" => "Position Report",
        b"30" | b"31" | b"32" => "Flight Status / Load",
        b"44" => "Position / Weather",
        b"5U" => "Weather Request / Report",
        b"5Z" => "Airline Service",
        b"80" | b"81" | b"82" | b"83" => "Aircrew / Dispatch Text",
        b"B6" => "ADS / CPDLC",
        b"B9" => "ATIS Request / Report",
        b"BA" => "ATC / Pre-Departure",
        _ => "ACARS Data",
    }
}

/// Apply odd parity to a 7-bit ASCII byte (bit 7 set so total 1-bits is odd).
#[inline]
pub const fn with_odd_parity(b: u8) -> u8 {
    let v = b & 0x7F;
    if (v.count_ones() & 1) == 0 {
        v | 0x80
    } else {
        v
    }
}

/// CRC-16-CCITT (Kermit, reflected poly `0x8408`, init `0x0000`) used by ARINC 618.
#[inline]
pub fn crc16_update(mut crc: u16, byte: u8) -> u16 {
    crc ^= byte as u16;
    let mut i = 0;
    while i < 8 {
        if (crc & 1) != 0 {
            crc = (crc >> 1) ^ 0x8408;
        } else {
            crc >>= 1;
        }
        i += 1;
    }
    crc
}

pub fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc = crc16_update(crc, b);
    }
    crc
}

/// Fast `#![no_std]` `1 / sqrt(x)` using initial bit-level guess + 2 Newton-Raphson steps (~1e-7 accuracy).
#[inline]
fn fast_inv_sqrt(x: f32) -> f32 {
    let xhalf = 0.5 * x;
    let i = 0x5f37_59dfu32.wrapping_sub(x.to_bits() >> 1);
    let mut y = f32::from_bits(i);
    y = y * (1.5 - xhalf * y * y);
    y = y * (1.5 - xhalf * y * y);
    y
}

/// Fast `#![no_std]` `(sin(x), cos(x))` for `x in [0, 2*PI]` via Bhaskara/minimax polynomial (~1e-5 accuracy).
#[inline]
fn sincos_approx(mut x: f32) -> (f32, f32) {
    // Wrap to [-PI, PI]
    while x > PI {
        x -= 2.0 * PI;
    }
    while x < -PI {
        x += 2.0 * PI;
    }
    (sin_poly(x), cos_poly(x))
}

#[inline]
fn sin_poly(mut x: f32) -> f32 {
    // Fold to [-PI/2, PI/2]
    const HALF_PI: f32 = PI * 0.5;
    if x > HALF_PI {
        x = PI - x;
    } else if x < -HALF_PI {
        x = -PI - x;
    }
    let x2 = x * x;
    x * (1.0 + x2 * (-0.16666657 + x2 * (0.008333026 - x2 * 0.00019807418)))
}

#[inline]
fn cos_poly(mut x: f32) -> f32 {
    const HALF_PI: f32 = PI * 0.5;
    let mut sign = 1.0f32;
    if x > HALF_PI {
        x = PI - x;
        sign = -1.0;
    } else if x < -HALF_PI {
        x = -PI - x;
        sign = -1.0;
    }
    let x2 = x * x;
    sign * (1.0 + x2 * (-0.4999999 + x2 * (0.04166653 - x2 * 0.001388676)))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameState {
    Wsyn,
    Syn2,
    Soh,
    Txt,
    Crc1,
    Crc2,
}

/// Real-time 24 kHz VHF ACARS MSK receiver.
///
/// Memory footprint: ~1.5 KB (zero heap allocations).
pub struct Receiver {
    // MSK demodulator state
    phi: f32,
    clk: f32,
    df: f32,
    msk_s: u8,
    idx: usize,
    inb: [(f32, f32); FLEN],
    h: [f32; FLENO],

    // Bit/byte slicer & ARINC 618 frame state
    outbits: u8,
    nbits: u8,
    state: FrameState,
    buf: [u8; 244],
    len: usize,
    crc_lo: u8,

    // Decoded message output buffer (reused in-place)
    msg: Message,

    // Diagnostics
    frames_ok: u32,
    frames_err: u32,
    peak_ema: u16,
}

impl Receiver {
    /// Construct a new 24 kHz ACARS receiver.
    pub fn new() -> Self {
        let mut h = [0.0f32; FLENO];
        let half = (FLENO - 1) as f32 * 0.5;
        let k = 2.0 * PI * 600.0 / ((RATE_HZ as f32) * (MFLTOVER as f32));
        for (i, slot) in h.iter_mut().enumerate() {
            let c = cos_poly(k * (i as f32 - half));
            *slot = if c > 0.0 { c } else { 0.0 };
        }
        Self {
            phi: 0.0,
            clk: 0.0,
            df: 0.0,
            msk_s: 0,
            idx: 0,
            inb: [(0.0, 0.0); FLEN],
            h,
            outbits: 0,
            nbits: 1,
            state: FrameState::Wsyn,
            buf: [0; 244],
            len: 0,
            crc_lo: 0,
            msg: Message::empty(),
            frames_ok: 0,
            frames_err: 0,
            peak_ema: 0,
        }
    }

    /// Initialize directly into uninitialized memory (for `ferrite-core` `Decoder` union).
    ///
    /// # Safety
    /// `dst` must be valid, properly aligned, and writable for `size_of::<Self>()`.
    #[inline(never)]
    pub unsafe fn init_in_place(dst: *mut Self) {
        dst.write(Self::new());
    }

    /// Diagnostic counters: `(decoded_ok, crc_failed, audio_peak_0_32767)`.
    pub fn stats(&self) -> (u32, u32, u16) {
        (self.frames_ok, self.frames_err, self.peak_ema)
    }

    /// Feed a block of 24 kHz `i16` AM audio samples; invokes `on_msg` for each valid ACARS frame.
    pub fn push<F>(&mut self, samples: &[i16], mut on_msg: F)
    where
        F: FnMut(&Message),
    {
        let mut blk_peak: u16 = 0;
        for &raw in samples {
            let a = raw.unsigned_abs();
            if a > blk_peak {
                blk_peak = a;
            }
            let x = raw as f32 * (1.0 / 32768.0);

            let step = NOMINAL_STEP + self.df;
            self.phi += step;
            if self.phi >= 2.0 * PI {
                self.phi -= 2.0 * PI;
            }
            let (s, c) = sincos_approx(self.phi);
            self.inb[self.idx] = (x * c, -x * s);
            self.idx += 1;
            if self.idx >= FLEN {
                self.idx = 0;
            }

            self.clk += step;
            if self.clk >= 1.5 * PI - 0.5 * step {
                self.clk -= 1.5 * PI;

                let frac = (self.clk / step + 0.5) * (MFLTOVER as f32);
                let mut o = if frac <= 0.0 {
                    0usize
                } else {
                    (frac as usize).min(MFLTOVER)
                };

                let mut vr = 0.0f32;
                let mut vi = 0.0f32;
                let mut k = self.idx;
                for _ in 0..FLEN {
                    let w = self.h[o];
                    let (ir, ii) = self.inb[k];
                    vr += w * ir;
                    vi += w * ii;
                    o += MFLTOVER;
                    k += 1;
                    if k >= FLEN {
                        k = 0;
                    }
                }

                let inv = fast_inv_sqrt(vr * vr + vi * vi + 1e-12);
                let nr = vr * inv;
                let ni = vi * inv;

                let (vo, dphi) = if (self.msk_s & 1) != 0 {
                    (ni, if ni >= 0.0 { -nr } else { nr })
                } else {
                    (nr, if nr >= 0.0 { ni } else { -ni })
                };

                let bit = if (self.msk_s & 2) != 0 { vo < 0.0 } else { vo >= 0.0 };
                self.msk_s = self.msk_s.wrapping_add(1);

                self.df = (PLLC * self.df + (1.0 - PLLC) * PLLG * dphi).clamp(-MAX_DF, MAX_DF);

                self.outbits >>= 1;
                if bit {
                    self.outbits |= 0x80;
                }
                self.nbits -= 1;
                if self.nbits == 0 {
                    if self.step_byte() {
                        on_msg(&self.msg);
                    }
                }
            }
        }
        self.peak_ema = ((self.peak_ema as u32 * 3 + blk_peak as u32) >> 2) as u16;
    }

    fn reset_frame(&mut self) {
        self.state = FrameState::Wsyn;
        self.df = 0.0;
        self.nbits = 1;
        self.len = 0;
    }

    /// Process one assembled byte; returns `true` if `self.msg` now holds a newly verified ACARS message.
    fn step_byte(&mut self) -> bool {
        let r = self.outbits;
        match self.state {
            FrameState::Wsyn => {
                if r == SYN {
                    self.state = FrameState::Syn2;
                    self.nbits = 8;
                } else if r == !SYN {
                    self.msk_s ^= 2;
                    self.state = FrameState::Syn2;
                    self.nbits = 8;
                } else {
                    self.nbits = 1;
                }
                false
            }
            FrameState::Syn2 => {
                if r == SYN {
                    self.state = FrameState::Soh;
                    self.nbits = 8;
                } else if r == !SYN {
                    self.msk_s ^= 2;
                    self.state = FrameState::Soh;
                    self.nbits = 8;
                } else {
                    self.reset_frame();
                }
                false
            }
            FrameState::Soh => {
                if r == SOH {
                    self.state = FrameState::Txt;
                    self.len = 0;
                    self.nbits = 8;
                } else {
                    self.reset_frame();
                }
                false
            }
            FrameState::Txt => {
                if self.len >= self.buf.len() {
                    self.reset_frame();
                    return false;
                }
                self.buf[self.len] = r;
                self.len += 1;
                self.nbits = 8;
                if self.len >= 13 && (r == ETX_P || r == ETB_P) {
                    self.state = FrameState::Crc1;
                }
                false
            }
            FrameState::Crc1 => {
                self.crc_lo = r;
                self.state = FrameState::Crc2;
                self.nbits = 8;
                false
            }
            FrameState::Crc2 => {
                let crc_hi = r;
                let ok = self.finish_frame(crc_hi);
                self.reset_frame();
                ok
            }
        }
    }

    fn finish_frame(&mut self, crc_hi: u8) -> bool {
        let n = self.len;
        if n < 13 {
            self.frames_err = self.frames_err.wrapping_add(1);
            return false;
        }

        // Count odd-parity errors across buf[0..n]
        let mut perr_cnt = 0usize;
        let mut perr_idx = 0usize;
        for i in 0..n {
            if (self.buf[i].count_ones() & 1) == 0 {
                perr_idx = i;
                perr_cnt += 1;
            }
        }
        if perr_cnt > 1 {
            self.frames_err = self.frames_err.wrapping_add(1);
            return false;
        }

        let mut crc = crc16(&self.buf[..n]);
        crc = crc16_update(crc, self.crc_lo);
        crc = crc16_update(crc, crc_hi);

        let mut fixed = 0u8;
        if crc != 0 {
            if perr_cnt == 1 {
                // Attempt single-bit error correction in the sole parity-failing byte.
                let mut found = false;
                for bit in 0..8u8 {
                    self.buf[perr_idx] ^= 1 << bit;
                    let mut c = crc16(&self.buf[..n]);
                    c = crc16_update(c, self.crc_lo);
                    c = crc16_update(c, crc_hi);
                    if c == 0 {
                        found = true;
                        fixed = 1;
                        break;
                    }
                    self.buf[perr_idx] ^= 1 << bit;
                }
                if !found {
                    self.frames_err = self.frames_err.wrapping_add(1);
                    return false;
                }
            } else {
                self.frames_err = self.frames_err.wrapping_add(1);
                return false;
            }
        } else if perr_cnt != 0 {
            self.frames_err = self.frames_err.wrapping_add(1);
            return false;
        }

        let more = self.buf[n - 1] == ETB_P;

        // Strip odd-parity MSB
        for b in &mut self.buf[..n] {
            *b &= 0x7F;
        }

        let mut m = Message::empty();
        m.mode = self.buf[0];
        m.reg.copy_from_slice(&self.buf[1..8]);
        m.ack = self.buf[8];
        m.label = [self.buf[9], self.buf[10]];
        m.block_id = self.buf[11];
        m.more = more;
        m.errors = fixed;

        // Body starts after STX (buf[12] == 0x02) and ends before ETX/ETB (buf[n-1]).
        if self.buf[12] == STX && n > 14 {
            let body = &self.buf[13..n - 1];
            let text_src = if m.is_downlink() && body.len() >= 10 {
                // Downlink standard layout: 4-byte msg_no + 6-byte flight_id + text
                m.msg_no.copy_from_slice(&body[0..4]);
                m.flight.copy_from_slice(&body[4..10]);
                &body[10..]
            } else {
                body
            };
            let take = text_src.len().min(MAX_TEXT);
            for i in 0..take {
                let c = text_src[i];
                m.text[i] = if (0x20..=0x7E).contains(&c) || c == b'\r' || c == b'\n' {
                    c
                } else {
                    b' '
                };
            }
            m.text_len = take as u8;
        }

        self.msg = m;
        self.frames_ok = self.frames_ok.wrapping_add(1);
        true
    }
}

impl Default for Receiver {
    fn default() -> Self {
        Self::new()
    }
}

/// Encode an ARINC 618 ACARS message into 24 kHz `i16` MSK audio (for testing & simulation).
///
/// Writes into `out` and returns the number of samples written.
pub fn encode_msk_24k(
    mode: u8,
    reg: &[u8; 7],
    ack: u8,
    label: [u8; 2],
    block_id: u8,
    body: &[u8],
    amp: f32,
    out: &mut [i16],
) -> usize {
    // Build ARINC 618 payload (from mode through ETX with odd parity)
    let mut frame = [0u8; 256];
    let mut flen = 0usize;
    frame[flen] = with_odd_parity(mode);
    flen += 1;
    for &b in reg {
        frame[flen] = with_odd_parity(b);
        flen += 1;
    }
    frame[flen] = with_odd_parity(ack);
    flen += 1;
    frame[flen] = with_odd_parity(label[0]);
    flen += 1;
    frame[flen] = with_odd_parity(label[1]);
    flen += 1;
    frame[flen] = with_odd_parity(block_id);
    flen += 1;
    if !body.is_empty() {
        frame[flen] = with_odd_parity(STX);
        flen += 1;
        for &b in body.iter().take(220) {
            frame[flen] = with_odd_parity(b);
            flen += 1;
        }
    }
    frame[flen] = ETX_P;
    flen += 1;

    let crc = crc16(&frame[..flen]);
    let crc_lo = (crc & 0xFF) as u8;
    let crc_hi = (crc >> 8) as u8;

    // Assemble full wire stream: 16x 0xFF pre-key, '+' (0x2B), '*' (0x2A), SYN, SYN, SOH, frame, CRC, DEL
    let mut wire = [0u8; 288];
    let mut wlen = 0usize;
    for _ in 0..16 {
        wire[wlen] = 0xFF;
        wlen += 1;
    }
    wire[wlen] = 0x2B;
    wlen += 1;
    wire[wlen] = 0x2A;
    wlen += 1;
    wire[wlen] = SYN;
    wlen += 1;
    wire[wlen] = SYN;
    wlen += 1;
    wire[wlen] = SOH;
    wlen += 1;
    wire[wlen..wlen + flen].copy_from_slice(&frame[..flen]);
    wlen += flen;
    wire[wlen] = crc_lo;
    wlen += 1;
    wire[wlen] = crc_hi;
    wlen += 1;
    wire[wlen] = 0x7F;
    wlen += 1;

    // Differential / NRZI MSK synthesis at 24 kHz (10 samples/bit):
    // bit == prev_bit -> 2400 Hz (+600 Hz above 1800 Hz)
    // bit != prev_bit -> 1200 Hz (-600 Hz below 1800 Hz)
    let mut phi = 0.0f32;
    let mut prev_bit = 1u8;
    let mut n = 0usize;
    let dphi_hi = 2.0 * PI * 2400.0 / (RATE_HZ as f32);
    let dphi_lo = 2.0 * PI * 1200.0 / (RATE_HZ as f32);

    for &byte in &wire[..wlen] {
        for bit_idx in 0..8 {
            let b = (byte >> bit_idx) & 1;
            let dphi = if b == prev_bit { dphi_hi } else { dphi_lo };
            prev_bit = b;
            for _ in 0..10 {
                if n >= out.len() {
                    return n;
                }
                let (_, c) = sincos_approx(phi);
                out[n] = (c * amp).clamp(-32767.0, 32767.0) as i16;
                n += 1;
                phi += dphi;
                if phi >= 2.0 * PI {
                    phi -= 2.0 * PI;
                }
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    #[test]
    fn crc16_matches_arinc_kermit_vector() {
        // From acarsdec syndrom.h: crc_ccitt_table[1] == 0x1189
        assert_eq!(crc16(&[0x01]), 0x1189);
        let sample = [
            with_odd_parity(b'2'),
            with_odd_parity(b'.'),
            with_odd_parity(b'N'),
            with_odd_parity(b'1'),
            with_odd_parity(b'2'),
            with_odd_parity(b'3'),
            with_odd_parity(b'4'),
            with_odd_parity(b'5'),
            with_odd_parity(0x15),
            with_odd_parity(b'Q'),
            with_odd_parity(b'0'),
            with_odd_parity(b'1'),
            ETX_P,
        ];
        let c = crc16(&sample);
        let check = crc16_update(crc16_update(c, (c & 0xFF) as u8), (c >> 8) as u8);
        assert_eq!(check, 0);
    }

    #[test]
    fn loopback_downlink_flight_message() {
        let mut audio = [0i16; 16_000];
        let body = b"M01AUA1234POS N41587W087542,350,KORD";
        let n = encode_msk_24k(b'2', b".N772UA", 0x15, *b"H1", b'3', body, 18_000.0, &mut audio);

        let mut rx = Receiver::new();
        let mut got: Vec<Message> = Vec::new();
        // Feed leading silence + burst + trailing silence in 192-sample chunks (8 ms @ 24 kHz)
        let silence = [0i16; 480];
        rx.push(&silence, |m| got.push(*m));
        for chunk in audio[..n].chunks(192) {
            rx.push(chunk, |m| got.push(*m));
        }
        rx.push(&silence, |m| got.push(*m));

        assert_eq!(got.len(), 1, "expected 1 decoded ACARS message");
        let m = &got[0];
        assert_eq!(m.mode, b'2');
        assert_eq!(m.reg_trimmed(), b"N772UA");
        assert_eq!(m.label, *b"H1");
        assert_eq!(m.block_id, b'3');
        assert!(m.is_downlink());
        assert_eq!(&m.msg_no, b"M01A");
        assert_eq!(m.flight_trimmed(), b"UA1234");
        assert_eq!(m.text_bytes(), b"POS N41587W087542,350,KORD");
        assert_eq!(m.errors, 0);
    }

    #[test]
    fn loopback_inverted_polarity_and_noisy_channel() {
        let mut audio = [0i16; 16_000];
        let body = b"S02AAA0456ORD GATE B12 ON 1542Z";
        let n = encode_msk_24k(b'2', b"..N901A", 0x15, *b"10", b'7', body, 14_000.0, &mut audio);

        // Invert audio polarity AND add deterministic LCG noise (~14 dB SNR)
        let mut rng = 0x1234_5678u32;
        for s in &mut audio[..n] {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = ((rng >> 16) as i16) / 14;
            *s = (-*s).saturating_add(noise);
        }

        let mut rx = Receiver::new();
        let mut got: Vec<Message> = Vec::new();
        // Start at an arbitrary fractional sample offset (7 samples of noise)
        rx.push(&[200, -150, 80, -300, 120, 50, -90], |m| got.push(*m));
        rx.push(&audio[..n], |m| got.push(*m));
        rx.push(&[0; 240], |m| got.push(*m));

        assert_eq!(got.len(), 1, "should decode inverted + noisy burst");
        assert_eq!(got[0].reg_trimmed(), b"N901A");
        assert_eq!(got[0].flight_trimmed(), b"AA0456");
        assert_eq!(got[0].text_bytes(), b"ORD GATE B12 ON 1542Z");
    }

    #[test]
    fn loopback_short_ack_only_frame() {
        let mut audio = [0i16; 8_000];
        let n = encode_msk_24k(b'2', b".N12345", b'0', *b"Q0", b'A', b"", 16_000.0, &mut audio);
        let mut rx = Receiver::new();
        let mut got: Vec<Message> = Vec::new();
        rx.push(&audio[..n], |m| got.push(*m));
        rx.push(&[0; 200], |m| got.push(*m));

        assert_eq!(got.len(), 1);
        assert_eq!(got[0].reg_trimmed(), b"N12345");
        assert_eq!(got[0].label, *b"Q0");
        assert!(!got[0].is_downlink());
        assert_eq!(got[0].text_len, 0);
    }

    #[test]
    fn receiver_size_fits_tiny_mcu_budget() {
        assert!(core::mem::size_of::<Receiver>() < 2048, "Receiver size = {}", core::mem::size_of::<Receiver>());
    }
}
