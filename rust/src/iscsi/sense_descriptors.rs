//! The layout of descriptor format sense data (ISO/IEC 14776-453:2008, SPC-3 4.5.2): when a target answers a
//! REQUEST SENSE with DESC 1 by returning response code 72h or 73h, the header, the descriptor list and the
//! four descriptor types the standard fixes (information 00h, command-specific 01h, sense key specific 02h,
//! field replaceable unit 03h) are checked. Every check is a "shall" of 4.5.2.1 to 4.5.2.4.

use super::cases::record;
use super::disk::{SECTION, label};
use crate::compliance::Case;

/// SPC-3 4.5.2.1: the additional sense length counts the bytes after byte 7 and is at most 244.
const MAX_ADDITIONAL: usize = 244;

/// The descriptor types and the ADDITIONAL LENGTH each one must carry (4.5.2.2 to 4.5.2.5).
const FIXED: [(u8, u8, &str); 4] = [
    (0x00, 0x0a, "information 00h, ADDITIONAL LENGTH 0Ah"),
    (0x01, 0x0a, "command-specific 01h, ADDITIONAL LENGTH 0Ah"),
    (0x02, 0x06, "sense key specific 02h, ADDITIONAL LENGTH 06h"),
    (
        0x03,
        0x02,
        "field replaceable unit 03h, ADDITIONAL LENGTH 02h",
    ),
];

/// Every way the descriptor-format sense data in `d` breaks the standard. Empty when it conforms.
pub(super) fn problems(d: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    if d.len() < 8 {
        out.push(format!("header is {} bytes, 8 needed", d.len()));
        return out;
    }
    if !matches!(d[0] & 0x7f, 0x72 | 0x73) {
        out.push(format!(
            "response code {:02x}h, 72h or 73h needed",
            d[0] & 0x7f
        ));
        return out;
    }
    let additional = d[7] as usize;
    if additional > MAX_ADDITIONAL {
        out.push(format!("ADDITIONAL SENSE LENGTH {additional}, at most 244"));
    }
    let end = 8 + additional;
    if d.len() < end {
        out.push(format!(
            "data ends at byte {}, the ADDITIONAL SENSE LENGTH says {end}",
            d.len()
        ));
    }
    let list = &d[8..end.min(d.len())];
    let mut seen_types: Vec<u8> = Vec::new();
    let mut at = 0;
    while at < list.len() {
        if at + 2 > list.len() {
            out.push(format!("descriptor at byte {} is cut short", at + 8));
            break;
        }
        let (kind, len) = (list[at], list[at + 1] as usize);
        let body = at + 2 + len;
        if body > list.len() {
            out.push(format!(
                "descriptor type {kind:02x}h at byte {} runs past the sense data",
                at + 8
            ));
            break;
        }
        let desc = &list[at..body];
        if seen_types.contains(&kind) {
            out.push(format!("descriptor type {kind:02x}h appears twice"));
        }
        seen_types.push(kind);
        if let Some((_, want_len, what)) = FIXED.iter().find(|(k, _, _)| *k == kind) {
            if len != *want_len as usize {
                out.push(format!("{what} expected, got length {len:02x}h"));
            }
            // 4.5.2.2 and 4.5.2.4.1: VALID and SKSV shall be set to one.
            if kind == 0x00 && desc.get(2).is_none_or(|b| b & 0x80 == 0) {
                out.push("information descriptor VALID bit is zero, shall be one".to_string());
            }
            if kind == 0x02 && desc.get(4).is_none_or(|b| b & 0x80 == 0) {
                out.push(
                    "sense key specific descriptor SKSV bit is zero, shall be one".to_string(),
                );
            }
        }
        at = body;
    }
    out
}

/// Records one case for the descriptor layout of `d`, which the caller has already checked is 72h or 73h.
pub(super) fn record_layout(cases: &mut Vec<Case>, name: &str, d: &[u8]) {
    let found = problems(d);
    let actual = if found.is_empty() {
        "every descriptor as 4.5.2 defines it".to_string()
    } else {
        found.join("; ")
    };
    record(
        cases,
        SECTION,
        label(
            name,
            "SPC-3 4.5.2.1 to 4.5.2.4 descriptor format sense layout",
        ),
        "header, descriptor lengths and the VALID and SKSV bits as 4.5.2 requires",
        actual,
        found.is_empty(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A conforming block: the information, sense key specific and FRU descriptors after the header.
    fn good() -> Vec<u8> {
        let mut d = vec![0x72, 0x05, 0x25, 0x00, 0, 0, 0, 0];
        d.extend_from_slice(&[0x00, 0x0a, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        d.extend_from_slice(&[0x02, 0x06, 0, 0, 0x80, 0x14, 0, 0]);
        d.extend_from_slice(&[0x03, 0x02, 0x00, 0x09]);
        let n = (d.len() - 8) as u8;
        d[7] = n;
        d
    }

    #[test]
    fn a_conforming_block_has_no_problems() {
        assert_eq!(problems(&good()), Vec::<String>::new());
    }

    #[test]
    fn a_fixed_format_block_is_not_descriptor_format() {
        let mut d = good();
        d[0] = 0x70;
        assert_eq!(problems(&d).len(), 1);
    }

    #[test]
    fn the_valid_and_skss_bits_must_be_set() {
        let mut d = good();
        d[10] = 0x00; // information VALID
        d[24] = 0x00; // sense key specific SKSV
        let p = problems(&d);
        assert!(p.iter().any(|m| m.contains("VALID")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("SKSV")), "{p:?}");
    }

    #[test]
    fn a_wrong_length_and_a_repeated_type_are_found() {
        let mut d = good();
        d[9] = 0x09; // information length 09h, should be 0Ah
        let mut repeat = d.clone();
        repeat.extend_from_slice(&[0x03, 0x02, 0x00, 0x09]);
        repeat[7] = (repeat.len() - 8) as u8;
        let p = problems(&d);
        assert!(p.iter().any(|m| m.contains("length 09h")), "{p:?}");
        let q = problems(&repeat);
        assert!(q.iter().any(|m| m.contains("appears twice")), "{q:?}");
    }

    #[test]
    fn a_descriptor_past_the_length_is_found() {
        let mut d = good();
        d[7] -= 1;
        assert!(problems(&d).iter().any(|m| m.contains("runs past")));
    }
}
