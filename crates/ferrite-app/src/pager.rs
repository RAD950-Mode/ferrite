//! POCSAG pagers (manual chapter 27: DEC-4, DEC-7, DEC-18; 0 4 2): when the pager decoder is wanted, and what a
//! decoded page becomes. Shared by the firmware's UI task and the simulators.

use crate::data::{Event, Src};
use crate::App;
use ferrite_core::decoders::Page;
use ferrite_core::msg::LiveAll;
use ferrite_ui::text::Buf;
use ufmt::uwrite;

/// DEC-4.3: how many recent pages are kept to spot one sent again.
pub const SEEN: usize = 16;
/// DEC-4.3: a page the same as one shown this long ago or less is a repeat, in seconds.
pub const REPEAT_S: u16 = 600;

/// DEC-4.2: a page with nothing to read: tone only (no text), or text without a single letter or digit (blanks,
/// padding, punctuation alone).
pub fn page_empty(p: &Page) -> bool {
    !p.text().iter().any(|c| c.is_ascii_alphanumeric())
}

/// DEC-4.3: what makes two pages the same: capcode, function and text (FNV-1a), never 0 (an unused entry).
fn page_hash(p: &Page) -> u32 {
    let mut h = 0x811c_9dc5u32;
    for &b in p.capcode.to_le_bytes().iter().chain(&[p.function]).chain(p.text()) {
        h = (h ^ b as u32).wrapping_mul(0x0100_0193);
    }
    h | 1
}

impl App {
    /// The pager slot: C in Pager mode (DEC-20; PWR-24: never in Low Power Mode).
    pub fn pager_slot(&self, _live: &LiveAll) -> Option<u8> {
        self.pager_on().then_some(crate::aprs::APRS_SLOT)
    }

    /// DEC-23: the speed 0 4 2 5 sets, in baud.
    pub fn pager_baud(&self) -> u16 {
        ferrite_core::pagerrx::BAUDS[self.set.pocsag_fast as usize % 2]
    }

    /// Whether the DSP task should run the pager decoder (DEC-18: it gets the slot when APRS doesn't want it).
    pub fn pager_wanted(&self, live: &LiveAll) -> bool {
        self.pager_slot(live).is_some()
    }

    /// A page the decoder heard: through the capcode filter (0 4 2 3), past the empty pages (DEC-4.2) and the
    /// repeats (DEC-4.3), into the inbox with a toast if Popups is on (DEC-7), and the event log record to keep
    /// (INBOX-6). None when it is dropped.
    pub fn pager_hit(&mut self, p: &Page, live: &LiveAll) -> Option<Event> {
        let cap = self.set.pocsag_cap;
        if cap != 0 && p.capcode != cap {
            return None;
        }
        // DEC-4.2: a tone-only or empty page is shown only for the capcode the filter names (a pager's own alert);
        // DEC-20.1: the card counts what was hidden
        if cap == 0 && page_empty(p) || self.page_repeat(p) {
            self.pages_hidden = self.pages_hidden.saturating_add(1);
            return None;
        }
        let s = &self.set;
        let slot = self.pager_slot(live).unwrap_or(0);
        let freq = s.pocsag_freq;
        let mut head = Buf::<20>::new();
        let _ = uwrite!(head, "Pager {}", p.capcode);
        let text: &[u8] = if p.len == 0 { b"(tone only)" } else { p.text() };
        self.notify_decode(head.as_bytes(), text);
        self.pages_unread = self.pages_unread.saturating_add(1); // DEC-22: in the mail badge
        self.pages_boot = self.pages_boot.saturating_add(1); // DEC-20.1: the card's count and newest page
        self.last_page = (p.capcode, self.now);
        Some(Event { src: Src::Pocsag, ago_s: 0, freq, slot, unread: true, id: p.capcode, x: p.baud, y: p.function as u16, pos: None, name: Buf::new(), text: Buf::from(text) })
    }

