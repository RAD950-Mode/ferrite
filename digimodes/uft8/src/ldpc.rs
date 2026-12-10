//! FT8 LDPC(174, 91) encoder and fixed-point scaled min-sum belief propagation decoder.

use crate::crc::{add_crc, check_crc};
use crate::tables::{COSTAS, GRAY_MAP, LDPC_GEN, LDPC_MN, LDPC_NM};

pub const N_BITS: usize = 174;
pub const K_BITS: usize = 91;
pub const M_BITS: usize = 83;
pub const N_SYMBOLS: usize = 79;

/// Encode 91 bits (77 payload + 14 CRC, MSB-first in `a91[0..12]`) into a 174-bit codeword (`out[0..22]`).
pub fn encode_ldpc(a91: &[u8; 12]) -> [u8; 22] {
    let mut cw = [0u8; 22];
    cw[..12].copy_from_slice(a91);
    cw[11] &= 0xE0; // keep top 91 bits (bits 0..90)
    for m in 0..M_BITS {
        let mut acc = 0u8;
        for b in 0..12 {
            acc ^= a91[b] & LDPC_GEN[m][b];
        }
        if (acc.count_ones() & 1) != 0 {
            let bit = K_BITS + m;
            cw[bit >> 3] |= 0x80 >> (bit & 7);
        }
    }
    cw
}

/// Encode a 77-bit FT8 payload into 79 8-GFSK channel symbols (`0..=7`), including CRC-14,
/// LDPC(174, 91), 3-bit Gray mapping, and the three 7-symbol Costas sync arrays.
pub fn encode_tones(payload: &[u8; 10]) -> [u8; N_SYMBOLS] {
    let a91 = add_crc(payload);
    let cw = encode_ldpc(&a91);
    let mut tones = [0u8; N_SYMBOLS];
    tones[0..7].copy_from_slice(&COSTAS);
    tones[36..43].copy_from_slice(&COSTAS);
    tones[72..79].copy_from_slice(&COSTAS);

    let get_bit = |i: usize| -> u8 { (cw[i >> 3] >> (7 - (i & 7))) & 1 };
    let mut data_sym = 0usize;
    for k in 0..N_SYMBOLS {
        if k < 7 || (36..43).contains(&k) || k >= 72 {
            continue;
        }
        let b = data_sym * 3;
        let idx = ((get_bit(b) << 2) | (get_bit(b + 1) << 1) | get_bit(b + 2)) as usize;
        tones[k] = GRAY_MAP[idx];
        data_sym += 1;
    }
    tones
}

/// Scratch buffer for LDPC(174, 91) belief propagation (~1.3 KB).
pub struct BpScratch {
    /// Check-to-variable messages (`83 x 7`).
    c2v: [[i8; 7]; M_BITS],
    /// Variable-to-check messages (`174 x 3`).
    v2c: [[i8; 3]; N_BITS],
    /// Posterior LLR per variable node.
    post: [i16; N_BITS],
}

impl BpScratch {
    pub const fn new() -> Self {
        Self {
            c2v: [[0; 7]; M_BITS],
            v2c: [[0; 3]; N_BITS],
            post: [0; N_BITS],
        }
    }
}

/// Check if hard decisions (`post[i] < 0 => bit 1`, `post[i] >= 0 => bit 0`) satisfy all 83 parity checks
/// and have a valid CRC-14 (rejecting the all-zero codeword).
fn try_extract(post: &[i16; N_BITS]) -> Option<[u8; 12]> {
    for row in &LDPC_NM {
        let mut parity = 0u8;
        for &v1 in row {
            if v1 != 0 && post[(v1 - 1) as usize] < 0 {
                parity ^= 1;
            }
        }
        if parity != 0 {
            return None;
        }
    }
    let mut a91 = [0u8; 12];
    let mut any_one = false;
    for i in 0..K_BITS {
        if post[i] < 0 {
            a91[i >> 3] |= 0x80 >> (i & 7);
            any_one = true;
        }
    }
    if !any_one {
        return None;
    }
    check_crc(&a91).then_some(a91)
}

/// Decode 174 channel LLRs (`positive => bit 0`, `negative => bit 1`) via scaled min-sum BP.
/// Returns the 91-bit payload+CRC (MSB-first, verified by both zero LDPC syndrome and CRC-14).
#[inline(never)]
pub fn decode_bp(llr: &[i8; N_BITS], scratch: &mut BpScratch, max_iters: usize) -> Option<[u8; 12]> {
    for v in 0..N_BITS {
        let x = llr[v];
        scratch.post[v] = x as i16;
        scratch.v2c[v] = [x; 3];
    }
    if let Some(a91) = try_extract(&scratch.post) {
        return Some(a91);
    }

    for _iter in 0..max_iters {
        // Check-node update (scaled min-sum with alpha = 0.75)
        for m in 0..M_BITS {
            let row = &LDPC_NM[m];
            let mut min1: i16 = 127;
            let mut min2: i16 = 127;
            let mut min1_j = 0usize;
            let mut sign_all: u8 = 0;
            let mut signs = [0u8; 7];

            for j in 0..7 {
                let v1 = row[j];
                if v1 == 0 {
                    continue;
                }
                let v = (v1 - 1) as usize;
                // Find which slot `k` in `LDPC_MN[v]` points to check `m + 1`
                let mn = &LDPC_MN[v];
                let m1 = (m + 1) as u8;
                let msg = if mn[0] == m1 {
                    scratch.v2c[v][0]
                } else if mn[1] == m1 {
                    scratch.v2c[v][1]
                } else {
                    scratch.v2c[v][2]
                } as i16;
                let s = if msg < 0 { 1u8 } else { 0u8 };
                signs[j] = s;
                sign_all ^= s;
                let a = msg.abs();
                if a < min1 {
                    min2 = min1;
                    min1 = a;
                    min1_j = j;
                } else if a < min2 {
                    min2 = a;
                }
            }
            // Scale by 3/4 (normalized min-sum, optimal for irregular degree 6-7 checks)
            let s1 = ((min1 * 3) >> 2).clamp(0, 120);
            let s2 = ((min2 * 3) >> 2).clamp(0, 120);
            for j in 0..7 {
                if row[j] == 0 {
                    scratch.c2v[m][j] = 0;
                    continue;
                }
                let mag = if j == min1_j { s2 } else { s1 };
                let out_s = sign_all ^ signs[j];
                scratch.c2v[m][j] = (if out_s != 0 { -mag } else { mag }) as i8;
            }
        }

        // Variable-node update + posterior accumulation
        for v in 0..N_BITS {
            let mn = &LDPC_MN[v];
            let v1 = (v + 1) as u8;
            let mut inc = [0i16; 3];
            for k in 0..3 {
                let m = (mn[k] - 1) as usize;
                let row = &LDPC_NM[m];
                let mut val = 0i16;
                for j in 0..7 {
                    if row[j] == v1 {
                        val = scratch.c2v[m][j] as i16;
                        break;
                    }
                }
                inc[k] = val;
            }
            let total = llr[v] as i16 + inc[0] + inc[1] + inc[2];
            scratch.post[v] = total;
            scratch.v2c[v][0] = (total - inc[0]).clamp(-120, 120) as i8;
            scratch.v2c[v][1] = (total - inc[1]).clamp(-120, 120) as i8;
            scratch.v2c[v][2] = (total - inc[2]).clamp(-120, 120) as i8;
        }

        if let Some(a91) = try_extract(&scratch.post) {
            return Some(a91);
        }
    }
    None
}
