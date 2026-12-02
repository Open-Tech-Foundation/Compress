//! The checksums the formats carry: CRC-32, CRC-32C, Adler-32, XXH32 and
//! XXH64.
//!
//! PNG and gzip put a CRC-32 on their data (PNG spec §5.5, RFC 1952), zlib an
//! Adler-32 (RFC 1950 §2.2), Zstandard the low 32 bits of an XXH64
//! (RFC 8878 §3.1.1), Snappy's framing format a masked CRC-32C, and LZ4's
//! frame format XXH32s. All are computed incrementally, so a streaming decoder
//! verifies as bytes arrive rather than buffering to check afterwards.

/// The CRC-32 lookup table, built at compile time.
///
/// The polynomial is the reflected `0xEDB8_8320`, as PNG and zlib both use.
const CRC_TABLE: [u32; 256] = crc_table(0xEDB8_8320);

/// The CRC-32C (Castagnoli) lookup table: the reflected polynomial
/// `0x82F6_3B78`, as RFC 3720 (iSCSI) and Snappy's framing format use.
const CRC32C_TABLE: [u32; 256] = crc_table(0x82F6_3B78);

/// A byte-at-a-time table for the reflected CRC with `polynomial`.
#[allow(
    clippy::indexing_slicing,
    reason = "a const fn cannot use get_mut; n < 256 is a loop invariant"
)]
const fn crc_table(polynomial: u32) -> [u32; 256] {
    let mut table = [0_u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                polynomial ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
}

/// An incremental CRC-32, as specified for PNG chunks.
#[derive(Debug, Clone, Copy)]
pub struct Crc32 {
    state: u32,
}

impl Crc32 {
    /// A fresh checksum.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    /// Fold `bytes` into the checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        let mut state = self.state;
        for &byte in bytes {
            let index = ((state ^ u32::from(byte)) & 0xFF) as usize;
            // The index is masked to 8 bits, so the table lookup is total; the
            // fallback keeps the code panic-free without an unreachable claim.
            let entry = CRC_TABLE.get(index).copied().unwrap_or(0);
            state = entry ^ (state >> 8);
        }
        self.state = state;
    }

    /// The checksum of everything folded in so far.
    #[must_use]
    pub const fn finish(self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }

    /// The checksum of `bytes` in one call.
    #[must_use]
    pub fn of(bytes: &[u8]) -> u32 {
        let mut crc = Self::new();
        crc.update(bytes);
        crc.finish()
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

/// An incremental CRC-32C (Castagnoli), as Snappy's framing format and
/// iSCSI (RFC 3720 §B.4) use.
#[derive(Debug, Clone, Copy)]
pub struct Crc32c {
    state: u32,
}

impl Crc32c {
    /// A fresh checksum.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    /// Fold `bytes` into the checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        let mut state = self.state;
        for &byte in bytes {
            let index = ((state ^ u32::from(byte)) & 0xFF) as usize;
            let entry = CRC32C_TABLE.get(index).copied().unwrap_or(0);
            state = entry ^ (state >> 8);
        }
        self.state = state;
    }

    /// The checksum of everything folded in so far.
    #[must_use]
    pub const fn finish(self) -> u32 {
        self.state ^ 0xFFFF_FFFF
    }

    /// The checksum of `bytes` in one call.
    #[must_use]
    pub fn of(bytes: &[u8]) -> u32 {
        let mut crc = Self::new();
        crc.update(bytes);
        crc.finish()
    }
}

impl Default for Crc32c {
    fn default() -> Self {
        Self::new()
    }
}

/// An incremental Adler-32, as specified for zlib streams.
#[derive(Debug, Clone, Copy)]
pub struct Adler32 {
    a: u32,
    b: u32,
}

impl Adler32 {
    /// The largest run of bytes that cannot overflow the accumulators.
    const CHUNK: usize = 5552;
    /// The modulus: the largest prime below 2^16.
    const BASE: u32 = 65521;

    /// A fresh checksum.
    #[must_use]
    pub const fn new() -> Self {
        Self { a: 1, b: 0 }
    }

    /// Fold `bytes` into the checksum.
    pub fn update(&mut self, bytes: &[u8]) {
        // Deferring the modulo to chunk boundaries is the standard trick: 5552
        // bytes of 0xFF cannot overflow a u32, so the reduction is exact.
        for chunk in bytes.chunks(Self::CHUNK) {
            let (mut a, mut b) = (self.a, self.b);
            for &byte in chunk {
                a += u32::from(byte);
                b += a;
            }
            self.a = a % Self::BASE;
            self.b = b % Self::BASE;
        }
    }

    /// The checksum of everything folded in so far.
    #[must_use]
    pub const fn finish(self) -> u32 {
        (self.b << 16) | self.a
    }

    /// The checksum of `bytes` in one call.
    #[must_use]
    pub fn of(bytes: &[u8]) -> u32 {
        let mut adler = Self::new();
        adler.update(bytes);
        adler.finish()
    }
}

impl Default for Adler32 {
    fn default() -> Self {
        Self::new()
    }
}

/// XXH32's five primes.
const Q1: u32 = 0x9E37_79B1;
const Q2: u32 = 0x85EB_CA77;
const Q3: u32 = 0xC2B2_AE3D;
const Q4: u32 = 0x27D4_EB2F;
const Q5: u32 = 0x1656_67B1;

/// XXH32, the 32-bit xxHash (as its reference specification defines it),
/// which LZ4's frame format uses for its header, block and content checks.
#[derive(Debug, Clone)]
pub struct Xxh32 {
    seed: u32,
    lanes: [u32; 4],
    /// Bytes not yet making a full 16-byte stripe.
    buffer: [u8; 16],
    buffered: usize,
    total: u64,
}

impl Xxh32 {
    /// A hasher with `seed` (LZ4 uses 0).
    #[must_use]
    pub const fn new(seed: u32) -> Self {
        Self {
            seed,
            lanes: [
                seed.wrapping_add(Q1).wrapping_add(Q2),
                seed.wrapping_add(Q2),
                seed,
                seed.wrapping_sub(Q1),
            ],
            buffer: [0; 16],
            buffered: 0,
            total: 0,
        }
    }

    const fn round(acc: u32, input: u32) -> u32 {
        acc.wrapping_add(input.wrapping_mul(Q2))
            .rotate_left(13)
            .wrapping_mul(Q1)
    }

    fn stripe(&mut self, stripe: &[u8]) {
        for (lane, word) in self.lanes.iter_mut().zip(stripe.chunks_exact(4)) {
            let mut bytes = [0; 4];
            bytes.copy_from_slice(word);
            *lane = Self::round(*lane, u32::from_le_bytes(bytes));
        }
    }

    /// Add `bytes` to the hash.
    pub fn update(&mut self, mut bytes: &[u8]) {
        self.total = self.total.wrapping_add(bytes.len() as u64);
        if self.buffered > 0 {
            let n = (16 - self.buffered).min(bytes.len());
            if let (Some(slot), Some(head)) = (
                self.buffer.get_mut(self.buffered..self.buffered + n),
                bytes.get(..n),
            ) {
                slot.copy_from_slice(head);
            }
            self.buffered += n;
            bytes = bytes.get(n..).unwrap_or(&[]);
            if self.buffered < 16 {
                return;
            }
            let stripe = self.buffer;
            self.stripe(&stripe);
            self.buffered = 0;
        }
        let mut stripes = bytes.chunks_exact(16);
        for stripe in &mut stripes {
            self.stripe(stripe);
        }
        let rest = stripes.remainder();
        if let Some(slot) = self.buffer.get_mut(..rest.len()) {
            slot.copy_from_slice(rest);
        }
        self.buffered = rest.len();
    }

    /// The hash of everything added so far.
    #[must_use]
    pub fn finish(&self) -> u32 {
        let [v1, v2, v3, v4] = self.lanes;
        let mut h = if self.total >= 16 {
            v1.rotate_left(1)
                .wrapping_add(v2.rotate_left(7))
                .wrapping_add(v3.rotate_left(12))
                .wrapping_add(v4.rotate_left(18))
        } else {
            self.seed.wrapping_add(Q5)
        };
        // The length, modulo 2^32, as the reference adds it.
        h = h.wrapping_add(self.total as u32);
        let tail = self.buffer.get(..self.buffered).unwrap_or(&[]);
        let mut words = tail.chunks_exact(4);
        for word in &mut words {
            let mut bytes = [0; 4];
            bytes.copy_from_slice(word);
            h = h
                .wrapping_add(u32::from_le_bytes(bytes).wrapping_mul(Q3))
                .rotate_left(17)
                .wrapping_mul(Q4);
        }
        for &byte in words.remainder() {
            h = h
                .wrapping_add(u32::from(byte).wrapping_mul(Q5))
                .rotate_left(11)
                .wrapping_mul(Q1);
        }
        h ^= h >> 15;
        h = h.wrapping_mul(Q2);
        h ^= h >> 13;
        h = h.wrapping_mul(Q3);
        h ^ (h >> 16)
    }

    /// The hash of `bytes` with `seed`, in one call.
    #[must_use]
    pub fn of(bytes: &[u8], seed: u32) -> u32 {
        let mut hasher = Self::new(seed);
        hasher.update(bytes);
        hasher.finish()
    }
}

/// XXH64's five primes.
const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;
const P5: u64 = 0x27D4_EB2F_1656_67C5;

/// XXH64, the 64-bit xxHash (as specified by its reference implementation and
/// used by Zstandard's content checksum).
#[derive(Debug, Clone)]
pub struct Xxh64 {
    seed: u64,
    lanes: [u64; 4],
    /// Bytes not yet making a full 32-byte stripe.
    buffer: [u8; 32],
    buffered: usize,
    total: u64,
}

impl Xxh64 {
    /// A hasher with `seed` (Zstandard uses 0).
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self {
            seed,
            lanes: [
                seed.wrapping_add(P1).wrapping_add(P2),
                seed.wrapping_add(P2),
                seed,
                seed.wrapping_sub(P1),
            ],
            buffer: [0; 32],
            buffered: 0,
            total: 0,
        }
    }

    const fn round(acc: u64, input: u64) -> u64 {
        acc.wrapping_add(input.wrapping_mul(P2))
            .rotate_left(31)
            .wrapping_mul(P1)
    }

    const fn merge(acc: u64, lane: u64) -> u64 {
        (acc ^ Self::round(0, lane))
            .wrapping_mul(P1)
            .wrapping_add(P4)
    }

    fn stripe(&mut self, stripe: &[u8; 32]) {
        for (lane, word) in self.lanes.iter_mut().zip(stripe.chunks_exact(8)) {
            let mut bytes = [0; 8];
            bytes.copy_from_slice(word);
            *lane = Self::round(*lane, u64::from_le_bytes(bytes));
        }
    }

    /// Add `bytes` to the hash.
    pub fn update(&mut self, mut bytes: &[u8]) {
        self.total = self.total.wrapping_add(bytes.len() as u64);
        if self.buffered > 0 {
            let take = (32 - self.buffered).min(bytes.len());
            let (head, rest) = bytes.split_at(take);
            if let Some(slot) = self.buffer.get_mut(self.buffered..self.buffered + take) {
                slot.copy_from_slice(head);
            }
            self.buffered += take;
            bytes = rest;
            if self.buffered < 32 {
                return;
            }
            let stripe = self.buffer;
            self.stripe(&stripe);
            self.buffered = 0;
        }
        let mut stripes = bytes.chunks_exact(32);
        for chunk in &mut stripes {
            let mut stripe = [0; 32];
            stripe.copy_from_slice(chunk);
            self.stripe(&stripe);
        }
        let rest = stripes.remainder();
        if let Some(slot) = self.buffer.get_mut(..rest.len()) {
            slot.copy_from_slice(rest);
        }
        self.buffered = rest.len();
    }

    /// The hash of everything added.
    #[must_use]
    pub fn finish(&self) -> u64 {
        let [v1, v2, v3, v4] = self.lanes;
        let mut h = if self.total >= 32 {
            let mut h = v1
                .rotate_left(1)
                .wrapping_add(v2.rotate_left(7))
                .wrapping_add(v3.rotate_left(12))
                .wrapping_add(v4.rotate_left(18));
            for lane in self.lanes {
                h = Self::merge(h, lane);
            }
            h
        } else {
            self.seed.wrapping_add(P5)
        };
        h = h.wrapping_add(self.total);
        let tail = self.buffer.get(..self.buffered).unwrap_or(&[]);
        let mut words = tail.chunks_exact(8);
        for word in &mut words {
            let mut bytes = [0; 8];
            bytes.copy_from_slice(word);
            h ^= Self::round(0, u64::from_le_bytes(bytes));
            h = h.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        }
        let mut rest = words.remainder();
        if rest.len() >= 4 {
            let mut bytes = [0; 4];
            bytes.copy_from_slice(rest.get(..4).unwrap_or(&[0; 4]));
            h ^= u64::from(u32::from_le_bytes(bytes)).wrapping_mul(P1);
            h = h.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
            rest = rest.get(4..).unwrap_or(&[]);
        }
        for &byte in rest {
            h ^= u64::from(byte).wrapping_mul(P5);
            h = h.rotate_left(11).wrapping_mul(P1);
        }
        h ^= h >> 33;
        h = h.wrapping_mul(P2);
        h ^= h >> 29;
        h = h.wrapping_mul(P3);
        h ^ (h >> 32)
    }

    /// The hash of `bytes` with `seed`, in one call.
    #[must_use]
    pub fn of(bytes: &[u8], seed: u64) -> u64 {
        let mut hasher = Self::new(seed);
        hasher.update(bytes);
        hasher.finish()
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    reason = "tests operate on known-good values and assert shapes directly"
)]
mod tests {
    use alloc::{vec, vec::Vec};

