//! SPC-3 5.6.4.1 (ISO/IEC 14776-453 and INCITS 408-2005) and SBC-3 4.15.9: a registration and a reservation made with
//! APTPL 1 survive a power cycle, and data synchronized before the power loss is read back after it. The cycle is a
//! restart command given with `--power-cycle` (the lab runs `systemctl restart target`). It runs only on the
//! designated test LUN (iqn.2026-12.com.stutools:spit-pr-ram, LUN 0), only with `--power-cycle`, and only when the
//! target reports PTPL_C (REPORT CAPABILITIES byte 2 bit 0). Afterwards the registration is cleared.

use super::cases::{Want, expect, record, record_info};
use super::disk::{SECTION, label};
use super::login;
use super::lun_access::{Creds, open};
use super::ops::{self, persistent_reserve_in, persistent_reserve_out, pr_parameters};
use super::path::Path;
use crate::compliance::Case;
use std::time::{Duration, Instant};

/// The reservation key of this test, apart from the other sections' keys.
const KEY: u64 = 0x4150_5450_0000_0001;
/// The block written and synchronized before the power cycle.
const LBA: u32 = 100;
const WAIT: Duration = Duration::from_secs(180);

/// The PERSISTENT RESERVE OUT parameter list with the APTPL flag (byte 20 bit 0) set.
fn aptpl(key: u64, service_key: u64) -> [u8; 24] {
    let mut l = pr_parameters(key, service_key);
    l[20] = 0x01;
    l
}

pub(super) fn run(
    path: &Path,
    initiator: &str,
    creds: Creds,
    name: &str,
    restart: &str,
    cases: &mut Vec<Case>,
) {
    let at = |what: &str| label(name, &format!("SPC-3 5.6.4.1 {what}"));
    let Ok(mut s) = open(path, initiator, creds, login::random_isid()) else {
        return;
    };
    // REPORT CAPABILITIES, byte 2 bit 0: PTPL_C. Without it the device does not offer APTPL, and the cases do not apply.
    let ptpl_c = persistent_reserve_in(&mut s, ops::PR_IN_REPORT_CAPABILITIES, 8)
        .ok()
        .filter(|o| o.status == 0 && o.data.len() > 2)
        .map(|o| o.data[2] & 0x01 != 0);
    if ptpl_c != Some(true) {
        record_info(
            cases,
            SECTION,
            at("APTPL (PTPL_C in REPORT CAPABILITIES)"),
            "not run: the target does not report PTPL_C",
        );
        return;
    }
    // Phase 1: REGISTER with APTPL, RESERVE type 1, and a block written and synchronized.
    expect(
        cases,
        SECTION,
        at("REGISTER with APTPL 1 is GOOD"),
        &[Want::Good],
        persistent_reserve_out(&mut s, ops::PR_REGISTER, 0, &aptpl(0, KEY)),
    );
    expect(
        cases,
        SECTION,
        at("RESERVE type 1 while APTPL 1 is set"),
        &[Want::Good],
        persistent_reserve_out(&mut s, ops::PR_RESERVE, 0x01, &pr_parameters(KEY, 0)),
    );
    let data = vec![0x5au8; 512];
    let w = s.command(&super::block_io::cdb10(0x2a, 0, LBA, 1), 0, Some(&data));
    expect(
        cases,
        SECTION,
        label(
            name,
            "SBC-3 4.15.9 WRITE (10) before the power cycle is GOOD",
        ),
        &[Want::Good],
        w,
    );
    expect(
        cases,
        SECTION,
        label(
            name,
            "SBC-3 4.15.9 SYNCHRONIZE CACHE (10) before the power cycle is GOOD",
        ),
        &[Want::Good],
        s.command(
            &[0x35, 0, 0, 0, (LBA >> 8) as u8, LBA as u8, 0, 0, 1, 0],
            0,
            None,
        ),
    );
    let _ = s.logout();

    // The power cycle.
    let status = std::process::Command::new("sh")
        .arg("-c")
        .arg(restart)
        .status();
    let restarted = matches!(status, Ok(st) if st.success());
    record(
        cases,
        SECTION,
        at("the restart command completes"),
        "exit 0",
        format!("{status:?}"),
        restarted,
    );
    if !restarted {
        return;
    }
    // Wait for the target to answer again.
    let began = Instant::now();
    let mut back = None;
    while began.elapsed() < WAIT {
        if let Ok(p) = open(path, initiator, creds, login::random_isid()) {
            back = Some(p);
            break;
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    let Some(mut s) = back else {
        record(
            cases,
            SECTION,
            at("the target answers after the restart"),
            format!("answers within {} s", WAIT.as_secs()),
            "no session",
            false,
        );
        return;
    };

    // Phase 2: the registration and the reservation survived; the synchronized block reads back.
    let keys = persistent_reserve_in(&mut s, ops::PR_IN_READ_KEYS, 256);
    let listed = keys
        .as_ref()
        .ok()
        .map(|o| {
            o.data
                .as_chunks::<8>()
                .0
                .iter()
                .any(|c| u64::from_be_bytes(*c) == KEY)
        })
        .unwrap_or(false);
    record(
        cases,
        SECTION,
        at("after the restart READ KEYS lists the APTPL registration"),
        "the key is listed",
        if listed { "listed" } else { "not listed" },
        listed,
    );
    let rsv = persistent_reserve_in(&mut s, ops::PR_IN_READ_RESERVATIONS, 64);
    let held = rsv
        .as_ref()
        .ok()
        .filter(|o| o.data.len() >= 21)
        .map(|o| {
            (
                u64::from_be_bytes(o.data[8..16].try_into().unwrap_or([0; 8])) == KEY,
                o.data[21] & 0x0f == 0x01,
            )
        })
        .unwrap_or((false, false));
    record(
        cases,
        SECTION,
        at("after the restart READ RESERVATION shows the key with type 1"),
        "key and type 1 held",
        if held.0 && held.1 { "held" } else { "not held" },
        held.0 && held.1,
    );
    let read = s.command(&super::block_io::cdb10(0x28, 0, LBA, 1), 512, None);
    let synced =
        matches!(&read, Ok(o) if o.status == 0 && o.data.iter().take(512).all(|&b| b == 0x5a));
    record(
        cases,
        SECTION,
        label(
            name,
            "SBC-3 4.15.9 the block synchronized before the power cycle reads back as written",
        ),
        "0x5a in every byte",
        if synced {
            "as written"
        } else {
            "not as written"
        },
        synced,
    );
    // Clear the test's registration and reservation.
    let _ = persistent_reserve_out(&mut s, ops::PR_CLEAR, 0, &pr_parameters(KEY, 0));
    let _ = s.logout();
}
