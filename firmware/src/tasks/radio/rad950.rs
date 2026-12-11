//! RAD950 10 m weak-signal mode: SI4732 USB receive (`AVC ON`, 3.0 kHz filter, `SI_VOLUME = 56`, signed
//! `rx_corr_hz` BFO trim) and, in the `tx` build, BK4829 direct-PLL-stepped 4-FSK transmit (`REG_38/39` +
//! `REG_30` VCO toggle timed by TMR5).

use super::*;

/// RAD950's own index in `Radio::tuned` / `tx.slot` (distinct from `HF_SLOT = 3` and `SAT_SLOT = 4`).
#[cfg(feature = "tx")]
pub(super) const RAD950_SLOT: u8 = 5;

/// SI4732 front-end LNA gain offset (same as `hf.rs`).
const SI_FRONT_DB: i16 = 20;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Rad950Run {
    pub dial: Freq10,
    pub rx_corr_hz: i16,
    pub rx_ready: bool,
    pub tx_active: bool,
    pub spk_monitor: bool,
    /// True during `RAD950-60` inter-sub-burst gaps (`:09..:10`..`:39..:40`) while keeping the band relay on `Rx::Bk`.
    pub path_held_bk: bool,
    pub tx_end_ms: u32,
}

impl Radio {
    /// Enter, retune, or exit RAD950 mode on the SI4732 USB receiver.
    pub(super) async fn rad950_rx(&mut self, dial: Freq10, rx_corr_hz: i16, on: bool) {
        self.seek_cancel();
        if !on {
            #[cfg(feature = "tx")]
            if self.rad950.is_some_and(|r| r.tx_active) {
                self.rad950_tx_finish(false).await;
            }
            if self.rad950.take().is_some() {
                speaker(false);
                let _ = broadcast(&mut self.si, BroadcastCmd::Off, self.si_opts).await;
                self.tuned = [None; 2];
                self.live.mode = ModeLive::Off;
                let f = self.slots[self.active as usize].freq;
                let mut s = Steps::default();
                let _ = self.path.rx(Rx::Bk(Sel::rx(f)), Cause::HfReceiver, now_ms() as u32, &mut s);
                self.run(&s).await;
                log(b"rad950 off", 0);
            }
            return;
        }
        // Sleep both BK4829s and mute the speaker while tuning/initializing the SI4732 receive path.
        let spk_monitor = self.rad950.is_some_and(|r| r.spk_monitor);
        for n in 0..2u8 {
            self.tune_chip(n, None).await;
        }
        speaker(false);
        let mut s = Steps::default();
        let _ = self.path.rx(Rx::Si, Cause::HfReceiver, now_ms() as u32, &mut s);
        self.run(&s).await;
        let ok = self.si_ssb_rad950(dial, rx_corr_hz).await;
        log(if ok.is_ok() { b"rad950 si rx ok, khz " } else { b"rad950 si rx FAILED, khz " }, dial / 100);
        let rx_ready = ok.is_ok();
        self.rad950 = Some(Rad950Run {
            dial,
            rx_corr_hz,
            rx_ready,
            tx_active: false,
            spk_monitor,
            path_held_bk: false,
            tx_end_ms: 0,
        });
        speaker(spk_monitor && rx_ready && !self.muted);
        self.rad950_poll();
    }

    /// Toggle speaker monitor while RAD950 is active so the operator can listen to the HF USB passband.
    pub(super) fn rad950_monitor(&mut self, on: bool) {
        if let Some(r) = self.rad950.as_mut() {
            r.spk_monitor = on;
            speaker(on && r.rx_ready && !r.tx_active && !self.muted);
        }
    }