    use super::*;

    #[test]
    fn crc32_matches_known_vectors() {
        // Vectors from the zlib and PNG test suites.
        assert_eq!(Crc32::of(b""), 0x0000_0000);
        assert_eq!(Crc32::of(b"a"), 0xE8B7_BE43);
        assert_eq!(Crc32::of(b"abc"), 0x3524_41C2);
        assert_eq!(Crc32::of(b"123456789"), 0xCBF4_3926);
        assert_eq!(
            Crc32::of(b"IEND"),
            0xAE42_6082,
            "the IEND chunk CRC in every PNG"
        );
    }

    /// Values from the xxHash reference implementation and its documented
    /// examples; split every way, to cover the stripe buffer.
    #[test]
    fn xxh32_matches_known_vectors() {
        assert_eq!(Xxh32::of(b"", 0), 0x02CC_5D05);
        assert_eq!(Xxh32::of(b"a", 0), 0x550D_7456);
        assert_eq!(Xxh32::of(b"abc", 0), 0x32D1_53FF);
        assert_eq!(
            Xxh32::of(b"Nobody inspects the spammish repetition", 0),
            0xE229_3B2F
        );
        let long: Vec<u8> = (0..1000_u32).map(|i| (i * 7) as u8).collect();
        let once = Xxh32::of(&long, 0x1234);
        for split in [0, 1, 3, 15, 16, 17, 33, 999] {
            let mut h = Xxh32::new(0x1234);
            h.update(&long[..split]);
            h.update(&long[split..]);
            assert_eq!(h.finish(), once, "split at {split}");
        }
    }

