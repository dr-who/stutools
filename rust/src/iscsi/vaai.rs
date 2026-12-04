//! The `vaai` cases of `--compliance`: the offloaded operations VMware ESXi (VAAI) and Windows (ODX) use,
//! beyond what the `io`, `unmap`, `ats` and `odx` sections already send, and one verdict per operation.
//!
//! Block Zero is WRITE SAME. SBC-3 5.43 to 5.45: every block of the range holds the block sent; NDOB 1 with
//! UNMAP 0 is INVALID FIELD IN CDB (table 122); ANCHOR 1 with UNMAP 0 is INVALID FIELD IN CDB on a logical unit
//! with logical block provisioning management (table 120), and ignored or refused on a fully provisioned one;
//! NUMBER OF LOGICAL BLOCKS 0 with WSNZ 1, and more blocks than MAXIMUM WRITE SAME LENGTH, are INVALID FIELD IN
//! CDB; a range past the last LBA is terminated (SBC-3 4.5, LOGICAL BLOCK ADDRESS OUT OF RANGE its example).
//!
//! Full Copy is EXTENDED COPY (LID1) with an identification descriptor target descriptor (E4h, SPC-3 6.3.6.2)
//! naming this logical unit by its VPD 83h designator, and block to block segment descriptors (02h, 6.3.7.5).
//! SPC-3 6.3.1: a parameter list length of zero is no error and moves nothing; a list cut short by the length is
//! PARAMETER LIST LENGTH ERROR and moves nothing; more target or segment descriptors than the operating
//! parameters allow are TOO MANY TARGET (26h/06h) or SEGMENT (26h/08h) DESCRIPTORS. 6.3.6.1 and 6.3.7.1: an
//! unsupported target descriptor type is 26h/07h and an unsupported segment descriptor type 26h/09h; a copy
//! target the copy manager cannot reach is COPY ABORTED with UNREACHABLE COPY TARGET (08h/04h, 6.3.7.1) or COPY
//! TARGET DEVICE NOT REACHABLE (0Dh/02h, 6.3.3). 6.3.7.5: a segment of zero blocks is no error and writes nothing;
//! a segment of n blocks copies them. 6.17.4: the OPERATING PARAMETERS list the descriptor type codes the copy
//! manager supports, in ascending order.
//!
//! Every block the cases change is read first and written back at the end. The verdict per operation comes from
//! what every section recorded in `seen`: not implemented (refused cleanly), implemented and correct, or
//! implemented and wrong.

use super::block_io::cdb16;
use super::cases::{REFUSED_SA, Want, describe, expect, record, record_info};
use super::disk::Disk;
use super::lun_access::pattern;
use super::port::Port;
use super::seen::Seen;
use super::vpd_pages::{Designation, names_lun, parse_designations};
use crate::Result;
use crate::compliance::{Case, Verdict};

const SECTION: &str = "vaai";

/// WRITE SAME (16) byte 1 (SBC-3 table 121): ANCHOR and NDOB. The UNMAP bit is the `unmap` section's.
const WS_ANCHOR: u8 = 0x10;
const WS_NDOB: u8 = 0x01;

/// The ranges the cases use, counted back from the last LBA so they stay clear of the last two blocks the
/// other sections use: WRITE SAME at 40 before the end, the copy source at 30 and destination at 24.
const WS_BACK: u64 = 40;
const WS_BLOCKS: u32 = 8;
const COPY_SOURCE_BACK: u64 = 30;
const COPY_DEST_BACK: u64 = 24;
const COPY_BLOCKS: u16 = 4;
/// The ranges reach 40 blocks back from the last LBA; the MAXIMUM WRITE SAME LENGTH case checks its own room.
const MIN_BLOCKS: u64 = 128;
const MAX_WRITE_SAME_PROBED: u64 = 1024;

/// EXTENDED COPY descriptor codes (SPC-3 table 52): identification descriptor target descriptor, block to block
/// segment, and one reserved code of each kind (reserved in SPC-4 too).
const TARGET_E4: u8 = 0xe4;
const SEGMENT_B2B: u8 = 0x02;
const TARGET_RESERVED: u8 = 0xf0;
const SEGMENT_RESERVED: u8 = 0xbf;

/// The `seen` fact set when EXTENDED COPY was taken but no copy could be described to it.
const COPY_UNTESTED: &str = "EXTENDED COPY (LID1) copy not tested";

pub(super) fn run(s: &mut Port, name: &str, disk: &Disk, cases: &mut Vec<Case>, seen: &mut Seen) {
    if disk.last_lba < MIN_BLOCKS {
        record_info(
            cases,
            SECTION,
            format!("{name} WRITE SAME and EXTENDED COPY depth"),
            format!("not run: the LUN has fewer than {MIN_BLOCKS} blocks"),
        );
        return;
    }
    write_same(s, name, disk, cases, seen);
    extended_copy(s, name, disk, cases, seen);
}

/// READ (16) of `n` blocks.
fn read_blocks(s: &mut Port, lba: u64, n: u32, bs: usize) -> Result<Vec<u8>> {
    let o = s.command(&cdb16(0x88, 0, lba, n), (n as usize * bs) as u32, None)?;
    if o.status != 0 || o.data.len() != n as usize * bs {
        return Err(format!(
            "READ (16) of {n} blocks at {lba}: {}",
            describe(&o)
        ));
    }
    Ok(o.data)
}

