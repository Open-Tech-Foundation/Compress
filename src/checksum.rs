//! The checksums the formats carry: CRC-32, CRC-32C, Adler-32, XXH32 and
//! XXH64; and XXH3, which none does, for general use (cache keys, `ETag`s,
//! sharding), so a program needs no other crate for these.
//!
//! PNG and gzip put a CRC-32 on their data (PNG spec §5.5, RFC 1952), zlib an
//! Adler-32 (RFC 1950 §2.2), Zstandard the low 32 bits of an XXH64
//! (RFC 8878 §3.1.1), Snappy's framing format a masked CRC-32C, and LZ4's
//! frame format XXH32s. All are computed incrementally, so a streaming decoder
//! verifies as bytes arrive rather than buffering to check afterwards.
//!
//! All are safe Rust without SIMD intrinsics: CRCs sixteen bytes per step from
//! tables, Adler-32 in lanes a compiler can vectorize, the xxHashes as their
//! reference implementation's scalar code. Each matches its reference (`tests/reference_checksums.rs`).

/// The CRC-32 tables: the reflected polynomial `0xEDB8_8320`, as PNG and
/// zlib both use.
static CRC_TABLES: [[u32; 256]; 16] = crc_tables(0xEDB8_8320);

/// The CRC-32C (Castagnoli) tables: the reflected polynomial `0x82F6_3B78`,
/// as RFC 3720 (iSCSI) and Snappy's framing format use.
static CRC32C_TABLES: [[u32; 256]; 16] = crc_tables(0x82F6_3B78);

/// Tables for the reflected CRC with `polynomial`, sixteen bytes at a time
/// ("slicing-by-16"): `[0]` is the classic byte table, and `[k]` advances a
/// byte's contribution past `k` more bytes, so sixteen input bytes fold in
/// with sixteen independent lookups instead of a chain of sixteen.
#[allow(
    clippy::indexing_slicing,
    reason = "a const fn cannot use get_mut; every index is a loop bound below 16 or 256"
)]
const fn crc_tables(polynomial: u32) -> [[u32; 256]; 16] {
    let mut tables = [[0_u32; 256]; 16];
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
        tables[0][n] = c;
        n += 1;
    }
    let mut k = 1;
    while k < 16 {
        let mut n = 0;
        while n < 256 {
            let previous = tables[k - 1][n];
            tables[k][n] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            n += 1;
        }
        k += 1;
    }
    tables
}

