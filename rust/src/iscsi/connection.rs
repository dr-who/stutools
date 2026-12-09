//! iSCSI as a path transport for the shared multi-path pool: `IscsiFabric` logs in to a portal and reads
//! the LUN's geometry, and a session sends each request as one READ(10) or WRITE(10).

use super::credentials::login_with_fallback;
use super::path::Path;
use super::scsi;
use super::session::Session;
use crate::Result;
use crate::paths::lanes;
use crate::paths::{Done, Fabric, Geometry, Io, Transport};
use std::sync::Mutex;

/// How the pool opens an iSCSI path: the initiator name, and CHAP where a target asks for it.
pub struct IscsiFabric {
    initiator: String,
    chap: Option<(String, Vec<u8>)>,
    /// The LUN the first path reached (its VPD 0x83 logical unit designators) and that path's label.
    first_lun: Mutex<Option<(String, String)>>,
}

impl IscsiFabric {
    pub fn new(initiator: &str, chap: Option<(&str, &[u8])>) -> Self {
        Self {
            initiator: initiator.to_string(),
            chap: chap.map(|(u, s)| (u.to_string(), s.to_vec())),
            first_lun: Mutex::new(None),
        }
    }

    /// spit opens one LUN per run, so every path, however it is named (another portal, another target name,
    /// another LUN number), must reach the LUN the first path reached: the same VPD 0x83 designators for
    /// the logical unit (SPC-3 7.6.3). A LUN that reports none is held to the same geometry in the pool only.
    fn same_lun(&self, path: &Path, designators: &[scsi::Designator]) -> Result<()> {
        let mut ids: Vec<String> = designators
            .iter()
            .filter(|d| d.association == 0)
            .map(|d| format!("{}:{}", super::report::designator_kind(d.kind), d.value))
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        ids.sort();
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
            Some((seen, there)) => Err(format!(
                "{here} reaches a different LUN from {there} (VPD 0x83 {id}, not {seen}); \
                 spit opens one LUN per run, so every path must reach the same LUN"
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

    fn open(&self, path: &Path) -> Result<(Session, Geometry)> {
        let chap = self.chap.as_ref().map(|(u, s)| (u.as_str(), s.as_slice()));
        let mut session = login_with_fallback(path, &self.initiator, chap, "CRC32C,None")?;
        let designators = scsi::designators(&mut session)?;
        self.same_lun(path, &designators)?;
        session.access_tier = access_tier(&mut session, &designators)?;
        let (last, block_len) = scsi::capacity(&mut session)?;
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

/// The lane tier of a portal, from the ALUA state of the port group it is in: optimized when the group is
/// active/optimized, non-optimized when it is active/non-optimized or LBA-dependent, and standby otherwise
/// (standby, unavailable, transitioning, offline). A target that does not report ALUA, or a portal in no
/// group, counts as optimized.
fn access_tier(session: &mut Session, designators: &[scsi::Designator]) -> Result<Option<u8>> {
    let Ok(groups) = scsi::port_groups(session) else {
        return Ok(None);
    };
    let own = designators
        .iter()
        .find(|d| d.kind == 4 && d.association == 1)
        .and_then(|d| u16::from_str_radix(&d.value, 16).ok());
    let Some(group) = own.and_then(|port| groups.iter().find(|g| g.ports.contains(&port))) else {
        return Ok(None);
    };
    Ok(Some(match group.state {
        0x0 => lanes::TIER_OPTIMIZED,
        0x1 | 0x4 => lanes::TIER_NON_OPTIMIZED,
        _ => lanes::TIER_STANDBY,
    }))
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
        let op = if io.write { "WRITE(10)" } else { "READ(10)" };
        scsi::check_status(op, done.status, &done.sense[..done.sense_len]).unwrap_err()
    }

    fn unavailable(&self, done: &Done) -> String {
        format!("ASC {:02x}/{:02x}", done.sense[12], done.sense[13])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        };
        assert!(
            fabric
                .same_lun(&path("h1", "iqn.a", 0), &lun("6001"))
                .is_ok()
        );
        // Another portal and another target name, same LUN: accepted.
        assert!(
            fabric
                .same_lun(&path("h2", "iqn.b", 0), &lun("6001"))
                .is_ok()
        );
        // A LUN that reports no logical unit designator is left to the geometry check.
        assert!(fabric.same_lun(&path("h3", "iqn.a", 0), &[]).is_ok());
        let e = fabric
            .same_lun(&path("h1", "iqn.a", 1), &lun("6002"))
            .unwrap_err();
        assert!(
            e.contains("h1/iqn.a/1 reaches a different LUN from h1/iqn.a/0"),
            "{e}"
        );
        assert!(e.contains("NAA:6002") && e.contains("NAA:6001"), "{e}");
    }
}
