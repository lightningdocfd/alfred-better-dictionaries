//! Parser for Apple's `.dictionary` Body.data files.
//! Original format notes: https://gist.github.com/josephg/5e134adf70760ee7e49d
use anyhow::{bail, Context, Result};
use flate2::read::ZlibDecoder;
use memmap2::Mmap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::pack::MAX_DEFINITION_BYTES;

/// What holding one definition costs beyond its text: the `String` and its allocation.
const DEFINITION_OVERHEAD: u64 = 64;

/// Size limits of a parse: per decompressed section, all sections together (with what their
/// definitions cost to hold), and per definition.
#[derive(Debug, Clone, Copy)]
struct Caps {
    section: u64,
    total: u64,
    definition: u64,
}

const CAPS: Caps = Caps {
    section: 256 << 20,
    total: 2 << 30,
    definition: MAX_DEFINITION_BYTES,
};

fn check_definition(len: usize, cap: u64) -> Result<()> {
    if len as u64 > cap {
        bail!("a definition is larger than {cap} bytes");
    }
    Ok(())
}

fn int_at(d: &[u8], pos: usize) -> Result<i32> {
    let b = d
        .get(pos..pos.saturating_add(4))
        .context("Body.data truncated")?;
    Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Inflate one section, failing if it expands past `cap` bytes.
fn inflate(comp: &[u8], cap: u64) -> Result<Vec<u8>> {
    let mut dec = Vec::new();
    ZlibDecoder::new(comp)
        .take(cap.saturating_add(1))
        .read_to_end(&mut dec)?;
    if dec.len() as u64 > cap {
        bail!("section expands past {cap} bytes");
    }
    Ok(dec)
}

/// Keep one definition, taking from `remaining` what it holds beyond the inflated bytes already
/// counted. Without this, millions of tiny records would use many times the total cap.
fn keep(bytes: &[u8], remaining: &mut u64, out: &mut Vec<String>) -> Result<()> {
    // Replacing invalid UTF-8 never shortens the text, and can triple it, so the decoded length
    // is charged before the text is allocated.
    let replacement = char::REPLACEMENT_CHARACTER;
    let len: usize = bytes
        .utf8_chunks()
        .map(|c| match c.invalid() {
            [] => c.valid().len(),
            _ => c.valid().len() + replacement.len_utf8(),
        })
        .sum();
    let extra = DEFINITION_OVERHEAD + (len - bytes.len()) as u64;
    *remaining = remaining
        .checked_sub(extra)
        .context("the definitions are too many or too large together")?;
    let mut text = String::with_capacity(len);
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            text.push(replacement);
        }
    }
    out.push(text);
    Ok(())
}

/// Split a decompressed section of length-prefixed records; a record that runs past the end is an error.
fn split_records(dec: &[u8], cap: u64, remaining: &mut u64, out: &mut Vec<String>) -> Result<()> {
    let mut p = 0;
    while p < dec.len() {
        let n = int_at(dec, p).context("record header clipped")?;
        let n = usize::try_from(n).context("negative record length")?;
        check_definition(n, cap)?;
        let start = p + 4;
        let end = start
            .checked_add(n)
            .filter(|&e| e <= dec.len())
            .context("record runs past the end of its section")?;
        keep(&dec[start..end], remaining, out)?;
        p = end;
    }
    Ok(())
}

/// Parse the whole file within `caps`. A file shorter than the body its header declares is an
/// error, so a truncated copy never imports as a partial one.
fn parse(data: &[u8], caps: Caps) -> Result<Vec<String>> {
    let declared = int_at(data, 0x40)?;
    // Two header layouts: body at 0x60 or at 0x44.
    let mut pos = if (int_at(data, 0x44)?, int_at(data, 0x48)?) == (0, -1) {
        0x60
    } else {
        0x44
    };
    let limit = usize::try_from(declared)
        .ok()
        .and_then(|n| n.checked_add(0x40))
        .filter(|&l| l >= pos)
        .with_context(|| {
            format!("Body.data is corrupt: its header declares a body of {declared} bytes")
        })?;
    if limit > data.len() {
        bail!(
            "Body.data truncated: its body runs past end of file ({limit} bytes declared, {} present)",
            data.len()
        );
    }
    let data = &data[..limit];
    let mut out = Vec::new();
    let mut remaining = caps.total;
    while pos < limit {
        let section = pos;
        let compressed_size = int_at(data, pos)? as i64 - 8;
        if compressed_size < 0 {
            bail!("corrupt section at offset {section}");
        }
        let compressed_size = compressed_size as usize;
        let decompressed_size = usize::try_from(int_at(data, pos + 8)?)
            .with_context(|| format!("section at offset {section} declares a negative size"))?;
        let start = pos.checked_add(12).context("corrupt section")?;
        let comp = data
            .get(start..start.saturating_add(compressed_size))
            .context("section runs past the end of the body")?;
        let dec = inflate(comp, caps.section.min(remaining))
            .with_context(|| format!("section at offset {section}"))?;
        remaining -= dec.len() as u64;
        // Apple's sections inflate to exactly their declared size; any other size is damage
        if dec.len() != decompressed_size {
            bail!(
                "section at offset {section} is damaged: it inflates to {} bytes but declares {decompressed_size}",
                dec.len()
            );
        }
        pos = start + compressed_size;

        if dec.starts_with(b"<d:entry") {
            check_definition(dec.len(), caps.definition)
                .with_context(|| format!("section at offset {section}"))?;
            keep(&dec, &mut remaining, &mut out)
                .with_context(|| format!("section at offset {section}"))?;
        } else {
            split_records(&dec, caps.definition, &mut remaining, &mut out)
                .with_context(|| format!("section at offset {section}"))?;
        }
    }
    Ok(out)
}

