//! SPC-3 6.13 PREVENT ALLOW MEDIUM REMOVAL (ISO/IEC 14776-453:2008, table 118; SBC-3 5.15 for block devices, where
//! the command is optional): a device that implements it answers PREVENT 00b and 01b GOOD, and one that does not
//! refuses it as an invalid operation code (5/20/00), which is allowed. The values 10b and 11b are valid only when the RMB and MCHNGR bits
//! of the standard INQUIRY data are both one, so on a fixed disk (RMB 0) they are refused as an invalid field in
//! the CDB (5/24/00). Prevention is cleared before the section ends, so the target is left as it was found.

use super::cases::{Want, expect, record_info};
use super::disk::{SECTION, label};
use super::port::Port;
use crate::compliance::Case;

/// PREVENT ALLOW MEDIUM REMOVAL with the PREVENT field `prevent` (bits 1 and 0 of byte 4).
fn prevent(s: &mut Port, prevent: u8) -> crate::Result<super::session::Outcome> {
    s.command(&[0x1e, 0, 0, 0, prevent & 0x03, 0], 0, None)
}

pub(super) fn run(s: &mut Port, name: &str, cases: &mut Vec<Case>) {
    // SPC-3 6.4.2: byte 1 bit 7 is RMB and byte 6 bit 3 is MCHNGR in the standard INQUIRY data.
    let inquiry = s.command(&[0x12, 0, 0, 0, 36, 0], 36, None);
    let Some(rmb) = inquiry
        .ok()
        .filter(|o| o.status == 0 && o.data.len() > 1)
        .map(|o| o.data[1] & 0x80 != 0)
    else {
        return;
    };
    let at = |what: &str| {
        label(
            name,
            &format!("SPC-3 6.13 PREVENT ALLOW MEDIUM REMOVAL {what}"),
        )
    };
    expect(
        cases,
        SECTION,
        at("PREVENT 00b (allow removal), or not implemented (5/20/00)"),
        &[Want::Good, Want::Ascq(0x5, 0x20, 0x00)],
        prevent(s, 0b00),
    );
    expect(
        cases,
        SECTION,
        at("PREVENT 01b (prohibit removal from the data transport element)"),
        &[Want::Good, Want::Ascq(0x5, 0x20, 0x00)],
        prevent(s, 0b01),
    );
    // Clear the prevention before anything else is sent on this I_T nexus.
    expect(
        cases,
        SECTION,
        at("PREVENT 00b clears the prevention"),
        &[Want::Good, Want::Ascq(0x5, 0x20, 0x00)],
        prevent(s, 0b00),
    );
    if rmb {
        record_info(
            cases,
            SECTION,
            at("PREVENT 10b and 11b"),
            "RMB 1: the values are valid for this logical unit, not tested here",
        );
        return;
    }
    for (value, what) in [
        (0b10, "PREVENT 10b (changer only) refused on a fixed disk"),
        (0b11, "PREVENT 11b (both) refused on a fixed disk"),
    ] {
        expect(
            cases,
            SECTION,
            at(what),
            &[Want::Ascq(0x5, 0x24, 0x00), Want::Ascq(0x5, 0x20, 0x00)],
            prevent(s, value),
        );
    }
    // A refused 10b or 11b changes nothing, so the removal state is still allowed: a clearing 00b is sent anyway.
    let _ = prevent(s, 0b00);
}