    /// DEC-4.3: whether this page is one shown in the last [`REPEAT_S`] (the same capcode, function and text);
    /// if not, it is noted in place of the oldest.
    fn page_repeat(&mut self, p: &Page) -> bool {
        let (h, now) = (page_hash(p), (self.now / 1000) as u16);
        let (hs, ts) = &mut self.page_seen;
        if hs.iter().zip(ts.iter()).any(|(&x, &t)| x == h && now.wrapping_sub(t) <= REPEAT_S) {
            return true;
        }
        let old = (0..SEEN).max_by_key(|&i| if hs[i] == 0 { u16::MAX } else { now.wrapping_sub(ts[i]) }).unwrap_or(0);
        (hs[old], ts[old]) = (h, now);
        false
    }
}

#[cfg(test)]
mod tests {
    use crate::App;
    use ferrite_core::decoders::{Page, PAGE_TEXT};
    use ferrite_core::msg::LiveAll;

    struct Harness {
        app: App,
    }

    fn page(capcode: u32, text: &[u8]) -> Page {
        let mut p = Page { capcode, baud: 1200, function: 3, numeric: false, len: text.len() as u8, text: [0; PAGE_TEXT] };
        p.text[..text.len()].copy_from_slice(text);
        p
    }

    /// DEC-20: Decode (0 4 2 2) is Pager mode: slot C on the pager frequency, the decoder there; off puts back
    /// the APRS mode it replaced; none in Low Power Mode.
    #[test]
    fn pager_mode_holds_c() {
        let mut t = Harness { app: App::new(crate::tests::set(), crate::tests::alert()) };
        let live = LiveAll::default();
        assert!(!t.app.pager_wanted(&live), "POCSAG off by default");
        t.app.set_aprs_select(2); // APRS mode On
        t.app.set_pager(true);
        assert_eq!(t.app.aprs_holder(), Some(crate::aprs::Holder::Pager));
        assert_eq!(t.app.set.aprs_select(), 4, "0 5 3 says Pager");
        assert!(!t.app.set.aprs_mode && !t.app.aprs_on(), "APRS off meanwhile");
        assert_eq!(t.app.pager_slot(&live), Some(crate::aprs::APRS_SLOT));
        assert_eq!(t.app.tuned_freq(crate::aprs::APRS_SLOT), 43_998_750, "C on 0 4 2's frequency");
        let x = t.app.toast.expect("a toast");
        assert_eq!((x.head.as_bytes(), x.body.as_bytes()), (&b"Pager on"[..], &b"C on 439.987, APRS off"[..]));
        t.app.set_pager(false);
        assert_eq!(t.app.aprs_holder(), Some(crate::aprs::Holder::Mode), "APRS mode back");
        assert!(!t.app.pager_wanted(&live));
    }

    #[test]
    fn capcode_filter_and_the_record() {
        let mut t = Harness { app: App::new(crate::tests::set(), crate::tests::alert()) };
        t.app.set.pocsag_on = true;
        let mut live = LiveAll::default();
        live.slots[2].freq = 43_998_750;
        let before = (t.app.badge(), t.app.log_unread);
        let e = t.app.pager_hit(&page(1_234_567, b"MEETING MOVED TO 1930"), &live).expect("logged");
        assert_eq!((e.id, e.x, e.y, e.slot, e.freq), (1_234_567, 1200, 3, 2, 43_998_750));
        assert_eq!(e.text.as_bytes(), b"MEETING MOVED TO 1930");
        assert_eq!((t.app.badge(), t.app.log_unread), (before.0 + 1, before.1 + 1), "DEC-22: in the mail badge and the log's count");
        t.app.set.pocsag_cap = 42;
        assert!(t.app.pager_hit(&page(1_234_567, b"NOT FOR US"), &live).is_none(), "filtered");
        assert!(t.app.pager_hit(&page(42, b""), &live).is_some_and(|e| e.text.as_bytes() == b"(tone only)"));
    }

