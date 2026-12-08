//! SPC-3 5.6.7 registering and moving the reservation: PERSISTENT RESERVE OUT REGISTER AND MOVE (6.12.4,
//! table 117). The holder A moves an exclusive access reservation to B's I_T nexus, and the reservation key
//! of that nexus is registered with the move. The cases first show the refusals the standard lists (an
//! unregistered nexus, A's own port as the TransportID, a wrong reservation key, a registered nexus that
//! does not hold the reservation), then the move, then a move back with UNREG set, which unregisters the
//! nexus that sent the command.
//!
//! The relative target port of each nexus is read from READ FULL STATUS (SPC-3 6.16.2), not assumed. The
//! TransportID is the iSCSI form the target reports: an initiator name and ISID (protocol 5, format 01b).

use super::cases::{Want, describe, record_info};
use super::lun_access::unit_attentions;
use super::ops::{self, persistent_reserve_in, persistent_reserve_out};
use super::port::Port;
use super::pr_commands::{FullStatus, hex, out, parse_full_status, read_holder, read_keys};
use super::pr_ports::{ISID_A, ISID_B, ISID_C, KEY_A, KEY_B, KEY_C, KEY_WRONG, Run, SECTION};
use super::session::Outcome;
use crate::Result;

const ISCSI_PROTOCOL_FORMAT: u8 = 0x45;

/// The iSCSI TransportID of an I_T nexus: protocol 5 with format 01b, then the initiator name, ",i,0x", and
/// the ISID in hex, null-padded to a multiple of four bytes (SPC-3 7.5.4.6).
fn transport_id(name: &str, isid: [u8; 6]) -> Vec<u8> {
    let mut text = format!("{name},i,0x{}", hex(&isid)).into_bytes();
    text.push(0);
    while text.len() % 4 != 0 {
        text.push(0);
    }
    let mut id = vec![ISCSI_PROTOCOL_FORMAT, 0];
    id.extend_from_slice(&(text.len() as u16).to_be_bytes());
    id.extend_from_slice(&text);
    id
}

/// The REGISTER AND MOVE parameter list (table 117): the reservation key, the service action reservation key,
/// UNREG (byte 17 bit 1), the relative target port (bytes 18 and 19), the TransportID length and the
/// TransportID from byte 24.
fn move_list(key: u64, service_key: u64, unreg: bool, relative_port: u16, id: &[u8]) -> Vec<u8> {
    let mut list = vec![0u8; 24];
    list[0..8].copy_from_slice(&key.to_be_bytes());
    list[8..16].copy_from_slice(&service_key.to_be_bytes());
    list[17] = if unreg { 0x02 } else { 0 };
    list[18..20].copy_from_slice(&relative_port.to_be_bytes());
    list[20..24].copy_from_slice(&(id.len() as u32).to_be_bytes());
    list.extend_from_slice(id);
    list
}

/// The type of the reservation every move here is sent against: exclusive access.
const MOVED_TYPE: u8 = 3;

/// REGISTER AND MOVE with SCOPE LU_SCOPE and TYPE that of the reservation being moved. SPC-3 contradicts
/// itself on these fields: 5.6.7 b) says the device server ignores them, while table 116 marks TYPE valid
/// for REGISTER AND MOVE. A real type satisfies both, so a device server that checks TYPE gets one it can
/// accept, where TYPE 0 (obsolete) would be refused as INVALID FIELD IN CDB.
fn register_and_move(s: &mut Port, list: &[u8]) -> Result<super::session::Outcome> {
    persistent_reserve_out(s, ops::PR_REGISTER_AND_MOVE, MOVED_TYPE, list)
}

/// Whether the answers say REGISTER AND MOVE is not implemented: a move that is valid in every respect
/// refused as INVALID FIELD IN CDB (the answer to an unsupported service action), and none of the moves
/// that had to be refused accepted or left without an answer.
fn not_implemented(refusals: &[(&str, &Result<Outcome>)], moved: &Result<Outcome>) -> bool {
    let invalid_cdb = |r: &Result<Outcome>| matches!(r, Ok(o) if Want::Asc(0x05, 0x24).matches(o));
    invalid_cdb(moved)
        && refusals
            .iter()
            .all(|(_, r)| matches!(r, Ok(o) if o.status != 0))
}