/// Every definition (an `<d:entry ...>` XML string) in the file.
pub fn definitions(path: impl AsRef<Path>) -> Result<Vec<String>> {
    let path = path.as_ref();
    let reading = || format!("reading {}", path.display());
    let file = File::open(path).with_context(reading)?;
    // Mapped, not read, so the file is not held in memory beside the definitions parsed from it.
    // SAFETY: bd never writes a Body.data, and the map is dropped before this returns. Should
    // another program truncate the file meanwhile, the process is stopped by SIGBUS while parsing,
    // before anything is published, so a working import is left as it was.
    let data = unsafe { Mmap::map(&file) }.with_context(reading)?;
    parse(&data, CAPS)
}

/// Replace a test bundle's body with `definitions`.
#[cfg(test)]
pub fn test_body(path: &Path, definitions: &[&str]) {
    tests::write_body(path, definitions);
}

/// Write a test dictionary bundle with one definition.
#[cfg(test)]
pub fn test_bundle(path: &Path, id: &str, title: &str, word: &str) {
    tests::write_bundle(path, id, title, word);
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::ZlibEncoder, Compression};
    use std::io::Write;

    fn zlib(b: &[u8]) -> Vec<u8> {
        let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }

    /// One section: size+8, unused word, declared decompressed size, zlib bytes.
    fn section(plain: &[u8], declared: i32) -> Vec<u8> {
        let comp = zlib(plain);
        let mut s = Vec::new();
        s.extend((comp.len() as i32 + 8).to_le_bytes());
        s.extend(0i32.to_le_bytes());
        s.extend(declared.to_le_bytes());
        s.extend(comp);
        s
    }

    /// Records with 4-byte length prefixes.
    fn records(items: &[&str]) -> Vec<u8> {
        items
            .iter()
            .flat_map(|i| {
                let mut r = (i.len() as i32).to_le_bytes().to_vec();
                r.extend(i.as_bytes());
                r
            })
            .collect()
    }

    /// Body.data with the body at 0x60 (`wide`) or 0x44.
    fn body_data(sections: &[Vec<u8>], wide: bool) -> Vec<u8> {
        let start = if wide { 0x60 } else { 0x44 };
        let body: Vec<u8> = sections.concat();
        let mut d = vec![0u8; start];
        d[0x40..0x44].copy_from_slice(&((start - 0x40 + body.len()) as i32).to_le_bytes());
        if wide {
            d[0x48..0x4c].copy_from_slice(&(-1i32).to_le_bytes());
        }
        d.extend(body);
        d
    }

    pub(super) fn write_body(path: &Path, definitions: &[&str]) {
        let plain = records(definitions);
        let body = body_data(&[section(&plain, plain.len() as i32)], false);
        std::fs::write(path.join("Contents/Body.data"), body).unwrap();
    }

    pub(super) fn write_bundle(path: &Path, id: &str, title: &str, word: &str) {
        let contents = path.join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        let mut info = plist::Dictionary::new();
        info.insert("CFBundleIdentifier".into(), id.into());
        info.insert("CFBundleDisplayName".into(), title.into());
        plist::Value::Dictionary(info)
            .to_file_xml(contents.join("Info.plist"))
            .unwrap();
        let def = format!(r#"<d:entry d:title="{word}">a definition</d:entry>"#);
        let body = body_data(&[section(def.as_bytes(), def.len() as i32)], false);
        std::fs::write(contents.join("Body.data"), body).unwrap();
    }

    fn entry(n: usize) -> Vec<u8> {
        format!("<d:entry id=\"{n}\" d:title=\"w{n}\"></d:entry>").into_bytes()
    }

    #[test]
    fn single_entry_section_in_both_header_layouts() {
        for wide in [true, false] {
            let e = entry(1);
            let d = body_data(&[section(&e, e.len() as i32)], wide);
            let got = parse(&d, CAPS).unwrap();
            assert_eq!(got, [String::from_utf8(e).unwrap()], "wide={wide}");
        }
    }

    #[test]
    fn multi_record_section_and_several_sections() {
        let a = records(&["<d:entry id=\"a\"/>", "<d:entry id=\"b\"/>"]);
        let b = entry(3);
        let d = body_data(
            &[
                section(&a, a.len() as i32),
                section(&b, b.len() as i32),
                section(&[], 0),
            ],
            true,
        );
        let got = parse(&d, CAPS).unwrap();
        assert_eq!(got.len(), 3);
        assert_eq!(got[0], "<d:entry id=\"a\"/>");
        assert_eq!(got[1], "<d:entry id=\"b\"/>");
        assert!(got[2].starts_with("<d:entry id=\"3\""));
    }

    #[test]
    fn truncated_files_error() {
        assert!(parse(&[0u8; 0x20], CAPS).is_err());
        assert!(parse(&[0u8; 0x4a], CAPS).is_err());
        let e = entry(1);
        let mut d = body_data(&[section(&e, e.len() as i32)], false);
        d.truncate(d.len() - 3);
        let err = parse(&d, CAPS).unwrap_err().to_string();
        assert!(err.contains("past end of file"), "{err}");
    }

    #[test]
    fn a_mapped_file_is_read_and_an_empty_or_missing_one_errors() {
        let dir = std::env::temp_dir().join(format!("bd-map-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("Body.data");
        assert!(definitions(&path).is_err(), "missing");
        std::fs::write(&path, b"").unwrap();
        let err = format!("{:#}", definitions(&path).unwrap_err());
        assert!(err.contains("truncated"), "{err}");
        let e = entry(1);
        std::fs::write(&path, body_data(&[section(&e, e.len() as i32)], true)).unwrap();
        assert_eq!(definitions(&path).unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_cut_after_a_complete_section_is_not_a_smaller_dictionary() {
        let (a, b) = (entry(1), entry(2));
        let mut d = body_data(
            &[section(&a, a.len() as i32), section(&b, b.len() as i32)],
            true,
        );
        d.truncate(0x60 + section(&a, a.len() as i32).len());
        let err = format!("{:#}", parse(&d, CAPS).unwrap_err());
        assert!(err.contains("truncated"), "{err}");
    }

    #[test]
    fn negative_and_oversized_section_sizes_error() {
        let e = entry(1);
        for size in [-1i32, 4, i32::MAX] {
            let mut d = body_data(&[section(&e, e.len() as i32)], false);
            d[0x44..0x48].copy_from_slice(&size.to_le_bytes());
            assert!(parse(&d, CAPS).is_err(), "size {size}");
        }
    }

    #[test]
    fn a_negative_or_too_small_body_length_is_an_error_not_an_empty_dictionary() {
        let e = entry(1);
        for wide in [true, false] {
            for declared in [-1i32, i32::MIN, 0, 3] {
                let mut d = body_data(&[section(&e, e.len() as i32)], wide);
                d[0x40..0x44].copy_from_slice(&declared.to_le_bytes());
                let err = format!("{:#}", parse(&d, CAPS).unwrap_err());
                assert!(
                    err.contains("corrupt"),
                    "wide={wide} declared={declared}: {err}"
                );
            }
        }
    }

    #[test]
    fn errors_name_the_offset_where_the_failing_section_starts() {
        let (a, mut r) = (entry(1), records(&["<d:entry id=\"a\"/>"]));
        r.extend([1u8, 2]);
        let first = section(&a, a.len() as i32);
        let d = body_data(&[first.clone(), section(&r, r.len() as i32)], true);
        let err = format!("{:#}", parse(&d, CAPS).unwrap_err());
        assert!(
            err.contains(&format!("offset {}", 0x60 + first.len())),
            "{err}"
        );
    }

    #[test]
    fn a_section_declaring_a_smaller_size_is_an_error_not_cut_short() {
        let (a, b) = (entry(1), entry(2));
        for declared in [0, 10] {
            let d = body_data(&[section(&a, a.len() as i32), section(&b, declared)], true);
            let err = format!("{:#}", parse(&d, CAPS).unwrap_err());
            assert!(err.contains("damaged"), "{declared}: {err}");
        }
    }

    #[test]
    fn a_section_declaring_a_negative_or_larger_size_is_an_error_not_dropped() {
        let (a, b) = (entry(1), entry(2));
        for declared in [-1i32, i32::MIN, b.len() as i32 + 1] {
            let d = body_data(&[section(&a, a.len() as i32), section(&b, declared)], true);
            let err = format!("{:#}", parse(&d, CAPS).unwrap_err());
            assert!(err.contains("section at offset"), "{declared}: {err}");
        }
    }

    #[test]
    fn section_expanding_past_the_cap_errors() {
        let big = format!("<d:entry>{}</d:entry>", "x".repeat(4096)).into_bytes();
        let d = body_data(&[section(&big, big.len() as i32)], true);
        assert!(parse(&d, section_cap(big.len() as u64)).is_ok());
        let err = format!("{:#}", parse(&d, section_cap(1024)).unwrap_err());
        assert!(err.contains("expands past"), "{err}");
    }

    fn section_cap(section: u64) -> Caps {
        Caps { section, ..CAPS }
    }

    #[test]
    fn all_sections_together_are_capped() {
        let (a, b) = (entry(1), entry(2));
        let d = body_data(
            &[section(&a, a.len() as i32), section(&b, b.len() as i32)],
            true,
        );
        let total = (a.len() + b.len()) as u64 + 2 * DEFINITION_OVERHEAD;
        assert!(parse(&d, Caps { total, ..CAPS }).is_ok());
        let err = parse(
            &d,
            Caps {
                total: total - DEFINITION_OVERHEAD - 1,
                ..CAPS
            },
        )
        .unwrap_err();
        assert!(format!("{err:#}").contains("expands past"), "{err:#}");
    }

    #[test]
    fn an_oversized_definition_is_refused_while_parsing() {
        let e = entry(1);
        let r = records(&["<d:entry id=\"a\"/>"]);
        for plain in [&e, &r] {
            let d = body_data(&[section(plain, plain.len() as i32)], true);
            let caps = Caps {
                definition: 10,
                ..CAPS
            };
            let err = format!("{:#}", parse(&d, caps).unwrap_err());
            assert!(err.contains("larger than 10"), "{err}");
        }
    }

    #[test]
    fn many_tiny_records_count_against_the_total_cap() {
        for record in ["", "x"] {
            let r = records(&[record; 1000]);
            let d = body_data(&[section(&r, r.len() as i32)], true);
            let total = 2 * r.len() as u64;
            let err = format!("{:#}", parse(&d, Caps { total, ..CAPS }).unwrap_err());
            assert!(err.contains("together"), "{record:?}: {err}");
        }
    }

    #[test]
    fn invalid_utf8_counts_at_its_replaced_size() {
        let mut r = 1000i32.to_le_bytes().to_vec();
        r.extend([0xff; 1000]);
        let d = body_data(&[section(&r, r.len() as i32)], true);
        let total = 2000;
        let err = format!("{:#}", parse(&d, Caps { total, ..CAPS }).unwrap_err());
        assert!(err.contains("together"), "{err}");
    }

    #[test]
    fn replaced_text_is_sized_before_it_is_allocated() {
        // lone bytes, a cut-off sequence, a surrogate and valid text around them
        let bytes = b"a\xff\xfe b\xe2\x82 \xed\xa0\x80 \xc3\xa9 \xf0\x9f";
        let mut out = Vec::new();
        let mut remaining = 1000;
        keep(bytes, &mut remaining, &mut out).unwrap();
        assert_eq!(out[0], String::from_utf8_lossy(bytes));
        // no spare capacity, which the budget would not count
        assert_eq!(out[0].capacity(), out[0].len());
        let extra = (out[0].len() - bytes.len()) as u64;
        assert_eq!(remaining, 1000 - DEFINITION_OVERHEAD - extra);
    }

    #[test]
    fn clipped_record_errors_instead_of_importing_partial_data() {
        let mut r = records(&["<d:entry id=\"a\"/>"]);
        r.extend(100i32.to_le_bytes());
        r.extend(b"short");
        let d = body_data(&[section(&r, r.len() as i32)], true);
        let err = format!("{:#}", parse(&d, CAPS).unwrap_err());
        assert!(err.contains("past the end"), "{err}");
    }

    #[test]
    fn trailing_fragment_shorter_than_a_header_errors() {
        let mut r = records(&["<d:entry id=\"a\"/>"]);
        r.extend([1u8, 2]);
        let d = body_data(&[section(&r, r.len() as i32)], true);
        assert!(parse(&d, CAPS).is_err());
    }

    #[test]
    fn negative_record_length_errors() {
        let mut r = (-5i32).to_le_bytes().to_vec();
        r.extend(b"abcdef");
        let d = body_data(&[section(&r, r.len() as i32)], true);
        assert!(parse(&d, CAPS).is_err());
    }

    #[test]
    fn record_ending_exactly_at_the_boundary_is_accepted() {
        let r = records(&["<d:entry id=\"a\"/>"]);
        let d = body_data(&[section(&r, r.len() as i32)], true);
        assert_eq!(parse(&d, CAPS).unwrap().len(), 1);
    }
}
