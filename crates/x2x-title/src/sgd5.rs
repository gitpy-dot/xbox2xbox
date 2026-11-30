//! Safe structural discovery and bounded inflation of SGD5 records.
//!
//! The marker framing was cross-checked against the read-only
//! `victory-game/src/sgd5.rs` implementations in VIctory-7900XTX and
//! VIctory-NVIDIA. This module is independently written: it validates framing,
//! inflates raw DEFLATE with the declared output bound, and checks the exact
//! decoded length. It does not interpret engine-specific record semantics.

/// SGD5 container marker.
pub const MAGIC: &[u8; 4] = b"SGD5";

/// Marker immediately before a record's second length field.
pub const RECORD_MARKER: u32 = 0x000D_DCE7;

const MARKER_BYTES: [u8; 4] = RECORD_MARKER.to_le_bytes();
const MAX_UNPACKED_SIZE: usize = 64 << 20;
const MAX_NAME_LEN: usize = u8::MAX as usize;

/// Invalid packed data or an inflated size different from the record header.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Sgd5Error {
    #[error(transparent)]
    Inflate(#[from] x2x_formats::zlib::Error),
    #[error("SGD5 record declares {expected} unpacked bytes, inflated {actual}")]
    SizeMismatch { expected: usize, actual: usize },
}

/// One structurally valid record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Record<'a> {
    /// Offset of the marker in the containing byte slice.
    pub marker_offset: usize,
    /// Best-effort printable name, when a valid NUL-terminated name is present.
    pub name: Option<&'a str>,
    /// Engine record kind.
    pub kind: u8,
    /// Size declared by the record, bounded by this parser's safety limit.
    pub unpacked_size: usize,
    /// Raw DEFLATE bytes. [`Self::inflate`] validates and decompresses them.
    packed: &'a [u8],
}

impl Record<'_> {
    /// Returns the packed payload without decompressing it.
    pub fn packed(&self) -> &[u8] {
        self.packed
    }

    /// Inflates one raw-DEFLATE payload within its declared size bound.
    pub fn inflate(&self) -> Result<Vec<u8>, Sgd5Error> {
        let bytes = x2x_formats::zlib::decompress_raw(self.packed, self.unpacked_size)?;
        if bytes.len() != self.unpacked_size {
            return Err(Sgd5Error::SizeMismatch {
                expected: self.unpacked_size,
                actual: bytes.len(),
            });
        }
        Ok(bytes)
    }
}

/// Whether a byte slice contains an SGD5 container marker.
pub fn is_sgd5(file: &[u8]) -> bool {
    find_subslice(file, MAGIC).is_some()
}

/// Discovers structurally valid records in a byte slice.
///
/// Malformed markers are skipped so one damaged record does not make unrelated
/// records inaccessible. Every read is bounds-checked. Inflation is explicit
/// through [`Record::inflate`] and remains bounded by the declared size.
pub fn records(file: &[u8]) -> impl Iterator<Item = Record<'_>> {
    let mut search_from = 0;
    std::iter::from_fn(move || {
        let relative = find_subslice(&file[search_from..], &MARKER_BYTES)?;
        let marker_offset = search_from + relative;
        search_from = marker_offset + 1;
        parse_record(file, marker_offset)
    })
}

fn parse_record(file: &[u8], marker_offset: usize) -> Option<Record<'_>> {
    // The first length dword, kind byte, and name NUL precede the marker.
    if marker_offset < 6 {
        return None;
    }
    let first_len_at = marker_offset.checked_sub(4)?;
    let record_len = read_u32(file, first_len_at)? as usize;
    if record_len < 12 {
        return None;
    }
    if read_u32(file, marker_offset.checked_add(4)?)? as usize != record_len {
        return None;
    }
    let unpacked_size = read_u32(file, marker_offset.checked_add(8)?)? as usize;
    if unpacked_size > MAX_UNPACKED_SIZE {
        return None;
    }

    let record_end = marker_offset.checked_add(record_len)?;
    if record_end > file.len() {
        return None;
    }
    let packed_start = marker_offset.checked_add(12)?;
    let packed = file.get(packed_start..record_end)?;
    let kind = *file.get(marker_offset.checked_sub(5)?)?;
    let name_nul = marker_offset - 6;
    let name = if *file.get(name_nul)? == 0 {
        printable_name_before(file, name_nul)
    } else {
        None
    };
    Some(Record {
        marker_offset,
        name,
        kind,
        unpacked_size,
        packed,
    })
}

