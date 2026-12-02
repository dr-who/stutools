//! The command support cases of the `disk` section: REPORT SUPPORTED OPERATION CODES (SPC-6 6.32) in
//! all its forms, its list agreeing with the one-command answers, and REPORT SUPPORTED TASK
//! MANAGEMENT FUNCTIONS (6.35) with and without REPD.

use super::cases::{REFUSED_SA, Want, expect, record};
use super::disk::{Disk, SECTION, label};
use super::operation_codes::{parse_rsoc, rsoc_all, rsoc_one};
use super::port::Port;
use super::scsi_fields::be16;
use super::seen::Seen;
use super::session::Outcome;
use crate::Result;
use crate::compliance::Case;

/// SPC-6 6.32 REPORT SUPPORTED OPERATION CODES and 6.35 REPORT SUPPORTED TASK MANAGEMENT FUNCTIONS.
pub(super) fn operation_codes(
    s: &mut Port,
    name: &str,
    cases: &mut Vec<Case>,
    seen: &mut Seen,
    disk: &mut Disk,
) {
    let mut wants = vec![Want::Good];
    wants.extend(REFUSED_SA);
    let answer = expect(
        cases,
        SECTION,
        label(name, "REPORT SUPPORTED OPERATION CODES, all, RCTD"),
        &wants,
        rsoc_all(s, true),
    );
    let rctd = matches!(&answer.1, Some(o) if o.status == 0);
    seen.fact("RSOC RCTD", rctd);
    let list = if rctd {
        seen.answer("REPORT SUPPORTED OPERATION CODES", SECTION, &answer);
        answer.1.map(|o| o.data)
    } else {
        let again = expect(
            cases,
            SECTION,
            label(name, "REPORT SUPPORTED OPERATION CODES, all"),
            &wants,
            rsoc_all(s, false),
        );
        seen.answer("REPORT SUPPORTED OPERATION CODES", SECTION, &again);
        again.1.filter(|o| o.status == 0).map(|o| o.data)
    };
    seen.fact("RSOC 000b", list.is_some());
    disk.rsoc = list.as_deref().map(parse_rsoc);
    if let Some(rsoc) = &disk.rsoc {
        // The commands this section has already seen answer GOOD must be listed.
        let required: [(u8, Option<u16>, &str); 6] = [
            (0x12, None, "INQUIRY"),
            (0x25, None, "READ CAPACITY (10)"),
            (0x9e, Some(0x10), "READ CAPACITY (16)"),
            (0x5a, None, "MODE SENSE (10)"),
            (0xa3, Some(0x0c), "REPORT SUPPORTED OPERATION CODES"),
            (0x00, None, "TEST UNIT READY"),
        ];
        let missing: Vec<&str> = required
            .iter()
            .filter(|(op, sa, _)| {
                !rsoc
                    .iter()
                    .any(|c| c.opcode == *op && (sa.is_none() || c.service_action == *sa))
            })
            .map(|(_, _, n)| *n)
            .collect();
        record(
            cases,
            SECTION,
            label(
                name,
                "REPORT SUPPORTED OPERATION CODES lists the discovery commands",
            ),
            "all listed",
            if missing.is_empty() {
                format!("{} commands listed", rsoc.len())
            } else {
                format!("missing {}", missing.join(", "))
            },
            missing.is_empty(),
        );
        // SPC-6 6.32.3: one_command for READ (10) reports SUPPORT 011b and a 10-byte CDB usage map.
        let one = rsoc_one(s, 0x28, None);
        let ok = matches!(&one, Ok(o) if o.status == 0 && o.data[1] & 0x07 == 0x03 && be16(&o.data, 2) == 10 && o.data[4] == 0x28);
        seen.fact("RSOC 001b", ok);
        record(
            cases,
            SECTION,
            label(name, "one_command (001b) for READ (10)"),
            "SUPPORT 011b, CDB SIZE 10",
            show_one(&one),
            ok,
        );
        // SPC-3 6.23.3 (ISO/IEC 14776-453): the CDB usage map of READ (10). The first byte is the operation code, and
        // a field the device evaluates has all its bits set to one: the LOGICAL BLOCK ADDRESS (CDB bytes 2 to 5) and
        // the TRANSFER LENGTH (bytes 7 and 8).
        let problems = match &one {
            Ok(o) if o.status == 0 => one_command_usage_problems(&o.data),
            _ => vec!["no answer".to_string()],
        };
        record(
            cases,
            SECTION,
            label(
                name,
                "SPC-3 6.23.3 one_command (001b) for READ (10): CDB usage map",
            ),
            "reserved SUPPORT not used; usage data starts 28h; LBA and TRANSFER LENGTH bits all one",
            if problems.is_empty() {
                "usage map as 6.23.3 requires".to_string()
            } else {
                problems.join("; ")
            },
            problems.is_empty(),
        );
        // SPC-6 6.32.3: 010b names an operation code with service actions: READ CAPACITY (16).
        let both = rsoc_one(s, 0x9e, Some(0x10));
        let ok = matches!(&both, Ok(o) if o.status == 0 && o.data[1] & 0x07 == 0x03 && be16(&o.data, 2) == 16);
        seen.fact("RSOC 010b", ok);
        record(
            cases,
            SECTION,
            label(name, "one_command (010b) for READ CAPACITY (16)"),
            "SUPPORT 011b, CDB SIZE 16",
            show_one(&both),
            ok,
        );
        // FORMAT UNIT is mandatory (SBC-5 table 34) and destroys data, so only RSOC is asked about it.
        disk.format_unit_support = rsoc_one(s, 0x04, None)
            .ok()
            .filter(|o| o.status == 0)
            .map(|o| o.data[1] & 0x07);
    }
    let a = 16u32.to_be_bytes();
    // SPC-6 6.35: the basic form first, so a device that has the command but not REPD (INVALID FIELD
    // IN CDB for that bit) is known to support it.
    let basic = s.command(
        &[0xa3, 0x0d, 0, 0, 0, 0, a[0], a[1], a[2], a[3], 0, 0],
        16,
        None,
    );
    let mut wants = vec![Want::Good];
    wants.extend(REFUSED_SA);
    let answer = expect(
        cases,
        SECTION,
        label(name, "REPORT SUPPORTED TASK MANAGEMENT FUNCTIONS"),
        &wants,
        basic,
    );
    seen.answer(
        "REPORT SUPPORTED TASK MANAGEMENT FUNCTIONS",
        SECTION,
        &answer,
    );
    if let Some(o) = answer.1.filter(|o| o.status == 0) {
        disk.tmf_bits = Some([o.data[0], o.data[1]]);
    }
    let repd = s.command(
        &[0xa3, 0x0d, 0x80, 0, 0, 0, a[0], a[1], a[2], a[3], 0, 0],
        16,
        None,
    );
    let mut wants = vec![Want::Good];
    wants.extend(REFUSED_SA);
    let answer = expect(
        cases,
        SECTION,
        label(name, "REPORT SUPPORTED TASK MANAGEMENT FUNCTIONS, REPD"),
        &wants,
        repd,
    );
    seen.answer(
        "REPORT SUPPORTED TASK MANAGEMENT FUNCTIONS",
        SECTION,
        &answer,
    );
    if let Some(o) = answer.1.filter(|o| o.status == 0) {
        // SPC-6 table 267: with REPD the additional data length is 0Ch.
        seen.fact("RSTMF REPD", o.data.get(3) == Some(&0x0c));
        disk.tmf_bits = Some([o.data[0], o.data[1]]);
        record(
            cases,
            SECTION,
            label(name, "REPD answer is the extended format"),
            "ADDITIONAL DATA LENGTH 0Ch",
            format!("{:02x}h", o.data[3]),
            o.data.get(3) == Some(&0x0c),
        );
        // SPC-4 added REPD; in SPC-3 the bit is reserved.
        super::cases::introduced_in(cases, crate::compliance::Edition::Spc(4));
    } else {
        seen.fact("RSTMF REPD", false);
    }
}