/// WRITE (16) of whole blocks.
fn write_blocks(s: &mut Port, lba: u64, data: &[u8], bs: usize) -> Result<()> {
    let n = (data.len() / bs) as u32;
    let o = s.command(&cdb16(0x8a, 0, lba, n), 0, Some(data))?;
    if o.status != 0 {
        return Err(format!(
            "WRITE (16) of {n} blocks at {lba}: {}",
            describe(&o)
        ));
    }
    Ok(())
}

/// Whether every block of `data` is `block`.
fn every_block_is(data: &[u8], block: &[u8]) -> bool {
    !block.is_empty()
        && data.len().is_multiple_of(block.len())
        && data.chunks(block.len()).all(|c| c == block)
}

fn write_same(s: &mut Port, name: &str, disk: &Disk, cases: &mut Vec<Case>, seen: &mut Seen) {
    let label = |what: &str| format!("{name} {what}");
    let bs = disk.block_len as usize;
    let supported = |seen: &Seen, c: &str| seen.probe(c).is_some_and(|p| p.supported);
    let (ws10, ws16) = (
        supported(seen, "WRITE SAME (10)"),
        supported(seen, "WRITE SAME (16)"),
    );
    // Not taken at all: the `io` section has judged the refusal, and the verdict reports it.
    if !ws10 && !ws16 {
        return;
    }
    let start = disk.last_lba - WS_BACK;
    let original = match read_blocks(s, start, WS_BLOCKS, bs) {
        Ok(d) => d,
        Err(err) => {
            record(
                cases,
                SECTION,
                label("read the WRITE SAME test blocks"),
                "GOOD",
                err,
                false,
            );
            return;
        }
    };
    let lbpme = disk.lbpme();
    // WSNZ is byte 4 bit 0 of the Block Limits page (SBC-3 table 175), read on its own: a page shorter than the
    // standard's (LIO's is 20 bytes) still carries it.
    let wsnz = disk
        .page(0xb0)
        .and_then(|d| d.get(4))
        .is_some_and(|b| b & 0x01 != 0);

    if ws16 {
        // SBC-3 5.43: each LBA of the range is written with the one block sent.
        let fill = pattern(bs, 0x51);
        let a = expect(
            cases,
            SECTION,
            label(&format!("SBC-3 5.44 WRITE SAME (16) of {WS_BLOCKS} blocks")),
            &[Want::Good],
            s.command(&cdb16(0x93, 0, start, WS_BLOCKS), 0, Some(&fill)),
        );
        seen.answer("WRITE SAME (16)", SECTION, &a);
        if a.0 {
            let ok = read_blocks(s, start, WS_BLOCKS, bs).is_ok_and(|d| every_block_is(&d, &fill));
            record(
                cases,
                SECTION,
                label("SBC-3 5.43 every block of the WRITE SAME (16) range holds the block sent"),
                format!("{WS_BLOCKS} blocks as sent"),
                if ok { "as sent" } else { "not as sent" },
                ok,
            );
            seen.note("WRITE SAME (16)", SECTION, true, ok, "see vaai");
        }
        // SBC-3 table 122: NDOB 1 with UNMAP 0 is invalid whatever the device supports.
        let a = expect(
            cases,
            SECTION,
            label("SBC-3 5.44 table 122 WRITE SAME (16) with NDOB 1 and UNMAP 0 refused"),
            &[Want::Ascq(0x5, 0x24, 0x00)],
            s.command(&cdb16(0x93, WS_NDOB, start, 1), 0, None),
        );
        seen.answer("WRITE SAME (16)", SECTION, &a);
        // SBC-3 table 120 and 5.43: ANCHOR 1 with UNMAP 0 is an error with logical block provisioning management;
        // a fully provisioned logical unit ignores both bits (and writes) or refuses the CDB.
        let anchor_wants: Vec<Want> = if lbpme {
            vec![Want::Ascq(0x5, 0x24, 0x00)]
        } else {
            vec![Want::Good, Want::Ascq(0x5, 0x24, 0x00)]
        };
        let fill2 = pattern(bs, 0x52);
        let a = expect(
            cases,
            SECTION,
            label(&format!(
                "SBC-3 5.43 table 120 WRITE SAME (16) with ANCHOR 1 and UNMAP 0 (LBPME {})",
                lbpme as u8
            )),
            &anchor_wants,
            s.command(&cdb16(0x93, WS_ANCHOR, start, 1), 0, Some(&fill2)),
        );
        seen.answer("WRITE SAME (16)", SECTION, &a);
        // SBC-3 5.43: with WSNZ 1 a NUMBER OF LOGICAL BLOCKS of zero is invalid. With WSNZ 0 it would write to
        // the end of the medium, so it is not sent.
        if wsnz {
            let a = expect(
                cases,
                SECTION,
                label("SBC-3 5.43 WRITE SAME (16) of 0 blocks with WSNZ 1 refused"),
                &[Want::Ascq(0x5, 0x24, 0x00)],
                s.command(&cdb16(0x93, 0, start, 0), 0, Some(&fill2)),
            );
            seen.answer("WRITE SAME (16)", SECTION, &a);
        }
        over_the_limit(s, name, disk, cases, seen);
        past_the_end(s, name, disk, cases, seen);
    }

    if ws10 && let Ok(lba) = u32::try_from(start) {
        let fill = pattern(bs, 0x53);
        let l = lba.to_be_bytes();
        let n = (WS_BLOCKS as u16).to_be_bytes();
        let cdb = [0x41, 0, l[0], l[1], l[2], l[3], 0, n[0], n[1], 0];
        let a = expect(
            cases,
            SECTION,
            label(&format!("SBC-3 5.43 WRITE SAME (10) of {WS_BLOCKS} blocks")),
            &[Want::Good],
            s.command(&cdb, 0, Some(&fill)),
        );
        seen.answer("WRITE SAME (10)", SECTION, &a);
        if a.0 {
            let ok = read_blocks(s, start, WS_BLOCKS, bs).is_ok_and(|d| every_block_is(&d, &fill));
            record(
                cases,
                SECTION,
                label("SBC-3 5.43 every block of the WRITE SAME (10) range holds the block sent"),
                format!("{WS_BLOCKS} blocks as sent"),
                if ok { "as sent" } else { "not as sent" },
                ok,
            );
            seen.note("WRITE SAME (10)", SECTION, true, ok, "see vaai");
        }
    }

    if let Err(err) = write_blocks(s, start, &original, bs) {
        record(
            cases,
            SECTION,
            label("restore the WRITE SAME test blocks"),
            "written back",
            err,
            false,
        );
    }
}

