//! What identifies the LUN behind one path, read after login: standard INQUIRY, VPD 80h and 83h, READ
//! CAPACITY (16), the answering port and REPORT TARGET PORT GROUPS (`collect`). Whether two paths agree is
//! judged on the identity table's rows (`report::identity_differences`).

use super::credentials::login_with_fallback;
use super::login::Negotiated;
use super::path::Path;
use super::scsi::{self, Designator, Inquiry, PortGroup};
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
}

pub fn collect(path: &Path, initiator: &str, chap: Option<(&str, &[u8])>) -> Result<Collected> {
    let mut session = login_with_fallback(path, initiator, chap, "CRC32C,None")?;
    let negotiated = session.negotiated.clone();
    let collected = gather(&mut session, negotiated)?;
    session.logout()?;
    Ok(collected)
}

/// What `collect_luns` read: the login, and each LUN with its identity or why it could not be read.
pub type TargetLuns = (Negotiated, Vec<(u16, Result<Collected>)>);

/// Logs in to `path`'s target once and collects every LUN it reports (REPORT LUNS), in its order, each
/// with its own result. A target that cannot report its LUNs is collected at `path`'s LUN alone.
pub fn collect_luns(
    path: &Path,
    initiator: &str,
    chap: Option<(&str, &[u8])>,
) -> Result<TargetLuns> {
    let mut session = login_with_fallback(path, initiator, chap, "CRC32C,None")?;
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
        out.push((lun, gather(&mut session, negotiated.clone())));
    }
    let _ = session.logout();
    Ok((negotiated, out))
}

/// Reads the identity of the LUN `session` addresses.
fn gather(session: &mut super::session::Session, negotiated: Negotiated) -> Result<Collected> {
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
    })
}
