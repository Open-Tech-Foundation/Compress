//! Shared inputs for the conformance tests and benchmarks.

pub mod dropbox;
pub mod images;

/// A deterministic generator, so a failure names an input that reproduces.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// `len` bytes over `alphabet` symbols.
    pub fn bytes(&mut self, len: usize, alphabet: u64) -> Vec<u8> {
        (0..len).map(|_| (self.next() % alphabet) as u8).collect()
    }
}

/// Inputs that exercise the paths compressors take: empty, tiny, constant,
/// text-like, incompressible, and mixtures that switch between them, at sizes
/// either side of the usual window and block boundaries.
pub fn corpus() -> Vec<(String, Vec<u8>)> {
    let mut rng = Rng::new(0x5EED_CAFE);
    let text: Vec<u8> = include_str!("lib.rs")
        .bytes()
        .cycle()
        .take(300_000)
        .collect();
    let mut out = vec![
        ("empty".to_string(), Vec::new()),
        ("one byte".to_string(), vec![0x5A]),
        ("zeros 1M".to_string(), vec![0; 1 << 20]),
        ("text 300K".to_string(), text.clone()),
        ("noise 200K".to_string(), rng.bytes(200_000, 256)),
    ];
    for len in [1, 2, 3, 100, 4_095, 32_768, 65_535, 65_536, 131_073] {
        for alphabet in [2, 16, 256] {
            out.push((
                format!("{len} bytes over {alphabet}"),
                rng.bytes(len, alphabet),
            ));
        }
    }
    let mut mixed = rng.bytes(50_000, 256);
    mixed.extend_from_slice(&text[..80_000]);
    mixed.extend(std::iter::repeat_n(7, 70_000));
    mixed.extend(rng.bytes(3_000, 4).iter().cycle().take(90_000));
    out.push(("mixed".to_string(), mixed));
    out
}