/// SBC-3 5.43: more blocks than MAXIMUM WRITE SAME LENGTH is INVALID FIELD IN CDB. Sent only when the limit is
/// small enough that the range can be read first and written back if the device writes it anyway.
fn over_the_limit(s: &mut Port, name: &str, disk: &Disk, cases: &mut Vec<Case>, seen: &mut Seen) {
    let max = disk.limits().map_or(0, |l| l.max_write_same);
    if max == 0 || max > MAX_WRITE_SAME_PROBED {
        return;
    }
    let bs = disk.block_len as usize;
    let n = max as u32 + 1;
    let Some(start) = disk.last_lba.checked_sub(64 + u64::from(n)) else {
        return;
    };
    let Ok(before) = read_blocks(s, start, n, bs) else {
        return;
    };
    let a = expect(
        cases,
        SECTION,
        format!(
            "{name} SBC-3 5.43 WRITE SAME (16) of {n} blocks, over MAXIMUM WRITE SAME LENGTH {max}, refused"
        ),
        &[Want::Ascq(0x5, 0x24, 0x00)],
        s.command(&cdb16(0x93, 0, start, n), 0, Some(&pattern(bs, 0x54))),
    );
    seen.answer("WRITE SAME (16)", SECTION, &a);
    let after = read_blocks(s, start, n, bs);
    let unchanged = after.as_ref().is_ok_and(|d| *d == before);
    record(
        cases,
        SECTION,
        format!("{name} SBC-3 5.43 the refused WRITE SAME (16) over the limit wrote nothing"),
        "unchanged",
        if unchanged { "unchanged" } else { "changed" },
        unchanged,
    );
    seen.note("WRITE SAME (16)", SECTION, true, unchanged, "see vaai");
    if !unchanged {
        let _ = write_blocks(s, start, &before, bs);
    }
}

/// SBC-3 4.5: a command that references a block past the capacity shall be terminated (LOGICAL BLOCK ADDRESS
/// OUT OF RANGE is the example the clause gives). Two blocks from the last LBA: the second is past the end. The
/// last block is read first and written back if the device wrote it.
fn past_the_end(s: &mut Port, name: &str, disk: &Disk, cases: &mut Vec<Case>, seen: &mut Seen) {
    let bs = disk.block_len as usize;
    let last = disk.last_lba;
    let Ok(before) = read_blocks(s, last, 1, bs) else {
        return;
    };
    let a = expect(
        cases,
        SECTION,
        format!(
            "{name} SBC-3 4.5 WRITE SAME (16) of 2 blocks from the last LBA terminated (5/21/00 the example)"
        ),
        &[Want::Ascq(0x5, 0x21, 0x00), Want::Key(0x5)],
        s.command(&cdb16(0x93, 0, last, 2), 0, Some(&pattern(bs, 0x55))),
    );
    seen.answer("WRITE SAME (16)", SECTION, &a);
    if read_blocks(s, last, 1, bs).is_ok_and(|d| d != before) {
        let _ = write_blocks(s, last, &before, bs);
    }
}

/// The association 0 designator the E4h target descriptor names this logical unit by: one that names the LUN
/// uniquely and fits the 20-byte IDENTIFIER field (SPC-3 6.3.6.2), an NAA one first.
fn lun_designator(disk: &Disk) -> Option<Designation> {
    let (list, _) = parse_designations(disk.page(0x83)?);
    let usable: Vec<Designation> = list
        .into_iter()
        .filter(|d| names_lun(d) && d.value.len() <= 20)
        .collect();
    usable
        .iter()
        .find(|d| d.kind == 3)
        .or(usable.first())
        .cloned()
}

/// An identification descriptor target descriptor (SPC-3 table 56) for a direct access block device with this
/// block length (table 58).
fn target_descriptor(code: u8, d: &Designation, block_len: u32) -> [u8; 32] {
    let mut t = [0u8; 32];
    t[0] = code;
    t[4] = d.code_set & 0x0f;
    t[5] = (d.association << 4) | (d.kind & 0x0f);
    t[7] = d.value.len() as u8;
    t[8..8 + d.value.len()].copy_from_slice(&d.value);
    t[29..32].copy_from_slice(&block_len.to_be_bytes()[1..]);
    t
}

