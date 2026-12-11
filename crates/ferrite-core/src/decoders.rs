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
use uft8::{Ft8Receiver, ToneCal};
use uwspr::WsprReceiver;
use crate::wwv::{WwvReceiver, WwvStatus};

/// Audio rate the DSP task feeds the decoders.
pub const RATE_HZ: u32 = 24_000;

/// RAM the slot may take: holds RAD950-60 dual-phase Layout B (`21,864 B`) alongside FT8/WSPR/APRS/POCSAG.
pub const BUDGET: usize = 22 * 1024;

union DecoderInner {
    off: (),
    afsk: ManuallyDrop<Afsk>,
    dsc: ManuallyDrop<Dsc>,
    rad950: ManuallyDrop<Rad950>,
    rad950_60: ManuallyDrop<Rad950_60>,
    ft8: ManuallyDrop<Ft8Receiver>,
    wspr: ManuallyDrop<WsprReceiver>,
    tone_cal: ManuallyDrop<ToneCal>,
    wwv: ManuallyDrop<WwvReceiver>,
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
    /// SSTV-2: a picture started (its VIS code), a line of it, or its end (whole or not).
    SstvStart(u8),
    SstvLine(u16, &'a [u16; usstv::mode::WIDTH]),
    SstvEnd(bool),
    /// ACARS-11: a frame's bytes after SOH, up to its CRC.
    Acars(&'a [u8]),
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
    unsafe fn init_acars(dst: *mut ManuallyDrop<crate::acarsrx::Demod>) {
        dst.write(ManuallyDrop::new(crate::acarsrx::Demod::new(RATE_HZ)));
    }

    /// Switch the active decoder in-place without constructing a `Decoder`-sized temporary on the stack.
    #[inline(never)]
    pub fn switch(&mut self, kind: DecoderKind) {
        self.kind = DecoderKind::Off;
        match kind {
            DecoderKind::Off | DecoderKind::Sstv => {}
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
            DecoderKind::Ft8 => {
                unsafe {
                    Ft8Receiver::init_in_place(core::ptr::addr_of_mut!(self.inner.ft8) as *mut Ft8Receiver);
                }
                self.kind = DecoderKind::Ft8;
            }
            DecoderKind::Wspr => {
                unsafe {
                    WsprReceiver::init_in_place(core::ptr::addr_of_mut!(self.inner.wspr) as *mut WsprReceiver);
                }
                self.kind = DecoderKind::Wspr;
            }
            DecoderKind::ToneCal => {
                unsafe {
                    ToneCal::init_in_place(core::ptr::addr_of_mut!(self.inner.tone_cal) as *mut ToneCal);
                }
                self.kind = DecoderKind::ToneCal;
            }
            DecoderKind::Wwv => {
                unsafe {
                    core::ptr::addr_of_mut!(self.inner.wwv).write(ManuallyDrop::new(WwvReceiver::new()));
                }
                self.kind = DecoderKind::Wwv;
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
        } else if self.kind == DecoderKind::Ft8 {
            let d = unsafe { &mut *self.inner.ft8 };
            d.take_wf_col()
        } else if self.kind == DecoderKind::Wspr {
            let d = unsafe { &mut *self.inner.wspr };
            d.take_wf_col()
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

    /// Finish the current 15 s FT8 slot, write decoded messages into `out`, and reset for the next slot.
    #[inline(never)]
    pub fn ft8_finish(&mut self, out: &mut [uft8::Decoded; uft8::MAX_DECODED]) -> (usize, u16) {
        if self.kind != DecoderKind::Ft8 {
            return (0, 0);
        }
        let d = unsafe { &mut *self.inner.ft8 };
        let rows = d.rows_captured();
        let n = d.finish_slot(out);
        d.reset();
        (n, rows)
    }

    /// Reset the FT8 receiver cleanly for a fresh 15 s RX slot without decoding (used after TX).
    pub fn ft8_reset(&mut self) {
        if self.kind == DecoderKind::Ft8 {
            unsafe { (*self.inner.ft8).reset() };
        }
    }

    #[inline(never)]
    pub fn wspr_finish(&mut self, out: &mut [uwspr::Decoded; uwspr::MAX_DECODED]) -> (usize, u16) {
        if self.kind != DecoderKind::Wspr {
            return (0, 0);
        }
        let d = unsafe { &mut *self.inner.wspr };
        let rows = d.rows_captured();
        let n = d.finish_slot(out);
        d.reset();
        (n, rows)
    }

    pub fn wspr_reset(&mut self) {
        if self.kind == DecoderKind::Wspr {
            unsafe { (*self.inner.wspr).reset() };
        }
    }

    /// Finish the BK4829 -> Si4732 leakage self-calibration tone measurement and reset.
    #[inline(never)]
    pub fn tone_cal_finish(&mut self) -> Option<uft8::CalResult> {
        if self.kind != DecoderKind::ToneCal {
            return None;
        }
        let d = unsafe { &mut *self.inner.tone_cal };
        let res = d.finish();
        d.reset();
        res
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

    /// SSTV-2.5: disabled on sol950 build.
    pub fn sstv_force(&mut self, _vis: u8, _found: impl FnMut(Found)) {}

    /// The AFSK demodulator's carrier detect: 1200-baud data heard now (APRS-56.4); false for the others.
    pub fn busy(&self) -> bool {
        self.kind == DecoderKind::Afsk && unsafe { (*self.inner.afsk).busy() }
    }

    /// One block of audio. Each decoder in a frame of its own (ferrite#73).
    #[inline]
    pub fn push(&mut self, block: &[i16], mut found: impl FnMut(Found)) {
        match self.kind {
            DecoderKind::Off | DecoderKind::Sstv => {}
            DecoderKind::Afsk => push_afsk(unsafe { &mut *self.inner.afsk }, block, &mut found),
            DecoderKind::Dsc => push_dsc(unsafe { &mut *self.inner.dsc }, block, &mut found),
            DecoderKind::Rad950 => unsafe { (*self.inner.rad950).push_samples(block) },
            DecoderKind::Rad950_60 => unsafe { (*self.inner.rad950_60).push_samples(block) },
            DecoderKind::Ft8 => unsafe { (*self.inner.ft8).push_samples(block) },
            DecoderKind::Wspr => unsafe { (*self.inner.wspr).push_24k(block) },
            DecoderKind::ToneCal => unsafe { (*self.inner.tone_cal).push_samples(block) },
            DecoderKind::Wwv => {
                let d = unsafe { &mut *self.inner.wwv };
                if let Some(st) = d.feed(block) {
                    found(Found::Wwv(st));
                }
            }
            DecoderKind::Acars => push_acars(unsafe { &mut *self.inner.acars }, block, &mut found),
        }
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

}
