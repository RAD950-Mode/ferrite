//! The decoder slot. The radio runs one decoder at a time, so the active one lives in a single static of this
//! enum and every decoder shares its memory: the slot is as large as the largest. FT8/FT4 (uft48) and WSPR
//! (uwspr), about 12.75 KB each, join when their audio path is in (milestone 6); the budget below already holds
//! them.

use crate::msg::DecoderKind;
use core::mem::ManuallyDrop;
use udsc::Receiver as Dsc;
use uafsk::Demodulator as Afsk;
use urad950::Receiver as Rad950;
use urad950::CompactReceiver60 as Rad950_60;
use crate::wwv::{WwvReceiver, WwvStatus};
use urtcw::{CwDecoder, CwMeter};

/// Audio rate the DSP task feeds the decoders.
pub const RATE_HZ: u32 = 24_000;

/// RAM the slot may take: holds RAD950-60 dual-phase Layout B (`21,864 B`) alongside FT8/WSPR/APRS/POCSAG.
pub const BUDGET: usize = 22 * 1024;

/// Exact Q14 `round(2 * cos(2*pi*((k+0.5)*125)/6000) * 16384)` for `k = 0..24` (`0..3,000 Hz` @ `6,000 Hz`, 125 Hz/bin).
const CW_SPEC_COEFF_Q14: [i32; 24] = [
    32698, 32138, 31029, 29389, 27246, 24636, 21605, 18205,
    14493, 10533,  6393,  2143, -2143, -6393,-10533,-14493,
   -18205,-21605,-24636,-27246,-29389,-31029,-32138,-32698,
];

/// Per-bin lightweight CW skimmer state (`24 B × 24 = 576 B` inside `Decoder` union, 0 B extra RAM).
/// Each bin independently adapts to any CW speed (`7.5..54 WPM`) via `(min_on, max_on)` element tracking.
#[derive(Copy, Clone)]
struct SkimBin {
    sig_ema: u32,
    prev_m: u32,
    run_ms: u16,
    min_on: u16, // tracks shortest element (dit), 22..=160 ms
    max_on: u16, // tracks longest element (dah), 66..=480 ms
    dit_ms: u8,  // active dit estimate, 22..=160 ms
    pat: u8,     // urtcw::Pattern raw u8 (1 = empty)
    tone_on: bool,
    space_sent: bool,
}

impl SkimBin {
    const fn new() -> Self {
        Self {
            sig_ema: 0,
            prev_m: 0,
            run_ms: 0,
            min_on: 0,
            max_on: 0,
            dit_ms: 48, // ~25 WPM fallback until first 2 elements lock speed
            pat: urtcw::Pattern::EMPTY.0,
            tone_on: false,
            space_sent: true,
        }
    }
}

/// Lightweight 24-bin CW audio spectrum + 24-channel parallel CW Skimmer (`0..3,000 Hz`, 125 Hz/bin, 8 ms envelope).
struct CwSpectrum {
    dec_acc: i32,
    dec_cnt: u8,
    samp_n: u8,
    blocks: u8,
    s1: [i32; 24],
    s2: [i32; 24],
    peak: [u32; 24],
    floor_ema: u32,
    med_ema: u32,
    pending: Option<[u8; 12]>,
    skim: [SkimBin; 24],
}

impl CwSpectrum {
    const fn new() -> Self {
        Self {
            dec_acc: 0,
            dec_cnt: 0,
            samp_n: 0,
            blocks: 0,
            s1: [0; 24],
            s2: [0; 24],
            peak: [0; 24],
            floor_ema: 32,
            med_ema: 32,
            pending: None,
            skim: [SkimBin::new(); 24],
        }
    }

    fn push_24k(&mut self, samples: &[i16], mut on_skim: impl FnMut(u8, u8)) {
        for &s in samples {
            self.dec_acc += s as i32;
            self.dec_cnt += 1;
            if self.dec_cnt == 4 {
                let x = self.dec_acc >> 6; // average of 4 samples, scaled >> 4 (-2048..2047)
                self.dec_acc = 0;
                self.dec_cnt = 0;
                for i in 0..24 {
                    let s1 = self.s1[i];
                    let s0 = x + (((CW_SPEC_COEFF_Q14[i] as i64 * s1 as i64) >> 14) as i32) - self.s2[i];
                    self.s2[i] = s1;
                    self.s1[i] = s0;
                }
                self.samp_n += 1;
                if self.samp_n == 48 {
                    self.samp_n = 0;
                    self.finish_8ms(&mut on_skim);
                }
            }
        }
    }

