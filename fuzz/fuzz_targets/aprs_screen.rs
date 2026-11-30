//! APRS from the decoder to the screen on the radio's own records (ferrite#73): frames through the APRS task's
//! receive path, the store's queue, power cycles, keys, time and every APRS screen drawn (`fuzz/src/aprs_screen.rs`).
#![no_main]
use libfuzzer_sys::fuzz_target;

#[path = "../src/aprs_screen.rs"]
mod aprs_screen;

fuzz_target!(|data: &[u8]| aprs_screen::aprs_screen(data));
