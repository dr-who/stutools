//! iSCSI as a path transport for the shared multi-path pool: `IscsiFabric` logs in to a portal and reads
//! the LUN's geometry, and a session sends each request as one READ(10) or WRITE(10).

use super::credentials::{Chap, ChapSecrets, login_with_fallback};
use super::path::Path;
use super::scsi;
use super::session::Session;
use crate::Result;
use crate::paths::lanes;
use crate::paths::{Done, Fabric, Flushed, Geometry, Io, Transport};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// How the pool opens an iSCSI path: the initiator name, and CHAP where a target asks for it.
pub struct IscsiFabric {
    initiator: String,
    chap: Option<ChapSecrets>,
    /// The LUN the first path reached (its VPD 0x83 logical unit designators) and that path's label.
    first_lun: Mutex<Option<(String, String)>>,
}

/// Whether the LUN's details have been printed, and the path lines printed so far: once per run, though the
/// engine opens the paths twice (to plan, then to run), and a reconnect that logs in the same way says nothing.
static LUN_SAID: AtomicBool = AtomicBool::new(false);
static PATHS_SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The paths said to report their own serial for the run's LUN ID, once each.
static SERIALS_SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());

impl IscsiFabric {
    pub fn new(initiator: &str, chap: Option<Chap<'_>>) -> Self {
        Self {
            initiator: initiator.to_string(),
            chap: chap.map(ChapSecrets::from),
            first_lun: Mutex::new(None),
        }
    }

    /// The LUN the first path reached, and that path: what `expecting` takes.
    pub fn reached(&self) -> Option<(String, String)> {
        self.first_lun.lock().ok().and_then(|l| l.clone())
    }

    /// Holds every path to `lun`, the LUN an earlier open reached (`reached`), rather than to the LUN its own
    /// first path reaches: the workers' opens, and the check after the run, are held to the LUN the plan saw.
    pub fn expecting(self, lun: Option<(String, String)>) -> Self {
        Self {
            first_lun: Mutex::new(lun),
            ..self
        }
    }

