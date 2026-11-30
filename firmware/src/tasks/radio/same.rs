//! The SAME weather-alert decode.

use super::*;

impl Radio {
    /// SAME (DEC-19, WX-4): the BK4829's own receiver on the chip of a slot tuned to a weather channel, as
    /// long as alerts are on. Each burst's FIFO words go through [`Assembler`]; the first that parses raises
    /// the alert, through the UI task ([`ALERTS`]), and the same text again within `REPEAT_S` doesn't (the
    /// header's other two bursts). The modem is set up when the owner table gives SAME the chip (TX-49.2), and
    /// again whenever its chip retunes or wakes (Battery Save keeps its cycle, WX-11) and after each burst.
    pub(super) fn same_tick(&mut self, now: u32) {
        // TERM-43: the bench's FSK modem test has the modem meanwhile; SAME sets up again after it.
        #[cfg(feature = "bench")]
        if self.fsk.is_some() {
            return self.fsk_tick();
        }
        let tuned = self.tuned;
        let wx = |n: u8| tuned[n as usize].filter(|&(s, f)| (s as usize) < SLOTS && WX.contains(&f));
        let chip = if self.same_on { (0..2u8).find(|&n| self.has(n) && wx(n).is_some()) } else { None };
        let at = chip.and_then(wx);
        (self.same.chip, self.same.at) = (chip, at);
        // TX-49.2: the chip let go of (its modem off) or claimed
        let acts = self.own_step(Use::Same, [chip == Some(0), chip == Some(1)]);
        let (Some(n), Some((slot, freq))) = (chip, at) else { return };
        match acts[n as usize] {
            Act::SetUp(_) => return radio_chip::same_arm(&mut self.chip(n)),
            Act::Keep => {}
            _ => return, // someone else has it: set up when it comes free
        }
        let flags = self.chip(n).interrupts();
        if flags & int::FSK_SYNC != 0 {
            self.same.asm.start();
        }
        if flags & (int::FSK_FIFO_FULL | int::FSK_RX_DONE) == 0 {
            return;
        }
        // Almost full is 4 words (REG_5E's default); done leaves at most the FIFO's 8.
        let words = if flags & int::FSK_RX_DONE != 0 { 8 } else { 4 };
        for _ in 0..words {
            let w = self.chip(n).fsk_read();
            match self.same.asm.push(w) {
                Step::More => continue,
                Step::Done => {
                    if let Some(header) = self.same.repeats.take(self.same.asm.text(), now / 1000) {
                        let _ = ALERTS.try_send(SameDecoded { header, slot, freq });
                    }
                    self.own.again(n, Use::Same); // listen for the next burst
                }
                Step::Bad => self.own.again(n, Use::Same),
            }
            break;
        }
        if flags & int::FSK_RX_DONE != 0 {
            self.own.again(n, Use::Same);
        }
    }
}
