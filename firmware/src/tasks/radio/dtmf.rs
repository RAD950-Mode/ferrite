//! DTMF heard (DEC-6): the BK4829's own detector on each chip that receives for a slot.

use super::*;

impl Radio {
    /// DEC-6: the detector on every chip that receives for a slot, while 0 4 3 is on, and its digits into the slot's
    /// string ([`ferrite_core::dtmfrx::Track`]), published for the card. Set up on the chips the owner table gives it
    /// (TX-49.2, decision 492): again whenever the chip retunes or wakes, and after a transmission or the bench's
    /// test had the chip. Never on the chip SAME listens with: that chip's interrupt flags are SAME's to read
    /// (DEC-19); on the others they are read here alone. A digit counts only with that chip's squelch open this tick
    /// (`sq`, DEC-6.2): the detector finds digits in noise. Off on every chip while the APRS slot is held (DEC-6.3):
    /// the packet tones are its, not DTMF's.
    pub(super) fn dtmf_tick(&mut self, now: u32, sq: &[bool; 2]) {
        if !self.live.tx.keyed {
            let home = [0u8, 1].map(|n| self.has(n) && self.tuned[n as usize].is_some_and(|(s, _)| (s as usize) < SLOTS));
            // the bench's FSK test (TERM-43) takes its chip on the table: DTMF detection waits there meanwhile
            let want = ferrite_core::chipown::dtmf_want(self.dtmf_on, self.aprs_slots != 0, home, self.same.chip);
            let acts = self.own_step(Use::Dtmf, want);
            for n in 0..2u8 {
                match acts[n as usize] {
                    Act::SetUp(_) => self.chip(n).dtmf_rx(true),
                    Act::Keep => {}
                    _ => continue,
                }
                let Some((s, _)) = self.tuned[n as usize] else { continue };
                let mut bk = self.chip(n);
                if bk.interrupts() & int::DTMF != 0 && sq[n as usize] {
                    let code = bk.dtmf_index();
                    self.dtmf[s as usize].digit(code, now);
                }
            }
        }
        for s in 0..SLOTS {
            let carrier = self.live.slots[s].carrier; // SQL-13.1
            self.dtmf[s].tick(now, carrier);
            self.live.slots[s].dtmf = self.dtmf[s].heard;
        }
    }
}
