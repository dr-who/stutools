//! SPC-3 6.3.3 and 6.3.5 (ISO/IEC 14776-453:2008, EXTENDED COPY): "If a copy manager receives an unsupported
//! descriptor type code in a segment descriptor, the command shall be terminated with CHECK CONDITION status, with
//! the sense key set to ILLEGAL REQUEST, and the additional sense code set to UNSUPPORTED SEGMENT DESCRIPTOR TYPE
//! CODE" (26h/09h). The probe sends an EXTENDED COPY (LID1) list with one segment descriptor of type EEh and no
//! target descriptors, so nothing is copied. Target descriptors are not sent, so a device that checks the target
//! index first answers INVALID FIELD IN PARAMETER LIST (26h/00h) instead; that is recorded as not isolated. A device without EXTENDED COPY refuses it as an invalid operation code (20h), which is allowed.

use super::cases::{Want, expect};
use super::disk::{SECTION, label};
use super::port::Port;
use crate::compliance::Case;

/// A LID1 parameter list: header (16 bytes, no target descriptors) and one 8-byte segment descriptor of type EEh.
fn list() -> Vec<u8> {
    let mut v = vec![
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00,
    ];
    v.extend_from_slice(&[0xee, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0x00]);
    v
}

pub(super) fn run(s: &mut Port, name: &str, cases: &mut Vec<Case>) {
    let data = list();
    let n = (data.len() as u32).to_be_bytes();
    // EXTENDED COPY (LID1): opcode 83h, service action 00h, parameter list length in bytes 10 to 13.
    let cdb = [
        0x83, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, n[0], n[1], n[2], n[3], 0, 0,
    ];
    let answer = s.command(&cdb, 0, Some(&data));
    // A device that checks the (absent) target index first answers 26h/00h: the segment check is then not reached,
    // so that answer is information, not a pass for the segment rule.
    let not_isolated = matches!(&answer, Ok(o) if o.status == 2 && super::cases::sense(&o.sense) == (0x5, 0x26, 0x00));
    if not_isolated {
        super::cases::record_info(
            cases,
            SECTION,
            label(
                name,
                "SPC-3 6.3.3 EXTENDED COPY unsupported segment descriptor type EEh",
            ),
            "not isolated: INVALID FIELD IN PARAMETER LIST (26h/00h) answered first, the segment type was not reached",
        );
        return;
    }
    expect(
        cases,
        SECTION,
        label(
            name,
            "SPC-3 6.3.3 EXTENDED COPY unsupported segment descriptor type EEh",
        ),
        &[Want::Ascq(0x5, 0x26, 0x09), Want::Ascq(0x5, 0x20, 0x00)],
        answer,
    );
}
