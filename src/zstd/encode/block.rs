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

/// The tables a decoder holds between blocks of a frame, which a block may
/// reuse instead of describing its own: the last Huffman code, and each
/// sequence field's last table (literal lengths, offsets, match lengths) as
/// normalized counts and accuracy log. A dictionary sets them for the first
/// block.
#[derive(Debug, Clone, Default)]
pub(crate) struct Entropy {
    pub(crate) huffman: Option<Code>,
    pub(crate) fields: [Option<(Vec<i16>, u8)>; 3],
}

/// Huffman-coded literals with `code`, with its description unless the
/// block reuses it (treeless); `None` where the streams do not fit.
fn huffman_literals(literals: &[u8], code: &Code, treeless: bool) -> Option<Vec<u8>> {
    let four = literals.len() >= 256;
    let streams = if four {
        code.four_streams(literals)?
    } else {
        code.stream(literals)
    };
    let description = if treeless {
        &[][..]
    } else {
        code.description()
    };
    let compressed = description.len() + streams.len();
    // One stream has 10-bit sizes.
    if !four && compressed >= 1024 {
        return None;
    }
    let mut out = Vec::with_capacity(compressed + 5);
    literals_header(
        &mut out,
        if treeless { 3 } else { 2 },
        literals.len(),
        Some((compressed, four)),
    );
    out.extend_from_slice(description);
    out.extend_from_slice(&streams);
    Some(out)
}

/// Append the literals section for `literals`: raw, RLE, Huffman-coded with
/// a new code, or with the previous one (treeless), whichever is smallest.
/// A new code becomes `entropy`'s Huffman code.
fn literals_section(out: &mut Vec<u8>, literals: &[u8], entropy: &mut Entropy) {
    if let Some((&first, rest)) = literals.split_first() {
        if literals.len() > 2 && rest.iter().all(|&b| b == first) {
            literals_header(out, 1, literals.len(), None);
            out.push(first);
            return;
        }
    }
    let mut best = Vec::with_capacity(literals.len() + 3);
    literals_header(&mut best, 0, literals.len(), None);
    best.extend_from_slice(literals);
    let mut new_code = None;
    // A new code only pays once there are enough literals to outweigh its
    // description.
    if literals.len() >= 64 {
        if let Some(code) = Code::new(literals) {
            if let Some(coded) = huffman_literals(literals, &code, false) {
                if coded.len() + 2 < best.len() {
                    best = coded;
                    new_code = Some(code);
                }
            }
        }
    }
    if let Some(code) = entropy.huffman.as_ref().filter(|c| c.covers(literals)) {
        if let Some(coded) = huffman_literals(literals, code, true) {
            if coded.len() <= best.len() {
                best = coded;
                new_code = None;
            }
        }
    }
    if let Some(code) = new_code {
        entropy.huffman = Some(code);
    }
    out.extend_from_slice(&best);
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
    /// The distribution the decoder holds afterwards; `None` when the
    /// block repeats the previous one.
    kept: Option<(Vec<i16>, u8)>,
}

/// Pick predefined, RLE, a described table, or the previous table (repeat)
/// for one field's codes.
fn choose(
    codes: &[u8],
    max_symbol: usize,
    max_log: u8,
    default: (&[i16], u8),
    previous: Option<&(Vec<i16>, u8)>,
) -> Choice {
    let mut counts = vec![0_u32; max_symbol + 1];
    for &c in codes {
        if let Some(n) = counts.get_mut(usize::from(c)) {
            *n += 1;
        }
    }
    let distinct: Vec<usize> = (0..counts.len())
        .filter(|&s| counts.get(s).is_some_and(|&c| c > 0))
        .collect();
    let repeat_cost = previous.and_then(|(norm, log)| cost(&counts, norm, *log));
    let repeat = |previous: &(Vec<i16>, u8)| Choice {
        mode: 3,
        table: Table::new(&previous.0, previous.1),
        header: Vec::new(),
        kept: None,
    };
    if let [only] = distinct[..] {
        if codes.len() > 2 {
            // Repeating an RLE table of the same symbol costs nothing.
            if let (Some(previous), Some(0)) = (previous, repeat_cost) {
                return repeat(previous);
            }
            return Choice {
                mode: 1,
                table: Table::new(&rle_norm(only), 0),
                header: vec![only as u8],
                kept: Some((rle_norm(only), 0)),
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
    let fresh = match (predefined_cost, custom) {
        (Some(p), Some(c)) if p <= c => None,
        (_, Some(c)) => Some(c),
        _ => None,
    };
    let fresh_cost = fresh.or(predefined_cost).unwrap_or(u64::MAX);
    if let (Some(previous), Some(r)) = (previous, repeat_cost) {
        if r <= fresh_cost {
            return repeat(previous);
        }
    }
    if fresh.is_some() {
        Choice {
            mode: 2,
            table: Table::new(&norm, log),
            header,
            kept: Some((norm, log)),
        }
    } else {
        Choice {
            mode: 0,
            table: Table::new(default.0, default.1),
            header: Vec::new(),
            kept: Some((default.0.to_vec(), default.1)),
        }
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

/// Append the sequences section (§3.1.1.3.2), updating `entropy`'s tables
/// to those the decoder will hold.
fn sequences_section(out: &mut Vec<u8>, sequences: &[Sequence], entropy: &mut Entropy) {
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
    let [ll_prev, of_prev, ml_prev] = &entropy.fields;
    let ll_choice = choose(
        &codes(&ll),
        35,
        9,
        predefined::LITERALS_DEFAULT,
        ll_prev.as_ref(),
    );
    let of_choice = choose(
        &codes(&of),
        31,
        8,
        predefined::OFFSETS_DEFAULT,
        of_prev.as_ref(),
    );
    let ml_choice = choose(
        &codes(&ml),
        52,
        9,
        predefined::MATCHES_DEFAULT,
        ml_prev.as_ref(),
    );
    for (slot, choice) in entropy
        .fields
        .iter_mut()
        .zip([&ll_choice, &of_choice, &ml_choice])
    {
        if let Some(kept) = &choice.kept {
            *slot = Some(kept.clone());
        }
    }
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
/// `entropy` is the tables the decoder holds before the block, and becomes
/// those it holds after; if the block is then stored instead, the caller
/// must restore it.
pub(crate) fn encode(literals: &[u8], sequences: &[Sequence], entropy: &mut Entropy) -> Vec<u8> {
    let mut out = Vec::new();
    literals_section(&mut out, literals, entropy);
    sequences_section(&mut out, sequences, entropy);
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
