//! gzip against `flate2` (over the C zlib): its single- and multi-member
//! decoders read ours, and we read what its `GzBuilder` writes, header
//! fields included.

use std::io::{Read, Write};

use flate2::{Compression, GzBuilder};
use otf_compress::deflate::Level;
use otf_compress::gzip::{self, Header};
use otf_compress_conformance::corpus;

#[test]
fn flate2_decodes_ours() {
    for (name, data) in corpus() {
        for level in [0, 1, 6, 9] {
            let ours = gzip::compress(&data, Level::new(level).unwrap()).unwrap();
            let mut back = Vec::new();
            flate2::read::GzDecoder::new(&ours[..])
                .read_to_end(&mut back)
                .unwrap();
            assert!(back == data, "{name} level {level}");
        }
    }
}

#[test]
fn flate2_reads_our_header_fields_and_members() {
    let header = Header {
        text: true,
        mtime: 1_600_000_000,
        xfl: 2,
        os: 3,
        extra: Some(b"Xy\x03\x00abc".to_vec()),
        name: Some(b"report.csv".to_vec()),
        comment: Some(b"made by otf-compress".to_vec()),
        header_crc: true,
    };
    let ours = gzip::compress_with(b"a,b,c\n1,2,3\n", Level::DEFAULT, &header).unwrap();
    let mut decoder = flate2::read::GzDecoder::new(&ours[..]);
    let mut back = Vec::new();
    decoder.read_to_end(&mut back).unwrap();
    assert_eq!(back, b"a,b,c\n1,2,3\n");
    let theirs = decoder.header().unwrap();
    assert_eq!(theirs.filename(), Some(&b"report.csv"[..]));
    assert_eq!(theirs.comment(), Some(&b"made by otf-compress"[..]));
    assert_eq!(theirs.extra(), Some(&b"Xy\x03\x00abc"[..]));
    assert_eq!(theirs.mtime(), 1_600_000_000);
    assert_eq!(theirs.operating_system(), 3);

    let two = [
        ours.clone(),
        gzip::compress(b"more\n", Level::FAST).unwrap(),
    ]
    .concat();
    let mut back = Vec::new();
    flate2::read::MultiGzDecoder::new(&two[..])
        .read_to_end(&mut back)
        .unwrap();
    assert_eq!(back, b"a,b,c\n1,2,3\nmore\n");
}

#[test]
fn we_read_flate2() {
    for (name, data) in corpus() {
        for level in [0, 1, 6, 9] {
            let mut enc = GzBuilder::new()
                .filename("data.bin")
                .comment("from flate2")
                .extra(b"Zz\x01\x00!".to_vec())
                .mtime(42)
                .write(Vec::new(), Compression::new(level));
            enc.write_all(&data).unwrap();
            let theirs = enc.finish().unwrap();

            let mut decoder = gzip::Decoder::new(data.len());
            let mut back = Vec::new();
            for chunk in theirs.chunks(8_191) {
                back.extend(decoder.push(chunk).unwrap());
            }
            back.extend(decoder.finish().unwrap());
            assert!(back == data, "{name} level {level}");
            let header = decoder.header().unwrap();
            assert_eq!(header.name.as_deref(), Some(&b"data.bin"[..]));
            assert_eq!(header.comment.as_deref(), Some(&b"from flate2"[..]));
            assert_eq!(header.extra.as_deref(), Some(&b"Zz\x01\x00!"[..]));
            assert_eq!(header.mtime, 42);
        }
    }
}
