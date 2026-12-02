//! SPC-3 6.17.4 RECEIVE COPY RESULTS, OPERATING PARAMETERS (service action 03h; ISO/IEC 14776-453:2008, table 139):
//! "If a device server supports the EXTENDED COPY command, then it shall also support the RECEIVE COPY RESULTS
//! command with OPERATING PARAMETERS service action." The case runs only when REPORT SUPPORTED OPERATION CODES
//! lists EXTENDED COPY (LID1, 83h/00h). Without EXTENDED COPY the command may be refused, which is allowed. The
//! parameter data is checked against table 139: AVAILABLE DATA (n-3), reserved bytes 4 to 7 zero, and at least the
//! 38 bytes the table defines.

use super::cases::{Want, expect, record};
use super::disk::{SECTION, label};
use super::operation_codes::support;
use super::port::Port;
use crate::compliance::Case;

/// The RECEIVE COPY RESULTS CDB with service action 03h and an allocation length of `alloc` (bytes 10 to 13).
fn operating_parameters(alloc: u32) -> [u8; 16] {
    let a = alloc.to_be_bytes();
    [
        0x84, 0x03, 0, 0, 0, 0, 0, 0, 0, 0, a[0], a[1], a[2], a[3], 0, 0,
    ]
}

/// Every way the OPERATING PARAMETERS data `d` breaks table 139.
fn problems(d: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    if d.len() < 4 {
        return vec![format!(
            "{} bytes, the AVAILABLE DATA field is 4 bytes",
            d.len()
        )];
    }
    let available = u32::from_be_bytes([d[0], d[1], d[2], d[3]]) as usize;
    if available < 34 {
        out.push(format!(
            "AVAILABLE DATA {available}, table 139 defines bytes 0 to 37 (at least 34)"
        ));
    }
    if d.len() < 8 || d[4..8].iter().any(|&b| b != 0) {
        out.push(format!(
            "reserved bytes 4 to 7 are {:02x?}",
            d.get(4..8).unwrap_or(&[])
        ));
    }
    out
}

/// SPC-3 6.17.4: runs when EXTENDED COPY is listed, and then the copy manager's parameters are read and checked.
pub(super) fn run(s: &mut Port, name: &str, cases: &mut Vec<Case>) {
    let copy = support(s, 0x83, Some(0x00));
    let listed = matches!(copy, Some(0b011 | 0b101));
    let r = s.command(&operating_parameters(256), 256, None);
    if !listed {
        // The command may be refused when EXTENDED COPY is not implemented: either answer passes.
        expect(
            cases,
            SECTION,
            label(
                name,
                "SPC-3 6.17.4 RECEIVE COPY RESULTS OPERATING PARAMETERS, EXTENDED COPY not listed",
            ),
            &[
                Want::Good,
                Want::Ascq(0x5, 0x20, 0x00),
                Want::Ascq(0x5, 0x24, 0x00),
            ],
            r,
        );
        return;
    }
    let (ok, o) = expect(
        cases,
        SECTION,
        label(
            name,
            "SPC-3 6.17.4 RECEIVE COPY RESULTS OPERATING PARAMETERS (EXTENDED COPY listed)",
        ),
        &[Want::Good],
        r,
    );
    if let Some(o) = o.filter(|_| ok) {
        let found = problems(&o.data);
        record(
            cases,
            SECTION,
            label(name, "SPC-3 6.17.4 OPERATING PARAMETERS data (table 139)"),
            "AVAILABLE DATA at least 34, reserved bytes 4 to 7 zero",
            if found.is_empty() {
                "as table 139 requires".to_string()
            } else {
                found.join("; ")
            },
            found.is_empty(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conforming_block_passes_and_each_fault_is_found() {
        let mut d = vec![0, 0, 0, 34];
        d.extend_from_slice(&[0; 34]);
        assert!(problems(&d).is_empty());
        d[5] = 1;
        assert_eq!(problems(&d).len(), 1);
        let short = vec![0, 0, 0, 10, 0, 0, 0, 0, 0, 0];
        assert!(
            problems(&short)
                .iter()
                .any(|m| m.contains("AVAILABLE DATA 10"))
        );
    }
}