    /// Tune the SI4732 to USB at `dial` with `AVC ON` (`0x9012`, 3.0 kHz filter), `SI_VOLUME = 56`, and
    /// `SSB_BFO = base_bfo + rx_corr_hz`.
    async fn si_ssb_rad950(&mut self, dial: Freq10, rx_corr_hz: i16) -> Result<(), si4732::Error> {
        use si4732::prop;
        let d = &mut BusyDelay;
        let (khz, _usb, base_bfo) = ferrite_core::ssb::tune(dial, true, false);
        let bfo = (base_bfo as i32 + rx_corr_hz as i32).clamp(-16_000, 16_000) as i16;
        if self.si.mode() != Some(SiMode::Ssb) {
            self.ssb_at = None;
            if self.si.mode().is_some() {
                self.si.power_down(d)?;
            }
            si_input(SiMode::Ssb);
            SI_RST.write(false);
            Timer::after_millis(10).await;
            SI_RST.write(true);
            Timer::after_millis(10).await;
            self.si.power_up_start(SiMode::Ssb)?;
            let t0 = now_ms();
            while !self.si.ready()? {
                if now_ms() - t0 > SI_TUNE_MAX_MS {
                    return Err(si4732::Error::Timeout);
                }
                Timer::after_millis(5).await;
            }
            let up = now_ms();
            self.ssb_patch(dial, true).await?;
            let settled = up + 550;
            if now_ms() < settled {
                Timer::after_millis(settled - now_ms()).await;
            }
            self.si.volume(SI_VOLUME, d)?;
        }
        // Bench-verified RAD950 RX baseline: 3.0 kHz USB, sideband cutoff, AVC ON (0x9012), soft-mute off.
        let cfg = si4732::SsbConfig {
            audio_bw: 2, // 3.0 kHz
            sideband_cutoff: 1,
            avc_divider: 0,
            avc: true,
            soft_mute_snr: false,
            afc_off: true,
        };
        self.si.set_property(prop::SSB_MODE, cfg.bits(), d)?;
        self.si.set_property(prop::AM_AVC_MAX_GAIN, 0x7800, d)?;
        self.si.set_property(prop::AM_SOFT_MUTE_MAX_ATTENUATION, 0, d)?;
        self.si.agc(SiOpts::agc_index(self.si_opts.am_agc, 37), d)?;
        self.si.mute(false, d)?;
        if self.ssb_at != Some((khz, true)) {
            self.si.tune_start(khz, Sideband::Usb, d)?;
            let t0 = now_ms();
            while self.si.tune_poll(d)?.is_none() {
                if now_ms() - t0 > SI_TUNE_MAX_MS {
                    return Err(si4732::Error::Timeout);
                }
                Timer::after_millis(10).await;
            }
            self.ssb_at = Some((khz, true));
        }
        self.si.bfo(bfo, d)
    }

    /// Periodic poll while RAD950 is active: publishes `ModeLive::Rad950`.
    pub(super) fn rad950_poll(&mut self) {
        let Some(r) = self.rad950 else { return };
        let rssi = if r.rx_ready && !r.tx_active && !r.path_held_bk {
            match self.si.rsq(&mut BusyDelay) {
                Ok(q) => q.rssi as i16 - 107 - SI_FRONT_DB,
                Err(_) => -127,
            }
        } else {
            -127
        };
        self.live.mode = ModeLive::Rad950 {
            rx_ready: r.rx_ready,
            tx_active: r.tx_active,
            rssi,
            loading: 255,
        };
    }

    /// Abort any in-flight RAD950 burst immediately (PTT takeover, Stop, or mode exit).
    pub(super) async fn rad950_abort(&mut self) {
        #[cfg(feature = "tx")]
        if self.rad950.is_some_and(|r| r.tx_active) {
            self.rad950_tx_finish(false).await;
        } else if self.rad950.is_some_and(|r| r.path_held_bk) {
            if let Some(r) = self.rad950.as_mut() {
                r.path_held_bk = false;
            }
            self.rad950_restore_rx().await;
            self.rad950_poll();
        }
    }

    /// Safety watchdog: if a `RAD950-60` held TX path is not re-keyed within 2 s, restore SI4732 USB RX.
    #[cfg(feature = "tx")]
    pub(super) async fn rad950_release_held_path_if_stale(&mut self) {
        let stale = self.rad950.is_some_and(|r| {
            !r.tx_active && r.path_held_bk && (now_ms() as u32).wrapping_sub(r.tx_end_ms) > 2_000
        });
        if stale {
            if let Some(r) = self.rad950.as_mut() {
                r.path_held_bk = false;
            }
            self.rad950_restore_rx().await;
        }
    }
}