/// Every way the one_command parameter data in `d` breaks SPC-3 6.23.3 for READ (10).
fn one_command_usage_problems(d: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    if d.len() < 4 {
        return vec![format!(
            "data is {} bytes, 4 needed before the CDB usage data",
            d.len()
        )];
    }
    // Table 158: 010b, 100b, 110b and 111b are reserved.
    let support = d[1] & 0x07;
    if matches!(support, 0b010 | 0b100 | 0b110 | 0b111) {
        out.push(format!("SUPPORT {support:03b}b is reserved (table 158)"));
    }
    let size = be16(d, 2) as usize;
    let Some(usage) = d.get(4..4 + size) else {
        return vec![format!("CDB SIZE {size} runs past the data")];
    };
    if usage.first() != Some(&0x28) {
        out.push(format!(
            "first usage byte {:02x}h, the operation code is 28h",
            usage[0]
        ));
    }
    for (i, name) in [(2usize, "LBA"), (7, "TRANSFER LENGTH")] {
        let len = if name == "LBA" { 4 } else { 2 };
        for b in i..i + len {
            if usage.get(b).copied() != Some(0xff) {
                out.push(format!(
                    "{name} usage byte {b} is {:02x}h, all bits of an evaluated field are one",
                    usage.get(b).copied().unwrap_or(0)
                ));
                break;
            }
        }
    }
    out
}

pub(super) fn show_one(r: &Result<Outcome>) -> String {
    match r {
        Ok(o) if o.status == 0 => format!(
            "SUPPORT {:03b}b, CDB SIZE {}",
            o.data[1] & 0x07,
            be16(&o.data, 2)
        ),
        Ok(o) => super::cases::describe(o),
        Err(e) => e.clone(),
    }
}

#[cfg(test)]
mod usage_tests {
    use super::one_command_usage_problems;

    /// SPC-3 6.23.3: READ (10) with SUPPORT 011b, CDB SIZE 10, the LBA and TRANSFER LENGTH bits all set.
    fn good() -> Vec<u8> {
        vec![
            0x00, 0x03, 0x00, 0x0a, 0x28, 0x00, 0xff, 0xff, 0xff, 0xff, 0x00, 0xff, 0xff, 0x00,
        ]
    }

    #[test]
    fn a_conforming_usage_map_has_no_problems() {
        assert!(one_command_usage_problems(&good()).is_empty());
    }

    #[test]
    fn a_reserved_support_value_an_unset_lba_bit_and_a_wrong_opcode_are_found() {
        let mut d = good();
        d[1] = 0x02;
        d[4 + 3] = 0x0f;
        d[4] = 0x2a;
        let p = one_command_usage_problems(&d);
        assert!(p.iter().any(|m| m.contains("reserved")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("LBA")), "{p:?}");
        assert!(p.iter().any(|m| m.contains("28h")), "{p:?}");
    }
}