    /// Says what spit connected to, so whoever reads the output, a person or a tool, knows exactly: a line
    /// per path with how it logged in (authentication, digests) and its ALUA state, then the LUN's details,
    /// once.
    fn say_connected(&self, session: &mut Session, path: &Path, lun: &LunFacts) {
        let n = &session.negotiated;
        let digest = |on: bool| if on { "CRC32C" } else { "none" };
        let line = format!(
            "# path {} {}: authentication: {}, header digest: {}, data digest: {}, ALUA: {}",
            path.portal,
            path.target,
            super::credentials::authentication(n, self.chap.as_ref().map(|c| c.user.as_str())),
            digest(n.header_digest),
            digest(n.data_digest),
            lun.alua
        );
        let mut said = PATHS_SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&line) {
            println!("{line}");
            said.push(line);
            if n.chap_algorithm.is_none() {
                super::credentials::warn_no_authentication(&format!(
                    "{} {}",
                    path.portal, path.target
                ));
            }
        }
        drop(said);
        if !LUN_SAID.swap(true, Ordering::Relaxed) {
            let blocks = u128::from(lun.last_lba) + 1;
            let bytes = blocks * u128::from(lun.block_len);
            println!(
                "# LUN {} of {}: {} ({bytes} bytes), {blocks} blocks of {} bytes",
                path.lun,
                path.target,
                crate::columns::human_bytes_u128(bytes),
                lun.block_len
            );
            let serial = scsi::serial(session).unwrap_or_else(|e| format!("not reported ({e})"));
            match scsi::inquiry(session) {
                Ok(i) => println!(
                    "#   vendor: {}, product: {}, revision: {}, serial: {serial}",
                    i.vendor, i.product, i.revision
                ),
                Err(e) => println!("#   INQUIRY failed ({e}), serial: {serial}"),
            }
            let ids = lun_ids(&lun.designators);
            println!(
                "#   id: {}",
                if ids.is_empty() {
                    "none reported (VPD 0x83)".to_string()
                } else {
                    ids.join(", ")
                }
            );
        }
    }

    /// spit opens one LUN per run, so every path, however it is named (another portal, another target name,
    /// another LUN number), must reach the LUN the first path reached: the same VPD 0x83 designators for
    /// the logical unit (SPC-3 7.6.3). A LUN that reports none is held to the same geometry in the pool only.
    fn same_lun(&self, path: &Path, designators: &[scsi::Designator], serial: &str) -> Result<()> {
        let mut ids = lun_ids(designators);
        if !serial.is_empty() {
            ids.push(format!("serial:{serial}"));
        }
        if ids.is_empty() {
            return Ok(());
        }
        let id = ids.join(" ");
        let here = format!("{}/{}/{}", path.portal, path.target, path.lun);
        let mut first = self
            .first_lun
            .lock()
            .map_err(|_| "LUN check lock poisoned")?;
        match first.as_ref() {
            None => {
                *first = Some((id, here));
                Ok(())
            }
            Some((seen, _)) if *seen == id => Ok(()),
            Some((seen, there)) if *there != here && serial_per_path(path, designators, seen) => {
                let mut said = SERIALS_SAID.lock().unwrap_or_else(|e| e.into_inner());
                if !said.contains(&here) {
                    let old = seen
                        .split(' ')
                        .find_map(|p| p.strip_prefix("serial:"))
                        .unwrap_or("none");
                    let new = if serial.is_empty() { "none" } else { serial };
                    eprintln!(
                        "*warning* {here} reports serial {new} and {there} serial {old} for one LUN ID \
                         ({}): spit takes them for one LUN with a serial per controller, as SPC allows \
                         and a host's multipath does, going by the ID",
                        lun_ids(designators).join(" ")
                    );
                    said.push(here.clone());
                }
                Ok(())
            }
            Some((seen, there)) if *there == here => Err(format!(
                "{here} {} from the one the run opened there: {}",
                crate::paths::DIFFERENT_LUN,
                identity_change(&id, seen)
            )),
            Some((seen, there)) => Err(format!(
                "{here} {} from {there}: {}; spit opens one LUN per run, so every path must reach \
                 the same LUN",
                crate::paths::DIFFERENT_LUN,
                identity_change(&id, seen)
            )),
        }
    }
}

impl Fabric for IscsiFabric {
    type Path = Path;
    type Session = Session;

    fn label(&self, path: &Path) -> String {
        format!("{} {}", path.portal, path.target)
    }

    /// The path with its session's side ISID: the same qualifier with `ASIDE` set.
    fn aside(&self, path: &Path) -> Path {
        use super::login::{ASIDE, qualified, qualifier};
        Path {
            isid: path
                .isid
                .map(|isid| qualified(isid, qualifier(isid) | ASIDE)),
            ..path.clone()
        }
    }

