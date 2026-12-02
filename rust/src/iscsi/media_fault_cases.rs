//! SBC-3 4.18.1 and table 13: a command that meets a condition in table 13 terminates with CHECK CONDITION, and
//! the sense key is the one the table gives. A block with a media fault (a LUN under fault injection, named by
//! `--fault-lba`) is read, and its MEDIUM ERROR (sense key 03h) must be reported. The block before it is read
//! too, to show the fault is local to the block.

use super::cases::{Want, expect, record};
use super::lun_access::read_cmd;
use super::port::Port;
use crate::compliance::Case;

const SECTION: &str = "sbc";

pub(super) fn run(s: &mut Port, name: &str, lba: u32, cases: &mut Vec<Case>) {
    expect(
        cases,
        SECTION,
        format!(
            "{name} SBC-3 4.18.1 READ (10) of the injected media fault at LBA {lba}: CHECK CONDITION, MEDIUM ERROR"
        ),
        &[Want::Key(0x03)],
        read_cmd(s, lba, 512),
    );
    deferred_write(s, name, lba, cases);
    if let Some(before) = lba.checked_sub(1) {
        expect(
            cases,
            SECTION,
            format!(
                "{name} SBC-3 4.18.1 READ (10) of LBA {before}, the block before the fault: GOOD"
            ),
            &[Want::Good],
            read_cmd(s, before, 512),
        );
    }
}

/// SPC-3 4.5.5: a write that fails is reported. Without the write cache it is a current error (70h, CHECK CONDITION
/// MEDIUM ERROR). If the device accepted the write into its cache (GOOD), the error must come back later as a deferred
/// error: a SYNCHRONIZE CACHE for the block must report MEDIUM ERROR, and it is then judged by its response code
/// (71h or 73h deferred, 70h current, all allowed). A write that is GOOD and whose error is never reported is a fault.
fn deferred_write(s: &mut Port, name: &str, lba: u32, cases: &mut Vec<Case>) {
    let data = vec![0xa5u8; 512];
    let w = s.command(&super::block_io::cdb10(0x2a, 0, lba, 1), 0, Some(&data));
    let write_key = match &w {
        Ok(o) if o.status == 2 => Some(super::cases::sense(&o.sense).0),
        _ => None,
    };
    if write_key == Some(0x3) {
        let code = w
            .as_ref()
            .map(|o| o.sense.first().map_or(0, |b| b & 0x7f))
            .unwrap_or(0);
        super::cases::record_info(
            cases,
            SECTION,
            format!(
                "{name} SPC-3 4.5.5 WRITE (10) of the fault at LBA {lba}: MEDIUM ERROR, response code {code:02x}h"
            ),
            "a current error (70h) because the write was not cached",
        );
        return;
    }
    if !matches!(&w, Ok(o) if o.status == 0) {
        // SBC-3 4.18.1: a write that meets the medium fault is a MEDIUM ERROR, as the read of it is.
        let got = match &w {
            Ok(o) if o.status == 2 => {
                let (k, a, q) = super::cases::sense(&o.sense);
                format!("CHECK CONDITION {k:x}/{a:02x}/{q:02x}")
            }
            Ok(o) => super::cases::describe(o),
            Err(e) => e.clone(),
        };
        record(
            cases,
            SECTION,
            format!(
                "{name} SBC-3 4.18.1 WRITE (10) of the injected media fault at LBA {lba}: CHECK CONDITION, MEDIUM ERROR"
            ),
            "CHECK CONDITION 3",
            got,
            false,
        );
        return;
    }
    let sync = s.command(
        &[
            0x35,
            0,
            (lba >> 24) as u8,
            (lba >> 16) as u8,
            (lba >> 8) as u8,
            lba as u8,
            0,
            0,
            1,
            0,
        ],
        0,
        None,
    );
    let (key, code) = match &sync {
        Ok(o) if o.status == 2 => (
            super::cases::sense(&o.sense).0,
            o.sense.first().map_or(0, |b| b & 0x7f),
        ),
        _ => (0, 0),
    };
    record(
        cases,
        SECTION,
        format!(
            "{name} SPC-3 4.5.5 cached WRITE (10) of the fault at LBA {lba}: the error is reported by SYNCHRONIZE CACHE"
        ),
        "MEDIUM ERROR from SYNCHRONIZE CACHE (70h, 71h or 73h)",
        if key == 0x3 {
            format!("MEDIUM ERROR, response code {code:02x}h")
        } else {
            "not reported: the write was GOOD and the error is lost".to_string()
        },
        key == 0x3 && matches!(code, 0x70 | 0x71 | 0x73),
    );
}