fn show(r: &Result<Outcome>) -> String {
    match r {
        Ok(o) => describe(o),
        Err(e) => e.to_string(),
    }
}

/// From no registrations and no reservation, A and B registered: A registers and clears the LUN, then A
/// and B register. The CLEAR leaves RESERVATIONS PREEMPTED pending on every other registered nexus (SPC-3
/// 5.6.10.6), and B's next command would only report it, so its REGISTER would not run: the unit
/// attentions are drained first.
fn a_and_b_registered(a: &mut Port, b: &mut Port, c: &mut Port) {
    let _ = out(a, ops::PR_REGISTER_AND_IGNORE, 0, 0, KEY_A);
    let _ = out(a, ops::PR_CLEAR, 0, KEY_A, 0);
    for s in [&mut *a, &mut *b, &mut *c] {
        let _ = unit_attentions(s);
    }
    let _ = out(a, ops::PR_REGISTER_AND_IGNORE, 0, 0, KEY_A);
    let _ = out(b, ops::PR_REGISTER_AND_IGNORE, 0, 0, KEY_B);
}

/// READ FULL STATUS of the LUN, as the registrations of every I_T nexus.
fn full_status(s: &mut Port) -> Result<Vec<FullStatus>> {
    let o = persistent_reserve_in(s, ops::PR_IN_READ_FULL_STATUS, 8192)?;
    Ok(parse_full_status(&o.data))
}

/// The relative target port of the registration with this key.
fn relative_port_of(list: &[FullStatus], key: u64) -> Option<u16> {
    list.iter()
        .find(|d| d.key == key)
        .map(|d| d.relative_port as u16)
}

/// A target that does not list B's registration apart from A's (the same initiator name with a different ISID is
/// one I_T nexus to it, as the READ KEYS cases show): the cases that need two nexuses are not run, and the run says so.
fn not_separate(run: &mut Run<'_>, what: &str, listed: &[FullStatus]) {
    record_info(
        run.cases,
        SECTION,
        format!(
            "{} {what} not tested: B's registration is not listed apart from A's",
            run.name
        ),
        format!("{} registrations listed", listed.len()),
    );
}

