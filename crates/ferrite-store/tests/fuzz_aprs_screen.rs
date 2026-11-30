//! ferrite#73: APRS from the decoder to the screen, on the radio's own records (`fuzz/src/aprs_screen.rs`, which
//! cargo-fuzz runs as `aprs_screen`): every frame through the APRS task's receive path, the store's rows, power
//! cycles and the APRS screens, seeded with the spec packets and the shapes DMR radios send (Anytone's Mic-E with
//! its device code and `}` altitude, padded fixed-length comments, NULs and bytes past ASCII, long paths), then
//! mutated. No panic, no step that never ends.

#[path = "../../../fuzz/src/aprs_screen.rs"]
mod aprs_screen;

use ferrite_fuzzkit::{mutate, root, Fuzz, Rng};

fn corpus() -> Vec<Vec<u8>> {
    let spec = std::fs::read_to_string(root().join("digimodes/uaprs/tests/spec_packets.txt")).unwrap();
    aprs_screen::seeds(spec.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).map(|l| l.as_bytes().to_vec()))
}

fn from(r: &mut Rng, corpus: &[Vec<u8>], max: usize) -> Vec<u8> {
    let mut d = r.pick(corpus).clone();
    for _ in 0..r.range(0, 4) {
        mutate(r, &mut d, max, corpus);
    }
    d
}

/// ferrite_73: every DMR-shaped beacon, heard over and over, through the whole receive path and every screen.
#[test]
fn ferrite_73_dmr_beacons_through_the_screens() {
    for c in corpus() {
        aprs_screen::aprs_screen(&c);
    }
}

#[test]
fn fuzz_aprs_screen() {
    let corpus = corpus();
    Fuzz::new("aprs_screen", 0x0073_A9C5, 1_500).slow_ms(20_000).run(|r| from(r, &corpus, 4096), aprs_screen::aprs_screen);
}