/// A block to block segment descriptor (SPC-3 table 66) with DC 0.
fn segment(code: u8, source: u16, dest: u16, blocks: u16, from: u64, to: u64) -> [u8; 28] {
    let mut g = [0u8; 28];
    g[0] = code;
    g[2..4].copy_from_slice(&0x0018u16.to_be_bytes());
    g[4..6].copy_from_slice(&source.to_be_bytes());
    g[6..8].copy_from_slice(&dest.to_be_bytes());
    g[10..12].copy_from_slice(&blocks.to_be_bytes());
    g[12..20].copy_from_slice(&from.to_be_bytes());
    g[20..28].copy_from_slice(&to.to_be_bytes());
    g
}

/// An EXTENDED COPY (LID1) parameter list (SPC-3 table 51): the header, the target descriptors, the segment
/// descriptors, no inline data.
fn parameter_list(targets: &[[u8; 32]], segments: &[[u8; 28]]) -> Vec<u8> {
    let mut l = vec![0u8; 16];
    l[0] = 0x01;
    l[2..4].copy_from_slice(&((targets.len() * 32) as u16).to_be_bytes());
    l[8..12].copy_from_slice(&((segments.len() * 28) as u32).to_be_bytes());
    for t in targets {
        l.extend_from_slice(t);
    }
    for g in segments {
        l.extend_from_slice(g);
    }
    l
}

/// EXTENDED COPY (LID1): opcode 83h, service action 00h, PARAMETER LIST LENGTH in bytes 10 to 13 (SPC-3 table 50).
fn xcopy_cdb(length: u32) -> [u8; 16] {
    let mut c = [0u8; 16];
    c[0] = 0x83;
    c[10..14].copy_from_slice(&length.to_be_bytes());
    c
}

fn xcopy(s: &mut Port, list: &[u8], length: u32) -> Result<super::session::Outcome> {
    s.command(&xcopy_cdb(length), 0, (!list.is_empty()).then_some(list))
}

/// The OPERATING PARAMETERS the copy cases need (SPC-3 table 139): the descriptor limits and the list of
/// implemented descriptor type codes.
#[derive(Debug, Default, PartialEq)]
struct Operating {
    max_targets: u16,
    max_segments: u16,
    max_list: u32,
    implemented: Vec<u8>,
}

fn parse_operating(d: &[u8]) -> Option<Operating> {
    if d.len() < 44 {
        return None;
    }
    let n = d[43] as usize;
    Some(Operating {
        max_targets: u16::from_be_bytes([d[8], d[9]]),
        max_segments: u16::from_be_bytes([d[10], d[11]]),
        max_list: u32::from_be_bytes([d[12], d[13], d[14], d[15]]),
        implemented: d.get(44..44 + n).unwrap_or(&d[44..]).to_vec(),
    })
}

fn operating(s: &mut Port) -> Option<Operating> {
    let mut c = [0u8; 16];
    c[0] = 0x84;
    c[1] = 0x03;
    c[10..14].copy_from_slice(&256u32.to_be_bytes());
    let o = s.command(&c, 256, None).ok().filter(|o| o.status == 0)?;
    parse_operating(&o.data)
}