    /// RFC 3720 §B.4's vectors, and the common check value.
    #[test]
    fn crc32c_matches_known_vectors() {
        assert_eq!(Crc32c::of(b""), 0);
        assert_eq!(Crc32c::of(b"123456789"), 0xE306_9283);
        assert_eq!(Crc32c::of(&[0; 32]), 0x8A91_36AA);
        assert_eq!(Crc32c::of(&[0xFF; 32]), 0x62A8_AB43);
        let ascending: Vec<u8> = (0..32).collect();
        assert_eq!(Crc32c::of(&ascending), 0x46DD_794E);
        let descending: Vec<u8> = (0..32).rev().collect();
        assert_eq!(Crc32c::of(&descending), 0x113F_DB5C);
        let mut crc = Crc32c::new();
        crc.update(b"1234");
        crc.update(b"56789");
        assert_eq!(crc.finish(), 0xE306_9283);
    }

    #[test]
    fn crc32_is_incremental() {
        let data = b"the quick brown fox jumps over the lazy dog";
        let once = Crc32::of(data);
        for split in 0..data.len() {
            let mut crc = Crc32::new();
            crc.update(&data[..split]);
            crc.update(&data[split..]);
            assert_eq!(crc.finish(), once, "split at {split}");
        }
    }

    #[test]
    fn adler32_matches_known_vectors() {
        // Vectors from RFC 1950 and zlib's test suite.
        assert_eq!(Adler32::of(b""), 0x0000_0001);
        assert_eq!(Adler32::of(b"a"), 0x0062_0062);
        assert_eq!(Adler32::of(b"abc"), 0x024D_0127);
        assert_eq!(Adler32::of(b"123456789"), 0x091E_01DE);
        assert_eq!(Adler32::of(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn adler32_is_incremental() {
        let data: Vec<u8> = (0..1000).map(|i| (i % 251) as u8).collect();
        let once = Adler32::of(&data);
        for split in [0, 1, 7, 499, 999, 1000] {
            let mut adler = Adler32::new();
            adler.update(&data[..split]);
            adler.update(&data[split..]);
            assert_eq!(adler.finish(), once, "split at {split}");
        }
    }

    #[test]
    fn adler32_survives_runs_longer_than_the_chunk_window() {
        // The deferred-modulo trick is only valid within 5552 bytes; this
        // checks the chunking that keeps it valid for longer inputs.
        let data = vec![0xFF_u8; 5552 * 3 + 17];
        let once = Adler32::of(&data);
        let mut adler = Adler32::new();
        for piece in data.chunks(1000) {
            adler.update(piece);
        }
        assert_eq!(adler.finish(), once);
        // And it stays within the modulus.
        assert!(once & 0xFFFF < Adler32::BASE);
        assert!(once >> 16 < Adler32::BASE);
    }

    #[test]
    fn empty_updates_change_nothing() {
        let mut crc = Crc32::new();
        crc.update(b"abc");
        crc.update(b"");
        assert_eq!(crc.finish(), Crc32::of(b"abc"));

        let mut adler = Adler32::new();
        adler.update(b"abc");
        adler.update(b"");
        assert_eq!(adler.finish(), Adler32::of(b"abc"));
    }

    #[test]
    fn defaults_are_fresh_checksums() {
        assert_eq!(Crc32::default().finish(), Crc32::new().finish());
        assert_eq!(Adler32::default().finish(), Adler32::new().finish());
    }

    /// Values from the xxHash reference implementation's sanity checks.
    #[test]
    fn xxh64_reference_values() {
        assert_eq!(Xxh64::of(b"", 0), 0xEF46_DB37_51D8_E999);
        assert_eq!(Xxh64::of(b"abc", 0), 0x44BC_2CF5_AD77_0999);
        assert_eq!(
            Xxh64::of(b"Nobody inspects the spammish repetition", 0),
            0xFBCE_A83C_8A37_8BF1
        );
    }

    #[test]
    fn xxh64_incremental_matches_one_shot() {
        let data: Vec<u8> = (0..1000_u32).map(|i| (i * 31 + i / 7) as u8).collect();
        for seed in [0, 1, u64::MAX] {
            let whole = Xxh64::of(&data, seed);
            for split in [1, 3, 31, 32, 33, 64, 100] {
                let mut hasher = Xxh64::new(seed);
                for piece in data.chunks(split) {
                    hasher.update(piece);
                }
                assert_eq!(hasher.finish(), whole, "split {split}");
            }
        }
    }
}
