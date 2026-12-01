//! A forward bit writer, least-significant bit first, for both of the
//! format's bit orders: closed with an end marker, its output is read
//! backward (§4.1); closed plain, forward (FSE table descriptions).

use alloc::vec::Vec;

#[derive(Debug, Default)]
pub(crate) struct BitWriter {
    out: Vec<u8>,
    acc: u64,
    count: u32,
}

impl BitWriter {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Append the low `bits` bits of `value` (at most 56).
    pub(crate) fn add(&mut self, value: u64, bits: u32) {
        if bits == 0 {
            return;
        }
        self.acc |= (value & ((1_u64 << bits) - 1)) << self.count;
        self.count += bits;
        while self.count >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.count -= 8;
        }
    }

    /// Close a stream to be read backward: an end marker, then padding.
    pub(crate) fn finish_backward(mut self) -> Vec<u8> {
        self.add(1, 1);
        self.finish_forward()
    }

    /// Close a stream to be read forward, padding the last byte with zeros.
    pub(crate) fn finish_forward(mut self) -> Vec<u8> {
        if self.count > 0 {
            self.out.push(self.acc as u8);
        }
        self.out
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "tests operate on known-good values")]
mod tests {
    use super::*;
    use crate::zstd::bits::{BackwardReader, ForwardReader};

    #[test]
    fn backward_streams_read_last_written_first() {
        let mut writer = BitWriter::new();
        let fields = [
            (5_u64, 3_u32),
            (0, 1),
            (0x1FFF, 13),
            (2, 2),
            (12_345_678, 24),
            (1, 1),
        ];
        for &(value, bits) in &fields {
            writer.add(value, bits);
        }
        let bytes = writer.finish_backward();
        let mut reader = BackwardReader::new(&bytes).unwrap();
        for &(value, bits) in fields.iter().rev() {
            assert_eq!(reader.read(bits), value);
        }
        assert!(reader.exhausted());
    }

    #[test]
    fn forward_streams_read_in_order() {
        let mut writer = BitWriter::new();
        writer.add(0b101, 3);
        writer.add(0x3FF, 10);
        let bytes = writer.finish_forward();
        let mut reader = ForwardReader::new(&bytes);
        assert_eq!(reader.read(3), 0b101);
        assert_eq!(reader.read(10), 0x3FF);
        assert_eq!(reader.bytes_used().unwrap(), 2);
    }
}
