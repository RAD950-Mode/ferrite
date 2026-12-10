//! Input sampler: the knob every 2 ms, the keys every 10 ms (debounced; press and release); while the screen is
//! dark, one turn every 25 ms for both (PWR-26.17: a key or knob step there only wakes it; PTT acts). It
//! runs on its own interrupt executor, above the Radio task's, so neither a slow redraw nor a busy scan makes it
//! miss a knob step or a key;
//! the UI task owns what the keys mean.
//!
//! With the keys, the side connector's speaker-mic detect (PC15, SND-12): stock's boot check, then its 10 ms poll
//! and four-reading debounce (`ferrite_core::acc`). The state goes to [`ACCESSORY`]; each change to the Radio task,
//! which owns the audio switches (PE1, PB8).

use crate::board::{ACC_DET, ENC_A, ENC_B, KEY_DIRECT0, KEY_DIRECT1, KEY_DRIVE, KEY_PTT, KEY_SENSE, KEY_SIDE1, KEY_SIDE2};
use crate::bus::{BusyDelay, In, Out};
use crate::chan::{Input, ACCESSORY, INPUT, RAD950_KEYED, RADIO, SCREEN_DARK};
use crate::hal::gpio::Mode;
use core::sync::atomic::Ordering::Relaxed;
use embassy_time::{Duration, Instant, Timer};
use ferrite_core::acc::AccDet;
use ferrite_core::msg::RadioCmd;
use ferrite_core::keys::{CODE_PTT_A, CODE_PTT_B, CODE_PTT_VFO, DIRECT, GROUND_ROW, ROWS};
use keypad::{Encoder, Keys, Matrix};

/// Quadrature steps per click: 2 on the RT-950 Pro's channel knob (20 clicks a turn; with 4, only every other
/// click counted on the radio, Oct 12, 2026).
const PER_DETENT: i8 = 2;

/// PWR-26.17: after a knob step seen in the slow turn, the full speed for this long (ms), whatever the screen.
const FAST_AFTER_MS: u32 = 1000;
/// PWR-26.17: the turn: the knob's pins (a fast spin changes them about every 8 ms), and the keys' scan.
const KNOB_MS: u32 = 2;
const KEYS_MS: u32 = 10;
/// The dark screen's one turn for both: a key is seen in 25-50 ms (two readings to debounce).
const DARK_MS: u32 = 25;

#[embassy_executor::task]
pub async fn task() {
    for p in KEY_DRIVE {
        p.output(true, Mode::OutOd); // open drain: two keys in one column cannot short two rows
    }
    for p in KEY_SENSE.into_iter().chain([KEY_DIRECT0, KEY_DIRECT1, KEY_PTT, KEY_SIDE1, KEY_SIDE2, ENC_A, ENC_B]) {
        p.config(Mode::InPu);
    }
    let mut matrix = Matrix::new(
        KEY_DRIVE.map(Out),
        KEY_SENSE.map(In),
        [In(KEY_DIRECT0), In(KEY_DIRECT1)],
        Some(GROUND_ROW),
        ROWS,
        DIRECT,
        20,
    );
    let ptt = [(KEY_PTT, CODE_PTT_A), (KEY_SIDE1, CODE_PTT_B), (KEY_SIDE2, CODE_PTT_VFO)];
    // 20 ms debounce; press and release only: long press and repeat are the UI's (ferrite-app's KeyTracker,
    // KEY-3, KEY-4), which also handles keys held together.
    let mut keys = Keys::new(2, 0, 0);
    let mut enc = Encoder::new(PER_DETENT);
    // KEY-24: A before B again (Nov 9, 2026, reversing Oct 19's B before A: Alex, "turns the wrong way").
    enc.update(ENC_A.read(), ENC_B.read());
    // SND-12: PC15 (board::init made it an input with its pull-up) with the keys: stock's boot check, then its
    // debounce. What the Radio task has been told: it starts with PE1 low, nothing connected; a full queue is
    // tried again on the next poll.
    let mut acc = AccDet::new();
    let mut told = false;
    // PWR-26.17: the knob every 2 ms (was 1: 1000 wakes a second were about 5 % of the CPU at 24 MHz); while the
    // screen is dark one turn every 25 ms for keys and knob. The knob isn't decoded there: any change on its pins is
    // one step, which only wakes the screen (DISP-22's wake), and the full speed follows for FAST_AFTER_MS.
    let (mut ms, mut keys_at, mut fast_until, mut rad950_blank_until) = (0u32, 0u32, 0u32, 0u32);
    let mut ab = (ENC_A.read(), ENC_B.read());
    let mut next = Instant::now();
    loop {
        if RAD950_KEYED.load(Relaxed) {
            rad950_blank_until = ms.wrapping_add(100);
        }
        let rad950_blank = RAD950_KEYED.load(Relaxed) || (ms.wrapping_sub(rad950_blank_until) as i32) < 0;
        let slow = SCREEN_DARK.load(Relaxed) && ms.wrapping_sub(fast_until) as i32 >= 0;
        let now_ab = (ENC_A.read(), ENC_B.read());
        let d = enc.update(now_ab.0, now_ab.1);
        if !rad950_blank {
            if slow {
                if now_ab != ab {
                    let _ = INPUT.try_send(Input::Knob(1));
                    fast_until = ms.wrapping_add(FAST_AFTER_MS);
                }
            } else if d != 0 {
                let _ = INPUT.try_send(Input::Knob(d));
            }
        }
        ab = now_ab;
        if ms.wrapping_sub(keys_at) as i32 >= 0 {
            keys_at = ms.wrapping_add(if slow { DARK_MS } else { KEYS_MS });
            let raw = if rad950_blank {
                // Suppress HF RF-induced phantom keypad/side-key glitches during autonomous RAD950 TX bursts.
                0
            } else {
                let mut r = matrix.scan(&mut BusyDelay);
                for (p, code) in ptt {
                    if !p.read() {
                        r |= 1 << code;
                    }
                }
                r
            };
            keys.tick(raw, |e| {
                let _ = INPUT.try_send(Input::Key(e));
            });
            if !rad950_blank {
                acc_poll(&mut acc, &mut told);
            }
        }
        let step = if slow { DARK_MS } else { KNOB_MS };
        ms = ms.wrapping_add(step);
        next += Duration::from_millis(step as u64);
        if next < Instant::now() {
            next = Instant::now(); // behind (a long interrupt): no burst of turns to catch up
        }
        Timer::at(next).await;
    }
}

/// SND-12: one reading of PC15 into the debounce, the state to [`ACCESSORY`], a change to the Radio task.
#[inline(never)]
fn acc_poll(acc: &mut AccDet, told: &mut bool) {
    acc.poll(!ACC_DET.read());
    ACCESSORY.store(acc.pack(), Relaxed);
    if acc.on() != *told && RADIO.try_send(RadioCmd::Accessory(acc.on())).is_ok() {
        *told = acc.on();
    }
}