fn extended_copy(s: &mut Port, name: &str, disk: &Disk, cases: &mut Vec<Case>, seen: &mut Seen) {
    let label = |what: &str| format!("{name} {what}");
    const COMMAND: &str = "EXTENDED COPY (LID1)";
    let listed = disk.lists(0x83, Some(0x00));
    // SPC-3 6.3.1: a parameter list length of zero moves nothing and is no error. It is also the probe of
    // support: a device without EXTENDED COPY refuses it as an unsupported operation code or service action.
    let wants: Vec<Want> = match listed {
        Some(true) => vec![Want::Good],
        Some(false) => REFUSED_SA.to_vec(),
        None => [Want::Good]
            .iter()
            .chain(REFUSED_SA.iter())
            .copied()
            .collect(),
    };
    let a = expect(
        cases,
        SECTION,
        label("SPC-3 6.3.1 EXTENDED COPY (LID1) with a parameter list length of 0"),
        &wants,
        xcopy(s, &[], 0),
    );
    seen.answer(COMMAND, SECTION, &a);
    if !matches!(&a.1, Some(o) if o.status == 0) {
        return;
    }
    let Some(id) = lun_designator(disk) else {
        record_info(
            cases,
            SECTION,
            label("EXTENDED COPY block to block"),
            "not run: VPD 83h has no association 0 designator of 20 bytes or less to name the LUN",
        );
        seen.fact(COPY_UNTESTED, true);
        return;
    };
    let bs = disk.block_len as usize;
    let n = u32::from(COPY_BLOCKS);
    let (from, to) = (
        disk.last_lba - COPY_SOURCE_BACK,
        disk.last_lba - COPY_DEST_BACK,
    );
    let (Ok(source_before), Ok(dest_before)) =
        (read_blocks(s, from, n, bs), read_blocks(s, to, n, bs))
    else {
        record(
            cases,
            SECTION,
            label("read the EXTENDED COPY test blocks"),
            "GOOD",
            "failed",
            false,
        );
        return;
    };
    let source = pattern(n as usize * bs, 0x61);
    if let Err(err) = write_blocks(s, from, &source, bs) {
        record(
            cases,
            SECTION,
            label("write the EXTENDED COPY source blocks"),
            "GOOD",
            err,
            false,
        );
        return;
    }
    let me = target_descriptor(TARGET_E4, &id, disk.block_len);
    let dest_unchanged = |s: &mut Port| read_blocks(s, to, n, bs).is_ok_and(|d| d == dest_before);

    // SPC-3 6.3.7.5: a segment of zero blocks (DC 0) is no error and reads and writes nothing.
    let list = parameter_list(&[me], &[segment(SEGMENT_B2B, 0, 0, 0, from, to)]);
    let a = expect(
        cases,
        SECTION,
        label("SPC-3 6.3.7.5 EXTENDED COPY block to block of 0 blocks"),
        &[Want::Good],
        xcopy(s, &list, list.len() as u32),
    );
    seen.answer(COMMAND, SECTION, &a);
    let kept = dest_unchanged(s);
    record(
        cases,
        SECTION,
        label("SPC-3 6.3.7.5 a copy of 0 blocks writes nothing"),
        "destination unchanged",
        if kept { "unchanged" } else { "changed" },
        kept,
    );
    seen.note(COMMAND, SECTION, true, kept, "see vaai");

    // SPC-3 6.3.6.1: an unsupported target descriptor type code is 26h/07h.
    let other = target_descriptor(TARGET_RESERVED, &id, disk.block_len);
    let list = parameter_list(&[other], &[segment(SEGMENT_B2B, 0, 0, 0, from, to)]);
    let a = expect(
        cases,
        SECTION,
        label("SPC-3 6.3.6.1 EXTENDED COPY with reserved target descriptor type F0h refused"),
        &[Want::Ascq(0x5, 0x26, 0x07)],
        xcopy(s, &list, list.len() as u32),
    );
    seen.answer(COMMAND, SECTION, &a);

    // SPC-3 6.3.7.1: an unsupported segment descriptor type code is 26h/09h. The target descriptor is valid, so
    // the segment type is what is judged.
    let list = parameter_list(&[me], &[segment(SEGMENT_RESERVED, 0, 0, 0, from, to)]);
    let a = expect(
        cases,
        SECTION,
        label("SPC-3 6.3.7.1 EXTENDED COPY with reserved segment descriptor type BFh refused"),
        &[Want::Ascq(0x5, 0x26, 0x09)],
        xcopy(s, &list, list.len() as u32),
    );
    seen.answer(COMMAND, SECTION, &a);

    // SPC-3 6.3.7.1 and 6.3.3: a copy target the copy manager cannot reach is COPY ABORTED. The source names a
    // designator no logical unit has (the last byte changed); the destination is this LUN.
    let mut nowhere = id.clone();
    if let Some(b) = nowhere.value.last_mut() {
        *b ^= 0xff;
    }
    let absent = target_descriptor(TARGET_E4, &nowhere, disk.block_len);
    let list = parameter_list(&[me, absent], &[segment(SEGMENT_B2B, 1, 0, 1, from, to)]);
    let a = expect(
        cases,
        SECTION,
        label(
            "SPC-3 6.3.7.1 EXTENDED COPY from a copy target no logical unit matches is COPY ABORTED",
        ),
        &[Want::Ascq(0xa, 0x08, 0x04), Want::Ascq(0xa, 0x0d, 0x02)],
        xcopy(s, &list, list.len() as u32),
    );
    seen.answer(COMMAND, SECTION, &a);
    let kept = dest_unchanged(s);
    record(
        cases,
        SECTION,
        label("SPC-3 6.3.7.1 a copy from an unreachable copy target writes nothing"),
        "destination unchanged",
        if kept { "unchanged" } else { "changed" },
        kept,
    );
    seen.note(COMMAND, SECTION, true, kept, "see vaai");

    // SPC-3 6.3.1: a parameter list length that cuts the segment descriptor short is PARAMETER LIST LENGTH
    // ERROR, and no data is moved.
    let list = parameter_list(&[me], &[segment(SEGMENT_B2B, 0, 0, COPY_BLOCKS, from, to)]);
    let a = expect(
        cases,
        SECTION,
        label("SPC-3 6.3.1 EXTENDED COPY with the segment descriptor cut short by the length"),
        &[Want::Ascq(0x5, 0x1a, 0x00)],
        xcopy(s, &list[..list.len() - 4], list.len() as u32 - 4),
    );
    seen.answer(COMMAND, SECTION, &a);
    let kept = dest_unchanged(s);
    record(
        cases,
        SECTION,
        label("SPC-3 6.3.1 a list cut short moves no data"),
        "destination unchanged",
        if kept { "unchanged" } else { "changed" },
        kept,
    );
    seen.note(COMMAND, SECTION, true, kept, "see vaai");

    // SPC-3 6.3.7.5: the copy itself, four blocks from the source range to the destination range.
    let a = expect(
        cases,
        SECTION,
        label(&format!(
            "SPC-3 6.3.7.5 EXTENDED COPY block to block of {COPY_BLOCKS} blocks"
        )),
        &[Want::Good],
        xcopy(s, &list, list.len() as u32),
    );
    seen.answer(COMMAND, SECTION, &a);
    let copied = a.0 && read_blocks(s, to, n, bs).is_ok_and(|d| d == source);
    if a.0 {
        record(
            cases,
            SECTION,
            label("SPC-3 6.3.7.5 the destination holds the source blocks"),
            "the source data",
            if copied {
                "the source data"
            } else {
                "other data"
            },
            copied,
        );
        seen.note(COMMAND, SECTION, true, copied, "see vaai");
    }

    if let Some(op) = operating(s) {
        operating_cases(s, name, &op, copied, &me, from, to, cases, seen);
    }

    for (lba, data, what) in [
        (from, &source_before, "source"),
        (to, &dest_before, "destination"),
    ] {
        if let Err(err) = write_blocks(s, lba, data, bs) {
            record(
                cases,
                SECTION,
                label(&format!("restore the EXTENDED COPY {what} blocks")),
                "written back",
                err,
                false,
            );
        }
    }
}