fn read_u32(file: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes: [u8; 4] = file.get(offset..end)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn printable_name_before(file: &[u8], nul: usize) -> Option<&str> {
    let begin = nul.saturating_sub(MAX_NAME_LEN);
    for length_at in (begin..nul).rev() {
        if file[length_at] as usize != nul - length_at {
            continue;
        }
        let name = std::str::from_utf8(file.get(length_at + 1..nul)?).ok()?;
        if !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Some(name);
        }
    }
    None
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_record(name: &str, kind: u8, unpacked_size: usize, packed: &[u8]) -> Vec<u8> {
        let record_len = packed.len() + 12;
        let mut bytes = vec![0xF4, 0x01, 0, 0];
        bytes.push((name.len() + 1) as u8);
        bytes.extend_from_slice(name.as_bytes());
        bytes.push(0);
        bytes.push(kind);
        bytes.extend_from_slice(&(record_len as u32).to_le_bytes());
        bytes.extend_from_slice(&RECORD_MARKER.to_le_bytes());
        bytes.extend_from_slice(&(record_len as u32).to_le_bytes());
        bytes.extend_from_slice(&(unpacked_size as u32).to_le_bytes());
        bytes.extend_from_slice(packed);
        bytes
    }

    #[test]
    fn finds_synthetic_records_and_their_packed_payloads() {
        let mut file = b"SGD5 synthetic prefix".to_vec();
        let first = synthetic_record("synthetic-first", 7, 12, &[1, 2, 3]);
        let first_marker = file.len() + first.len() - 15;
        file.extend_from_slice(&first);
        file.extend_from_slice(b"padding between records");
        let second = synthetic_record("synthetic-second", 9, 20, &[4, 5, 6, 7]);
        let second_marker = file.len() + second.len() - 16;
        file.extend_from_slice(&second);

        assert!(is_sgd5(&file));
        let found: Vec<_> = records(&file).collect();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].marker_offset, first_marker);
        assert_eq!(found[0].name, Some("synthetic-first"));
        assert_eq!(found[0].kind, 7);
        assert_eq!(found[0].unpacked_size, 12);
        assert_eq!(found[0].packed(), &[1, 2, 3]);
        assert_eq!(found[1].marker_offset, second_marker);
        assert_eq!(found[1].name, Some("synthetic-second"));
        assert_eq!(found[1].packed(), &[4, 5, 6, 7]);
    }

    #[test]
    fn skips_bad_lengths_markers_and_oversized_declarations() {
        let mut file = Vec::new();
        let mut short = synthetic_record("short", 1, 1, &[]);
        let short_marker = short.len() - 12;
        short.splice(short_marker - 4..short_marker, 11_u32.to_le_bytes());
        file.extend_from_slice(&short);

        let mut mismatched = synthetic_record("mismatch", 2, 2, &[]);
        let marker = mismatched.len() - 12;
        mismatched.splice(marker + 4..marker + 8, 13_u32.to_le_bytes());
        file.extend_from_slice(&mismatched);

        let mut oversized = synthetic_record("oversized", 3, 1, &[]);
        let marker = oversized.len() - 12;
        oversized.splice(
            marker + 8..marker + 12,
            ((MAX_UNPACKED_SIZE + 1) as u32).to_le_bytes(),
        );
        file.extend_from_slice(&oversized);

        file.extend_from_slice(&RECORD_MARKER.to_le_bytes());
        assert_eq!(records(&file).count(), 0);
    }

    #[test]
    fn truncated_prefixes_do_not_panic_or_form_a_record() {
        let record = synthetic_record("truncation", 4, 8, &[8, 9, 10]);
        for length in 0..record.len() {
            let found: Vec<_> = records(&record[..length]).collect();
            assert!(found.is_empty(), "prefix length {length} formed a record");
        }
        assert_eq!(records(&record).count(), 1);
    }

    #[test]
    fn a_marker_near_the_start_is_safely_rejected() {
        for length in 0..8 {
            let mut bytes = vec![0; length];
            if length >= 4 {
                bytes[..4].copy_from_slice(&MARKER_BYTES);
            }
            assert_eq!(records(&bytes).count(), 0);
        }
    }

    #[test]
    fn optional_names_are_not_invented_from_unrelated_bytes() {
        let mut record = synthetic_record("named", 5, 4, &[]);
        record[4] = 0;
        record.splice(5..11, [0xFF; 6]);
        assert_eq!(records(&record).next().and_then(|entry| entry.name), None);
        assert_eq!(records(&record).count(), 1);
    }

    #[test]
    fn inflates_synthetic_raw_deflate_and_checks_the_declared_size() {
        let plain = b"synthetic SGD5 payload".repeat(64);
        let packed = x2x_formats::zlib::compress(&plain, x2x_formats::zlib::Header::Raw, 6)
            .expect("compress synthetic payload");
        let file = synthetic_record("inflated", 6, plain.len(), &packed);
        let record = records(&file).next().expect("synthetic record");
        assert_eq!(record.inflate().expect("inflate synthetic record"), plain);

        let short = synthetic_record("short-size", 6, plain.len() - 1, &packed);
        assert!(matches!(
            records(&short).next().expect("record").inflate(),
            Err(Sgd5Error::Inflate(
                x2x_formats::zlib::Error::OutputLimit { .. }
            ))
        ));
        let long = synthetic_record("long-size", 6, plain.len() + 1, &packed);
        assert_eq!(
            records(&long).next().expect("record").inflate(),
            Err(Sgd5Error::SizeMismatch {
                expected: plain.len() + 1,
                actual: plain.len(),
            })
        );
    }

    #[test]
    fn inflation_rejects_truncated_corrupt_and_trailing_data() {
        let plain = b"bounded inflation test".repeat(32);
        let packed = x2x_formats::zlib::compress(&plain, x2x_formats::zlib::Header::Raw, 6)
            .expect("compress synthetic payload");
        for damaged in [
            packed[..packed.len() - 1].to_vec(),
            vec![0xFF; packed.len()],
            [packed.as_slice(), &[0]].concat(),
        ] {
            let file = synthetic_record("damaged", 7, plain.len(), &damaged);
            assert!(records(&file).next().expect("record").inflate().is_err());
        }
    }
}