impl Run<'_> {
    /// SPC-3 5.6.7 and 6.12.4: the refusals, the move, and the move back with UNREG.
    pub(super) fn register_and_move(
        &mut self,
        a: &mut Port,
        b: &mut Port,
        c: &mut Port,
        a_name: &str,
        b_name: &str,
        c_name: &str,
    ) {
        a_and_b_registered(a, b, c);
        let reserve = out(a, ops::PR_RESERVE, 3, KEY_A, 0);
        self.status(
            "SPC-3 5.6.7 A RESERVE, type 3 (exclusive access), before the move",
            &[Want::Good],
            reserve,
            false,
        );
        let listed = match full_status(a) {
            Ok(list) => list,
            Err(err) => {
                self.verdict(
                    "SPC-3 6.16.2 READ FULL STATUS before the move",
                    "GOOD".into(),
                    err.to_string(),
                    false,
                    false,
                );
                return;
            }
        };
        let (Some(rel_a), Some(rel_b)) = (
            relative_port_of(&listed, KEY_A),
            relative_port_of(&listed, KEY_B),
        ) else {
            not_separate(self, "REGISTER AND MOVE", &listed);
            return;
        };
        record_info(
            self.cases,
            SECTION,
            format!(
                "{} relative target ports from READ FULL STATUS: A {rel_a}, B {rel_b}",
                self.name
            ),
            "the port each nexus is on",
        );
        let id_a = transport_id(a_name, ISID_A);
        let id_b = transport_id(b_name, ISID_B);
        let id_c = transport_id(c_name, ISID_C);

        // SPC-3 5.6.7 a) to b): an unregistered nexus, A's own port, a wrong key and a registered nexus that
        // does not hold the reservation are each refused, and change nothing. Their answers are judged after
        // the move, which shows whether the device server implements REGISTER AND MOVE at all.
        let unregistered = register_and_move(c, &move_list(KEY_C, KEY_B, false, rel_b, &id_b));
        let own_port = register_and_move(a, &move_list(KEY_A, KEY_A, false, rel_a, &id_a));
        let wrong_key = register_and_move(a, &move_list(KEY_WRONG, KEY_B, false, rel_b, &id_b));
        let not_holder = register_and_move(b, &move_list(KEY_B, KEY_C, false, rel_b, &id_c));
        let holder = read_holder(c);
        let keys = read_keys(c);
        // SPC-3 5.6.7: A moves the reservation to B's nexus with the key B already holds. UNREG is zero, so A
        // stays registered.
        let moved = register_and_move(a, &move_list(KEY_A, KEY_B, false, rel_b, &id_b));

        let refusals = [
            ("from an unregistered nexus", &unregistered),
            ("to A's own port", &own_port),
            ("with a wrong key", &wrong_key),
            ("by a nexus that does not hold", &not_holder),
        ];
        if self.move_listed != Some(true) && not_implemented(&refusals, &moved) {
            // SPC-3 6.12.2 table 113 does not say which service actions a device server must implement. One
            // it does not support is an unsupported value, rejected (5.4) with INVALID FIELD IN CDB, as
            // SPC-3 rejects unsupported service actions elsewhere (8.3.3). Only an advertised one that is
            // refused is a failure, so one line says what was sent and nothing after the move is run.
            let answers: Vec<String> = refusals
                .iter()
                .map(|(what, r)| format!("{what} {}", show(r)))
                .chain(std::iter::once(format!("the move itself {}", show(&moved))))
                .collect();
            record_info(
                self.cases,
                SECTION,
                format!(
                    "{} SPC-3 6.12.2 REGISTER AND MOVE not implemented ({})",
                    self.name,
                    match self.move_listed {
                        Some(_) =>
                            "REPORT SUPPORTED OPERATION CODES does not list service action 07h",
                        None => "no REPORT SUPPORTED OPERATION CODES list to say",
                    }
                ),
                format!("every REGISTER AND MOVE refused: {}", answers.join("; ")),
            );
            self.holder_was(
                &holder,
                "SPC-3 5.6.7 A still holds after the refused moves",
                Some((KEY_A, 3)),
                false,
            );
            self.keys_were(
                &keys,
                "SPC-3 5.6.7 the refused moves registered nothing",
                vec![KEY_A, KEY_B],
                false,
            );
            return;
        }

        // Table 36: from an unregistered nexus, RESERVATION CONFLICT while a persistent reservation exists
        // (INVALID FIELD IN CDB only when none does); a wrong key, or a registered nexus that does not hold
        // the reservation, RESERVATION CONFLICT. A holds one here.
        self.status(
            "SPC-3 5.6.7 table 36 REGISTER AND MOVE from an unregistered nexus refused (RESERVATION CONFLICT: a reservation exists)",
            &[Want::Conflict],
            unregistered,
            false,
        );
        self.status(
            "SPC-3 5.6.7 REGISTER AND MOVE to the initiator's own port refused (INVALID FIELD IN PARAMETER LIST)",
            &[Want::Ascq(0x05, 0x26, 0x00)],
            own_port,
            false,
        );
        self.status(
            "SPC-3 6.12.4 REGISTER AND MOVE with a reservation key that is not A's refused (RESERVATION CONFLICT)",
            &[Want::Conflict],
            wrong_key,
            false,
        );
        self.status(
            "SPC-3 5.6.7 table 36 REGISTER AND MOVE by a registered nexus that does not hold the reservation refused (RESERVATION CONFLICT)",
            &[Want::Conflict],
            not_holder,
            false,
        );
        self.holder_was(
            &holder,
            "SPC-3 5.6.7 A still holds after the refused moves",
            Some((KEY_A, 3)),
            false,
        );
        self.keys_were(
            &keys,
            "SPC-3 5.6.7 the refused moves registered nothing",
            vec![KEY_A, KEY_B],
            false,
        );
        if !self.status(
            "SPC-3 5.6.7 A REGISTER AND MOVE to B's nexus (UNREG 0)",
            &[Want::Good],
            moved,
            false,
        ) {
            // What follows checks the result of the move: with the move refused, each would fail again for
            // the same reason.
            record_info(
                self.cases,
                SECTION,
                format!("{} SPC-3 5.6.7 the cases after the move not run", self.name),
                "the move was refused: the new holder, the writes and the move back with UNREG all depend on it",
            );
            return;
        }
        self.holder_is(
            c,
            "SPC-3 5.6.7 B holds the type 3 reservation after the move",
            Some((KEY_B, 3)),
            false,
        );
        self.keys_are(
            c,
            "SPC-3 5.6.7 A and B registered after the move",
            vec![KEY_A, KEY_B],
            false,
        );
        let write_a = self.write(a);
        self.access(
            "SPC-3 5.6.7 A (no longer the holder) WRITE conflicts",
            false,
            write_a,
            false,
        );
        let write_b = self.write(b);
        self.access(
            "SPC-3 5.6.7 B (the holder) WRITE allowed",
            true,
            write_b,
            false,
        );

        // SPC-3 6.12.4 UNREG: B moves the reservation back to A's nexus and unregisters its own.
        let back = register_and_move(b, &move_list(KEY_B, KEY_A, true, rel_a, &id_a));
        self.status(
            "SPC-3 6.12.4 B REGISTER AND MOVE to A's nexus with UNREG 1",
            &[Want::Good],
            back,
            false,
        );
        self.holder_is(
            c,
            "SPC-3 5.6.7 A holds again after the move back",
            Some((KEY_A, 3)),
            false,
        );
        self.keys_are(
            c,
            "SPC-3 6.12.4 UNREG unregistered B's nexus",
            vec![KEY_A],
            false,
        );
    }
}

