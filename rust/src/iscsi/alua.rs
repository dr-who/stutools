//! The `mpio` cases of `--compliance`: asymmetric logical unit access (SPC-6 5.18), which Windows
//! MSDSM, Linux dm-multipath (scsi_dh_alua) and VMware use to choose paths. The TPGS field of standard
//! INQUIRY must agree with REPORT TARGET PORT GROUPS; VPD 83h must name the answering port and its group
//! (relative target port and target port group designators) as RTPG does; each group's state must be
//! one its supported-state bits allow; the extended header format must list the same groups. SET TARGET
//! PORT GROUPS works only with explicit ALUA: a no-op on the answering port's group, a reserved state
//! refused, and a real transition of another group and back, which tells other nexuses ASYMMETRIC ACCESS
//! STATE CHANGED. Through a standby port, the commands SPC-3 5.8.2.4.4 lists must work and TEST UNIT
//! READY and READ must report the standby state.

use super::alua_transition::{current_state, refusals, transition};
use super::cases::{REFUSED_SA, Want, expect, introduced_in, record};
use super::lun_access::{Lun, unit_attentions, vpd};
use super::ops;
use super::path::Path;
use super::port::Port;
use super::port_groups::{parse_groups, rtpg, state_bit};
use super::scsi;
use super::scsi_fields::be16;
use super::seen::Seen;
use super::vpd_pages::parse_designations;
use crate::compliance::{Case, Edition};

pub(super) const SECTION: &str = "mpio";

/// What the ALUA cases found, for the Windows cases.
pub(super) struct Findings {
    /// TPGS is set and REPORT TARGET PORT GROUPS and the VPD 83h port designators agree.
    pub usable: bool,
    pub tpgs: u8,
    pub own_state: Option<u8>,
}