#[cfg(feature = "tx")]
impl Radio {
    /// Transmit the staged `chan::RAD950_TX` tones (`freq`, `power`) via direct BK4829 PLL stepping.
    pub(super) async fn rad950_tx(&mut self, freq: Freq10, power: u8, hold_path: bool) {
        let Some(tones) = crate::chan::RAD950_TX.try_take() else {
            crate::chan::RAD950_TX_DONE.signal(1);
            crate::chan::TERM_WAKE.signal(());
            return;
        };
        let Some(run) = self.rad950 else {
            crate::chan::RAD950_TX_DONE.signal(2);
            crate::chan::TERM_WAKE.signal(());
            return;
        };
        let now = now_ms() as u32;
        if let Some(c) = crate::chan::TX_CAL.try_take() {
            (self.tx.cal, self.tx.gauge) = c;
        }
        let Some((plan_f, region, extend, _)) = self.tx.plan.take() else {
            self.refuse(RAD950_SLOT, Refusal::Locked);
            crate::chan::RAD950_TX_DONE.signal(3);
            crate::chan::TERM_WAKE.signal(());
            return;
        };
        let f = if plan_f != 0 { plan_f } else { freq };
        if !self.ptt_seen_released() {
            self.refuse(RAD950_SLOT, Refusal::PttAtBoot);
            crate::chan::RAD950_TX_DONE.signal(4);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        let power = power.min(2);
        let n = Sel::tx(f).chip();
        if !self.has(n) {
            self.refuse(RAD950_SLOT, Refusal::Locked);
            crate::chan::RAD950_TX_DONE.signal(5);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        let Some(pa) = self.tx.cal.and_then(|c| c.dac(f, power)) else {
            self.refuse(RAD950_SLOT, Refusal::NotCalibrated);
            crate::chan::RAD950_TX_DONE.signal(6);
            crate::chan::TERM_WAKE.signal(());
            return;
        };
        // Nominal +400 ms TX burst start (centered at `start_sym = 5` in `urad950`'s `1..=9` window,
        // matching PC `rad950-app` and keeping `OtaSlotSync` symmetric with 0 ms bias between RT-950 Pros).
        Timer::after_millis(300).await;
        // Mute SI4732 and swing the RF path from `Rx::Si` to `Rx::Bk(Sel::HfRx)` (energizing the band relay).
        let _ = self.si.mute(true, &mut BusyDelay);
        let mut st = Steps::default();
        if self.path.rx(Rx::Bk(Sel::HfRx), Cause::HfReceiver, now, &mut st).is_err() {
            let _ = self.si.mute(false, &mut BusyDelay);
            speaker(run.spk_monitor && run.rx_ready && !self.muted);
            self.refuse(RAD950_SLOT, Refusal::Locked);
            crate::chan::RAD950_TX_DONE.signal(7);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        self.run(&st).await;

        let req = Req {
            tx: f,
            rx: run.dial,
            kind: TxKind::Data,
            person: false,
            confirmed: false,
            am: false,
            rx_only: false,
            busy: false,
            hf_si: false,
            si_on: false,
            region,
            extend,
            cal_ok: self.tx.cal.is_some(),
            cal_window: self.tx.cal.is_some_and(|c| c.in_window(f)),
            batt_ok: self.battery_ok(),
            power,
        };
        if let Err(why) = self.tx.seq.check(&req, &self.path, now_ms() as u32) {
            if let Some(r) = self.rad950.as_mut() {
                r.path_held_bk = false;
            }
            self.rad950_restore_rx().await;
            self.refuse(RAD950_SLOT, why);
            crate::chan::RAD950_TX_DONE.signal(100 + why as u8);
            crate::chan::TERM_WAKE.signal(());
            return;
        }

        crate::chan::RF_STATE.fetch_or(crate::chan::RF_BUSY_KEYED, core::sync::atomic::Ordering::Relaxed);
        crate::chan::RAD950_KEYED.store(true, core::sync::atomic::Ordering::Relaxed);
        crate::tasks::gps::pb10_low_now();
        speaker(false);
        self.ldo_on(n);
        self.tuned[n as usize] = Some((RAD950_SLOT, f));
        self.chip(n).dtmf_rx(false);
        let setup = self.tx_chip_setup(f, false, 0, true);
        radio_chip::tx_setup(&mut self.chip(n), &setup);
        self.tx.pa = pa;
        self.tx.fault = false;
        (self.tx.data, self.tx.slot, self.tx.dialled) = (Some(power), RAD950_SLOT, false);
        self.live.tx = TxLive {
            keyed: false,
            slot: RAD950_SLOT,
            mic: 0,
            refused: None,
            ..self.live.tx
        };
        let mut st = Steps::default();
        if let Err(why) = self.tx.seq.key(&req, &mut self.path, now_ms() as u32, &mut st) {
            crate::chan::RAD950_KEYED.store(false, core::sync::atomic::Ordering::Relaxed);
            self.unkeyed();
            if let Some(r) = self.rad950.as_mut() {
                r.path_held_bk = false;
            }
            self.rad950_restore_rx().await;
            self.refuse(RAD950_SLOT, why);
            crate::chan::RAD950_TX_DONE.signal(200 + why as u8);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        self.run(&st).await;
        if self.tx.fault {
            let mut st = Steps::default();
            self.tx.seq.safe(&mut self.path, now_ms() as u32, &mut st);
            self.run(&st).await;
            crate::chan::RAD950_KEYED.store(false, core::sync::atomic::Ordering::Relaxed);
            self.unkeyed();
            if let Some(r) = self.rad950.as_mut() {
                r.path_held_bk = false;
            }
            self.rad950_restore_rx().await;
            self.refuse(RAD950_SLOT, Refusal::Locked);
            crate::chan::RAD950_TX_DONE.signal(8);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        self.tx.chip = Some(n);
        self.live.tx.keyed = true;
        if let Some(r) = self.rad950.as_mut() {
            r.tx_active = true;
            r.path_held_bk = hold_path;
        }
        self.rad950_live_start(n, tones);
        self.rad950_poll();
    }

    /// Finish or abort a live RAD950 burst, unkey cleanly, and return the RF path to SI4732 USB RX.
    pub(super) async fn rad950_tx_finish(&mut self, completed: bool) {
        self.afsk_bk_stop();
        let now = now_ms() as u32;
        let mut cfg = self.tx_cfg();
        (cfg.end_tone, cfg.tail, cfg.cw_id) = (false, false, false);
        let mut st = Steps::default();
        self.tx.seq.release(&cfg, &mut self.path, now, &mut st);
        self.run(&st).await;
        self.tx.data = None;
        crate::chan::RAD950_KEYED.store(false, core::sync::atomic::Ordering::Relaxed);
        self.unkeyed();
        let keep_bk = completed && self.rad950.is_some_and(|r| r.path_held_bk);
        if let Some(r) = self.rad950.as_mut() {
            r.tx_active = false;
            r.path_held_bk = keep_bk;
            r.tx_end_ms = now;
        }
        // Signal TX completion immediately upon unkey (at ~9.3 s) before `rad950_restore_rx()` so the UI
        // always confirms `pending_tx` before the next `:00.00` slot rollover wipes `Engine::pending_tx`.
        crate::chan::RAD950_TX_DONE.signal(if completed { 0 } else { 99 });
        crate::chan::TERM_WAKE.signal(());
        if !keep_bk {
            self.rad950_restore_rx().await;
        }
        self.rad950_poll();
        log(if completed { b"rad950 tx done" } else { b"rad950 tx aborted" }, 0);
    }

    /// Transmit the staged `chan::FT8_TX` 79-symbol 8-GFSK burst via BK4829 all-ones CDCSS + `REG_40` deviation.
    pub(super) async fn ft8_tx(&mut self, freq: Freq10, power: u8, m0: u8) {
        self.narrow_fsk_tx(freq, power, m0, false).await;
    }

    pub(super) async fn wspr_tx(&mut self, freq: Freq10, power: u8, m0: u8) {
        self.narrow_fsk_tx(freq, power, m0, true).await;
    }

    async fn narrow_fsk_tx(&mut self, freq: Freq10, power: u8, m0: u8, is_wspr: bool) {
        let ft8_tones = if !is_wspr { crate::chan::FT8_TX.try_take() } else { None };
        let wspr_tones = if is_wspr { crate::chan::WSPR_TX.try_take() } else { None };
        if ft8_tones.is_none() && wspr_tones.is_none() {
            crate::chan::RAD950_TX_DONE.signal(1);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        let Some(run) = self.rad950 else {
            crate::chan::RAD950_TX_DONE.signal(2);
            crate::chan::TERM_WAKE.signal(());
            return;
        };
        if let Some(c) = crate::chan::TX_CAL.try_take() {
            (self.tx.cal, self.tx.gauge) = c;
        }
        let Some((plan_f, region, extend, _)) = self.tx.plan.take() else {
            self.refuse(RAD950_SLOT, Refusal::Locked);
            crate::chan::RAD950_TX_DONE.signal(3);
            crate::chan::TERM_WAKE.signal(());
            return;
        };
        let f = if plan_f != 0 { plan_f } else { freq };
        if !self.ptt_seen_released() {
            self.refuse(RAD950_SLOT, Refusal::PttAtBoot);
            crate::chan::RAD950_TX_DONE.signal(4);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        let power = power.min(2);
        let n = Sel::tx(f).chip();
        if !self.has(n) {
            self.refuse(RAD950_SLOT, Refusal::Locked);
            crate::chan::RAD950_TX_DONE.signal(5);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        let Some(pa) = self.tx.cal.and_then(|c| c.dac(f, power)) else {
            self.refuse(RAD950_SLOT, Refusal::NotCalibrated);
            crate::chan::RAD950_TX_DONE.signal(6);
            crate::chan::TERM_WAKE.signal(());
            return;
        };
        // FT8 starts at +500 ms (450 ms + ~45 ms setup); WSPR starts at +1000 ms (950 ms + ~45 ms setup)!
        Timer::after_millis(if is_wspr { 950 } else { 450 }).await;
        let _ = self.si.mute(true, &mut BusyDelay);
        let mut st = Steps::default();
        if self.path.rx(Rx::Bk(Sel::HfRx), Cause::HfReceiver, now_ms() as u32, &mut st).is_err() {
            let _ = self.si.mute(false, &mut BusyDelay);
            speaker(run.spk_monitor && run.rx_ready && !self.muted);
            self.refuse(RAD950_SLOT, Refusal::Locked);
            crate::chan::RAD950_TX_DONE.signal(7);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        self.run(&st).await;

        let req = Req {
            tx: f,
            rx: run.dial,
            kind: TxKind::Data,
            person: false,
            confirmed: false,
            am: false,
            rx_only: false,
            busy: false,
            hf_si: false,
            si_on: false,
            region,
            extend,
            cal_ok: self.tx.cal.is_some(),
            cal_window: self.tx.cal.is_some_and(|c| c.in_window(f)),
            batt_ok: self.battery_ok(),
            power,
        };
        if let Err(why) = self.tx.seq.check(&req, &self.path, now_ms() as u32) {
            self.rad950_restore_rx().await;
            self.refuse(RAD950_SLOT, why);
            crate::chan::RAD950_TX_DONE.signal(100 + why as u8);
            crate::chan::TERM_WAKE.signal(());
            return;
        }

        crate::chan::RF_STATE.fetch_or(crate::chan::RF_BUSY_KEYED, core::sync::atomic::Ordering::Relaxed);
        crate::chan::RAD950_KEYED.store(true, core::sync::atomic::Ordering::Relaxed);
        crate::tasks::gps::pb10_low_now();
        speaker(false);
        self.ldo_on(n);
        self.tuned[n as usize] = Some((RAD950_SLOT, f));
        self.chip(n).dtmf_rx(false);
        let setup = self.tx_chip_setup(f, false, 0, true);
        radio_chip::tx_setup(&mut self.chip(n), &setup);
        self.tx.pa = pa;
        self.tx.fault = false;
        (self.tx.data, self.tx.slot, self.tx.dialled) = (Some(power), RAD950_SLOT, false);
        self.live.tx = TxLive {
            keyed: false,
            slot: RAD950_SLOT,
            mic: 0,
            refused: None,
            ..self.live.tx
        };
        let mut st = Steps::default();
        if let Err(why) = self.tx.seq.key(&req, &mut self.path, now_ms() as u32, &mut st) {
            crate::chan::RAD950_KEYED.store(false, core::sync::atomic::Ordering::Relaxed);
            self.unkeyed();
            self.rad950_restore_rx().await;
            self.refuse(RAD950_SLOT, why);
            crate::chan::RAD950_TX_DONE.signal(200 + why as u8);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        self.run(&st).await;
        if self.tx.fault {
            let mut st = Steps::default();
            self.tx.seq.safe(&mut self.path, now_ms() as u32, &mut st);
            self.run(&st).await;
            crate::chan::RAD950_KEYED.store(false, core::sync::atomic::Ordering::Relaxed);
            self.unkeyed();
            self.rad950_restore_rx().await;
            self.refuse(RAD950_SLOT, Refusal::Locked);
            crate::chan::RAD950_TX_DONE.signal(8);
            crate::chan::TERM_WAKE.signal(());
            return;
        }
        self.tx.chip = Some(n);
        self.live.tx.keyed = true;
        if let Some(r) = self.rad950.as_mut() {
            r.tx_active = true;
            r.path_held_bk = false;
        }
        let narrow = self.tx.narrow;
        if let Some(tones) = wspr_tones {
            let init_m = (m0 as u32 + (((tones[0] as u32) * 1038 + 128) >> 8)).min(255) as u8;
            let saved = radio_chip::ft8_bk_prime(&mut self.chip(n), init_m, narrow);
            self.wspr_live_start(n, tones, m0, saved);
        } else if let Some(tones) = ft8_tones {
            let init_m = (m0 as u32 + ((tones[0] as u32 * 4430) >> 8)).min(255) as u8;
            let saved = radio_chip::ft8_bk_prime(&mut self.chip(n), init_m, narrow);
            self.ft8_live_start(n, tones, m0, saved);
        }
        self.rad950_poll();
    }

    /// Automatic BK4829 -> Si4732 leakage self-calibration: keys chip 1 at low PA drive (`0x40`)
    /// with a pure unmodulated carrier at `dial + 1,500 Hz` for 950 ms while leaving Si4732 unmuted
    /// (speaker stays muted) so DSP `ToneCal` measures the exact RX/TX crystal offset to < 0.5 Hz.
    pub(super) async fn hf_self_cal(&mut self, freq: Freq10) {
        let Some(run) = self.rad950 else {
            crate::chan::HF_CAL_DONE.signal(false);
            return;
        };
        if run.tx_active || !run.rx_ready {
            crate::chan::HF_CAL_DONE.signal(false);
            return;
        }
        let now = now_ms() as u32;
        if let Some(c) = crate::chan::TX_CAL.try_take() {
            (self.tx.cal, self.tx.gauge) = c;
        }
        let Some((plan_f, region, extend, _)) = self.tx.plan.take() else {
            crate::chan::HF_CAL_DONE.signal(false);
            return;
        };
        let f = if plan_f != 0 { plan_f } else { freq };
        let n = Sel::tx(f).chip();
        if !self.has(n) || !self.ptt_seen_released() {
            crate::chan::HF_CAL_DONE.signal(false);
            return;
        }
        // Keep speaker PA muted, but leave Si4732 audio UNMUTED so ADC hears board leakage!
        speaker(false);
        let mut st = Steps::default();
        if self.path.rx(Rx::Bk(Sel::HfRx), Cause::HfReceiver, now, &mut st).is_err() {
            speaker(run.spk_monitor && run.rx_ready && !self.muted);
            crate::chan::HF_CAL_DONE.signal(false);
            return;
        }
        self.run(&st).await;

        let req = Req {
            tx: f,
            rx: run.dial,
            kind: TxKind::Data,
            person: false,
            confirmed: false,
            am: false,
            rx_only: false,
            busy: false,
            hf_si: false,
            si_on: false,
            region,
            extend,
            cal_ok: self.tx.cal.is_some(),
            cal_window: self.tx.cal.is_some_and(|c| c.in_window(f)),
            batt_ok: self.battery_ok(),
            power: 0,
        };
        if self.tx.seq.check(&req, &self.path, now_ms() as u32).is_err() {
            self.rad950_restore_rx().await;
            crate::chan::HF_CAL_DONE.signal(false);
            return;
        }

        crate::chan::RF_STATE.fetch_or(crate::chan::RF_BUSY_KEYED, core::sync::atomic::Ordering::Relaxed);
        crate::chan::RAD950_KEYED.store(true, core::sync::atomic::Ordering::Relaxed);
        crate::tasks::gps::pb10_low_now();
        self.ldo_on(n);
        self.tuned[n as usize] = Some((RAD950_SLOT, f));
        self.chip(n).dtmf_rx(false);
        let setup = self.tx_chip_setup(f, false, 0, true);
        radio_chip::tx_setup(&mut self.chip(n), &setup);
        // Low PA drive (0x40) — matches the real PA VCO pull while keeping radiated power tiny
        self.tx.pa = 0x40;
        self.tx.fault = false;
        (self.tx.data, self.tx.slot, self.tx.dialled) = (Some(0), RAD950_SLOT, false);
        let mut st = Steps::default();
        if self.tx.seq.key(&req, &mut self.path, now_ms() as u32, &mut st).is_err() {
            crate::chan::RAD950_KEYED.store(false, core::sync::atomic::Ordering::Relaxed);
            self.unkeyed();
            self.rad950_restore_rx().await;
            crate::chan::HF_CAL_DONE.signal(false);
            return;
        }
        self.run(&st).await;
        if !self.tx.fault {
            self.tx.chip = Some(n);
            self.live.tx.keyed = true;
            let narrow = self.tx.narrow;
            self.chip(n).tx_on(bk4829::tx::Source::Tones, !narrow);
            self.chip(n).write(0x70, 0);
            self.chip(n).write(0x51, 0);
            // Hold pure unmodulated low-drive carrier for 950 ms while DSP ToneCal averages ~9 clean FFT blocks
            Timer::after_millis(950).await;
        }
        // Unkey cleanly and restore Rx::Si
        let mut cfg = self.tx_cfg();
        (cfg.end_tone, cfg.tail, cfg.cw_id) = (false, false, false);
        let mut st = Steps::default();
        self.tx.seq.release(&cfg, &mut self.path, now_ms() as u32, &mut st);
        self.run(&st).await;
        self.tx.data = None;
        crate::chan::RAD950_KEYED.store(false, core::sync::atomic::Ordering::Relaxed);
        self.unkeyed();
        self.rad950_restore_rx().await;
        self.rad950_poll();
        crate::chan::HF_CAL_DONE.signal(true);
        log(b"hf self-cal pulse done", 0);
    }

    async fn rad950_restore_rx(&mut self) {
        if self.rad950.is_none() {
            return;
        }
        for n in 0..2u8 {
            self.tune_chip(n, None).await;
        }
        let mut st = Steps::default();
        let _ = self.path.rx(Rx::Si, Cause::HfReceiver, now_ms() as u32, &mut st);
        self.run(&st).await;
        // `Act::SiInput(false)` during TX cleared `PA7/PC5` to `1/0`; `Act::SiInput(true)` does not
        // write `SI_IN` (`run.rs` assumes the mode sets it), so restore `PA7=PC5=1` (SW/SSB LNA path)!
        si_input(SiMode::Ssb);
        let _ = self.si.mute(false, &mut BusyDelay);
        if let Some(r) = self.rad950 {
            speaker(r.spk_monitor && r.rx_ready && !self.muted);
        }
    }
}
