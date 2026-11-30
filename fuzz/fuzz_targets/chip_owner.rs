//! The chip owner layer (TX-49.2 to TX-49.5, SND-11.1; decision 492): any sequence of key-ups, keyed tones, unkeys,
//! beeps, retunes, decoders on and off, Battery Save, exclusive modes and the bench test, two bytes an event, on the
//! simulator with the real chip recipes and the register model (`ferrite_radio::chipsim`). Panics on a broken
//! invariant. The host tests run the same body (`crates/ferrite-radio/tests/chipown.rs`).
#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| ferrite_radio::chipsim::run_bytes(data));