/// Fold `bytes` into the reflected CRC `state` with `tables`.
fn crc_update(tables: &[[u32; 256]; 16], mut state: u32, bytes: &[u8]) -> u32 {
    // `index` masks to a byte, so every lookup is in bounds; `get` keeps the
    // code panic-free and compiles to the same unchecked load.
    let at = |k: usize, index: u32| -> u32 {
        tables
            .get(k)
            .and_then(|t| t.get((index & 0xFF) as usize))
            .copied()
            .unwrap_or(0)
    };
    let mut chunks = bytes.chunks_exact(16);
    for chunk in &mut chunks {
        let mut b = [0_u8; 16];
        b.copy_from_slice(chunk);
        let [
            b0,
            b1,
            b2,
            b3,
            b4,
            b5,
            b6,
            b7,
            b8,
            b9,
            b10,
            b11,
            b12,
            b13,
            b14,
            b15,
        ] = b;
        let low = state ^ u32::from_le_bytes([b0, b1, b2, b3]);
        state = at(15, low)
            ^ at(14, low >> 8)
            ^ at(13, low >> 16)
            ^ at(12, low >> 24)
            ^ at(11, u32::from(b4))
            ^ at(10, u32::from(b5))
            ^ at(9, u32::from(b6))
            ^ at(8, u32::from(b7))
            ^ at(7, u32::from(b8))
            ^ at(6, u32::from(b9))
            ^ at(5, u32::from(b10))
            ^ at(4, u32::from(b11))
            ^ at(3, u32::from(b12))
            ^ at(2, u32::from(b13))
            ^ at(1, u32::from(b14))
            ^ at(0, u32::from(b15));
    }
    for &byte in chunks.remainder() {
        state = at(0, state ^ u32::from(byte)) ^ (state >> 8);
    }
    state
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
        self.state = crc_update(&CRC_TABLES, self.state, bytes);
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
        self.state = crc_update(&CRC32C_TABLES, self.state, bytes);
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
            let mut groups = chunk.chunks_exact(Self::LANES * Self::ROWS);
            for group in &mut groups {
                (a, b) = Self::fold(a, b, group);
            }
            for &byte in groups.remainder() {
                a += u32::from(byte);
                b += a;
            }
            self.a = a % Self::BASE;
            self.b = b % Self::BASE;
        }
    }

    /// Bytes per row of a group, each summed in a 16-bit lane of its own, so
    /// a compiler can add a row in one or two vector instructions.
    const LANES: usize = 16;
    /// Rows per group: with more, `Σ 255·i` could overflow a 16-bit lane.
    const ROWS: usize = 22;

    /// Fold one group in. With `d` the group's `n` bytes, `a` grows by
    /// `Σ d[i]` and `b` by `n·a + Σ (n − i)·d[i]`; the lanes hold those sums
    /// by column, `down[j] = Σ d` and `weighted[j] = Σ (ROWS − row)·d`.
    fn fold(a: u32, b: u32, group: &[u8]) -> (u32, u32) {
        let mut down = [0_u16; Self::LANES];
        let mut weighted = [0_u16; Self::LANES];
        for row in group.chunks_exact(Self::LANES) {
            for ((d, w), &byte) in down.iter_mut().zip(&mut weighted).zip(row) {
                *d += u16::from(byte);
                *w += *d;
            }
        }
        let mut grown = 0;
        let mut inner = 0;
        for (j, (&d, &w)) in down.iter().zip(&weighted).enumerate() {
            grown += u32::from(d);
            // Byte `j` of a row weighs `j` less than the row's first.
            inner += Self::LANES as u32 * u32::from(w) - j as u32 * u32::from(d);
        }
        (a + grown, b + (Self::LANES * Self::ROWS) as u32 * a + inner)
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

/// XXH3's default secret, from the reference implementation (`XXH3_kSecret`).
const XXH3_SECRET: [u8; 192] = [
    0xb8, 0xfe, 0x6c, 0x39, 0x23, 0xa4, 0x4b, 0xbe, 0x7c, 0x01, 0x81, 0x2c, 0xf7, 0x21, 0xad, 0x1c,
    0xde, 0xd4, 0x6d, 0xe9, 0x83, 0x90, 0x97, 0xdb, 0x72, 0x40, 0xa4, 0xa4, 0xb7, 0xb3, 0x67, 0x1f,
    0xcb, 0x79, 0xe6, 0x4e, 0xcc, 0xc0, 0xe5, 0x78, 0x82, 0x5a, 0xd0, 0x7d, 0xcc, 0xff, 0x72, 0x21,
    0xb8, 0x08, 0x46, 0x74, 0xf7, 0x43, 0x24, 0x8e, 0xe0, 0x35, 0x90, 0xe6, 0x81, 0x3a, 0x26, 0x4c,
    0x3c, 0x28, 0x52, 0xbb, 0x91, 0xc3, 0x00, 0xcb, 0x88, 0xd0, 0x65, 0x8b, 0x1b, 0x53, 0x2e, 0xa3,
    0x71, 0x64, 0x48, 0x97, 0xa2, 0x0d, 0xf9, 0x4e, 0x38, 0x19, 0xef, 0x46, 0xa9, 0xde, 0xac, 0xd8,
    0xa8, 0xfa, 0x76, 0x3f, 0xe3, 0x9c, 0x34, 0x3f, 0xf9, 0xdc, 0xbb, 0xc7, 0xc7, 0x0b, 0x4f, 0x1d,
    0x8a, 0x51, 0xe0, 0x4b, 0xcd, 0xb4, 0x59, 0x31, 0xc8, 0x9f, 0x7e, 0xc9, 0xd9, 0x78, 0x73, 0x64,
    0xea, 0xc5, 0xac, 0x83, 0x34, 0xd3, 0xeb, 0xc3, 0xc5, 0x81, 0xa0, 0xff, 0xfa, 0x13, 0x63, 0xeb,
    0x17, 0x0d, 0xdd, 0x51, 0xb7, 0xf0, 0xda, 0x49, 0xd3, 0x16, 0x55, 0x26, 0x29, 0xd4, 0x68, 0x9e,
    0x2b, 0x16, 0xbe, 0x58, 0x7d, 0x47, 0xa1, 0xfc, 0x8f, 0xf8, 0xb8, 0xd1, 0x7a, 0xd0, 0x31, 0xce,
    0x45, 0xcb, 0x3a, 0x8f, 0x95, 0x16, 0x04, 0x28, 0xaf, 0xd7, 0xfb, 0xca, 0xbb, 0x4b, 0x40, 0x7e,
];
/// Inputs up to this length are hashed whole, without the accumulators.
const XXH3_MIDSIZE_MAX: usize = 240;
/// The long-input loop reads 64-byte stripes, 16 to a block (with the
/// 192-byte secret), and scrambles the accumulators after each block.
const STRIPE: usize = 64;
const STRIPES_PER_BLOCK: usize = (192 - STRIPE) / 8;
const MX1: u64 = 0x1656_6791_9E37_79F9;
const MX2: u64 = 0x9FB2_1C65_1E98_DF25;

/// The 64-bit little-endian word at `at` in `bytes`, 0 past the end.
fn le64(bytes: &[u8], at: usize) -> u64 {
    match bytes.get(at..at + 8) {
        Some(word) => {
            let mut b = [0; 8];
            b.copy_from_slice(word);
            u64::from_le_bytes(b)
        }
        None => 0,
    }
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    match bytes.get(at..at + 4) {
        Some(&[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]),
        _ => 0,
    }
}

/// The 128-bit product of `a` and `b`, its halves folded by xor.
const fn fold64(a: u64, b: u64) -> u64 {
    let product = (a as u128).wrapping_mul(b as u128);
    (product as u64) ^ ((product >> 64) as u64)
}

const fn xxh64_avalanche(mut h: u64) -> u64 {
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}

const fn xxh3_avalanche(mut h: u64) -> u64 {
    h ^= h >> 37;
    h = h.wrapping_mul(MX1);
    h ^ (h >> 32)
}

const fn rrmxmx(mut h: u64, len: u64) -> u64 {
    h ^= h.rotate_left(49) ^ h.rotate_left(24);
    h = h.wrapping_mul(MX2);
    h ^= (h >> 35).wrapping_add(len);
    h = h.wrapping_mul(MX2);
    h ^ (h >> 28)
}

fn mix16(input: &[u8], at: usize, secret: &[u8], key: usize, seed: u64) -> u64 {
    fold64(
        le64(input, at) ^ le64(secret, key).wrapping_add(seed),
        le64(input, at + 8) ^ le64(secret, key + 8).wrapping_sub(seed),
    )
}

/// XXH3 of an input of at most 240 bytes, with the default secret.
fn xxh3_short(input: &[u8], seed: u64) -> u64 {
    let secret = &XXH3_SECRET;
    let len = input.len();
    let n = len as u64;
    match len {
        0 => xxh64_avalanche(seed ^ le64(secret, 56) ^ le64(secret, 64)),
        1..=3 => {
            let first = u32::from(input.first().copied().unwrap_or(0));
            let middle = u32::from(input.get(len >> 1).copied().unwrap_or(0));
            let last = u32::from(input.last().copied().unwrap_or(0));
            let combined = (first << 16) | (middle << 24) | last | ((len as u32) << 8);
            let flip = u64::from(le32(secret, 0) ^ le32(secret, 4)).wrapping_add(seed);
            xxh64_avalanche(u64::from(combined) ^ flip)
        }
        4..=8 => {
            let seed = seed ^ (u64::from((seed as u32).swap_bytes()) << 32);
            let flip = (le64(secret, 8) ^ le64(secret, 16)).wrapping_sub(seed);
            let word =
                u64::from(le32(input, len - 4)).wrapping_add(u64::from(le32(input, 0)) << 32);
            rrmxmx(word ^ flip, n)
        }
        9..=16 => {
            let flip1 = (le64(secret, 24) ^ le64(secret, 32)).wrapping_add(seed);
            let flip2 = (le64(secret, 40) ^ le64(secret, 48)).wrapping_sub(seed);
            let low = le64(input, 0) ^ flip1;
            let high = le64(input, len - 8) ^ flip2;
            xxh3_avalanche(
                n.wrapping_add(low.swap_bytes())
                    .wrapping_add(high)
                    .wrapping_add(fold64(low, high)),
            )
        }
        17..=128 => {
            let mut acc = n.wrapping_mul(P1);
            let rounds = (len - 1) / 32;
            for i in (0..=rounds).rev() {
                acc = acc
                    .wrapping_add(mix16(input, 16 * i, secret, 32 * i, seed))
                    .wrapping_add(mix16(input, len - 16 * (i + 1), secret, 32 * i + 16, seed));
            }
            xxh3_avalanche(acc)
        }
        _ => {
            let mut acc = n.wrapping_mul(P1);
            for i in 0..8 {
                acc = acc.wrapping_add(mix16(input, 16 * i, secret, 16 * i, seed));
            }
            // The last 16 bytes, against the secret at 136 - 17.
            let mut end = mix16(input, len - 16, secret, 119, seed);
            acc = xxh3_avalanche(acc);
            for i in 8..len / 16 {
                end = end.wrapping_add(mix16(input, 16 * i, secret, 16 * (i - 8) + 3, seed));
            }
            xxh3_avalanche(acc.wrapping_add(end))
        }
    }
}

/// XXH3's 64-bit hash (`XXH3_64bits`, and `XXH3_64bits_withSeed` with a
/// seed), the fast non-cryptographic hash for cache keys, `ETag`s and
/// sharding. Incremental, and identical to the one-shot hash however the
/// input is split.
#[derive(Debug, Clone)]
pub struct Xxh3 {
    seed: u64,
    /// The secret long inputs use: the default one, offset by the seed.
    secret: [u8; 192],
    acc: [u64; 8],
    /// Stripes accumulated in the current block.
    stripes: usize,
    /// Bytes not yet accumulated: all of them while the input is at most
    /// 240 bytes, then 1 to 64, so the stripe ending the input is always
    /// left for `finish`.
    buffer: [u8; XXH3_MIDSIZE_MAX + 16],
    buffered: usize,
    /// The last stripe accumulated, for the final stripe's overlap.
    last: [u8; STRIPE],
    total: u64,
}

impl Xxh3 {
    /// A hasher with `seed` (0 is `XXH3_64bits` itself).
    #[must_use]
    pub fn new(seed: u64) -> Self {
        let mut secret = [0; 192];
        for (i, pair) in secret.chunks_exact_mut(16).enumerate() {
            let low = le64(&XXH3_SECRET, 16 * i).wrapping_add(seed);
            let high = le64(&XXH3_SECRET, 16 * i + 8).wrapping_sub(seed);
            let (a, b) = pair.split_at_mut(8);
            a.copy_from_slice(&low.to_le_bytes());
            b.copy_from_slice(&high.to_le_bytes());
        }
        Self {
            seed,
            secret,
            acc: [
                u64::from(0xC2B2_AE3D_u32),
                P1,
                P2,
                P3,
                P4,
                u64::from(0x85EB_CA77_u32),
                P5,
                u64::from(0x9E37_79B1_u32),
            ],
            stripes: 0,
            buffer: [0; XXH3_MIDSIZE_MAX + 16],
            buffered: 0,
            last: [0; STRIPE],
            total: 0,
        }
    }

    /// Fold a 64-byte stripe into the accumulators with the 64 bytes of
    /// secret at `key`. Each lane pair is handled together, so every index
    /// is a constant the compiler checks once.
    fn accumulate(acc: &mut [u64; 8], stripe: &[u8], secret: &[u8], key: usize) {
        let (Some(stripe), Some(secret)) = (stripe.get(..STRIPE), secret.get(key..key + STRIPE))
        else {
            return;
        };
        for ((pair, data), keys) in acc
            .chunks_exact_mut(2)
            .zip(stripe.chunks_exact(16))
            .zip(secret.chunks_exact(16))
        {
            let (v0, v1) = (le64(data, 0), le64(data, 8));
            let (k0, k1) = (v0 ^ le64(keys, 0), v1 ^ le64(keys, 8));
            if let [a0, a1] = pair {
                // Each lane adds its neighbour's input and its own keyed
                // 32×32-bit product.
                *a0 = a0
                    .wrapping_add(v1)
                    .wrapping_add((k0 & 0xFFFF_FFFF).wrapping_mul(k0 >> 32));
                *a1 = a1
                    .wrapping_add(v0)
                    .wrapping_add((k1 & 0xFFFF_FFFF).wrapping_mul(k1 >> 32));
            }
        }
    }

    /// Accumulate one stripe that more input follows; the caller records
    /// the last one in `self.last`.
    fn stripe(&mut self, stripe: &[u8]) {
        Self::accumulate(&mut self.acc, stripe, &self.secret, 8 * self.stripes);
        self.stripes += 1;
        if self.stripes == STRIPES_PER_BLOCK {
            for (lane, acc) in self.acc.iter_mut().enumerate() {
                let key = le64(&self.secret, 192 - STRIPE + 8 * lane);
                *acc = ((*acc ^ (*acc >> 47)) ^ key).wrapping_mul(u64::from(0x9E37_79B1_u32));
            }
            self.stripes = 0;
        }
    }

    fn remember(&mut self, stripe: &[u8]) {
        if let Some(last) = stripe.get(..STRIPE) {
            self.last.copy_from_slice(last);
        }
    }

    /// Add `bytes` to the hash.
    pub fn update(&mut self, mut bytes: &[u8]) {
        self.total = self.total.wrapping_add(bytes.len() as u64);
        if self.total <= XXH3_MIDSIZE_MAX as u64 {
            if let Some(slot) = self
                .buffer
                .get_mut(self.buffered..self.buffered + bytes.len())
            {
                slot.copy_from_slice(bytes);
            }
            self.buffered += bytes.len();
            return;
        }
        // Long: drain whole stripes from the buffer while input follows.
        let mut from = 0;
        while self.buffered - from >= STRIPE && self.buffered - from - STRIPE + bytes.len() > 0 {
            let buffer = self.buffer;
            let stripe = buffer.get(from..from + STRIPE).unwrap_or(&[]);
            self.stripe(stripe);
            self.remember(stripe);
            from += STRIPE;
        }
        self.buffer.copy_within(from..self.buffered, 0);
        self.buffered -= from;
        // Complete a partial stripe, if input follows it.
        if self.buffered > 0 && self.buffered + bytes.len() > STRIPE {
            let n = STRIPE - self.buffered;
            if let (Some(slot), Some(head)) =
                (self.buffer.get_mut(self.buffered..STRIPE), bytes.get(..n))
            {
                slot.copy_from_slice(head);
            }
            let buffer = self.buffer;
            let stripe = buffer.get(..STRIPE).unwrap_or(&[]);
            self.stripe(stripe);
            self.remember(stripe);
            self.buffered = 0;
            bytes = bytes.get(n..).unwrap_or(&[]);
        }
        // Then straight from the input, keeping at least one byte back.
        if self.buffered == 0 {
            let mut last = None;
            while bytes.len() > STRIPE {
                let (stripe, rest) = bytes.split_at(STRIPE);
                self.stripe(stripe);
                last = Some(stripe);
                bytes = rest;
            }
            if let Some(stripe) = last {
                self.remember(stripe);
            }
        }
        if let Some(slot) = self
            .buffer
            .get_mut(self.buffered..self.buffered + bytes.len())
        {
            slot.copy_from_slice(bytes);
        }
        self.buffered += bytes.len();
    }

    /// The hash of everything added so far.
    #[must_use]
    pub fn finish(&self) -> u64 {
        if self.total <= XXH3_MIDSIZE_MAX as u64 {
            return xxh3_short(self.buffer.get(..self.buffered).unwrap_or(&[]), self.seed);
        }
        // The input's last 64 bytes: the end of the last stripe
        // accumulated, then what is buffered.
        let mut last = [0; STRIPE];
        let kept = STRIPE - self.buffered;
        if let (Some(head), Some(from)) = (last.get_mut(..kept), self.last.get(self.buffered..)) {
            head.copy_from_slice(from);
        }
        if let (Some(tail), Some(from)) = (last.get_mut(kept..), self.buffer.get(..self.buffered)) {
            tail.copy_from_slice(from);
        }
        let mut acc = self.acc;
        Self::accumulate(&mut acc, &last, &self.secret, 192 - STRIPE - 7);
        let mut h = self.total.wrapping_mul(P1);
        for i in 0..4 {
            let lanes = (
                acc.get(2 * i).copied().unwrap_or(0),
                acc.get(2 * i + 1).copied().unwrap_or(0),
            );
            h = h.wrapping_add(fold64(
                lanes.0 ^ le64(&self.secret, 11 + 16 * i),
                lanes.1 ^ le64(&self.secret, 11 + 16 * i + 8),
            ));
        }
        xxh3_avalanche(h)
    }

    /// The hash of `bytes` with `seed`, in one call.
    #[must_use]
    pub fn of(bytes: &[u8], seed: u64) -> u64 {
        if bytes.len() <= XXH3_MIDSIZE_MAX {
            return xxh3_short(bytes, seed);
        }
        let mut hasher = Self::new(seed);
        hasher.update(bytes);
        hasher.finish()
    }
}

impl Default for Xxh3 {
    fn default() -> Self {
        Self::new(0)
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

    /// Bytes from a fixed generator.
    fn sample(len: usize) -> Vec<u8> {
        let mut x = 0x2545_F491_u32;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    /// The reflected CRC one bit at a time, straight from its definition.
    fn bitwise_crc(polynomial: u32, bytes: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFF_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ polynomial
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }

    /// The sixteen-byte tables agree with the bit-at-a-time definition at
    /// every length around the chunk size and however the input is split.
    #[test]
    fn sliced_crcs_match_the_bitwise_definition() {
        let data = sample(1000);
        for len in (0..80).chain([255, 256, 257, 999, 1000]) {
            let bytes = &data[..len];
            assert_eq!(Crc32::of(bytes), bitwise_crc(0xEDB8_8320, bytes), "{len}");
            assert_eq!(Crc32c::of(bytes), bitwise_crc(0x82F6_3B78, bytes), "{len}");
        }
        for split in [1, 7, 15, 16, 17, 500] {
            let mut crc = Crc32c::new();
            crc.update(&data[..split]);
            crc.update(&data[split..]);
            assert_eq!(crc.finish(), Crc32c::of(&data), "split at {split}");
        }
    }

    /// The reference's published values: XXH3 of nothing (`xxhsum -H3`), and
    /// with a seed, of nothing, which must differ.
    #[test]
    fn xxh3_matches_known_vectors() {
        assert_eq!(Xxh3::of(b"", 0), 0x2D06_8005_38D3_94C2);
        assert_ne!(Xxh3::of(b"", 1), Xxh3::of(b"", 0));
    }

    /// Every path (lengths 0–3, 4–8, 9–16, 17–128, 129–240, long, across
    /// block boundaries), with and without a seed, gives the one-shot hash
    /// whatever the split.
    #[test]
    fn xxh3_is_the_same_however_the_input_is_split() {
        let data = sample(3000);
        for len in [
            0, 1, 3, 4, 8, 9, 16, 17, 128, 129, 240, 241, 255, 256, 1024, 1025, 2049, 3000,
        ] {
            for seed in [0, 0x9E37_79B9_7F4A_7C15] {
                let bytes = &data[..len];
                let once = Xxh3::of(bytes, seed);
                for split in [0, 1, 63, 64, 65, 200, 240, 241, len / 2, len] {
                    let split = split.min(len);
                    let mut h = Xxh3::new(seed);
                    h.update(&bytes[..split]);
                    h.update(&bytes[split..]);
                    assert_eq!(
                        h.finish(),
                        once,
                        "{len} bytes split at {split}, seed {seed}"
                    );
                }
                let mut h = Xxh3::new(seed);
                for byte in bytes {
                    h.update(core::slice::from_ref(byte));
                }
                assert_eq!(h.finish(), once, "{len} bytes one at a time");
            }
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
    fn adler32_in_lanes_matches_the_definition() {
        // Groups are 352 bytes and chunks 5552; all 0xFF fills every lane as
        // far as it goes.
        let mixed: Vec<u8> = (0..12_000_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        for data in [mixed, vec![0xFF; 12_000]] {
            for len in (0..720).chain([5551, 5552, 5553, 5904, 11_104, 12_000]) {
                let (mut a, mut b) = (1_u32, 0_u32);
                for &byte in &data[..len] {
                    a = (a + u32::from(byte)) % 65521;
                    b = (b + a) % 65521;
                }
                assert_eq!(Adler32::of(&data[..len]), b << 16 | a, "{len} bytes");
            }
        }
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
