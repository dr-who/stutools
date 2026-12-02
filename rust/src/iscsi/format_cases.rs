//! SBC-3 5.3 FORMAT UNIT, its parameter list (5.3.2.2) and the initialization pattern descriptor (5.3.2.3). These are
//! destructive: the medium is formatted. They run only with `--destructive`, and only on the designated test LUN (the
//! LIO RAM LUN of iqn.2026-12.com.stutools:spit-pr-ram, LUN 0). On any other target they are recorded as not run.
//!
//! Clauses: FMTDATA 0 needs no parameter data (5.3.1). A parameter list header of zeros with FMTDATA 1 is accepted. A
//! LONGLIST header is accepted or refused as an invalid field (5.3.2.2: a requested function the device server does not
//! implement is INVALID FIELD IN PARAMETER LIST). A PROTECTION FIELD USAGE other than 000b on a device with PROTECT 0
//! is illegal (table 39). An initialization pattern of type 01h is written to every block (table 41, 5.3.2.3), so a
//! READ (10) of block 0 shows the pattern. Type 00h with a pattern length is refused (table 41 note a). Reserved type
//! 02h is refused (table 41).

use super::cases::{Want, expect, record, record_info};
use super::disk::{SECTION, label};
use super::port::Port;
use crate::compliance::Case;

/// FORMAT UNIT CDB: FMTDATA is bit 4 of byte 1, IMMED 0.
fn format_cdb(fmtdata: bool) -> [u8; 6] {
    [0x04, if fmtdata { 0x10 } else { 0 }, 0, 0, 0, 0]
}

/// A short parameter list header (table 37) with the given byte 1 flags (IP is bit 3) and no defect list.
fn short_header(byte1: u8) -> Vec<u8> {
    vec![0, byte1, 0, 0]
}

/// The initialization pattern descriptor (table 40): SI 0, pattern type, length n-3, then the pattern.
fn pattern_descriptor(kind: u8, pattern: &[u8]) -> Vec<u8> {
    let mut d = vec![0, kind, 0, 0];
    let len = (pattern.len() as u16).to_be_bytes();
    d[2] = len[0];
    d[3] = len[1];
    d.extend_from_slice(pattern);
    d
}

/// READ CAPACITY (10): the block length of the unit, or None when the answer is not GOOD.
fn block_length(s: &mut Port) -> Option<u32> {
    let o = s
        .command(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], 8, None)
        .ok()?;
    (o.status == 0 && o.data.len() >= 8)
        .then(|| u32::from_be_bytes([o.data[4], o.data[5], o.data[6], o.data[7]]))
}

/// The PROTECT bit of the standard INQUIRY data (SPC-4 6.4.2, byte 5 bit 0).
fn protect(s: &mut Port) -> Option<bool> {
    let o = s.command(&[0x12, 0, 0, 0, 36, 0], 36, None).ok()?;
    (o.status == 0 && o.data.len() > 5).then(|| o.data[5] & 0x01 != 0)
}

pub(super) fn run(s: &mut Port, name: &str, designated: bool, cases: &mut Vec<Case>) {
    if !designated {
        record_info(
            cases,
            SECTION,
            label(name, "SBC-3 5.3 FORMAT UNIT (destructive)"),
            "not run: needs --destructive and the designated test LUN (iqn.2026-12.com.stutools:spit-pr-ram, LUN 0)",
        );
        return;
    }
    let at = |what: &str| label(name, &format!("SBC-3 {what}"));

    // SBC-3 5.3.1: the simplest form, no parameter data.
    expect(
        cases,
        SECTION,
        at("5.3.1 FORMAT UNIT, no parameter data"),
        &[Want::Good],
        s.command(&format_cdb(false), 0, None),
    );

    // SBC-3 5.3.2.2: a short parameter list header of zeros (no defect list, no pattern).
    expect(
        cases,
        SECTION,
        at("5.3.2.2 FORMAT UNIT, short parameter list header of zeros"),
        &[Want::Good],
        s.command(&format_cdb(true), 0, Some(&short_header(0))),
    );

    // SBC-3 5.3.2.2: a long parameter list header is accepted, or refused because the function is not implemented.
    expect(
        cases,
        SECTION,
        at(
            "5.3.2.2 FORMAT UNIT, LONGLIST header of zeros (accepted or INVALID FIELD IN PARAMETER LIST)",
        ),
        &[Want::Good, Want::Ascq(0x5, 0x26, 0x00)],
        s.command(&[0x04, 0x10 | 0x20, 0, 0, 0, 0], 0, Some(&[0u8; 8])),
    );

    // SBC-3 table 39: PROTECTION FIELD USAGE other than 000b is illegal when the device does not protect.
    if protect(s) == Some(false) {
        expect(
            cases,
            SECTION,
            at(
                "5.3.2.2 table 39 FORMAT UNIT, PROTECTION FIELD USAGE 001b on an unprotected device refused",
            ),
            &[Want::Ascq(0x5, 0x26, 0x00)],
            s.command(&format_cdb(true), 0, Some(&[0x01, 0, 0, 0])),
        );
    }

    // SBC-3 5.3.2.3 and table 41: an initialization pattern of type 01h is written to every block.
    let pattern = [0xa5u8, 0x5a];
    let mut list = short_header(0x08); // IP 1
    list.extend(pattern_descriptor(0x01, &pattern));
    let formatted = expect(
        cases,
        SECTION,
        at("5.3.2.3 FORMAT UNIT, initialization pattern type 01h (A5 5Ah)"),
        &[Want::Good],
        s.command(&format_cdb(true), 0, Some(&list)),
    );
    if let Some(bl) = formatted.0.then(|| block_length(s)).flatten() {
        let read = s.command(&[0x28, 0, 0, 0, 0, 0, 0, 0, 1, 0], bl, None);
        let ok = matches!(&read, Ok(o) if o.status == 0 && o.data.len() >= bl as usize
            && o.data[..bl as usize].chunks(2).all(|c| c == pattern));
        record(
            cases,
            SECTION,
            at("5.3.2.3 block 0 holds the pattern in every block read"),
            "A5 5Ah repeated over the block",
            if ok { "as sent" } else { "not as sent" },
            ok,
        );
    }

    // Table 41 note a: type 00h (default pattern) with a pattern length is illegal.
    let mut bad = short_header(0x08);
    bad.extend(pattern_descriptor(0x00, &[0x11]));
    expect(
        cases,
        SECTION,
        at("5.3.2.3 table 41 note a FORMAT UNIT, type 00h with a pattern length refused"),
        &[Want::Ascq(0x5, 0x26, 0x00)],
        s.command(&format_cdb(true), 0, Some(&bad)),
    );

    // Table 41: type 02h is reserved, and a reserved code value in a defined field is an error (SPC-4 3.3.9).
    let mut reserved = short_header(0x08);
    reserved.extend(pattern_descriptor(0x02, &[0x11]));
    expect(
        cases,
        SECTION,
        at("5.3.2.3 table 41 FORMAT UNIT, reserved pattern type 02h refused"),
        &[Want::Ascq(0x5, 0x26, 0x00)],
        s.command(&format_cdb(true), 0, Some(&reserved)),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_descriptor_carries_its_length_and_pattern() {
        assert_eq!(
            pattern_descriptor(0x01, &[0xa5, 0x5a]),
            vec![0, 1, 0, 2, 0xa5, 0x5a]
        );
        assert_eq!(format_cdb(true)[1], 0x10);
        assert_eq!(short_header(0x08), vec![0, 8, 0, 0]);
    }
}