/// The OPERATING PARAMETERS checks: the implemented descriptor type codes are in ascending order and include the
/// two a working copy used (SPC-3 6.17.4, 6.3.1), and one more target or segment descriptor than the limit is
/// refused (6.3.1). The limit cases run only when the list stays within MAXIMUM DESCRIPTOR LIST LENGTH, so the
/// length rule cannot answer first, and every segment copies 0 blocks, so nothing is written if they are taken.
#[allow(clippy::too_many_arguments)]
fn operating_cases(
    s: &mut Port,
    name: &str,
    op: &Operating,
    copied: bool,
    me: &[u8; 32],
    from: u64,
    to: u64,
    cases: &mut Vec<Case>,
    seen: &mut Seen,
) {
    let label = |what: &str| format!("{name} {what}");
    const COMMAND: &str = "EXTENDED COPY (LID1)";
    let ascending = op.implemented.windows(2).all(|w| w[0] < w[1]);
    record(
        cases,
        SECTION,
        label("SPC-3 6.17.4 implemented descriptor type codes in ascending order"),
        "ascending, each once",
        super::disk::hex_list(&op.implemented),
        ascending,
    );
    if copied {
        let both = op.implemented.contains(&TARGET_E4) && op.implemented.contains(&SEGMENT_B2B);
        record(
            cases,
            SECTION,
            label("SPC-3 6.3.1 OPERATING PARAMETERS list E4h and 02h, which the copy used"),
            "E4h and 02h listed",
            super::disk::hex_list(&op.implemented),
            both,
        );
        seen.note(COMMAND, SECTION, true, both, "see vaai");
    }
    let fits = |targets: usize, segments: usize| {
        op.max_list == 0 || (targets * 32 + segments * 28) as u64 <= u64::from(op.max_list)
    };
    let zero = segment(SEGMENT_B2B, 0, 0, 0, from, to);
    let t = usize::from(op.max_targets) + 1;
    if (2..=65).contains(&t) && fits(t, 1) {
        let list = parameter_list(&vec![*me; t], &[zero]);
        let a = expect(
            cases,
            SECTION,
            label(&format!(
                "SPC-3 6.3.1 EXTENDED COPY with {t} target descriptors, over MAXIMUM TARGET COUNT {}",
                op.max_targets
            )),
            &[Want::Ascq(0x5, 0x26, 0x06)],
            xcopy(s, &list, list.len() as u32),
        );
        seen.answer(COMMAND, SECTION, &a);
    }
    let g = usize::from(op.max_segments) + 1;
    if (2..=65).contains(&g) && fits(1, g) {
        let list = parameter_list(&[*me], &vec![zero; g]);
        let a = expect(
            cases,
            SECTION,
            label(&format!(
                "SPC-3 6.3.1 EXTENDED COPY with {g} segment descriptors, over MAXIMUM SEGMENT COUNT {}",
                op.max_segments
            )),
            &[Want::Ascq(0x5, 0x26, 0x08)],
            xcopy(s, &list, list.len() as u32),
        );
        seen.answer(COMMAND, SECTION, &a);
    }
}

/// The operations the verdict covers: VMware's VAAI primitives, Windows ODX, and the provisioning commands both
/// use, each with the name `seen` records it by and what the host calls it.
const OPERATIONS: [(&str, &str); 10] = [
    ("COMPARE AND WRITE", "VAAI ATS (atomic test and set)"),
    ("WRITE SAME (10)", "VAAI Block Zero"),
    (
        "WRITE SAME (16)",
        "VAAI Block Zero, and UNMAP through WRITE SAME",
    ),
    ("WRITE SAME (32)", "WRITE SAME with type 2 protection"),
    ("EXTENDED COPY (LID1)", "VAAI Full Copy (XCOPY)"),
    ("UNMAP", "VAAI space reclamation, Windows TRIM"),
    ("GET LBA STATUS (16)", "thin provisioning status"),
    ("POPULATE TOKEN", "Windows ODX"),
    ("WRITE USING TOKEN", "Windows ODX"),
    ("RECEIVE ROD TOKEN INFORMATION", "Windows ODX"),
];

