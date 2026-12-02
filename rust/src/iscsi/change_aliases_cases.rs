//! SPC-3 6.2.1 CHANGE ALIASES: MAINTENANCE OUT, service action 0Bh (the 2000 proposal 00-425r3 gives the
//! command as 7.xx; the final clause number may differ). CHANGE ALIASES is never sent in a state-changing
//! form. Two probes change nothing: a parameter list length of zero requests no change, and a length too short
//! for the 8-byte header is refused with PARAMETER LIST LENGTH ERROR before any alias is touched. A device
//! that does not implement the command refuses both as an invalid operation code or field, which is allowed.

use super::cases::{Want, expect};
use super::disk::{SECTION, label};
use super::port::Port;
use crate::compliance::Case;

/// MAINTENANCE OUT, service action 0Bh, with a parameter list of `length` bytes (bytes 6 to 9, MSB first).
fn change_aliases(length: u32) -> [u8; 12] {
    let n = length.to_be_bytes();
    [0xa4, 0x0b, 0, 0, 0, 0, n[0], n[1], n[2], n[3], 0, 0]
}

pub(super) fn run(s: &mut Port, name: &str, cases: &mut Vec<Case>) {
    // SPC-3 6.2.1: a zero length requests no change; GOOD is allowed, and so is a refusal for an unimplemented command.
    expect(
        cases,
        SECTION,
        label(
            name,
            "SPC-3 6.2.1 CHANGE ALIASES, parameter list length 0, changes nothing",
        ),
        &[Want::Good, Want::Asc(0x05, 0x20), Want::Asc(0x05, 0x24)],
        s.command(&change_aliases(0), 0, None),
    );
    // SPC-3 6.2.1: a list too short for its header is refused with PARAMETER LIST LENGTH ERROR (1Ah/00h), with no change.
    expect(
        cases,
        SECTION,
        label(
            name,
            "SPC-3 6.2.1 CHANGE ALIASES, a list shorter than its header: PARAMETER LIST LENGTH ERROR",
        ),
        &[
            Want::Ascq(0x05, 0x1a, 0x00),
            Want::Asc(0x05, 0x20),
            Want::Asc(0x05, 0x24),
        ],
        s.command(&change_aliases(4), 4, Some(&[0, 0, 0, 0])),
    );
}