impl Run<'_> {
    /// SPC-3 5.6.3: with CRH set, the exceptions to SPC-2. A RESERVE(6) or RELEASE(6) from a registered nexus
    /// under a registrants only reservation, or from the holder, returns GOOD and changes nothing. From an
    /// unregistered nexus the SPC-2 rules apply, so a RESERVE(6) conflicts.
    pub(super) fn spc2_exceptions(&mut self, a: &mut Port, b: &mut Port, c: &mut Port) {
        // Registrants only (type 5): A holds, B is registered, C is not.
        a_and_b_registered(a, b, c);
        let reserve = out(
            a,
            ops::PR_RESERVE,
            ops::PR_WRITE_EXCLUSIVE_REGISTRANTS,
            KEY_A,
            0,
        );
        self.status(
            "SPC-3 5.6.3 A RESERVE, registrants only (type 5)",
            &[Want::Good],
            reserve,
            false,
        );
        let keys = read_keys(c).map(|(_, k)| k).unwrap_or_default();
        if !(keys.contains(&KEY_A) && keys.contains(&KEY_B)) {
            not_separate(self, "RESERVE(6) and RELEASE(6)", &[]);
            return;
        }
        self.status(
            "SPC-3 5.6.3 RESERVE(6) from the registered non-holder B returns GOOD",
            &[Want::Good],
            b.command(&ops::RESERVE_6, 0, None),
            false,
        );
        self.holder_is(
            c,
            "SPC-3 5.6.3 B's RESERVE(6) changed nothing",
            Some((KEY_A, ops::PR_WRITE_EXCLUSIVE_REGISTRANTS)),
            false,
        );
        self.status(
            "SPC-3 5.6.3 RELEASE(6) from the registered non-holder B returns GOOD",
            &[Want::Good],
            b.command(&ops::RELEASE_6, 0, None),
            false,
        );
        self.holder_is(
            c,
            "SPC-3 5.6.3 B's RELEASE(6) released nothing",
            Some((KEY_A, ops::PR_WRITE_EXCLUSIVE_REGISTRANTS)),
            false,
        );
        self.status(
            "SPC-3 5.6.3 RESERVE(6) from the holder A returns GOOD",
            &[Want::Good],
            a.command(&ops::RESERVE_6, 0, None),
            false,
        );
        self.holder_is(
            c,
            "SPC-3 5.6.3 A's RESERVE(6) changed nothing",
            Some((KEY_A, ops::PR_WRITE_EXCLUSIVE_REGISTRANTS)),
            false,
        );
        self.status(
            "SPC-3 5.6.3 RELEASE(6) from the holder A returns GOOD",
            &[Want::Good],
            a.command(&ops::RELEASE_6, 0, None),
            false,
        );
        self.holder_is(
            c,
            "SPC-3 5.6.3 A's RELEASE(6) released nothing",
            Some((KEY_A, ops::PR_WRITE_EXCLUSIVE_REGISTRANTS)),
            false,
        );
        // C is not registered: the SPC-2 rules apply, and a RESERVE(6) of a reserved LUN conflicts.
        self.status(
            "SPC-3 5.6.3 RESERVE(6) from an unregistered nexus conflicts (SPC-2 rules)",
            &[Want::Conflict],
            c.command(&ops::RESERVE_6, 0, None),
            false,
        );
        self.holder_is(
            c,
            "SPC-3 5.6.3 C's RESERVE(6) changed nothing",
            Some((KEY_A, ops::PR_WRITE_EXCLUSIVE_REGISTRANTS)),
            false,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(status: u8, key: u8, asc: u8, ascq: u8) -> Result<Outcome> {
        let mut sense = vec![0u8; 18];
        sense[0] = 0x70;
        sense[2] = key;
        sense[12] = asc;
        sense[13] = ascq;
        Ok(Outcome {
            status,
            sense: if status == 2 { sense } else { Vec::new() },
            data: Vec::new(),
            received: 0,
        })
    }

    #[test]
    fn a_move_refused_as_an_invalid_cdb_field_is_not_implemented() {
        let invalid_cdb = answer(2, 5, 0x24, 0);
        let conflict = answer(0x18, 0, 0, 0);
        let refusals = [
            ("unregistered", &conflict),
            ("own port", &invalid_cdb),
            ("wrong key", &invalid_cdb),
            ("not holder", &conflict),
        ];
        assert!(not_implemented(&refusals, &invalid_cdb));
        // The move worked, or was refused another way: implemented, so each case is judged.
        assert!(!not_implemented(&refusals, &answer(0, 0, 0, 0)));
        assert!(!not_implemented(&refusals, &answer(2, 5, 0x26, 0)));
        // A move that had to be refused was accepted, or went unanswered: not a clean refusal.
        let good = answer(0, 0, 0, 0);
        let dropped: Result<Outcome> = Err("connection dropped".into());
        assert!(!not_implemented(&[("wrong key", &good)], &invalid_cdb));
        assert!(!not_implemented(&[("wrong key", &dropped)], &invalid_cdb));
    }

    #[test]
    fn the_move_list_follows_table_117() {
        let id = transport_id("iqn.2026-11.com.stutools:spit-initiator-b", ISID_B);
        assert_eq!(id[0], 0x45, "protocol 5, format 01b");
        assert_eq!(id.len() % 4, 0);
        assert!(id.len() >= 24);
        assert_eq!(u16::from_be_bytes([id[2], id[3]]) as usize, id.len() - 4);
        let list = move_list(1, 2, true, 6, &id);
        assert_eq!(list[0..8], 1u64.to_be_bytes());
        assert_eq!(list[8..16], 2u64.to_be_bytes());
        assert_eq!(list[16], 0);
        assert_eq!(list[17], 0x02, "UNREG is bit 1, APTPL bit 0 is clear");
        assert_eq!(list[18..20], 6u16.to_be_bytes());
        assert_eq!(list[20..24], (id.len() as u32).to_be_bytes());
        assert_eq!(list[24..], id[..]);
        // SCOPE LU_SCOPE (0h) and the type of the reservation being moved, exclusive access.
        assert_eq!(MOVED_TYPE, 3);
    }
}