/// The places that say whether the device supports an operation: REPORT SUPPORTED OPERATION CODES (SPC-3 6.23.1:
/// the list is of the commands the logical unit supports) and the VPD field a host reads for it. Each is a name
/// and whether it says yes.
pub(super) type Advertised = Vec<(&'static str, bool)>;

fn advertised_text(sources: &Advertised) -> String {
    let yes: Vec<&str> = sources
        .iter()
        .filter(|(_, y)| *y)
        .map(|(n, _)| *n)
        .collect();
    let no: Vec<&str> = sources
        .iter()
        .filter(|(_, y)| !*y)
        .map(|(n, _)| *n)
        .collect();
    match (yes.is_empty(), no.is_empty()) {
        (true, true) => "nothing advertises it either way".into(),
        (false, true) => format!("advertised by {}", yes.join(" and ")),
        (true, false) => format!("not advertised by {}", no.join(" or ")),
        (false, false) => format!(
            "advertised by {}, not by {}",
            yes.join(" and "),
            no.join(" or ")
        ),
    }
}

/// The verdict for one operation from what the sections recorded: `None` when nothing sent it.
pub(super) fn verdict(
    probe: Option<&super::seen::Probe>,
    sources: &Advertised,
    failing: &[String],
) -> String {
    let Some(p) = probe else {
        return "not tested in this run".into();
    };
    let advertised = advertised_text(sources);
    let claimed = sources.iter().any(|(_, y)| *y);
    let which = if failing.is_empty() {
        format!("; see the FAIL cases of the {} section", p.section)
    } else {
        format!(": {}", failing.join("; "))
    };
    match (p.supported, p.passed) {
        // `Seen::answer` records an answer that never came as "no answer": a timeout or a dropped connection.
        // The `sbc` probes record a dropped connection as "refused (connection failed: ...)".
        (false, false)
            if p.actual == "no answer" || p.actual.contains(super::command_probes::DROPPED) =>
        {
            format!(
                "no answer: the command timed out or the connection dropped ({advertised}){which}"
            )
        }
        (false, _) if claimed => format!(
            "advertised but refused: {advertised}, yet the device refuses it as not implemented{}",
            if p.passed { String::new() } else { which }
        ),
        (false, true) => format!("not implemented (refused cleanly; {advertised})"),
        (true, true) if !claimed && !sources.is_empty() => {
            format!("implemented and correct, but {advertised}, so hosts may not use it")
        }
        (true, true) => format!("implemented and correct ({advertised})"),
        (true, false) => format!("implemented but wrong ({advertised}){which}"),
        (false, false) => format!("refused, but not as the standard requires{which}"),
    }
}

/// Where each operation is advertised: REPORT SUPPORTED OPERATION CODES when the device has it, and the VPD
/// field the host checks (VMware reads MAXIMUM COMPARE AND WRITE LENGTH for ATS; LBPU says UNMAP is supported;
/// Windows reads the Third-party Copy page for ODX).
fn sources(command: &str, disk: &Disk) -> Advertised {
    let mut out = Advertised::new();
    let row = super::command_set::row(command);
    if let Some(listed) = row.and_then(|r| disk.lists(r.opcode, r.service_action)) {
        out.push(("REPORT SUPPORTED OPERATION CODES", listed));
    }
    match command {
        "COMPARE AND WRITE" => {
            if let Some(l) = disk.limits() {
                out.push((
                    "Block Limits MAXIMUM COMPARE AND WRITE LENGTH",
                    l.max_compare_and_write > 0,
                ));
            }
        }
        "UNMAP" => {
            if let Some(p) = disk.provisioning() {
                out.push(("Logical Block Provisioning LBPU", p.lbpu));
            }
        }
        "EXTENDED COPY (LID1)"
        | "POPULATE TOKEN"
        | "WRITE USING TOKEN"
        | "RECEIVE ROD TOKEN INFORMATION" => {
            if let (Some(page), Some(r)) = (disk.page(0x8f), row) {
                let sa = r.service_action.unwrap_or(0) as u8;
                let listed = super::odx::supported_commands(page)
                    .iter()
                    .any(|(op, sas)| *op == r.opcode && sas.contains(&sa));
                out.push(("the Third-party Copy VPD page", listed));
            }
        }
        _ => {}
    }
    out
}

/// The operation a case is about: the one whose name comes first in the case's name, so "WRITE SAME (16) with
/// UNMAP" is WRITE SAME (16)'s, not UNMAP's.
fn operation_of(case: &str) -> Option<&'static str> {
    OPERATIONS
        .iter()
        .filter_map(|(command, _)| case.find(command).map(|at| (at, *command)))
        .min_by_key(|(at, command)| (*at, std::cmp::Reverse(command.len())))
        .map(|(_, command)| command)
}

