//! The driver of the SCSI sections of `--compliance`: for each target it runs, in order, the `spc`
//! (with REPORT LUNS and the LUNs it does not list), `disk` (with the Linux scan replay, the INQUIRY and
//! VPD framing and the MODE SELECT that changes the write cache), `io` (with VERIFY, READ and WRITE (6),
//! the 1000-command runs and the 12 MiB cache runs), `unmap`, `ats`, `odx`, `mpio` (with the Windows
//! online replay), `pr`, `tmf`, `sbc` (with SPC-2 reservations across two nexuses), `features` and
//! `windows` sections, each in its own module, sharing what they find through `Seen` and the `Disk` the
//! `disk` section reads, and ends with the START STOP UNIT cases, which stop a spinning disk. A target
//! that cannot be logged in to fails one case in each section. A LUN reached through a standby port
//! runs only the standby cases of `mpio`. Every data-changing case writes the original data back.

use super::cases::{no_failures, record};
use super::login;
use super::lun_access::{Creds, Lun, open, short_name, unit_attentions};
use super::path::Path;
use super::seen::Seen;
use super::{
    alua, ats_race, block_commands, block_io, bulk_integrity, cache_integrity, cdb_lengths,
    change_aliases_cases, coherence, compare_and_write, data_path, disk, feature_sets,
    format_cases, header_digest, health_cases, host_traces, inquiry_framing, log_sense_cases,
    media_fault_cases, mode_block_descriptors, mode_select_change, mode_select_pages, odx,
    operating_parameters_cases, optional_commands, power_cycle_cases, pr_command_set,
    pr_empty_state, pr_ports, pr_single_nexus, prevent_removal_cases, provisioning,
    report_luns_cases, reservations, six_byte_io, spc_commands, spc2_reservations, standby_cases,
    start_stop_cases, task_management, unavailable_cases, unlisted_lun, vaai, verify_cases,
    vpd_framing, windows, windows_device_rules, xcopy_cases,
};
use crate::compliance::{Case, ScsiLevel};

const SECTIONS: [&str; 14] = [
    "spc",
    "disk",
    "io",
    "coherence",
    "unmap",
    "ats",
    "odx",
    "vaai",
    "mpio",
    "pr",
    "tmf",
    "sbc",
    "features",
    "windows",
];

