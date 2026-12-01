//! LZW against `weezl`, the crate the Rust `gif` and `tiff` crates use,
//! in both dialects and at every GIF code width.

use otf_compress::{BitOrder, LzwDecoder, LzwEncoder};
use otf_compress_conformance::corpus;

fn masked(data: &[u8], width: u8) -> Vec<u8> {
    let mask = if width >= 8 {
        0xFF
    } else {
        (1u16 << width) as u8 - 1
    };
    data.iter().map(|b| b & mask).collect()
}

#[test]
fn gif_dialect_both_ways() {
    for (name, data) in corpus() {
        for width in 2..=8_u8 {
            let data = masked(&data, width);
            let ours = LzwEncoder::gif(u32::from(width)).unwrap().encode(&data);
            let theirs_decoded = weezl::decode::Decoder::new(weezl::BitOrder::Lsb, width)
                .decode(&ours)
                .unwrap();
            assert!(
                theirs_decoded == data,
                "{name}, width {width}: weezl decoded ours differently"
            );

            let theirs = weezl::encode::Encoder::new(weezl::BitOrder::Lsb, width)
                .encode(&data)
                .unwrap();
            let ours_decoded = LzwDecoder::gif(u32::from(width))
                .unwrap()
                .decode(&theirs, data.len())
                .unwrap();
            assert!(
                ours_decoded == data,
                "{name}, width {width}: we decoded weezl's differently"
            );
        }
    }
}

#[test]
fn tiff_dialect_both_ways() {
    for (name, data) in corpus() {
        let ours = LzwEncoder::tiff().encode(&data);
        let theirs_decoded = weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
            .decode(&ours)
            .unwrap();
        assert!(
            theirs_decoded == data,
            "{name}: weezl decoded ours differently"
        );

        let theirs = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
            .encode(&data)
            .unwrap();
        let ours_decoded = LzwDecoder::tiff().decode(&theirs, data.len()).unwrap();
        assert!(
            ours_decoded == data,
            "{name}: we decoded weezl's differently"
        );
    }
}

#[test]
fn the_dialects_are_not_interchangeable() {
    // A guard on the test itself: if both orders produced the same bytes the
    // tests above would not distinguish them.
    let data = b"abracadabra abracadabra abracadabra".repeat(50);
    let lsb = LzwEncoder::new(BitOrder::LsbFirst, 8)
        .unwrap()
        .encode(&data);
    let msb = LzwEncoder::new(BitOrder::MsbFirst, 8)
        .unwrap()
        .encode(&data);
    assert_ne!(lsb, msb);
}
