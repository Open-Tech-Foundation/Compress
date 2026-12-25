//! The dictionary and tables of our Brotli decoder against the text of RFC
//! 7932, read here independently of `scripts/gen-brotli-tables.py`, which
//! generated them from the same text.
//!
//! The text comes from `fetch-vectors.sh`; without it this fails rather than
//! passing vacuously.

#[path = "../../src/brotli/tables.rs"]
#[allow(dead_code, reason = "the crate's own file, included whole")]
mod tables;

const DICTIONARY: &[u8] = include_bytes!("../../src/brotli/dictionary.bin");

/// The RFC without its page footers and headers.
fn rfc() -> Vec<String> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/vectors/rfc/rfc7932.txt");
    let text = std::fs::read_to_string(path).expect("run conformance/fetch-vectors.sh first");
    text.lines()
        .map(|line| line.trim_matches('\u{c}').trim_end().to_string())
        .filter(|line| {
            let footer = line.starts_with("Alakuijala & Szabadka") && line.ends_with(']');
            let header = line.starts_with("RFC 7932") && line.ends_with("2016");
            !footer && !header
        })
        .collect()
}

/// The lines after the last one that is `heading`, up to one that `ends`.
fn section<'a>(lines: &'a [String], heading: &str, ends: impl Fn(&str) -> bool) -> &'a [String] {
    let start = lines.iter().rposition(|line| line.trim() == heading);
    let rest = &lines[start.unwrap_or_else(|| panic!("no {heading:?}")) + 1..];
    let end = rest
        .iter()
        .position(|line| ends(line))
        .unwrap_or(rest.len());
    &rest[..end]
}

/// Bytes in hexadecimal, from lines of nothing else.
fn hexadecimal(lines: &[String]) -> Vec<u8> {
    let digits: String = lines
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty() && line.bytes().all(|b| b.is_ascii_hexdigit()))
        .collect();
    digits
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn the_dictionary_is_the_rfcs() {
    let lines = rfc();
    let next = |line: &str| line.starts_with("Appendix B.");
    let heading = "Appendix A.  Static Dictionary Data";
    let words = hexadecimal(section(&lines, heading, next));
    assert_eq!(words.len(), 122_784);
    assert!(words == DICTIONARY);
}

/// The numbers in braces or after a name, as the RFC lists its tables.
fn numbers(lines: &[String]) -> Vec<u8> {
    lines
        .iter()
        .flat_map(|line| line.split(|c: char| !c.is_ascii_digit()))
        .filter(|word| !word.is_empty())
        .map(|word| word.parse().unwrap())
        .collect()
}

#[test]
fn the_context_tables_are_the_rfcs() {
    let lines = rfc();
    for (name, ours) in [
        ("Lut0 :=", &tables::LUT0),
        ("Lut1 :=", &tables::LUT1),
        ("Lut2 :=", &tables::LUT2),
    ] {
        let listed = section(&lines, name, |line| {
            line.contains(":=") || line.contains("The lengths") || line.contains("CRC")
        });
        assert_eq!(&numbers(listed)[..256], ours, "{name}");
    }
}

/// The C string literals in a line, and what is between them.
fn literals(line: &str) -> Option<(Vec<u8>, &str, Vec<u8>)> {
    fn literal(text: &str) -> Option<(Vec<u8>, &str)> {
        let mut out = Vec::new();
        let mut rest = text.strip_prefix('"')?;
        loop {
            let c = rest.chars().next()?;
            rest = &rest[c.len_utf8()..];
            match c {
                '"' => return Some((out, rest)),
                '\\' if rest.starts_with('x') => {
                    out.push(u8::from_str_radix(rest.get(1..3)?, 16).ok()?);
                    rest = &rest[3..];
                }
                '\\' => {
                    out.push(match rest.as_bytes().first()? {
                        b'n' => b'\n',
                        b't' => b'\t',
                        other => *other,
                    });
                    rest = &rest[1..];
                }
                _ => out.push(u8::try_from(c).ok()?),
            }
        }
    }
    let (prefix, rest) = literal(&line[line.find('"')?..])?;
    let (name, _) = rest.split_at(rest.find('"')?);
    let (suffix, _) = literal(&rest[name.len()..])?;
    Some((prefix, name.trim(), suffix))
}

#[test]
fn the_transformations_are_the_rfcs() {
    let lines = rfc();
    let heading = "Appendix B.  List of Word Transformations";
    let listed: Vec<_> = section(&lines, heading, |line| line.starts_with("Appendix C."))
        .iter()
        .filter(|line| line.trim().starts_with(|c: char| c.is_ascii_digit()))
        .filter_map(|line| literals(line))
        .collect();
    assert_eq!(listed.len(), 121);
    for (i, ((prefix, name, suffix), ours)) in listed.iter().zip(tables::TRANSFORMS).enumerate() {
        let number = |text: &str| text.parse::<u8>().unwrap();
        let change = match *name {
            "Identity" => 0,
            "FermentFirst" => 1,
            "FermentAll" => 2,
            _ => match name.strip_prefix("OmitFirst") {
                Some(n) => 2 + number(n),
                None => 11 + number(name.strip_prefix("OmitLast").expect("a transformation")),
            },
        };
        assert_eq!(
            (&prefix[..], change, &suffix[..]),
            ours,
            "transformation {i}"
        );
    }
}

#[test]
fn the_dictionary_sizes_are_the_rfcs() {
    let lines = rfc();
    let at = lines.iter().position(|l| l.contains("NDBITS :=")).unwrap();
    let text = lines[at..at + 3].join(" ").replace("NDBITS", "");
    assert_eq!(numbers(&[text]), tables::WORD_BITS);
}
