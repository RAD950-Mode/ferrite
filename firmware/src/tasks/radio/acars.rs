//! VHF ACARS receive mode: tunes BK4829 chip 0 in AM on the selected airband frequency (`131.550 MHz`
//! default) with `AfOut::Normal` open to `EARO` -> `ADC1` PA2 so the DSP task's `uacars` 2400 bps MSK
//! decoder runs continuously regardless of squelch. Speaker output is muted unless `monitor` is enabled.

use super::*;

/// Dedicated `Radio::tuned` slot index for VHF ACARS (after `sat::SAT_TUNED = 6`).
pub(super) const ACARS_TUNED: u8 = 7;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct AcarsRun {
    pub freq: Freq10,
    pub monitor: bool,
}

impl Radio {
    /// Enter, retune, update monitor, or leave VHF ACARS AM receive mode.
    pub(super) async fn acars_rx(&mut self, freq: Freq10, flags: u8) {
        let on = (flags & 1) != 0;
        let monitor = (flags & 2) != 0;
        if !on || freq == 0 {
            if self.acars.take().is_some() {
                if self.has(0) {
                    self.chip(0).af_out(AfOut::Mute);
                }
                self.tuned = [None; 2];
                self.live.mode = ModeLive::Off;
                speaker(false);
                let a = self.slots[self.active as usize].freq;
                self.select_rx(a, Cause::Auto).await;
                log(b"acars off", 0);
            }
            return;
        }

        let prev = self.acars;
        let retune = prev.is_none_or(|p| p.freq != freq);
        self.acars = Some(AcarsRun { freq, monitor });

        if prev.is_none() {
            let a = self.save.activity(now_ms());
            self.apply(a).await;
            // Put chip 1 to sleep so only chip 0 drives EARO.
            self.tune_chip(1, None).await;
            self.tuned[0] = None;
            log(b"acars on, khz ", freq / 100);
        }

        if retune {
            self.select_rx(freq, Cause::Auto).await;
            self.tuned[0] = None;
            self.tune_chip(0, Some((ACARS_TUNED, freq))).await;
        }

        if self.has(0) {
            let mut bk = self.chip(0);
            bk.af_gain_rx();
            bk.af_out(AfOut::Normal);
        }
        speaker(monitor);
        self.acars_poll();
    }

    /// Periodic tick while ACARS mode is active: read chip 0 RSSI and publish `ModeLive::Acars`.
    pub(super) fn acars_poll(&mut self) {
        let Some(r) = self.acars else { return };
        let rssi = if self.has(0) {
            let mut bk = self.chip(0);
            bk.af_out(AfOut::Normal);
            bk.rssi_dbm()
        } else {
            -127
        };
        speaker(r.monitor);
        self.live.mode = ModeLive::Acars {
            freq: r.freq,
            rssi,
            monitor: r.monitor,
        };
    }
}