    /// The IDs and serial every path is held to; the long T10 vendor ID is left out when there is another.
    fn identity(&self) -> Option<String> {
        let (id, _) = self.reached()?;
        let parts: Vec<&str> = id.split(' ').collect();
        let short = parts
            .iter()
            .any(|p| !p.starts_with("T10:") && !p.starts_with("serial:"));
        Some(
            parts
                .into_iter()
                .filter(|p| !(short && p.starts_with("T10:")))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    fn open(&self, path: &Path) -> Result<(Session, Geometry)> {
        let chap = self.chap.as_ref().map(ChapSecrets::chap);
        let mut session = login_with_fallback(path, &self.initiator, chap, "CRC32C,None")?;
        let inquiry = scsi::inquiry(&mut session).map_err(|e| missing(e, &mut session, path))?;
        // No LUN behind the number: qualifier 3, or 0 with no device type (1Fh), as some targets say it.
        if inquiry.qualifier == scsi::NOT_CONNECTED || inquiry.peripheral == 0x1f {
            return Err(no_such_lun(&mut session, path));
        }
        let designators =
            scsi::designators(&mut session).map_err(|e| missing(e, &mut session, path))?;
        let serial = match scsi::serial(&mut session) {
            Ok(serial) => serial,
            // No serial page (VPD 0x80) at all: the LUN is held to its IDs alone.
            Err(e) if e.contains("ILLEGAL REQUEST") => String::new(),
            // Any other failure is the path's, for now: read as no serial, it would look like a new LUN.
            Err(e) => return Err(missing(e, &mut session, path)),
        };
        self.same_lun(path, &designators, &serial)?;
        let (tier, alua) = access_tier(&mut session, &designators)?;
        session.access_tier = tier;
        let (last, block_len) =
            scsi::capacity(&mut session).map_err(|e| missing(e, &mut session, path))?;
        let facts = LunFacts {
            designators,
            last_lba: last,
            block_len,
            alua,
        };
        self.say_connected(&mut session, path, &facts);
        Ok((
            session,
            Geometry {
                block_len,
                // The engine addresses bytes in 64 bits; a LUN past 16 EiB is reported at the largest offset it can name.
                capacity_bytes: u64::try_from((u128::from(last) + 1) * u128::from(block_len))
                    .unwrap_or(u64::MAX),
            },
        ))
    }
}

/// A command's error, or why the LUN cannot be opened when it says LOGICAL UNIT NOT SUPPORTED (ASC 25/00).
fn missing(e: String, session: &mut Session, path: &Path) -> String {
    if e.contains("ASC 25/00") {
        no_such_lun(session, path)
    } else {
        e
    }
}

/// Why a path's LUN cannot be opened when the target has no such LUN, with the LUNs it has.
fn no_such_lun(session: &mut Session, path: &Path) -> String {
    // REPORT LUNS goes to LUN 0, which every target has; the session is not used again.
    let lun0 = Path {
        lun: 0,
        ..path.clone()
    };
    let saved = session.lun_field();
    session.set_lun(lun0.lun_field());
    let reported = scsi::report_luns(session);
    session.set_lun(saved);
    let has = match reported {
        Ok(luns) if !luns.is_empty() => {
            let luns: Vec<String> = luns.iter().map(u16::to_string).collect();
            format!("; it has LUN {}", luns.join(", "))
        }
        _ => String::new(),
    };
    format!(
        "{} {}: {} {}{has} (--lun picks one)",
        path.portal,
        path.target,
        crate::paths::LUN_GONE,
        path.lun
    )
}

/// What spit learned of the LUN on connecting, for the lines it prints.
struct LunFacts {
    designators: Vec<scsi::Designator>,
    last_lba: u64,
    block_len: u32,
    alua: String,
}

/// Whether a path reaching `seen` (the run's LUN, "NAA:… serial:…") differs from it in the serial alone,
/// with an ID that tells the LUN from every other (`lun_ids::strong`): one LUN, a serial per controller.
fn serial_per_path(path: &Path, designators: &[scsi::Designator], seen: &str) -> bool {
    let ids = lun_ids(designators);
    let seen_ids: Vec<&str> = seen
        .split(' ')
        .filter(|p| !p.starts_with("serial:"))
        .collect();
    let own: Vec<(u8, String)> = designators
        .iter()
        .filter(|d| d.association == 0)
        .map(|d| (d.kind, d.value.to_lowercase()))
        .collect();
    !ids.is_empty() && ids == seen_ids && super::lun_ids::strong(&path.target, path.lun, &own)
}

/// What differs between two LUN identities ("NAA:… T10:… serial:…"), in words: "serial 10000002, not
/// 10000001; T10 'FreeBSD iSCSI DISK 10000002', not 'FreeBSD iSCSI DISK 10000001' (the same NAA)".
fn identity_change(found: &str, expected: &str) -> String {
    let split = |s: &str| -> Vec<(String, String)> {
        s.split(' ')
            .filter_map(|t| t.split_once(':'))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let (now, was) = (split(found), split(expected));
    let mut kinds: Vec<&str> = Vec::new();
    for (k, _) in now.iter().chain(&was) {
        if !kinds.contains(&k.as_str()) {
            kinds.push(k);
        }
    }
    // Every value of a kind: a LUN can report two NAA IDs, and only one change.
    let values = |ids: &[(String, String)], kind: &str| {
        let mut v: Vec<String> = ids
            .iter()
            .filter(|(k, _)| k == kind)
            .map(|(_, v)| shown(kind, v))
            .collect();
        v.sort();
        v
    };
    let (mut changed, mut same) = (Vec::new(), Vec::new());
    for kind in kinds {
        let (a, b) = (values(&now, kind), values(&was, kind));
        let added = a
            .iter()
            .filter(|x| !b.contains(x))
            .cloned()
            .collect::<Vec<_>>();
        let gone = b
            .iter()
            .filter(|x| !a.contains(x))
            .cloned()
            .collect::<Vec<_>>();
        let (added, gone) = (added.join(", "), gone.join(", "));
        match (added.is_empty(), gone.is_empty()) {
            (true, true) => same.push(kind),
            (false, false) => changed.push(format!("{kind} {added}, not {gone}")),
            (false, true) if b.is_empty() => {
                changed.push(format!("{kind} {added}, where it had none"))
            }
            (false, true) => changed.push(format!("{kind} {added} as well")),
            (true, false) if a.is_empty() => {
                changed.push(format!("no {kind}, where it had {gone}"))
            }
            (true, false) => changed.push(format!("no {kind} {gone} now")),
        }
    }
    let mut said = changed.join("; ");
    if !same.is_empty() {
        said.push_str(&format!(" (the same {})", same.join(", ")));
    }
    said
}

/// A T10 vendor ID is hex of ASCII text: shown as the text when it is printable.
fn shown(kind: &str, value: &str) -> String {
    if kind == "T10" && value.len().is_multiple_of(2) {
        let bytes: Option<Vec<u8>> = (0..value.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&value[i..i + 2], 16).ok())
            .collect();
        if let Some(text) = bytes.and_then(|b| String::from_utf8(b).ok())
            && text.chars().all(|c| c == ' ' || c.is_ascii_graphic())
        {
            return format!(
                "'{}'",
                text.split_whitespace().collect::<Vec<_>>().join(" ")
            );
        }
    }
    value.to_string()
}

fn lun_ids(designators: &[scsi::Designator]) -> Vec<String> {
    let mut ids: Vec<String> = designators
        .iter()
        .filter(|d| d.association == 0)
        .map(|d| format!("{}:{}", super::report::designator_kind(d.kind), d.value))
        .collect();
    ids.sort();
    ids
}

/// The lane tier of a portal, from the ALUA state of the port group it is in: optimized when the group is
/// active/optimized, non-optimized when it is active/non-optimized or LBA-dependent, and standby otherwise
/// (standby, unavailable, transitioning, offline). A target that does not report ALUA, or a portal in no
/// group, counts as optimized. Also the state in words, for the path's line.
fn access_tier(
    session: &mut Session,
    designators: &[scsi::Designator],
) -> Result<(Option<u8>, String)> {
    if scsi::inquiry(session)?.tpgs == 0 {
        return Ok((None, scsi::NO_ALUA.into()));
    }
    let Ok(groups) = scsi::port_groups(session) else {
        return Ok((None, "not reported".into()));
    };
    let own = designators
        .iter()
        .find(|d| d.kind == 4 && d.association == 1)
        .and_then(|d| u16::from_str_radix(&d.value, 16).ok());
    let Some(group) = own.and_then(|port| groups.iter().find(|g| g.ports.contains(&port))) else {
        return Ok((None, "this port is in no group".into()));
    };
    let tier = match group.state {
        0x0 => lanes::TIER_OPTIMIZED,
        0x1 | 0x4 => lanes::TIER_NON_OPTIMIZED,
        _ => lanes::TIER_STANDBY,
    };
    Ok((
        Some(tier),
        format!("{} (group {})", scsi::state_name(group.state), group.id),
    ))
}

impl Transport for Session {
    fn tier(&self) -> Option<u8> {
        self.access_tier
    }

    fn can_submit(&self) -> bool {
        Session::can_submit(self)
    }

    fn inflight(&self) -> usize {
        Session::inflight(self)
    }

    fn check(&self, io: Io) -> Result<()> {
        u32::try_from(io.lba).map_err(|_| "LBA beyond READ(10) range".to_string())?;
        u16::try_from(io.blocks).map_err(|_| "transfer beyond READ(10) range".to_string())?;
        Ok(())
    }

    unsafe fn submit(&mut self, tag: usize, io: Io, buf: *mut u8, len: usize) -> Result<()> {
        let cdb = scsi::block_cdb(
            if io.write { 0x2a } else { 0x28 },
            io.lba as u32,
            io.blocks as u16,
        );
        // SAFETY: the caller keeps `buf` valid until `poll` returns this tag.
        unsafe { Session::submit(self, &cdb, tag, buf, len, io.write) }
    }

    fn poll(&mut self) -> Result<Done> {
        Session::poll(self)
    }

    fn poll_within(&mut self, wait: std::time::Duration) -> Result<Done> {
        Session::poll_within(self, wait)
    }

    fn socket(&self) -> Option<crate::paths::wait::Socket> {
        Session::socket(self)
    }

    fn step(&mut self) -> Result<Option<Done>> {
        Session::step(self)
    }

    fn failure(&self, io: Io, done: &Done) -> String {
        let op = format!(
            "{} of {} block{} at LBA {}",
            if io.write { "WRITE(10)" } else { "READ(10)" },
            io.blocks,
            if io.blocks == 1 { "" } else { "s" },
            io.lba
        );
        scsi::check_status(&op, done.status, &done.sense[..done.sense_len]).unwrap_err()
    }

    fn unavailable(&self, done: &Done) -> String {
        format!("ASC {:02x}/{:02x}", done.sense[12], done.sense[13])
    }

    fn changed(&self, done: &Done) -> bool {
        let (key, _, _) = super::cases::sense(&done.sense[..done.sense_len]);
        done.status == super::ops::CHECK_CONDITION && key == scsi::UNIT_ATTENTION
    }

    fn flush(&mut self) -> Result<Flushed> {
        let out = self.command(&[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0], 0, None)?;
        let (key, asc, _) = super::cases::sense(&out.sense);
        let check = out.status == super::ops::CHECK_CONDITION;
        Ok(match scsi::check("SYNCHRONIZE CACHE(10)", &out) {
            Ok(()) => Flushed::Stored,
            // ILLEGAL REQUEST, INVALID COMMAND OPERATION CODE: no SYNCHRONIZE CACHE here.
            Err(_) if check && key == 0x5 && asc == 0x20 => Flushed::Unsupported,
            // NOT READY (a standby port), UNIT ATTENTION, or a status that is not an answer about the
            // data (BUSY, RESERVATION CONFLICT, TASK SET FULL): not now, not here.
            Err(e) if !check || key == 0x2 || key == scsi::UNIT_ATTENTION => Flushed::NotNow(e),
            Err(e) => Flushed::Failed(e),
        })
    }

    fn gone(&self, done: &Done) -> bool {
        let (_, asc, _) = super::cases::sense(&done.sense[..done.sense_len]);
        // LOGICAL UNIT NOT SUPPORTED, MEDIUM NOT PRESENT.
        done.status == super::ops::CHECK_CONDITION && matches!(asc, 0x25 | 0x3a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_identity_is_said_in_words() {
        let t10 = |n: char| {
            format!("FreeBSD iSCSI DISK      1000000{n}")
                .bytes()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let was = format!("NAA:30000000bb49ac1e T10:{} serial:10000001", t10('1'));
        let now = format!("NAA:30000000bb49ac1e T10:{} serial:10000002", t10('2'));
        assert_eq!(
            identity_change(&now, &was),
            "T10 'FreeBSD iSCSI DISK 10000002', not 'FreeBSD iSCSI DISK 10000001'; serial 10000002, \
             not 10000001 (the same NAA)"
        );
        assert_eq!(
            identity_change("NAA:1", "NAA:2 serial:9"),
            "NAA 1, not 2; no serial, where it had 9"
        );
        assert_eq!(
            identity_change("NAA:a NAA:c serial:9", "NAA:a NAA:b serial:9"),
            "NAA c, not b (the same serial)"
        );
    }

    fn lun(value: &str) -> Vec<scsi::Designator> {
        vec![
            scsi::Designator {
                kind: 3,
                association: 0,
                value: value.into(),
            },
            // The target device and port designators differ between names and portals of one LUN.
            scsi::Designator {
                kind: 8,
                association: 2,
                value: format!("other-{value}"),
            },
        ]
    }

    #[test]
    fn every_path_must_reach_the_lun_the_first_path_reached() {
        let fabric = IscsiFabric::new("iqn.i", None);
        let path = |portal: &str, target: &str, lun: u16| Path {
            portal: portal.into(),
            target: target.into(),
            lun,
            isid: None,
        };
        assert!(
            fabric
                .same_lun(&path("h1", "iqn.a", 0), &lun("6001"), "S1")
                .is_ok()
        );
        // Another portal and another target name, same LUN: accepted.
        assert!(
            fabric
                .same_lun(&path("h2", "iqn.b", 0), &lun("6001"), "S1")
                .is_ok()
        );
        // A LUN that reports neither designator nor serial is left to the geometry check.
        assert!(fabric.same_lun(&path("h3", "iqn.a", 0), &[], "").is_ok());
        let e = fabric
            .same_lun(&path("h1", "iqn.a", 1), &lun("6002"), "S2")
            .unwrap_err();
        assert!(
            e.contains("h1/iqn.a/1 reaches a different LUN from h1/iqn.a/0"),
            "{e}"
        );
        assert!(e.contains("NAA 6002, not 6001; serial S2, not S1"), "{e}");
        // One ID but another serial: not the same LUN.
        let e = fabric
            .same_lun(&path("h4", "iqn.a", 0), &lun("6001"), "S9")
            .unwrap_err();
        assert!(
            e.contains(crate::paths::DIFFERENT_LUN)
                && e.contains("serial S9, not S1 (the same NAA)"),
            "{e}"
        );
        // A random NAA, and a serial per controller: one LUN, said, through another path.
        let random = "6001405a3c1f9e2b7d4c8e6f1a2b3c4d";
        let fabric = IscsiFabric::new("iqn.i", None);
        assert!(
            fabric
                .same_lun(&path("h1", "iqn.a", 0), &lun(random), "A")
                .is_ok()
        );
        assert!(
            fabric
                .same_lun(&path("h2", "iqn.a", 0), &lun(random), "B")
                .is_ok()
        );
        // The same path back with another serial: a change, not a controller.
        let e = fabric
            .same_lun(&path("h1", "iqn.a", 0), &lun(random), "C")
            .unwrap_err();
        assert!(e.contains("from the one the run opened there"), "{e}");
        // istgt's NAA, made from the name: the serial is all that tells two servers apart.
        let fabric = IscsiFabric::new("iqn.i", None);
        let t = "iqn.2026-10.com.example:lun";
        assert!(
            fabric
                .same_lun(&path("h1", t, 0), &lun("30000000bb49ac1e"), "10000001")
                .is_ok()
        );
        assert!(
            fabric
                .same_lun(&path("h2", t, 0), &lun("30000000bb49ac1e"), "10000002")
                .unwrap_err()
                .contains("serial 10000002, not 10000001 (the same NAA)")
        );
    }
}