    fn finish_8ms(&mut self, on_skim: &mut impl FnMut(u8, u8)) {
        let mut mags = [0u32; 24];
        for i in 0..24 {
            let a = self.s1[i] as i64;
            let b = self.s2[i] as i64;
            let p = a * a + b * b - (((CW_SPEC_COEFF_Q14[i] as i64 * a) >> 14) * b);
            self.s1[i] = 0;
            self.s2[i] = 0;
            let mag = if p <= 0 { 0 } else { isqrt64(p as u64) as u32 };
            mags[i] = mag;
            if mag > self.peak[i] {
                self.peak[i] = mag;
            }
        }

        // Instantaneous 50th-percentile noise floor across all 24 bins (13th smallest)
        let mut sorted_m = mags;
        for i in 0..13 {
            let mut min_j = i;
            for j in (i + 1)..24 {
                if sorted_m[j] < sorted_m[min_j] {
                    min_j = j;
                }
            }
            sorted_m.swap(i, min_j);
        }
        let obs_med = sorted_m[12].max(16);
        self.med_ema = ((self.med_ema as u64 * 15 + obs_med as u64) >> 4).max(16) as u32;
        let max_all = mags.iter().copied().max().unwrap_or(0);
        // 4.5x median noise gate (~+13 dB) + sidelobe floor (-18 dB below strongest tone) silences empty bins cleanly
        let floor = ((self.med_ema.saturating_mul(9)) >> 1).max(max_all >> 3).max(128);

        // Parallel 24-bin CW Skimmer (8 ms envelope, 2-block boxcar, key-down peak-lock, independent 7.5..54 WPM per bin)
        for i in 1..23usize {
            let is_peak = mags[i] >= mags[i - 1] && mags[i] >= mags[i + 1];
            let b = &mut self.skim[i];
            let m = (mags[i].saturating_add(b.prev_m)) >> 1;
            b.prev_m = mags[i];
            if m > b.sig_ema {
                b.sig_ema = ((b.sig_ema as u64 * 3 + m as u64) >> 2) as u32;
            } else {
                b.sig_ema = ((b.sig_ema as u64 * 63 + m as u64) >> 6) as u32;
            }
            let on_thr = (b.sig_ema >> 1).max(floor);
            let off_thr = (on_thr * 3) >> 2;
            // Key-down peak-lock hysteresis: once key-down, stay locked until below off_thr
            let next_on = if b.tone_on { m >= off_thr } else { is_peak && mags[i] >= on_thr && m >= on_thr };

            if next_on == b.tone_on {
                b.run_ms = b.run_ms.saturating_add(8);
                if !b.tone_on {
                    let dit = b.dit_ms as u16;
                    let char_gap = dit.saturating_mul(2) + (dit >> 2);
                    let word_gap = dit.saturating_mul(5);
                    if b.pat > 1 && b.run_ms >= char_gap {
                        if let Some(ch) = urtcw::decode_pattern(urtcw::Pattern(b.pat)) {
                            on_skim(i as u8, ch);
                            b.space_sent = false;
                        }
                        b.pat = urtcw::Pattern::EMPTY.0;
                    }
                    if !b.space_sent && b.run_ms >= word_gap {
                        on_skim(i as u8, b' ');
                        b.space_sent = true;
                    }
                    // After 4 s quiet in this bin, reset speed bounds for the next station
                    if b.run_ms >= 4000 && (b.min_on != 0 || b.max_on != 0) {
                        b.min_on = 0;
                        b.max_on = 0;
                    }
                }
            } else {
                if b.tone_on {
                    let dur = b.run_ms;
                    if (24..=480).contains(&dur) {
                        // Update per-bin (min_on, max_on) speed bounds without slow/fast lock-out
                        if b.min_on == 0 {
                            b.min_on = dur.clamp(22, 480);
                            b.max_on = dur.clamp(22, 480);
                        } else {
                            if dur < b.min_on {
                                b.min_on = dur.max(22);
                            } else {
                                b.min_on = (b.min_on + ((dur - b.min_on) >> 4)).min(160);
                            }
                            if dur > b.max_on {
                                b.max_on = dur.min(480);
                            } else {
                                b.max_on = b.max_on.saturating_sub((b.max_on - dur) >> 4);
                            }
                        }
                        let (split, is_dah) = if b.max_on >= (b.min_on * 9) >> 2 {
                            // Both dits and dahs observed: exact midpoint between min_on and max_on
                            let s = (b.min_on + b.max_on) >> 1;
                            (s, dur >= s)
                        } else {
                            let s = (b.dit_ms as u16).saturating_mul(2);
                            (s, dur >= s)
                        };
                        let _ = split;
                        let obs_dit = if b.max_on >= (b.min_on * 9) >> 2 {
                            b.min_on.clamp(22, 160)
                        } else {
                            (if is_dah { dur / 3 } else { dur }).clamp(22, 160)
                        };
                        b.dit_ms = (((b.dit_ms as u16) * 3 + obs_dit) >> 2) as u8;
                        if let Some(p) = urtcw::Pattern(b.pat).push(is_dah) {
                            b.pat = p.0;
                        } else {
                            b.pat = urtcw::Pattern::EMPTY.0;
                        }
                    }
                }
                b.tone_on = next_on;
                b.run_ms = 8;
            }
        }

        self.blocks += 1;
        if self.blocks >= 12 {
            self.blocks = 0;
            // Estimate noise floor from 25th-percentile bin (6th smallest of 24).
            let mut sorted = self.peak;
            for i in 0..6 {
                let mut min_j = i;
                for j in (i + 1)..24 {
                    if sorted[j] < sorted[min_j] {
                        min_j = j;
                    }
                }
                sorted.swap(i, min_j);
            }
            let obs_floor = sorted[5].max(16);
            self.floor_ema = ((self.floor_ema as u64 * 7 + obs_floor as u64) >> 3).max(16) as u32;

            let mut packed = [0u8; 12];
            for i in 0..24 {
                // Map peak/floor ratio to 4-bit level (0..=15, ~2 dB per step above noise floor).
                let r = (self.peak[i].saturating_mul(8) / self.floor_ema.max(1)).max(1);
                let msb = 31 - r.leading_zeros();
                let frac = if msb >= 2 { (r >> (msb - 2)) & 3 } else { 0 };
                let q = (msb * 4 + frac).saturating_sub(11); // r=8 -> ~1, r=16 -> ~5, r=64 -> ~13
                let lvl = q.min(15) as u8;
                if i & 1 == 0 {
                    packed[i >> 1] = lvl << 4;
                } else {
                    packed[i >> 1] |= lvl;
                }
                self.peak[i] = 0;
            }
            self.pending = Some(packed);
        }
    }