/// One verdict per operation, as information: the failures themselves are already counted where they were found.
pub(super) fn verdicts(name: &str, disk: &Disk, seen: &Seen, cases: &mut Vec<Case>) {
    for (command, host) in OPERATIONS {
        let advertised = sources(command, disk);
        let failing: Vec<String> = cases
            .iter()
            .filter(|c| c.verdict() == Verdict::Fail && c.name.starts_with(name))
            .map(|c| c.name[name.len()..].trim().to_string())
            .filter(|label| operation_of(label) == Some(command))
            .take(3)
            .collect();
        let mut v = verdict(seen.probe(command), &advertised, &failing);
        if command == "EXTENDED COPY (LID1)" && seen.has(COPY_UNTESTED) == Some(true) {
            v.push_str(
                "; only the empty parameter list was sent: no VPD 83h designator of 20 bytes or less \
                 (an NAA one) names the LUN in an E4h target descriptor, so no copy was tested",
            );
        }
        record_info(
            cases,
            SECTION,
            format!("{name} verdict: {command} ({host})"),
            v,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_case_belongs_to_the_operation_named_first() {
        assert_eq!(
            operation_of("SBC-3 5.44 WRITE SAME (16) with UNMAP"),
            Some("WRITE SAME (16)")
        );
        assert_eq!(operation_of("UNMAP past the last LBA"), Some("UNMAP"));
        assert_eq!(
            operation_of("COMPARE AND WRITE, compare fails"),
            Some("COMPARE AND WRITE")
        );
        assert_eq!(operation_of("READ (16) of one block"), None);
    }

    fn naa() -> Designation {
        Designation {
            code_set: 1,
            association: 0,
            kind: 3,
            value: vec![0x60, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
        }
    }

    #[test]
    fn the_target_descriptor_carries_the_designator_and_block_length() {
        let t = target_descriptor(TARGET_E4, &naa(), 512);
        assert_eq!(t[0], 0xe4);
        assert_eq!((t[4], t[5], t[7]), (1, 3, 16));
        assert_eq!(&t[8..24], naa().value.as_slice());
        assert_eq!(&t[29..32], &[0, 2, 0]);
    }

    #[test]
    fn the_segment_descriptor_is_28_bytes_with_length_24() {
        let g = segment(SEGMENT_B2B, 0, 1, 4, 10, 20);
        assert_eq!(g.len(), 28);
        assert_eq!(&g[2..4], &[0, 0x18]);
        assert_eq!(&g[4..8], &[0, 0, 0, 1]);
        assert_eq!(&g[10..12], &[0, 4]);
        assert_eq!(u64::from_be_bytes(g[12..20].try_into().unwrap()), 10);
        assert_eq!(u64::from_be_bytes(g[20..28].try_into().unwrap()), 20);
    }

    #[test]
    fn the_parameter_list_header_counts_its_descriptors() {
        let me = target_descriptor(TARGET_E4, &naa(), 512);
        let l = parameter_list(&[me, me], &[segment(SEGMENT_B2B, 0, 1, 1, 0, 0)]);
        assert_eq!(l.len(), 16 + 64 + 28);
        assert_eq!(&l[2..4], &[0, 64]);
        assert_eq!(&l[8..12], &[0, 0, 0, 28]);
    }

    #[test]
    fn operating_parameters_are_read_from_their_offsets() {
        let mut d = vec![0u8; 48];
        d[8..10].copy_from_slice(&2u16.to_be_bytes());
        d[10..12].copy_from_slice(&1u16.to_be_bytes());
        d[12..16].copy_from_slice(&1024u32.to_be_bytes());
        d[43] = 3;
        d[44..47].copy_from_slice(&[0x02, 0xe4, 0xe9]);
        let op = parse_operating(&d).unwrap();
        assert_eq!((op.max_targets, op.max_segments, op.max_list), (2, 1, 1024));
        assert_eq!(op.implemented, vec![0x02, 0xe4, 0xe9]);
        assert_eq!(parse_operating(&d[..40]), None);
    }

    #[test]
    fn every_block_is_compares_each_block() {
        let b = vec![7u8; 4];
        assert!(every_block_is(&[7; 12], &b));
        assert!(!every_block_is(&[7, 7, 7, 7, 7, 7, 7, 8], &b));
        assert!(!every_block_is(&[7; 6], &b));
    }

    #[test]
    fn verdicts_name_each_of_the_three_outcomes() {
        let p = |supported, passed| super::super::seen::Probe {
            section: "x",
            supported,
            passed,
            actual: String::new(),
        };
        let yes: Advertised = vec![("RSOC", true)];
        let no: Advertised = vec![("RSOC", false)];
        assert!(verdict(Some(&p(false, true)), &no, &[]).starts_with("not implemented"));
        assert!(verdict(Some(&p(true, true)), &yes, &[]).starts_with("implemented and correct ("));
        let hidden = verdict(Some(&p(true, true)), &no, &[]);
        assert!(hidden.ends_with("so hosts may not use it"), "{hidden}");
        let wrong = verdict(Some(&p(true, false)), &yes, &["case a".into()]);
        assert!(
            wrong.starts_with("implemented but wrong") && wrong.ends_with("case a"),
            "{wrong}"
        );
        // Refused cleanly, or refused with the wrong code: either way an advertised command must work.
        assert!(verdict(Some(&p(false, true)), &yes, &[]).starts_with("advertised but refused"));
        assert!(verdict(Some(&p(false, false)), &yes, &[]).starts_with("advertised but refused"));
        assert!(
            verdict(Some(&p(false, false)), &no, &[])
                .starts_with("refused, but not as the standard")
        );
        let silent = super::super::seen::Probe {
            actual: "no answer".into(),
            ..p(false, false)
        };
        assert!(verdict(Some(&silent), &yes, &[]).starts_with("no answer"));
        assert_eq!(verdict(None, &no, &[]), "not tested in this run");
        assert_eq!(
            advertised_text(&Advertised::new()),
            "nothing advertises it either way"
        );
        assert_eq!(
            advertised_text(&vec![("A", true), ("B", false)]),
            "advertised by A, not by B"
        );
    }
}