    /// DEC-4.2: tone-only pages, and pages without a letter or digit, are dropped (no toast, no record, counted as
    /// hidden), except for the capcode the filter names; any page with a letter or digit stays.
    #[test]
    fn dec_4_2_tone_only_and_empty_pages_hidden() {
        let mut t = Harness { app: App::new(crate::tests::set(), crate::tests::alert()) };
        t.app.set.pocsag_on = true;
        let live = LiveAll::default();
        let badge = t.app.badge();
        for text in [&b""[..], b"   ", b"|%", b"-- ."] {
            assert!(t.app.pager_hit(&page(460_292, text), &live).is_none(), "{text:?} hidden");
        }
        assert!(t.app.toast.is_none() && t.app.badge() == badge && t.app.pages_boot == 0, "nothing counted");
        assert_eq!(t.app.pages_hidden, 4, "DEC-20.1: counted as hidden");
        for text in [&b"|u"[..], b"O%", b"---- 911 ----"] {
            assert!(t.app.pager_hit(&page(460_293, text), &live).is_some(), "{text:?} has a letter or digit: shown");
        }
        assert!(t.app.pager_hit(&page(873_253, b"OK"), &live).is_some(), "a short page stays");
        assert!(t.app.pager_hit(&page(873_254, b"5"), &live).is_some(), "a one-digit page stays");
        assert!(t.app.pager_hit(&page(873_255, b"555-1234"), &live).is_some(), "a phone number stays");
        assert!(t.app.pager_hit(&page(873_256, b"OK!"), &live).is_some());
        t.app.set.pocsag_cap = 460_292;
        assert!(t.app.pager_hit(&page(460_292, b""), &live).is_some_and(|e| e.text.as_bytes() == b"(tone only)"), "the filter's capcode shows its tones");
    }

    /// DEC-4.3: the same page (capcode, function, text) again within 10 minutes is dropped, even with 15 other
    /// pages between; from another capcode, with other text, or after 10 minutes it shows.
    #[test]
    fn dec_4_3_repeats_hidden() {
        let mut t = Harness { app: App::new(crate::tests::set(), crate::tests::alert()) };
        t.app.set.pocsag_on = true;
        let live = LiveAll::default();
        t.app.now = 5_000;
        assert!(t.app.pager_hit(&page(1_920_424, b"CASE 0255"), &live).is_some());
        t.app.now = 35_000;
        assert!(t.app.pager_hit(&page(1_920_424, b"CASE 0255"), &live).is_none(), "repeat hidden");
        assert!(t.app.pager_hit(&page(1_920_383, b"CASE 0255"), &live).is_some(), "another capcode: a group page");
        assert!(t.app.pager_hit(&page(1_920_424, b"CASE 0256"), &live).is_some(), "other text");
        for k in 0..13 {
            assert!(t.app.pager_hit(&page(2_000 + k, b"OTHER"), &live).is_some());
        }
        t.app.now = 580_000;
        assert!(t.app.pager_hit(&page(1_920_424, b"CASE 0255"), &live).is_none(), "15 pages later, 9 min 35 s on: still a repeat");
        assert_eq!(t.app.pages_hidden, 2);
        t.app.now = 606_000;
        assert!(t.app.pager_hit(&page(1_920_424, b"CASE 0255"), &live).is_some(), "past 10 minutes it shows again");
        assert_eq!(t.app.pages_boot, 17);
    }

    /// DEC-7: with Popups (0 4 4) off a page still counts in the log's unread and is logged, but shows no toast.
    #[test]
    fn popups_off_logs_without_a_toast() {
        let mut t = Harness { app: App::new(crate::tests::set(), crate::tests::alert()) };
        t.app.set.pocsag_on = true;
        t.app.set.popups = false;
        let mut live = LiveAll::default();
        live.slots[0].freq = 43_998_750;
        let before = (t.app.badge(), t.app.log_unread);
        assert!(t.app.pager_hit(&page(7, b"QUIET"), &live).is_some(), "still logged");
        assert_eq!((t.app.badge(), t.app.log_unread), (before.0 + 1, before.1 + 1), "DEC-22: in the mail badge and the log's count");
        assert!(t.app.toast.is_none(), "no toast with Popups off");
        t.app.set.popups = true;
        t.app.pager_hit(&page(7, b"LOUD"), &live);
        assert!(t.app.toast.is_some(), "a toast with Popups on");
    }
}