    fn take(&mut self) -> Option<[u8; 12]> {
        self.pending.take()
    }
}

fn isqrt64(n: u64) -> u64 {
    if n == 0 {
        return 0;
    }
    let mut x = n;
    let mut y = (x + 1) >> 1;
    while y < x {
        x = y;
        y = (x + n / x) >> 1;
    }
    x
}

struct CwSlot {
    dec: CwDecoder,
    spec: CwSpectrum,
}

union DecoderInner {
    off: (),
    afsk: ManuallyDrop<Afsk>,
    dsc: ManuallyDrop<Dsc>,
    rad950: ManuallyDrop<Rad950>,
    rad950_60: ManuallyDrop<Rad950_60>,
    wwv: ManuallyDrop<WwvReceiver>,
    cw: ManuallyDrop<CwSlot>,
    sstv: ManuallyDrop<usstv::Decoder>,
    acars: ManuallyDrop<crate::acarsrx::Demod>,
}

/// Shared decoder slot: holds one active decoder at a time inside a single union,
/// initialized in-place by [`Decoder::switch`] so `dsp::task` never allocates a giant temporary on the stack.
pub struct Decoder {
    kind: DecoderKind,
    inner: DecoderInner,
}

/// A screen that takes the slot while it's open, the other decoders waiting (SSTV-1, ACARS-11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    None,
    Sstv,
    Acars,
}

