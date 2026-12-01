//! A compressed block's body (RFC 8878 §3.1.1.3): the literals section and
//! the sequences section.

use alloc::{vec, vec::Vec};

use super::bits::BitWriter;
use super::fse::{self, State, Table, highbit};
use super::huffman::Code;
use super::matcher::Sequence;
use crate::zstd::fse as predefined;
use crate::zstd::sequences::{LITERAL_CODES, MATCH_CODES};

/// A literal length's code and extra bits: (code, extra value, extra bits).
fn literal_code(length: u32) -> (u8, u32, u32) {
    if length < 16 {
        return (length as u8, 0, 0);
    }
    let index = LITERAL_CODES
        .iter()
        .rposition(|&(base, _)| base <= length)
        .unwrap_or(0);
    let (base, bits) = LITERAL_CODES.get(index).copied().unwrap_or((16, 1));
    (16 + index as u8, length - base, u32::from(bits))
}

/// A match length's code and extra bits.
fn match_code(length: u32) -> (u8, u32, u32) {
    if length < 35 {
        return ((length - 3) as u8, 0, 0);
    }
    let index = MATCH_CODES
        .iter()
        .rposition(|&(base, _)| base <= length)
        .unwrap_or(0);
    let (base, bits) = MATCH_CODES.get(index).copied().unwrap_or((35, 1));
    (32 + index as u8, length - base, u32::from(bits))
}

/// An offset value's code and extra bits.
fn offset_code(value: u32) -> (u8, u32, u32) {
    let code = highbit(value);
    (code as u8, value - (1 << code), code)
}

/// The literals section header (§3.1.1.3.1.1).
fn literals_header(out: &mut Vec<u8>, kind: u8, size: usize, compressed: Option<(usize, bool)>) {
    match compressed {
        None => {
            let size = size as u32;
            if size < 32 {
                out.push(kind | (size << 3) as u8);
            } else if size < 4096 {
                out.extend_from_slice(
                    &((u32::from(kind) | 1 << 2 | size << 4) as u16).to_le_bytes(),
                );
            } else {
                let v = u32::from(kind) | 3 << 2 | size << 4;
                out.extend_from_slice(&v.to_le_bytes()[..3]);
            }
        }
        Some((compressed, four)) => {
            let largest = size.max(compressed);
            let (format, bits, bytes) = if !four {
                (0, 10, 3)
            } else if largest < 1024 {
                (1, 10, 3)
            } else if largest < 16_384 {
                (2, 14, 4)
            } else {
                (3, 18, 5)
            };
            let v = u64::from(kind)
                | format << 2
                | (size as u64) << 4
                | (compressed as u64) << (4 + bits);
            out.extend_from_slice(v.to_le_bytes().get(..bytes).unwrap_or(&[]));
        }
    }
}

/// Append the literals section for `literals`.
fn literals_section(out: &mut Vec<u8>, literals: &[u8]) {
    let raw = |out: &mut Vec<u8>| {
        literals_header(out, 0, literals.len(), None);
        out.extend_from_slice(literals);
    };
    if let Some((&first, rest)) = literals.split_first() {
        if literals.len() > 2 && rest.iter().all(|&b| b == first) {
            literals_header(out, 1, literals.len(), None);
            out.push(first);
            return;
        }
    }
    // Huffman only pays once there are enough literals to outweigh the tree.
    let Some(code) = (literals.len() >= 64)
        .then(|| Code::new(literals))
        .flatten()
    else {
        return raw(out);
    };
    let four = literals.len() >= 256;
    let streams = if four {
        code.four_streams(literals)
    } else {
        Some(code.stream(literals))
    };
    let Some(streams) = streams else {
        return raw(out);
    };
    let compressed = code.description().len() + streams.len();
    if compressed + 2 >= literals.len() || (!four && compressed >= 1024) {
        return raw(out);
    }
    literals_header(out, 2, literals.len(), Some((compressed, four)));
    out.extend_from_slice(code.description());
    out.extend_from_slice(&streams);
}

/// `log2(x)` in 1/256ths of a bit, approximately, for cost estimates.
fn log2_fixed(x: u32) -> u32 {
    if x == 0 {
        return 0;
    }
    let hb = highbit(x);
    let fraction = if hb >= 8 {
        (x >> (hb - 8)) & 0xFF
    } else {
        (x << (8 - hb)) & 0xFF
    };
    hb * 256 + fraction
}

