//! A user-space iSCSI initiator for spit, and the iSCSI side of `--compliance`. It speaks the protocol
//! directly, so spit can log in to a target without the operating system's initiator.
//!
//! - The initiator: `path` and `credentials` say where and as whom, `login` reaches full feature
//!   phase, `session` runs commands, `send_targets` discovers, `pdu` and `crc32c` are the wire
//!   format, `chap` the authentication; `scsi` and `ops` build the SCSI commands; `connection` puts
//!   sessions in the shared path pool.
//! - What spit prints without a workload: `discovery_listing` for HOST, `report` and `identity` for
//!   HOST/IQN.
//! - `--compliance`: `compliance` runs the login, identity, scsi, chap and session sections
//!   (`*_cases`), then `conformance` runs the SCSI sections on each LUN, each in its own file, judged
//!   with `cases`, reaching the LUN through `lun_access`, sharing what they find through `seen`, and
//!   checking each block command against the SBC tables in `command_set`. `STANDARDS.md` beside this
//!   crate records the standards each case cites.

mod alua;
mod alua_transition;
mod alua_window;
mod ats_race;
mod block_commands;
mod block_io;
mod bulk_integrity;
mod cache_integrity;
mod capacity_cases;
mod cases;
mod cdb_lengths;
mod change_aliases_cases;
pub mod chap;
mod chap_cases;
mod chap_mutual_cases;
mod coherence;
mod command_probes;
mod command_set;
mod commands;
mod compare_and_write;
pub mod compliance;
mod conformance;
pub mod connection;
pub mod crc32c;
pub mod credentials;
mod data_path;
mod data_transfer_cases;
pub mod discovery_listing;
mod disk;
mod feature_sets;
mod format_cases;
mod header_digest;
mod health_cases;
pub mod hold;
mod host_traces;
mod identity;
mod identity_cases;
pub mod initiator;
mod inquiry_cases;
mod inquiry_framing;
#[cfg(target_os = "linux")]
pub mod local_disk;
mod local_lun;
mod local_nexus;
mod log_sense_cases;
pub mod login;
mod login_cases;
mod login_phase_cases;
mod login_step;
mod lun_access;
mod lun_ids;
mod media_fault_cases;
mod mode_block_descriptors;
mod mode_page_cases;
mod mode_select_change;
mod mode_select_pages;
mod mode_sense_forms;
mod negotiation;
mod odx;
mod operating_parameters_cases;
mod operation_code_cases;
mod operation_codes;
pub mod ops;
mod optional_commands;
pub mod path;
pub mod pdu;
mod pdu_connection;
mod port;
mod port_groups;
pub mod portal;
mod power_cycle_cases;
mod pr_command_set;
mod pr_commands;
mod pr_empty_state;
mod pr_handover;
mod pr_move;
mod pr_ports;
mod pr_single_nexus;
mod prevent_removal_cases;
mod provisioning;
pub mod report;
mod report_luns_cases;
mod reservations;
mod scratch_region;
pub mod scsi;
mod scsi_cases;
mod scsi_fields;
mod seen;
mod send_targets;
mod sense_descriptors;
pub mod session;
mod session_cases;
mod six_byte_io;
mod spc2_reservations;
mod spc_commands;
mod standby_cases;
mod start_stop_cases;
mod task_management;
mod transfer_checks;
mod unavailable_cases;
mod unit_state_cases;
mod unlisted_lun;
mod vaai;
mod verify_cases;
mod version_descriptors;
mod vpd_framing;
mod vpd_pages;
mod windows;
mod windows_device_rules;
mod write_cache;
mod xcopy_cases;