/// What a decoder found, handed to the event bus.
pub enum Found<'a> {
    Frame(&'a [u8]),
    /// An FX.25 block, collected but not corrected (APRS-44): too slow for the DSP task, so the APRS task
    /// corrects it ([`uafsk::Fx25Block::decode`]).
    Fx25(&'a uafsk::Fx25Block),
    /// A frame heard but not decoded (APRS-56): its FCS failed on every slicer.
    Miss(&'a uafsk::Miss),
    Call(&'a udsc::Call<'a>),
    Wwv(WwvStatus),
    Cw { ch: Option<u8>, meter: CwMeter },
    CwSkim { bin: u8, ch: u8 },
    /// SSTV-2: a picture started (its VIS code), a line of it, or its end (whole or not).
    SstvStart(u8),
    SstvLine(u16, &'a [u16; usstv::mode::WIDTH]),
    SstvEnd(bool),
    /// ACARS-11: a frame's bytes after SOH, up to its CRC.
    Acars(&'a [u8]),
}

/// The SSTV decoder's lines, to the slot's caller.
struct SstvOut<'f, F: FnMut(Found)>(&'f mut F);

impl<F: FnMut(Found)> usstv::Sink for SstvOut<'_, F> {
    fn start(&mut self, mode: &'static usstv::Mode) {
        (self.0)(Found::SstvStart(mode.vis));
    }
    fn line(&mut self, y: u16, px: &[u16; usstv::mode::WIDTH]) {
        (self.0)(Found::SstvLine(y, px));
    }
    fn end(&mut self, complete: bool) {
        (self.0)(Found::SstvEnd(complete));
    }
}

impl Decoder {
    pub const fn off() -> Self {
        Self { kind: DecoderKind::Off, inner: DecoderInner { off: () } }
    }

    pub fn afsk() -> Self {
        let mut d = Self::off();
        d.switch(DecoderKind::Afsk);
        d
    }

    pub fn dsc() -> Self {
        let mut d = Self::off();
        d.switch(DecoderKind::Dsc);
        d
    }

    pub fn rad950() -> Self {
        let mut d = Self::off();
        d.switch(DecoderKind::Rad950);
        d
    }

    #[inline(never)]
    unsafe fn init_afsk(dst: *mut ManuallyDrop<Afsk>) {
        dst.write(ManuallyDrop::new(Afsk::new(uafsk::fsk::Config::new(RATE_HZ))));
    }

    #[inline(never)]
    unsafe fn init_dsc(dst: *mut ManuallyDrop<Dsc>) {
        dst.write(ManuallyDrop::new(Dsc::new(uafsk::fsk::Config::new(RATE_HZ))));
    }

    #[inline(never)]
    unsafe fn init_sstv(dst: *mut ManuallyDrop<usstv::Decoder>) {
        dst.write(ManuallyDrop::new(usstv::Decoder::new(RATE_HZ)));
    }

    #[inline(never)]
    unsafe fn init_acars(dst: *mut ManuallyDrop<crate::acarsrx::Demod>) {
        dst.write(ManuallyDrop::new(crate::acarsrx::Demod::new(RATE_HZ)));
    }

    /// Switch the active decoder in-place without constructing a `Decoder`-sized temporary on the stack.
    #[inline(never)]
    pub fn switch(&mut self, kind: DecoderKind) {
        self.kind = DecoderKind::Off;
        match kind {
            DecoderKind::Off => {}
            DecoderKind::Afsk => {
                unsafe {
                    Self::init_afsk(core::ptr::addr_of_mut!(self.inner.afsk));
                }
                self.kind = DecoderKind::Afsk;
            }
            DecoderKind::Dsc => {
                unsafe {
                    Self::init_dsc(core::ptr::addr_of_mut!(self.inner.dsc));
                }
                self.kind = DecoderKind::Dsc;
            }
            DecoderKind::Rad950 => {
                unsafe {
                    Rad950::init_in_place(core::ptr::addr_of_mut!(self.inner.rad950) as *mut Rad950);
                }
                self.kind = DecoderKind::Rad950;
            }
            DecoderKind::Rad950_60 => {
                unsafe {
                    Rad950_60::init_in_place(core::ptr::addr_of_mut!(self.inner.rad950_60) as *mut Rad950_60);
                }
                self.kind = DecoderKind::Rad950_60;
            }
            DecoderKind::Wwv => {
                unsafe {
                    core::ptr::addr_of_mut!(self.inner.wwv).write(ManuallyDrop::new(WwvReceiver::new()));
                }
                self.kind = DecoderKind::Wwv;
            }
            DecoderKind::Cw => {
                unsafe {
                    core::ptr::addr_of_mut!(self.inner.cw).write(ManuallyDrop::new(CwSlot {
                        dec: CwDecoder::new(700),
                        spec: CwSpectrum::new(),
                    }));
                }
                self.kind = DecoderKind::Cw;
            }
            DecoderKind::Sstv => {
                unsafe {
                    Self::init_sstv(core::ptr::addr_of_mut!(self.inner.sstv));
                }
                self.kind = DecoderKind::Sstv;
            }
            DecoderKind::Acars => {
                unsafe {
                    Self::init_acars(core::ptr::addr_of_mut!(self.inner.acars));
                }
                self.kind = DecoderKind::Acars;
            }
        }
    }

    /// Diagnostic snapshot of the active RAD950 receiver: `(symbols, active_tracks, acquired)`.
    pub fn rad950_diag(&self) -> (u16, u8, bool) {
        if self.kind == DecoderKind::Rad950 {
            let d = unsafe { &*self.inner.rad950 };
            d.diag()
        } else if self.kind == DecoderKind::Rad950_60 {
            let d = unsafe { &*self.inner.rad950_60 };
            let (syms, sub) = d.diag();
            (syms, sub, false)
        } else {
            (0, 0, false)
        }
    }

    /// Take the latest 24-bin packed 4-bit panafall column (RAD950 200 ms or RTCW CW 100 ms cadence).
    pub fn rad950_take_wf(&mut self) -> Option<[u8; 12]> {
        if self.kind == DecoderKind::Rad950 {
            let d = unsafe { &mut *self.inner.rad950 };
            d.take_wf_col()
        } else if self.kind == DecoderKind::Rad950_60 {
            let d = unsafe { &mut *self.inner.rad950_60 };
            d.take_waterfall_col()
        } else if self.kind == DecoderKind::Cw {
            let d = unsafe { &mut *self.inner.cw };
            d.spec.take()
        } else {
            None
        }
    }

    /// Finish the current RAD950 slot (or 60 s minute), write decoded frames to `out`, optionally export the best
    /// failed-CRC soft candidate for Cooperative RX, and reset for the next slot.
    #[inline(never)]
    pub fn rad950_finish_with_soft(
        &mut self,
        out: &mut [urad950::Decoded; urad950::MAX_DECODED],
        soft: Option<&mut Option<urad950::SoftCandidate>>,
    ) -> usize {
        self.rad950_finish_with_stats(out, soft).0
    }

    pub fn rad950_finish_with_stats(
        &mut self,
        out: &mut [urad950::Decoded; urad950::MAX_DECODED],
        soft: Option<&mut Option<urad950::SoftCandidate>>,
    ) -> (usize, Option<urad950::FinishStats>) {
        if self.kind == DecoderKind::Rad950 {
            let d = unsafe { &mut *self.inner.rad950 };
            let n = d.finish_slot_with_soft(out, soft);
            d.reset();
            (n, None)
        } else if self.kind == DecoderKind::Rad950_60 {
            let d = unsafe { &mut *self.inner.rad950_60 };
            let stats = d.finish_minute_with_stats(out);
            d.reset();
            (stats.total_decoded as usize, Some(stats))
        } else {
            (0, None)
        }
    }

    /// Reset the RAD950 receiver for a fresh RX slot/minute without running LDPC decode (used after a TX slot).
    pub fn rad950_reset(&mut self) {
        if self.kind == DecoderKind::Rad950 {
            unsafe { (*self.inner.rad950).reset() };
        } else if self.kind == DecoderKind::Rad950_60 {
            unsafe { (*self.inner.rad950_60).reset() };
        }
    }

    /// Advance `RAD950-60` to the next 10-second sub-burst inside the active 60 s RX minute.
    pub fn rad950_start_subslot(&mut self) {
        if self.kind == DecoderKind::Rad950_60 {
            unsafe { (*self.inner.rad950_60).start_subslot() };
        }
    }

    /// Finish the current 10 s RAD950 UTC slot, write decoded frames to `out`, and reset for the next slot.
    #[inline(never)]
    pub fn rad950_finish(&mut self, out: &mut [urad950::Decoded; urad950::MAX_DECODED]) -> usize {
        self.rad950_finish_with_soft(out, None)
    }

    pub fn sstv() -> Self {
        let mut d = Self::off();
        d.switch(DecoderKind::Sstv);
        d
    }

    /// Which screen has the slot now.
    pub fn claim(&self) -> Claim {
        match self.kind {
            DecoderKind::Sstv => Claim::Sstv,
            DecoderKind::Acars => Claim::Acars,
            _ => Claim::None,
        }
    }

    /// Puts a new decoder in the slot: SSTV's or ACARS's while its screen has it (SSTV-1, ACARS-11), else `kind`.
    #[inline(never)]
    pub fn set(&mut self, claim: Claim, kind: crate::msg::DecoderKind) {
        let target = match claim {
            Claim::Sstv => DecoderKind::Sstv,
            Claim::Acars => DecoderKind::Acars,
            Claim::None => kind,
        };
        self.switch(target);
    }

    /// SSTV-2.5: a mode started by hand (its VIS code; 0 stops the picture being received).
    pub fn sstv_force(&mut self, vis: u8, mut found: impl FnMut(Found)) {
        if self.kind == DecoderKind::Sstv {
            let d = unsafe { &mut *self.inner.sstv };
            let mut out = SstvOut(&mut found);
            match usstv::Mode::by_vis(vis) {
                Some(m) => d.force(m, &mut out),
                None => d.stop(&mut out),
            }
        }
    }

    /// The AFSK demodulator's carrier detect: 1200-baud data heard now (APRS-56.4); false for the others.
    pub fn busy(&self) -> bool {
        self.kind == DecoderKind::Afsk && unsafe { (*self.inner.afsk).busy() }
    }

    /// One block of audio. Each decoder in a frame of its own (ferrite#73).
    #[inline]
    pub fn push(&mut self, block: &[i16], mut found: impl FnMut(Found)) {
        match self.kind {
            DecoderKind::Off => {}
            DecoderKind::Afsk => push_afsk(unsafe { &mut *self.inner.afsk }, block, &mut found),
            DecoderKind::Dsc => push_dsc(unsafe { &mut *self.inner.dsc }, block, &mut found),
            DecoderKind::Rad950 => unsafe { (*self.inner.rad950).push_samples(block) },
            DecoderKind::Rad950_60 => unsafe { (*self.inner.rad950_60).push_samples(block) },
            DecoderKind::Wwv => {
                let d = unsafe { &mut *self.inner.wwv };
                if let Some(st) = d.feed(block) {
                    found(Found::Wwv(st));
                }
            }
            DecoderKind::Cw => push_cw(unsafe { &mut *self.inner.cw }, block, &mut found),
            DecoderKind::Sstv => push_sstv(unsafe { &mut *self.inner.sstv }, block, &mut found),
            DecoderKind::Acars => push_acars(unsafe { &mut *self.inner.acars }, block, &mut found),
        }
    }
}

#[inline(never)]
fn push_cw<F: FnMut(Found)>(d: &mut CwSlot, block: &[i16], found: &mut F) {
    let mut skim_out = [(0u8, 0u8); 8];
    let mut sn = 0usize;
    d.spec.push_24k(block, |bin, ch| {
        if sn < skim_out.len() {
            skim_out[sn] = (bin, ch);
            sn += 1;
        }
    });
    let mut chars = [0u8; 8];
    let mut n = 0usize;
    d.dec.feed(block, |ch| {
        if n < chars.len() {
            chars[n] = ch;
            n += 1;
        }
    });
    let meter = d.dec.meter;
    if n == 0 {
        found(Found::Cw { ch: None, meter });
    } else {
        for &ch in &chars[..n] {
            found(Found::Cw { ch: Some(ch), meter });
        }
    }
    for &(bin, ch) in &skim_out[..sn] {
        found(Found::CwSkim { bin, ch });
    }
}

#[inline(never)]
fn push_afsk<F: FnMut(Found)>(d: &mut Afsk, block: &[i16], found: &mut F) {
    block.iter().for_each(|&x| d.push(x, |f| found(Found::Frame(f))));
    // The demodulator's one block buffer: handed over (the DSP task copies it into APRS_RX's slot, which a plain
    // frame's size already sets), then freed for the next tag.
    if let Some(b) = d.pending_fx25() {
        found(Found::Fx25(b));
        d.release_fx25();
    }
    if let Some(m) = d.take_miss() {
        found(Found::Miss(&m)); // a miss's window (32 bits) is longer than a block: one at most
    }
}

#[inline(never)]
fn push_dsc<F: FnMut(Found)>(d: &mut Dsc, block: &[i16], found: &mut F) {
    block.iter().for_each(|&x| d.push(x, |c| found(Found::Call(c))));
}

#[inline(never)]
fn push_sstv<F: FnMut(Found)>(d: &mut usstv::Decoder, block: &[i16], found: &mut F) {
    d.feed(block, &mut SstvOut(found));
}

#[inline(never)]
fn push_acars<F: FnMut(Found)>(d: &mut crate::acarsrx::Demod, block: &[i16], found: &mut F) {
    d.feed(block, |f| found(Found::Acars(f)));
}

const _: () = assert!(core::mem::size_of::<Decoder>() <= BUDGET);

/// A pager message's characters kept: the event log's text field holds 64.
pub const PAGE_TEXT: usize = 64;
/// The largest capcode: POCSAG addresses are 21 bits.
pub const CAPCODE_MAX: u32 = (1 << 21) - 1;

/// A decoded page, small enough to cross from the DSP task to the UI task (DEC-4, DEC-7): 72 bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    /// The 21-bit address (capcode).
    pub capcode: u32,
    pub baud: u16,
    /// Function bits, 0-3.
    pub function: u8,
    /// Read as numeric characters (else 7-bit text).
    pub numeric: bool,
    pub len: u8,
    pub text: [u8; PAGE_TEXT],
}

impl Page {
    /// A message's text, read the way it most likely is (DEC-4.1): as 7-bit characters when nine in ten of them are
    /// printable (the padding senders end with, NUL, ETX and EOT, left out), else as numeric digits. Function 0 is
    /// numeric by convention, so there a clean digit reading (digits, space, '-' and '.' only) still wins; but many
    /// networks send text on function 0 too (fire and CAD pages, the sigid test pages), and going by the function
    /// bits alone showed those as digits and U, [ and ]. A tone-only page has no text.
    pub fn from(m: &upocsag::Message) -> Page {
        let mut p = Page { capcode: m.address, baud: m.baud, function: m.function, numeric: false, len: 0, text: [0; PAGE_TEXT] };
        let (mut n, mut ok, mut pad) = (0usize, 0usize, 0usize);
        for c in m.alpha() {
            n += 1;
            let printable = (0x20..0x7F).contains(&c);
            ok += printable as usize;
            pad = if matches!(c, 0 | 3 | 4) { pad + 1 } else { 0 };
        }
        let n = n - pad.min(n); // the trailing padding isn't the message
        let digits = m.numeric().filter(|&c| c != b' ').all(|c| c.is_ascii_digit() || c == b'-' || c == b'.');
        let text = n > 0 && ok * 10 >= n * 9;
        let mut put = |c: u8| {
            if (p.len as usize) < PAGE_TEXT {
                p.text[p.len as usize] = c;
                p.len += 1;
            }
        };
        // function 0 is numeric by convention: text only when the digits aren't clean; the others text first
        if text && (m.function != 0 || !digits) {
            m.alpha().filter(|c| (0x20..0x7F).contains(c)).for_each(&mut put);
        } else {
            p.numeric = true;
            m.numeric().for_each(&mut put);
        }
        while p.len > 0 && p.text[p.len as usize - 1] == b' ' {
            p.len -= 1; // numeric pages end padded with spaces
        }
        p
    }

    pub fn text(&self) -> &[u8] {
        &self.text[..self.len as usize]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page through the codec and back, as both kinds.
    #[test]
    fn page_text() {
        extern crate std;
        use std::vec::Vec;
        for (function, content, want, numeric) in [
            (3, upocsag::encode::Content::Alpha(b"STN 4 RESPOND HWY 417"), &b"STN 4 RESPOND HWY 417"[..], false),
            (0, upocsag::encode::Content::Numeric(b"5551234"), &b"5551234"[..], true),
            (0, upocsag::encode::Content::Numeric(b"0151-234.56"), &b"0151-234.56"[..], true),
            // DEC-4.1: text on function 0, as fire and CAD networks send it
            (0, upocsag::encode::Content::Alpha(b"STN 4 RESPOND HWY 417"), &b"STN 4 RESPOND HWY 417"[..], false),
            (0, upocsag::encode::Content::Alpha(b"THE QUICK BROWN FOX\x04\0\0"), &b"THE QUICK BROWN FOX"[..], false),
            // a short text page on function 3 stays text even where its digit reading would be clean
            (3, upocsag::encode::Content::Alpha(b"OK"), &b"OK"[..], false),
        ] {
            let mut words = Vec::new();
            upocsag::encode::encode(1_234_567, function, content, |w| words.push(w));
            let mut d: upocsag::decode::Decoder = upocsag::decode::Decoder::new();
            d.baud = 1200;
            let mut got = None;
            for w in words {
                if w == upocsag::SYNC {
                    d.sync(); // a batch starts
                } else {
                    d.word(w, |m| got = Some(Page::from(m)));
                }
            }
            d.end(|m| got = got.or(Some(Page::from(m))));
            let p = got.expect("decoded");
            assert_eq!((p.capcode, p.function, p.baud, p.numeric), (1_234_567, function, 1200, numeric));
            assert_eq!(p.text(), want);
        }
    }

    /// DEC-4.1: the recordings' text pages sent on function 0 (the sigid test page, a CAD fire page) show as text,
    /// as multimon-ng's alpha reading has them, through the same path the radio takes (upocsag's receiver, then
    /// [`Page::from`]). A missing recording is skipped.
    #[test]
    fn recorded_function_0_text_pages_read_as_text() {
        extern crate std;
        use std::vec::Vec;
        for (name, want) in [("sigid_1200", &b"THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG 1234567890"[..]), ("sigid_1200_variant", b"FROM: sducad@fire.ca.gov")] {
            let Some(path) = ferrite_fuzzkit::testdata_file(&std::format!("pocsag/{name}.9600.wav")) else { continue };
            let (samples, rate) = ferrite_fuzzkit::read_wav(&path).expect("a wav");
            let mut rx: upocsag::Receiver = upocsag::Receiver::new(rate);
            let mut pages = Vec::new();
            for x in samples {
                rx.push(x, |m| pages.push(Page::from(m)));
            }
            rx.flush(|m| pages.push(Page::from(m)));
            let p = pages.iter().find(|p| p.function == 0 && p.len > 0).unwrap_or_else(|| panic!("{name}: a function 0 page"));
            assert!(!p.numeric && p.text().starts_with(want), "{name}: {:?}", std::string::String::from_utf8_lossy(p.text()));
        }
    }

    #[test]
    fn slot_size() {
        let n = core::mem::size_of::<Decoder>();
        std::println!("decoder slot: {n} B");
        assert!(n <= BUDGET);
    }

    /// The other slots: Off takes audio and does nothing; DSC and AFSK decode nothing from silence.
    #[test]
    fn other_slots_on_silence() {
        let mut hits = 0;
        for mut d in [Decoder::off(), Decoder::dsc(), Decoder::afsk()] {
            d.push(&[0; 2400], |_| hits += 1);
        }
        assert_eq!(hits, 0);
    }

    /// DEC-4: a text page longer than the event log's field keeps its first [`PAGE_TEXT`] characters.
    #[test]
    fn long_page_cut_to_the_field() {
        extern crate std;
        use std::vec::Vec;
        let text: Vec<u8> = (0..90u8).map(|i| b'A' + i % 26).collect();
        let mut words = Vec::new();
        upocsag::encode::encode(42, 3, upocsag::encode::Content::Alpha(&text), |w| words.push(w));
        let mut d: upocsag::decode::Decoder = upocsag::decode::Decoder::new();
        d.baud = 1200;
        let mut got = None;
        for w in words {
            if w == upocsag::SYNC {
                d.sync();
            } else {
                d.word(w, |m| got = Some(Page::from(m)));
            }
        }
        d.end(|m| got = got.or(Some(Page::from(m))));
        let p = got.expect("decoded");
        assert!(!p.numeric);
        assert_eq!(p.text(), &text[..PAGE_TEXT]);
    }

    #[test]
    fn cw_skimmer_decodes_two_simultaneous_stations() {
        extern crate std;
        use std::vec::Vec;
        // Two simultaneous stations at VERY different speeds: 12 WPM (slow) + 36 WPM (contest fast)!
        let mut k1 = urtcw::IambicKeyer::new(urtcw::KeyerConfig { wpm: 12, ..Default::default() });
        let mut k2 = urtcw::IambicKeyer::new(urtcw::KeyerConfig { wpm: 36, ..Default::default() });
        k1.send_text(b"CQ CQ");
        k2.send_text(b"TEST TEST");

        let mut d = Decoder::off();
        d.switch(DecoderKind::Cw);

        let mut bins: [Vec<u8>; 24] = core::array::from_fn(|_| Vec::new());
        let mut p1 = 0.0f32;
        let mut p2 = 0.0f32;
        let dp1 = 2.0 * core::f32::consts::PI * 687.5 / 24_000.0; // bin 5 center
        let dp2 = 2.0 * core::f32::consts::PI * 1562.5 / 24_000.0; // bin 12 center
        let mut buf = [0i16; 24]; // 1 ms @ 24 kHz

        for _ in 0..8000 {
            let o1 = k1.tick(1, urtcw::PaddleInput::default());
            let o2 = k2.tick(1, urtcw::PaddleInput::default());
            for s in &mut buf {
                let mut v = 0.0f32;
                if o1.rf_key_down {
                    v += 8000.0 * p1.sin();
                }
                if o2.rf_key_down {
                    v += 8000.0 * p2.sin();
                }
                p1 += dp1;
                p2 += dp2;
                *s = v.clamp(-32767.0, 32767.0) as i16;
            }
            d.push(&buf, |f| {
                if let Found::CwSkim { bin, ch } = f {
                    if ch != b' ' {
                        bins[bin as usize].push(ch);
                    }
                }
            });
        }
        let s5 = core::str::from_utf8(&bins[5]).unwrap();
        let s12 = core::str::from_utf8(&bins[12]).unwrap();
        assert!(s5.ends_with("CQ"), "bin 5 (12 WPM) should lock and decode CQ, got {s5:?}");
        assert!(s12.ends_with("TEST"), "bin 12 (36 WPM) should lock and decode TEST, got {s12:?}");
        // Neighboring bins should stay silent thanks to local-peak suppression
        assert!(bins[4].is_empty() && bins[6].is_empty());
        assert!(bins[11].is_empty() && bins[13].is_empty());
    }
}