/// Estimated bits (×256) to code `counts` with distribution `norm`.
fn cost(counts: &[u32], norm: &[i16], log: u8) -> Option<u64> {
    let mut total = 0_u64;
    for (s, &c) in counts.iter().enumerate() {
        if c == 0 {
            continue;
        }
        let n = *norm.get(s)?;
        if n == 0 {
            return None;
        }
        let p = if n == -1 { 1 } else { n as u32 };
        total += u64::from(c) * u64::from(u32::from(log) * 256 - log2_fixed(p));
    }
    Some(total)
}

/// One field's chosen coding.
struct Choice {
    mode: u8,
    table: Table,
    /// RLE byte or table description to emit.
    header: Vec<u8>,
}

/// Pick predefined, RLE or a described table for one field's codes.
fn choose(codes: &[u8], max_symbol: usize, max_log: u8, default: (&[i16], u8)) -> Choice {
    let mut counts = vec![0_u32; max_symbol + 1];
    for &c in codes {
        if let Some(n) = counts.get_mut(usize::from(c)) {
            *n += 1;
        }
    }
    let distinct: Vec<usize> = (0..counts.len())
        .filter(|&s| counts.get(s).is_some_and(|&c| c > 0))
        .collect();
    if let [only] = distinct[..] {
        if codes.len() > 2 {
            return Choice {
                mode: 1,
                table: Table::new(&rle_norm(only), 0),
                header: vec![only as u8],
            };
        }
    }
    let predefined_cost = cost(&counts, default.0, default.1);
    let last = distinct.last().copied().unwrap_or(0);
    let used = counts.get(..=last).unwrap_or(&[]);
    let log = fse::table_log(codes.len() as u32, last, max_log);
    let norm = fse::normalize(used, log);
    let mut writer = BitWriter::new();
    fse::write_counts(&mut writer, &norm, log);
    let header = writer.finish_forward();
    let custom = cost(used, &norm, log).map(|c| c + header.len() as u64 * 8 * 256);
    match (predefined_cost, custom) {
        (Some(p), Some(c)) if p <= c => Choice {
            mode: 0,
            table: Table::new(default.0, default.1),
            header: Vec::new(),
        },
        (_, Some(_)) => Choice {
            mode: 2,
            table: Table::new(&norm, log),
            header,
        },
        _ => Choice {
            mode: 0,
            table: Table::new(default.0, default.1),
            header: Vec::new(),
        },
    }
}

/// A distribution with one symbol: its whole (single-cell) table.
fn rle_norm(symbol: usize) -> Vec<i16> {
    let mut norm = vec![0_i16; symbol + 1];
    if let Some(n) = norm.get_mut(symbol) {
        *n = 1;
    }
    norm
}

