//! FSE encoding (RFC 8878 §4.1): normalizing counts, describing the
//! distribution, and the encoder's state machine, which mirrors the decoding
//! table the decoder builds from the same description.

use alloc::{vec, vec::Vec};

use super::bits::BitWriter;

/// `floor(log2(x))` for `x > 0`.
pub(crate) const fn highbit(x: u32) -> u32 {
    31 - x.leading_zeros()
}

/// The accuracy log for `total` symbols over an alphabet ending at
/// `max_symbol`, as libzstd chooses it (`FSE_optimalTableLog`).
pub(crate) fn table_log(total: u32, max_symbol: usize, max_log: u8) -> u8 {
    let total = total.max(2);
    let source_bits = highbit(total - 1).saturating_sub(2);
    let min_bits = (highbit(total - 1) + 1).min(highbit(max_symbol.max(1) as u32) + 2);
    let mut log = u32::from(max_log).min(source_bits);
    log = log.max(min_bits);
    log.clamp(5, u32::from(max_log)) as u8
}

/// Scale `counts` to a distribution over `1 << log` in which every present
/// symbol has at least 1.
pub(crate) fn normalize(counts: &[u32], log: u8) -> Vec<i16> {
    let size = 1_u64 << log;
    let total: u64 = counts.iter().map(|&c| u64::from(c)).sum::<u64>().max(1);
    let mut norm: Vec<i16> = counts
        .iter()
        .map(|&c| {
            if c == 0 {
                0
            } else {
                ((u64::from(c) * size + total / 2) / total).max(1) as i16
            }
        })
        .collect();
    let sum: i64 = norm.iter().map(|&n| i64::from(n)).sum();
    let mut diff = size as i64 - sum;
    // Give or take the difference from the largest probabilities, which
    // changes the coding cost least.
    while diff != 0 {
        let mut order: Vec<usize> = (0..norm.len())
            .filter(|&s| norm.get(s).is_some_and(|&n| n > 0))
            .collect();
        order.sort_by_key(|&s| core::cmp::Reverse(norm.get(s).copied().unwrap_or(0)));
        let before = diff;
        for s in order {
            if diff == 0 {
                break;
            }
            if let Some(n) = norm.get_mut(s) {
                if diff > 0 {
                    *n += 1;
                    diff -= 1;
                } else if *n > 1 {
                    *n -= 1;
                    diff += 1;
                }
            }
        }
        if diff == before {
            break;
        }
    }
    norm
}

/// Describe a normalized distribution (§4.1.1), the inverse of the
/// decoder's `read_counts`.
pub(crate) fn write_counts(writer: &mut BitWriter, norm: &[i16], log: u8) {
    writer.add(u64::from(log - 5), 4);
    let mut remaining = (1_i32 << log) + 1;
    let mut threshold = 1_i32 << log;
    let mut bits = u32::from(log) + 1;
    let mut symbol = 0;
    let mut previous_zero = false;
    while remaining > 1 && symbol < norm.len() {
        if previous_zero {
            let mut start = symbol;
            while norm.get(symbol) == Some(&0) {
                symbol += 1;
            }
            while symbol >= start + 3 {
                start += 3;
                writer.add(3, 2);
            }
            writer.add((symbol - start) as u64, 2);
        }
        let count = i32::from(norm.get(symbol).copied().unwrap_or(0));
        symbol += 1;
        let max = 2 * threshold - 1 - remaining;
        remaining -= count.abs();
        let mut value = count + 1;
        if value >= threshold {
            value += max;
        }
        writer.add(value as u64, if value < max { bits - 1 } else { bits });
        previous_zero = value == 1;
        while remaining < threshold {
            bits -= 1;
            threshold >>= 1;
        }
    }
}

/// An FSE encoding table.
#[derive(Debug, Clone)]
pub(crate) struct Table {
    log: u8,
    states: Vec<u16>,
    /// Per symbol: `(delta_find_state, delta_bits)`.
    transforms: Vec<(i32, u32)>,
}

impl Table {
    /// Build the table for `norm`, which must be a valid distribution over
    /// `1 << log` (as [`normalize`] makes).
    pub(crate) fn new(norm: &[i16], log: u8) -> Self {
        if log == 0 {
            // RLE mode: the field's one symbol costs no bits at all.
            return Self {
                log,
                states: vec![1],
                transforms: vec![(0, 0); norm.len()],
            };
        }
        let size = 1_usize << log;
        let mut symbols = vec![0_u8; size];
        let mut cumulative = vec![0_u32; norm.len() + 1];
        let mut high = size;
        for (s, &n) in norm.iter().enumerate() {
            let previous = cumulative.get(s).copied().unwrap_or(0);
            if n == -1 {
                high -= 1;
                if let Some(cell) = symbols.get_mut(high) {
                    *cell = s as u8;
                }
            }
            if let Some(next) = cumulative.get_mut(s + 1) {
                *next = previous + if n == -1 { 1 } else { n.max(0) as u32 };
            }
        }
        // The same spread as the decoder's table.
        let step = (size >> 1) + (size >> 3) + 3;
        let mask = size - 1;
        let mut position = 0;
        for (s, &n) in norm.iter().enumerate() {
            for _ in 0..n.max(0) {
                if let Some(cell) = symbols.get_mut(position) {
                    *cell = s as u8;
                }
                position = (position + step) & mask;
                while position >= high {
                    position = (position + step) & mask;
                }
            }
        }
        let mut states = vec![0_u16; size];
        let mut next = cumulative.clone();
        for (u, &s) in symbols.iter().enumerate() {
            if let Some(slot) = next.get_mut(usize::from(s)) {
                if let Some(state) = states.get_mut(*slot as usize) {
                    *state = (size + u) as u16;
                }
                *slot += 1;
            }
        }
        let log32 = u32::from(log);
        let mut total = 0_i32;
        let transforms = norm
            .iter()
            .map(|&n| match n {
                0 => (0, ((log32 + 1) << 16) - (1 << log32)),
                -1 | 1 => {
                    let t = (total - 1, (log32 << 16) - (1 << log32));
                    total += 1;
                    t
                }
                _ => {
                    let n = n as u32;
                    let max_bits_out = log32 - highbit(n - 1);
                    let min_state_plus = n << max_bits_out;
                    let t = (total - n as i32, (max_bits_out << 16) - min_state_plus);
                    total += n as i32;
                    t
                }
            })
            .collect();
        Self {
            log,
            states,
            transforms,
        }
    }