/// One target to test: its path, credentials, whether the path is standby, and the iSCSIProtocolLevel
/// it negotiated.
pub(super) struct Target<'a> {
    pub path: &'a Path,
    pub creds: Creds<'a>,
    pub standby: bool,
    /// The path's ALUA state (0 active/optimized, 1 active/non-optimized, 2 standby, 3 unavailable).
    pub alua: Option<u8>,
    pub protocol_level: Option<u32>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn run(
    targets: &[Target],
    initiator: &str,
    second: Option<&str>,
    third: Option<&str>,
    fault_lba: Option<u32>,
    destructive: bool,
    power_cycle: Option<&str>,
    levels: &[ScsiLevel],
    cases: &mut Vec<Case>,
) {
    for t in targets {
        let name = short_name(t.path);
        let lun = Lun {
            path: t.path,
            initiator,
            creds: t.creds,
        };
        // Before this target's session opens, so the unit attentions a CLEAR raises are not its first
        // answers.
        if !t.standby {
            pr_ports::clean_slate(t.path, initiator, t.creds, &name, cases);
        }
        let mut s = match open(t.path, initiator, t.creds, login::random_isid()) {
            Ok(s) => s,
            Err(err) => {
                for section in SECTIONS {
                    record(
                        cases,
                        section,
                        format!("{name} login"),
                        "login ok",
                        format!("refused ({err})"),
                        false,
                    );
                }
                continue;
            }
        };
        let _ = unit_attentions(&mut s);
        if t.standby {
            standby_cases::run(&mut s, &name, cases);
            let _ = s.logout();
            continue;
        }
        // SPC-3 5.8.2.4.5: an unavailable port takes only a limited command set, so it runs its own cases and
        // the rest of the suite is not run through it. A non-optimized port must function as specified (5.8.2.4.3),
        // so it runs the whole suite, and that is recorded as the state under test.
        if t.alua == Some(3) {
            unavailable_cases::run(&mut s, &name, cases);
            let _ = s.logout();
            continue;
        }
        if t.alua == Some(1) {
            cases.push(crate::compliance::info(
                "mpio",
                format!("{name} ALUA state: active/non-optimized, the suite runs through it (SPC-3 5.8.2.4.3)"),
                "every command functions as specified".into(),
            ));
        }
        // A storage array controller (peripheral type 0Ch) is SCSI management, not a disk. The disk cases would
        // run against the wrong device and fail for that reason alone, so the path records that and names the fix.
        if let Ok(inq) = super::scsi::inquiry(&mut s)
            && inq.peripheral == 0x0c
        {
            record(
                cases,
                "disk",
                format!("{name} LUN is a disk"),
                "a direct-access LUN (peripheral type 00h): give the disk LUN in the path, host/target/LUN",
                format!(
                    "LUN {} is a storage array controller (peripheral type 0Ch): the disk cases are skipped",
                    t.path.lun
                ),
                false,
            );
            let _ = s.logout();
            continue;
        }
        health_cases::run(&mut s, &name, cases);
        let mut seen = Seen::default();
        spc_commands::run(&mut s, &name, cases, &mut seen);
        let luns = report_luns_cases::run(&mut s, &name, t.path.lun == 0, cases);
        let disk = disk::run(&mut s, &name, levels, cases, &mut seen);
        log_sense_cases::run(&mut s, &name, &disk, cases);
        if let Some(lba) = fault_lba {
            media_fault_cases::run(&mut s, &name, lba, cases);
        }
        unlisted_lun::run(lun, &name, &luns, disk.block_len, cases);
        let same_lun: Vec<&Path> = targets
            .iter()
            .filter(|o| !o.standby && o.path.target == t.path.target && o.path.lun == t.path.lun)
            .map(|o| o.path)
            .collect();
        let ports = inquiry_framing::target_ports(&same_lun, initiator, t.creds);
        inquiry_framing::run(&mut s, &name, &disk, ports, cases);
        vpd_framing::run(&mut s, &name, &disk, cases);
        mode_select_change::run(&mut s, lun, second, &name, &disk, cases);
        mode_select_pages::run(&mut s, &name, cases);
        mode_block_descriptors::run(&mut s, &name, &disk, cases);
        cdb_lengths::run(&mut s, &name, &disk, cases);
        optional_commands::run(&mut s, &name, cases);
        change_aliases_cases::run(&mut s, &name, cases);
        prevent_removal_cases::run(&mut s, &name, cases);
        operating_parameters_cases::run(&mut s, &name, cases);
        xcopy_cases::run(&mut s, &name, cases);
        host_traces::linux(&mut s, &name, &disk, cases);
        let io = block_io::run(&mut s, &name, &disk, cases, &mut seen);
        verify_cases::run(&mut s, &name, &disk, cases);
        let (reads6, writes6) = six_byte_io::run(&mut s, &name, &disk, cases);
        bulk_integrity::run(&mut s, &name, &disk, reads6 && writes6, cases);
        cache_integrity::run(&mut s, &name, &disk, cases);
        // The designated test LUN: the LIO RAM LUN of spit-pr-ram, LUN 0.
        let designated = t.path.target.ends_with(":spit-pr-ram") && t.path.lun == 0;
        // SBC-3 5.3: destructive, so only on the designated LUN and only with --destructive.
        format_cases::run(&mut s, &name, designated && destructive, cases);
        coherence::run(t.path, initiator, second, t.creds, &name, cases);
        data_path::run(t.path, initiator, second, t.creds, &name, &disk, cases);
        let thin = provisioning::run(&mut s, &name, &disk, cases, &mut seen);
        let first = cases.len();
        compare_and_write::run(&mut s, &name, &disk, cases, &mut seen);
        // The depth cases of `ats` (offsets, lengths, limits) judge COMPARE AND WRITE too.
        if seen.probe("COMPARE AND WRITE").is_some() {
            let clean = no_failures(&cases[first..]);
            seen.note("COMPARE AND WRITE", "ats", false, clean, "see ats");
        }
        if seen
            .probe("COMPARE AND WRITE")
            .is_some_and(|p| p.supported && p.passed)
        {
            ats_race::run(t.path, initiator, second, t.creds, &name, &disk, cases);
        }
        let first = cases.len();
        let odx = odx::run(&mut s, &name, &disk, cases, &mut seen);
        let odx_clean = no_failures(&cases[first..]);
        vaai::run(&mut s, &name, &disk, cases, &mut seen);
        // Every portal of this LUN, standby ones too: the transition probe needs the portal of the group that moves.
        let lun_paths: Vec<&Path> = targets
            .iter()
            .filter(|o| o.path.target == t.path.target && o.path.lun == t.path.lun)
            .map(|o| o.path)
            .collect();
        let alua = alua::run(
            &mut s,
            lun,
            &name,
            disk.tpgs(),
            &lun_paths,
            cases,
            &mut seen,
        );
        let windows_online = host_traces::windows(&mut s, &name, &disk, cases);
        pr_empty_state::run(&mut s, &name, cases);
        pr_single_nexus::run(&mut s, &name, cases);
        // The reservation and reset cases use sessions of their own; this one would sit idle meanwhile.
        let _ = s.logout();
        let first = cases.len();
        // Whether REGISTER AND MOVE is advertised decides whether its refusal is a failure.
        let move_listed = disk.lists(0x5f, Some(0x07));
        let pr = reservations::run(
            t.path,
            initiator,
            second,
            third,
            t.creds,
            &name,
            move_listed,
            cases,
        );
        pr_command_set::run(t.path, initiator, second, t.creds, &name, cases);
        let pr_ok = no_failures(&cases[first..]);
        seen.note("PERSISTENT RESERVE IN", "pr", true, pr_ok, "see pr");
        seen.note("PERSISTENT RESERVE OUT", "pr", true, pr_ok, "see pr");
        // Task management and header digests are iSCSI's; a local disk has neither here.
        if !t.path.is_local() {
            task_management::run(
                t.path,
                initiator,
                t.creds,
                &name,
                t.protocol_level,
                cases,
                &mut seen,
            );
            header_digest::run(t.path, initiator, t.creds, &name, disk.block_len, cases);
        }
        match open(t.path, initiator, t.creds, login::random_isid()) {
            Ok(mut s) => {
                let _ = unit_attentions(&mut s);
                block_commands::run(&mut s, lun, &name, &disk, levels, &mut seen, cases);
                let _ = s.logout();
            }
            Err(err) => {
                record(
                    cases,
                    "sbc",
                    format!("{name} login"),
                    "login ok",
                    err,
                    false,
                );
            }
        }
        let compare_and_write = seen.probe("COMPARE AND WRITE").is_some_and(|p| p.supported);
        if let Ok(lba) = u32::try_from(disk.last_lba.saturating_sub(1)) {
            spc2_reservations::run(
                lun,
                second,
                &name,
                lba,
                disk.block_len as usize,
                compare_and_write,
                cases,
            );
        }
        let mode_sense_6 = seen
            .probe("MODE SENSE (6)")
            .is_some_and(|p| p.supported && p.passed);
        windows::run(
            &name,
            &windows::Facts {
                unique_id: disk.unique_id,
                enumeration: windows_online,
                cluster: pr.cluster,
                flush: io.flush,
                alua,
                trim: thin.trim,
                provisioning_clean: thin.clean,
                provisioning_ran: thin.ran,
                odx,
                odx_clean,
                write_cache: disk.write_cache(),
                dpofua: disk.dpofua(),
                mode_sense_6,
            },
            cases,
        );
        windows_device_rules::run(&name, &disk, &luns, !t.path.is_local(), cases);
        // Last: a STOP spins a disk down.
        match open(t.path, initiator, t.creds, login::random_isid()) {
            Ok(mut s) => {
                start_stop_cases::run(&mut s, &name, disk.tpgs(), disk.block_len, cases);
                let _ = s.logout();
            }
            Err(err) => {
                record(
                    cases,
                    "disk",
                    format!("{name} login for START STOP UNIT"),
                    "login ok",
                    err,
                    false,
                );
            }
        }
        // After everything else: a target that closes the connection on a variable length CDB loses only
        // this session.
        match open(t.path, initiator, t.creds, login::random_isid()) {
            Ok(mut s) => {
                cdb_lengths::run_variable_length(&mut s, &name, &disk, cases);
                let _ = s.logout();
            }
            Err(err) => {
                record(
                    cases,
                    "disk",
                    format!("{name} login for READ (32) and WRITE (32)"),
                    "login ok",
                    err,
                    false,
                );
            }
        }
        // GET LBA STATUS after every other command of the LUN: a device that never answers it (CTL deviation 4)
        // answers nothing after it. The summaries that read its result follow it.
        if let Ok(mut s) = open(t.path, initiator, t.creds, login::random_isid()) {
            let _ = unit_attentions(&mut s);
            provisioning::get_lba_status(&mut s, &name, &disk, cases, &mut seen);
            let _ = s.logout();
        }
        feature_sets::run(&name, &disk, &seen, cases);
        vaai::verdicts(&name, &disk, &seen, cases);
        // SPC-3 5.6.4.1 and SBC-3 4.15.9: last, because the restart drops every session of the target.
        if let Some(cmd) = power_cycle.filter(|_| designated) {
            power_cycle_cases::run(t.path, initiator, t.creds, &name, cmd, cases);
        }
    }
}
