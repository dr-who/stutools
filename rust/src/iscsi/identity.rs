//! What identifies the LUN behind one path, read after login: standard INQUIRY, VPD 80h and 83h, READ
//! CAPACITY (16), the answering port and REPORT TARGET PORT GROUPS (`collect`). Whether two paths agree is
//! judged on the identity table's rows (`report::identity_differences`).

use super::credentials::{Chap, login_with_fallback};
use super::login::Negotiated;
use super::path::Path;
use super::scsi::{self, Designator, Inquiry, PortGroup};
use super::session::Session;
use crate::Result;

/// Everything read from one path after a successful login.
#[derive(Debug, Clone)]
pub struct Collected {
    pub login: Negotiated,
    pub inquiry: Inquiry,
    pub serial: String,
    pub designators: Vec<Designator>,
    pub last_lba: u64,
    pub block_len: u32,
    pub groups: Vec<PortGroup>,
    /// The relative target port that answered this path, from its identifier in VPD 0x83.
    pub own_port: Option<u16>,
    /// What the LUN holds at the sampled blocks, read by `collect_luns`; None when it could not read.
    pub sampled: Option<Sampled>,
}

/// What a LUN holds at seven blocks spread over it (`SAMPLES`): a CRC32C of each 4 KiB read, and whether
/// any read held more than one byte value, so LUNs that read alike only by being blank are not one volume.
#[derive(Debug, Clone, PartialEq)]
pub struct Sampled {
    pub crcs: Vec<u32>,
    pub varied: bool,
}

pub fn collect(path: &Path, initiator: &str, chap: Option<Chap<'_>>) -> Result<Collected> {
    let mut session =
        login_with_fallback(path, initiator, chap, super::connection::digest_offer())?;
    let negotiated = session.negotiated.clone();
    let collected = gather(&mut session, negotiated)?;
    session.logout()?;
    Ok(collected)
}

/// What `collect_luns` read: the login, and each LUN with its identity or why it could not be read.
pub type TargetLuns = (Negotiated, Vec<(u16, Result<Collected>)>);

/// Logs in to `path`'s target once and collects every LUN it reports (REPORT LUNS), in its order, each
/// with its own result. A target that cannot report its LUNs is collected at `path`'s LUN alone.
pub fn collect_luns(path: &Path, initiator: &str, chap: Option<Chap<'_>>) -> Result<TargetLuns> {
    let mut session =
        login_with_fallback(path, initiator, chap, super::connection::digest_offer())?;
    let negotiated = session.negotiated.clone();
    let luns = scsi::report_luns(&mut session)
        .ok()
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| vec![path.lun]);
    let mut out = Vec::with_capacity(luns.len());
    for lun in luns {
        session = session.for_lun(&Path {
            lun,
            ..path.clone()
        });
        let mut collected = gather(&mut session, negotiated.clone());
        if let Ok(c) = collected.as_mut() {
            c.sampled = sample(&mut session, c.last_lba, c.block_len);
        }
        out.push((lun, collected));
    }
    let _ = session.logout();
    Ok((negotiated, out))
}

/// Reads the sampled blocks of the LUN `session` addresses. None when a read fails (a standby path, a
/// reservation): the listing compares only what it could read.
fn sample(session: &mut Session, last_lba: u64, block_len: u32) -> Option<Sampled> {
    let block = u64::from(block_len.max(1));
    let blocks = last_lba.saturating_add(1);
    let per = (4096 / block).clamp(1, blocks.max(1));
    let mut lbas: Vec<u64> = crate::paths::pool::SAMPLES
        .iter()
        .map(|&(n, d)| (u128::from(blocks - per) * u128::from(n) / u128::from(d)) as u64)
        .collect();
    lbas.dedup();
    let mut crcs = Vec::with_capacity(lbas.len());
    let mut varied = false;
    for lba in lbas {
        let data = scsi::read(session, lba, per as u32, (per * block) as u32).ok()?;
        varied |= data.iter().any(|&b| b != data[0]);
        crcs.push(super::crc32c::crc32c(&data));
    }
    Some(Sampled { crcs, varied })
}

/// Reads the identity of the LUN `session` addresses.
fn gather(session: &mut Session, negotiated: Negotiated) -> Result<Collected> {
    let inquiry = scsi::inquiry(session)?;
    let serial = scsi::serial(session)?;
    let designators = scsi::designators(session)?;
    let (last_lba, block_len) = scsi::capacity(session)?;
    let groups = if inquiry.tpgs == 0 {
        Vec::new()
    } else {
        scsi::port_groups(session)?
    };
    let own_port = designators
        .iter()
        .find(|d| d.kind == 4 && d.association == 1)
        .and_then(|d| u16::from_str_radix(&d.value, 16).ok());
    Ok(Collected {
        login: negotiated,
        inquiry,
        serial,
        designators,
        last_lba,
        block_len,
        groups,
        own_port,
        sampled: None,
    })
}