    fn transform(&self, symbol: u8) -> (i32, u32) {
        self.transforms
            .get(usize::from(symbol))
            .copied()
            .unwrap_or((0, 0))
    }

    fn state(&self, index: i64) -> u32 {
        self.states
            .get(usize::try_from(index).unwrap_or(0))
            .copied()
            .map_or(0, u32::from)
    }
}

/// An encoder's state in a [`Table`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct State(u32);

impl State {
    /// Start with `symbol`, the last to be encoded and so the first decoded.
    pub(crate) fn new(table: &Table, symbol: u8) -> Self {
        let (find, delta) = table.transform(symbol);
        let bits = (delta + (1 << 15)) >> 16;
        let value = (bits << 16).wrapping_sub(delta);
        Self(table.state(i64::from(value >> bits) + i64::from(find)))
    }

    pub(crate) fn encode(&mut self, writer: &mut BitWriter, table: &Table, symbol: u8) {
        let (find, delta) = table.transform(symbol);
        let bits = (self.0.wrapping_add(delta)) >> 16;
        writer.add(u64::from(self.0), bits);
        self.0 = table.state(i64::from(self.0 >> bits) + i64::from(find));
    }

    pub(crate) fn flush(self, writer: &mut BitWriter, table: &Table) {
        writer.add(u64::from(self.0), u32::from(table.log));
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "tests operate on known-good values"
)]
mod tests {
    use super::*;
    use crate::zstd::bits::BackwardReader;
    use crate::zstd::fse::{self as decode, State as DecodeState, Table as DecodeTable};

    #[test]
    fn normalized_counts_sum_to_the_table() {
        for counts in [
            vec![1, 0, 0, 1],
            vec![1000, 1, 1, 1, 1],
            vec![5; 36],
            vec![0, 0, 7, 0, 3],
        ] {
            let total: u32 = counts.iter().sum();
            let log = table_log(total, counts.len() - 1, 9);
            let norm = normalize(&counts, log);
            assert_eq!(norm.iter().map(|&n| i32::from(n)).sum::<i32>(), 1 << log);
            for (c, n) in counts.iter().zip(&norm) {
                assert_eq!(*c == 0, *n == 0);
            }
        }
    }

    #[test]
    fn descriptions_parse_back() {
        for (norm, log) in [
            decode::LITERALS_DEFAULT,
            decode::MATCHES_DEFAULT,
            decode::OFFSETS_DEFAULT,
        ] {
            let mut writer = BitWriter::new();
            write_counts(&mut writer, norm, log);
            let bytes = writer.finish_forward();
            let (table, used) = DecodeTable::read(&bytes, 63, 9).unwrap();
            assert_eq!(used, bytes.len());
            assert_eq!(table, DecodeTable::build(norm, log).unwrap());
        }
        // Long runs of zeros use the repeat codes.
        let mut sparse = vec![0_i16; 40];
        sparse[0] = 16;
        sparse[39] = 16;
        let mut writer = BitWriter::new();
        write_counts(&mut writer, &sparse, 5);
        let bytes = writer.finish_forward();
        assert_eq!(
            DecodeTable::read(&bytes, 63, 9).unwrap().0,
            DecodeTable::build(&sparse, 5).unwrap()
        );
    }

    /// Encode a symbol sequence the way the sequences section does, and
    /// decode it with the decoder's table.
    #[test]
    fn encoder_and_decoder_states_agree() {
        let symbols: Vec<u8> = (0..500_u32)
            .map(|i| [0, 1, 1, 2, 3, 3, 3, 3, 4][(i * 7 % 9) as usize])
            .collect();
        let mut counts = vec![0_u32; 5];
        for &s in &symbols {
            counts[usize::from(s)] += 1;
        }
        for log in [5, 6, 9] {
            let norm = normalize(&counts, log);
            let table = Table::new(&norm, log);
            let mut writer = BitWriter::new();
            let (last, rest) = symbols.split_last().unwrap();
            let mut state = State::new(&table, *last);
            for &s in rest.iter().rev() {
                state.encode(&mut writer, &table, s);
            }
            state.flush(&mut writer, &table);
            let bytes = writer.finish_backward();

            let decode_table = DecodeTable::build(&norm, log).unwrap();
            let mut reader = BackwardReader::new(&bytes).unwrap();
            let mut state = DecodeState::new(&mut reader, &decode_table);
            for (i, &s) in symbols.iter().enumerate() {
                assert_eq!(state.symbol(&decode_table), s, "log {log}, symbol {i}");
                if i + 1 < symbols.len() {
                    state.update(&mut reader, &decode_table);
                }
            }
            assert!(reader.exhausted(), "log {log}");
        }
    }
}