/// The ALUA cases through an active port.
pub(super) fn run(
    s: &mut Port,
    lun: Lun,
    name: &str,
    tpgs: u8,
    others: &[&Path],
    cases: &mut Vec<Case>,
    seen: &mut Seen,
) -> Findings {
    let label = |what: &str| format!("{name} {what}");
    let mut findings = Findings {
        usable: false,
        tpgs,
        own_state: None,
    };
    // SPC-6 6.34: REPORT TARGET PORT GROUPS is supported when TPGS is not 00b, and refused otherwise.
    let wants: Vec<Want> = if tpgs != 0 {
        vec![Want::Good]
    } else {
        REFUSED_SA.to_vec()
    };
    let answer = expect(
        cases,
        SECTION,
        label(&format!(
            "SPC-3 6.25 REPORT TARGET PORT GROUPS (TPGS {tpgs:02b}b)"
        )),
        &wants,
        rtpg(s, false),
    );
    seen.answer("REPORT TARGET PORT GROUPS", SECTION, &answer);
    // SPC-3 6.25 negative: service action 1Fh is reserved in MAINTENANCE IN, so it is an invalid field in the CDB.
    expect(
        cases,
        SECTION,
        label("SPC-3 6.25 MAINTENANCE IN with reserved service action 1Fh refused"),
        &[Want::Ascq(0x5, 0x24, 0x00)],
        s.command(&[0xa3, 0x1f, 0, 0, 0, 0, 0, 0, 0x10, 0, 0, 0], 16, None),
    );
    // SPC-3 6.25 error: a short allocation length returns only that many bytes, while RETURN DATA LENGTH still
    // gives the whole list (SPC-3 4.3.4.6). Sent with 8 bytes allocated.
    let short = s.command(&[0xa3, 0x0a, 0, 0, 0, 0, 0, 0, 0, 8, 0, 0], 8, None);
    let a = expect(
        cases,
        SECTION,
        label("SPC-3 6.25 REPORT TARGET PORT GROUPS with an allocation length of 8"),
        &[Want::Good],
        short,
    );
    if let Some(sh) = a.1.filter(|o| o.status == 0) {
        let declared =
            4 + u32::from_be_bytes([sh.data[0], sh.data[1], sh.data[2], sh.data[3]]) as usize;
        record(
            cases,
            SECTION,
            label("SPC-3 6.25 short allocation returns 8 bytes and the full RETURN DATA LENGTH"),
            "8 bytes, declared length beyond 8".to_string(),
            format!("{} bytes, declared {declared}", sh.data.len()),
            sh.data.len() == 8 && declared > 8,
        );
    }
    // SPC-3 6.25 NVM not ready and command timeout need a device whose nonvolatile memory is not ready
    // or a target that stalls; none of the lab targets does either, so these are recorded as not run.
    cases.push(crate::compliance::info(
        SECTION,
        label("SPC-3 6.25 REPORT TARGET PORT GROUPS with nonvolatile memory not ready (NOT READY)"),
        "not run: no lab target has a nonvolatile memory that is not ready".into(),
    ));
    cases.push(crate::compliance::info(
        SECTION,
        label("SPC-3 6.25 REPORT TARGET PORT GROUPS command timeout"),
        "not run: no lab target stalls a MAINTENANCE IN command".into(),
    ));
    let Some(o) = answer.1.filter(|o| o.status == 0) else {
        return findings;
    };
    let (_, groups) = parse_groups(&o.data);
    if groups.is_empty() {
        record(
            cases,
            SECTION,
            label("REPORT TARGET PORT GROUPS lists a group"),
            "one or more",
            "none",
            false,
        );
        return findings;
    }
    // SPC-6 7.7.6, 7.7.6.8: with ALUA, VPD 83h names the relative target port (type 4h) and its
    // target port group (type 5h), association 1 (the target port).
    let ids = vpd(s, 0x83, 4096)
        .ok()
        .filter(|o| o.status == 0)
        .map(|o| parse_designations(&o.data).0)
        .unwrap_or_default();
    let port = ids
        .iter()
        .find(|d| d.kind == 4 && d.association == 1)
        .map(|d| be16(&d.value, 2));
    let group = ids
        .iter()
        .find(|d| d.kind == 5 && d.association == 1)
        .map(|d| be16(&d.value, 2));
    let listed = match (port, group) {
        (Some(p), Some(g)) => groups
            .iter()
            .find(|x| x.id == g)
            .filter(|x| x.ports.contains(&p)),
        _ => None,
    };
    record(
        cases,
        SECTION,
        label("VPD 83h port and group agree with REPORT TARGET PORT GROUPS"),
        "the group lists the port",
        format!("port {port:?}, group {group:?}"),
        listed.is_some(),
    );
    findings.own_state = listed.map(|g| g.state);
    findings.usable = tpgs != 0 && listed.is_some();
    // SPC-6 6.34: each group's state is one of the states it says it supports.
    for g in &groups {
        record(
            cases,
            SECTION,
            label(&format!(
                "SPC-3 6.25 group {} state is a supported state",
                g.id
            )),
            "its *_SUP bit set",
            format!(
                "{} with supported bits {:08b}b",
                scsi::state_name(g.state),
                g.supported
            ),
            g.supported & state_bit(g.state) != 0,
        );
    }
    // SPC-3 6.25: the return data length covers exactly the target port group descriptors, and there is one
    // descriptor for each target port group. Each descriptor is 8 bytes and 4 per target port (TARGET PORT COUNT).
    let (walked, consumed, declared) = walk_descriptors(&o.data);
    let mut unique = walked.clone();
    unique.sort_unstable();
    unique.dedup();
    record(
        cases,
        SECTION,
        label("SPC-3 6.25 RETURN DATA LENGTH covers the target port group descriptors"),
        format!("the descriptors end at byte {declared}"),
        format!("descriptors end at byte {consumed}"),
        consumed == declared && declared <= o.data.len(),
    );
    record(
        cases,
        SECTION,
        label("SPC-3 6.25 one target port group descriptor for each target port group"),
        format!(
            "{} descriptors, one per group, no group repeated",
            groups.len()
        ),
        format!(
            "{} descriptors, {} distinct groups",
            walked.len(),
            unique.len()
        ),
        walked.len() == groups.len() && unique.len() == walked.len(),
    );
    // SPC-6 6.34: PARAMETER DATA FORMAT 001b asks for the extended header; the groups are the same.
    let ext = rtpg(s, true);
    let a = expect(
        cases,
        SECTION,
        label("REPORT TARGET PORT GROUPS, extended header"),
        &[Want::Good],
        ext,
    );
    // SPC-4 added PARAMETER DATA FORMAT; in SPC-3 those bits are reserved.
    introduced_in(cases, Edition::Spc(4));
    if let Some(o) = a.1.filter(|o| o.status == 0) {
        let (extended, again) = parse_groups(&o.data);
        let same = again.iter().map(|g| (g.id, g.state)).collect::<Vec<_>>()
            == groups.iter().map(|g| (g.id, g.state)).collect::<Vec<_>>();
        record(
            cases,
            SECTION,
            label("extended header lists the same groups"),
            "RTPG_FMT 001b, same groups",
            format!(
                "RTPG_FMT {}, {}",
                if extended { "001b" } else { "000b" },
                if same {
                    "same groups"
                } else {
                    "different groups"
                }
            ),
            extended && same,
        );
        introduced_in(cases, Edition::Spc(4));
    }
    let explicit = tpgs & 0x2 != 0;
    let own = listed.cloned().unwrap_or_else(|| groups[0].clone());
    if !explicit {
        // SPC-6 6.43: SET TARGET PORT GROUPS is for explicit ALUA; without it the command is refused.
        let a = expect(
            cases,
            SECTION,
            label("SPC-3 6.31 SET TARGET PORT GROUPS without explicit ALUA"),
            &[Want::Key(0x5)],
            ops::set_port_group_state(s, own.id, own.state),
        );
        seen.answer("SET TARGET PORT GROUPS", SECTION, &a);
        return findings;
    }
    if own.state == 0xf {
        record(
            cases,
            SECTION,
            label("SET TARGET PORT GROUPS no-op"),
            "skipped",
            "group is transitioning",
            true,
        );
    } else {
        // SPC-6 6.43: setting a group to its own state changes nothing.
        let a = expect(
            cases,
            SECTION,
            label(&format!(
                "SPC-3 6.31 SET TARGET PORT GROUPS group {} to its own state",
                own.id
            )),
            &[Want::Good],
            ops::set_port_group_state(s, own.id, own.state),
        );
        seen.answer("SET TARGET PORT GROUPS", SECTION, &a);
        let after = current_state(s, own.id);
        record(
            cases,
            SECTION,
            label("state unchanged by the no-op"),
            scsi::state_name(own.state),
            after.map_or("group missing", scsi::state_name),
            after == Some(own.state),
        );
    }
    // SPC-6 6.43: an unsupported state (5h is reserved) is an invalid field in the parameter list.
    let a = expect(
        cases,
        SECTION,
        label("SPC-3 6.31 SET TARGET PORT GROUPS to reserved state 5h refused"),
        &[Want::Ascq(0x5, 0x26, 0x00)],
        ops::set_port_group_state(s, own.id, 0x5),
    );
    seen.answer("SET TARGET PORT GROUPS", SECTION, &a);
    let _ = unit_attentions(s);
    // SPC-3 6.31: a parameter list length of zero transfers no data and changes no asymmetric access state.
    let before = current_state(s, own.id);
    let zero = s.command(&[0xa3, 0x0a, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 0, None);
    let a = expect(
        cases,
        SECTION,
        label("SPC-3 6.31 SET TARGET PORT GROUPS with a parameter list length of zero"),
        &[Want::Good],
        zero,
    );
    seen.answer("SET TARGET PORT GROUPS", SECTION, &a);
    let after = current_state(s, own.id);
    record(
        cases,
        SECTION,
        label("SPC-3 6.31 no state change for a parameter list length of zero"),
        before.map_or("group missing", scsi::state_name),
        after.map_or("group missing", scsi::state_name),
        before.is_some() && before == after,
    );
    refusals(s, name, &groups, cases);
    transition(s, lun, name, &own, &groups, others, cases);
    findings
}

/// The target port group identifiers in REPORT TARGET PORT GROUPS parameter data, walked descriptor by
/// descriptor (SPC-3 6.25 table 164), and the byte count the descriptors span from the start of the list.
fn walk_descriptors(data: &[u8]) -> (Vec<u16>, usize, usize) {
    // RETURN DATA LENGTH counts the bytes after the 4-byte header: the list ends at 4 + that length.
    let declared = data.get(0..4).map_or(0, |b| {
        4 + u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
    });
    let end = declared.min(data.len());
    let mut ids = Vec::new();
    let mut at = 4;
    while at + 8 <= end {
        ids.push(u16::from_be_bytes([data[at + 2], data[at + 3]]));
        at += 8 + 4 * usize::from(data[at + 7]);
    }
    (ids, at, declared)
}