/// Append the sequences section (§3.1.1.3.2).
fn sequences_section(out: &mut Vec<u8>, sequences: &[Sequence]) {
    let n = sequences.len();
    if n < 128 {
        out.push(n as u8);
    } else if n < 0x7F00 {
        out.extend_from_slice(&[((n >> 8) + 128) as u8, n as u8]);
    } else {
        out.push(255);
        out.extend_from_slice(&((n - 0x7F00) as u16).to_le_bytes());
    }
    if n == 0 {
        return;
    }
    let ll: Vec<(u8, u32, u32)> = sequences.iter().map(|s| literal_code(s.literals)).collect();
    let ml: Vec<(u8, u32, u32)> = sequences.iter().map(|s| match_code(s.length)).collect();
    let of: Vec<(u8, u32, u32)> = sequences
        .iter()
        .map(|s| offset_code(s.offset_value))
        .collect();
    let codes = |v: &[(u8, u32, u32)]| v.iter().map(|c| c.0).collect::<Vec<u8>>();
    let ll_choice = choose(&codes(&ll), 35, 9, predefined::LITERALS_DEFAULT);
    let of_choice = choose(&codes(&of), 31, 8, predefined::OFFSETS_DEFAULT);
    let ml_choice = choose(&codes(&ml), 52, 9, predefined::MATCHES_DEFAULT);
    out.push(ll_choice.mode << 6 | of_choice.mode << 4 | ml_choice.mode << 2);
    out.extend_from_slice(&ll_choice.header);
    out.extend_from_slice(&of_choice.header);
    out.extend_from_slice(&ml_choice.header);

    // Written last-first: the decoder reads the first sequence first.
    let (lt, ot, mt) = (&ll_choice.table, &of_choice.table, &ml_choice.table);
    let mut writer = BitWriter::new();
    let last = n - 1;
    let (Some(&l), Some(&o), Some(&m)) = (ll.get(last), of.get(last), ml.get(last)) else {
        return;
    };
    let mut ml_state = State::new(mt, m.0);
    let mut of_state = State::new(ot, o.0);
    let mut ll_state = State::new(lt, l.0);
    writer.add(u64::from(l.1), l.2);
    writer.add(u64::from(m.1), m.2);
    writer.add(u64::from(o.1), o.2);
    for i in (0..last).rev() {
        let (Some(&l), Some(&o), Some(&m)) = (ll.get(i), of.get(i), ml.get(i)) else {
            continue;
        };
        // The decoder updates literal, match, then offset state; so these go
        // in the reverse order, then the extra bits it reads first.
        of_state.encode(&mut writer, ot, o.0);
        ml_state.encode(&mut writer, mt, m.0);
        ll_state.encode(&mut writer, lt, l.0);
        writer.add(u64::from(l.1), l.2);
        writer.add(u64::from(m.1), m.2);
        writer.add(u64::from(o.1), o.2);
    }
    ml_state.flush(&mut writer, mt);
    of_state.flush(&mut writer, ot);
    ll_state.flush(&mut writer, lt);
    out.extend(writer.finish_backward());
}

/// A compressed block's body for `sequences`, with `literals` the bytes they
/// and the trailing run take from the input.
pub(crate) fn encode(literals: &[u8], sequences: &[Sequence]) -> Vec<u8> {
    let mut out = Vec::new();
    literals_section(&mut out, literals);
    sequences_section(&mut out, sequences);
    out
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;

    #[test]
    fn length_codes_invert_the_decoders_tables() {
        use crate::zstd::sequences::{LITERAL_CODES, MATCH_CODES};
        for length in 0..70_000 {
            let (code, extra, bits) = literal_code(length);
            let (base, b) = if code < 16 {
                (u32::from(code), 0)
            } else {
                LITERAL_CODES[usize::from(code) - 16]
            };
            assert_eq!(
                (base + extra, u32::from(b)),
                (length, bits),
                "literal length {length}"
            );
            assert!(extra < 1 << bits.max(1) || bits == 0);
        }
        for length in 3..70_000 {
            let (code, extra, bits) = match_code(length);
            let (base, b) = if code < 32 {
                (u32::from(code) + 3, 0)
            } else {
                MATCH_CODES[usize::from(code) - 32]
            };
            assert_eq!(
                (base + extra, u32::from(b)),
                (length, bits),
                "match length {length}"
            );
        }
        assert_eq!(offset_code(1), (0, 0, 0));
        assert_eq!(offset_code(5), (2, 1, 2));
    }

    #[test]
    fn literal_headers_decode() {
        for (size, compressed) in [
            (5, None),
            (31, None),
            (32, None),
            (4095, None),
            (4096, None),
            (100_000, None),
            (200, Some((150, false))),
            (500, Some((400, true))),
            (2000, Some((1500, true))),
            (100_000, Some((60_000, true))),
        ] {
            let mut out = Vec::new();
            literals_header(
                &mut out,
                if compressed.is_some() { 2 } else { 0 },
                size,
                compressed,
            );
            let first = out[0];
            let format = first >> 2 & 3;
            let value = out.iter().rev().fold(0_u64, |v, &b| v << 8 | u64::from(b));
            let decoded = if compressed.is_none() {
                match format {
                    0 | 2 => (u64::from(first >> 3), 1),
                    1 => (value >> 4 & 0xFFF, 2),
                    _ => (value >> 4 & 0xF_FFFF, 3),
                }
            } else {
                let bits = [10, 10, 14, 18][usize::from(format)];
                (
                    value >> 4 & ((1 << bits) - 1),
                    [3, 3, 4, 5][usize::from(format)],
                )
            };
            assert_eq!(decoded, (size as u64, out.len()), "size {size}");
        }
    }
}
