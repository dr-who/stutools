//! What `spit --iscsi HOST` prints: the targets SendTargets reports, then for each target and address
//! spit logs in and prints a row of the LUN's details (size, block length, vendor, product, revision,
//! serial, ALUA state, authentication and digest), or why the login was refused and what to do about
//! it, and the command to run a workload on the first target that answered.

use super::credentials::chap_from_config;
use super::identity::{Collected, collect_luns};
use super::path::Path;
use super::scsi::{self};
use crate::columns::print_columns;
use crate::{Result, cli::Config};

/// Prints the table and the verdict. Returns an error when the paths are not one LUN.
/// `--iscsi HOST` with no IQN: lists the targets the portal reports with SendTargets, then logs in to each
/// at every address it gives and prints a row of what its LUN reports: size, block size, vendor,
/// product, revision, serial, ALUA state, authentication and digest. A target that refuses the login
/// says why. CHAP targets are logged in to with `--chap-user` and `--chap-secret-file` when given.
pub fn discover(config: &Config) -> Result<()> {
    let initiator = config.iscsi_initiator.as_deref().unwrap_or_default();
    let secret = chap_from_config(config)?;
    let chap = secret.as_ref().map(|(u, s)| (u.as_str(), s.as_slice()));
    let mut rows = vec![DISCOVERY_COLUMNS.map(String::from).to_vec()];
    let mut first = None;
    let mut tally = Tally::default();
    for host in &config.iscsi {
        let targets = super::send_targets::discover_targets(host, initiator)?;
        if targets.is_empty() {
            tally.empty_portals.push(host.clone());
        }
        tally.targets += targets.len();
        for target in targets {
            for address in &target.addresses {
                let path = Path {
                    portal: address.clone(),
                    target: target.target.clone(),
                    lun: 0,
                };
                let blank = |lun: &str, note: String| {
                    let mut row = vec![target.target.clone(), address.clone(), lun.to_string()];
                    row.extend(std::iter::repeat_n(
                        "-".to_string(),
                        DISCOVERY_COLUMNS.len() - 4,
                    ));
                    row.push(note);
                    row
                };
                match collect_luns(&path, initiator, chap) {
                    Ok((login, luns)) => {
                        tally.answered += 1;
                        if login.chap_algorithm.is_none() {
                            tally.open += 1;
                        }
                        for (lun, c) in luns {
                            match c {
                                Ok(c) => {
                                    first.get_or_insert_with(|| {
                                        (target.target.clone(), address.clone(), lun)
                                    });
                                    if !tally.luns.contains(&(target.target.clone(), lun)) {
                                        tally.luns.push((target.target.clone(), lun));
                                    }
                                    rows.push(discovery_row(
                                        &Path {
                                            lun,
                                            ..path.clone()
                                        },
                                        &c,
                                    ));
                                }
                                Err(e) => rows.push(blank(&lun.to_string(), refusal(&e))),
                            }
                        }
                    }
                    Err(e) => {
                        tally.refused += 1;
                        rows.push(blank("-", refusal(&e)));
                    }
                }
            }
        }
    }
    print_columns(&rows);
    let (summary, notes) = tally.footer(initiator);
    crate::columns::print_footer(&summary, &notes);
    if tally.open > 0 {
        super::credentials::warn_no_authentication(&format!(
            "{} of {} logins (AUTH none above)",
            tally.open, tally.answered
        ));
    }
    if let Some((target, portal, lun)) = first {
        let lun = if lun == 0 {
            String::new()
        } else {
            format!(" --lun {lun}")
        };
        println!(
            "# run a workload: spit --target {target} --portal {portal}{lun} -c rs0k4q32j4 -t 5"
        );
    }
    Ok(())
}

/// What the discovery found, for the line under the table.
#[derive(Default)]
struct Tally {
    targets: usize,
    /// Logins: one per target at each address it gives, each to LUN 0.
    answered: usize,
    refused: usize,
    /// The LUNs that answered, by target.
    luns: Vec<(String, u16)>,
    /// Logins that needed no authentication.
    open: usize,
    /// Portals that answered SendTargets with no target.
    empty_portals: Vec<String>,
}

impl Tally {
    /// The counts, and a note for each portal that reported no target, saying why that can be.
    fn footer(&self, initiator: &str) -> (String, Vec<String>) {
        use crate::columns::count;
        let paths = self.answered + self.refused;
        let summary = if self.targets == 0 {
            "0 targets, 0 LUNs".to_string()
        } else {
            format!(
                "{}, {}, {}: {} answered, {} refused",
                count(self.targets, "target", "targets"),
                count(self.luns.len(), "LUN", "LUNs"),
                count(paths, "path", "paths"),
                self.answered,
                self.refused
            )
        };
        let notes = self
            .empty_portals
            .iter()
            .map(|portal| {
                format!(
                    "{portal} reported no targets to {initiator}: it has none, or none admits this \
                     initiator (--initiator-iqn gives another name)"
                )
            })
            .collect();
        (summary, notes)
    }
}

pub(super) const DISCOVERY_COLUMNS: [&str; 14] = [
    "TARGET", "ADDRESS", "LUN", "SIZE", "BLOCK", "VENDOR", "MODEL", "REV", "SERIAL", "ID", "ALUA",
    "AUTH", "DIGEST", "NOTE",
];

/// The LUN's identifier for the table: its NAA name, else EUI-64, else SCSI name, else T10 vendor ID.
fn lun_id(c: &Collected) -> String {
    let own: Vec<_> = c
        .designators
        .iter()
        .filter(|d| d.association == 0)
        .collect();
    for (kind, prefix) in [(3, "naa."), (2, "eui."), (8, ""), (1, "t10.")] {
        if let Some(d) = own.iter().find(|d| d.kind == kind) {
            return format!("{prefix}{}", d.value.to_lowercase());
        }
    }
    "-".into()
}

/// One row of the discovery table for a target spit logged in to.
pub(super) fn discovery_row(path: &Path, c: &Collected) -> Vec<String> {
    let alua = c
        .own_port
        .and_then(|port| c.groups.iter().find(|g| g.ports.contains(&port)))
        .map(|g| format!("{} (group {})", scsi::state_name(g.state), g.id))
        .unwrap_or_else(|| "-".into());
    vec![
        path.target.clone(),
        path.portal.clone(),
        path.lun.to_string(),
        crate::columns::human_bytes_u128((u128::from(c.last_lba) + 1) * u128::from(c.block_len)),
        c.block_len.to_string(),
        c.inquiry.vendor.clone(),
        c.inquiry.product.clone(),
        c.inquiry.revision.clone(),
        c.serial.clone(),
        lun_id(c),
        alua,
        if c.login.chap_algorithm.is_some() {
            "CHAP"
        } else {
            "none"
        }
        .into(),
        if c.login.header_digest {
            "CRC32C"
        } else {
            "none"
        }
        .into(),
        String::new(),
    ]
}

/// Why a login was refused, in a few words, with what to do about it.
pub(super) fn refusal(error: &str) -> String {
    if error.contains(super::credentials::CHAP_REFUSED) {
        "CHAP refused: check --chap-user and the secret file".into()
    } else if error.contains("authentication failure") {
        "needs CHAP: --chap-user, --chap-secret-file".into()
    } else if error.contains("authorization failure") {
        "refused: initiator not in the target's ACL".into()
    } else {
        error
            .trim_start_matches("*error* ")
            .chars()
            .take(60)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_listing_says_so_and_why() {
        let tally = Tally {
            empty_portals: vec!["10.0.0.9".into()],
            ..Tally::default()
        };
        let (summary, notes) = tally.footer("iqn.2026-11.spit:host");
        assert_eq!(summary, "0 targets, 0 LUNs");
        assert_eq!(notes.len(), 1);
        assert!(notes[0].starts_with("10.0.0.9 reported no targets to iqn.2026-11.spit:host"));
        assert!(notes[0].contains("--initiator-iqn"));
    }

    #[test]
    fn a_listing_counts_targets_and_paths() {
        let tally = Tally {
            targets: 2,
            answered: 9,
            refused: 1,
            ..Tally::default()
        };
        let (summary, notes) = tally.footer("iqn.x");
        assert_eq!(
            summary,
            "2 targets, 0 LUNs, 10 paths: 9 answered, 1 refused"
        );
        assert!(notes.is_empty());
        let one = Tally {
            targets: 1,
            answered: 1,
            ..Tally::default()
        };
        assert_eq!(
            one.footer("iqn.x").0,
            "1 target, 0 LUNs, 1 path: 1 answered, 0 refused"
        );
    }

    #[test]
    fn refusals_say_what_to_do() {
        assert!(
            refusal("login refused: status class 2 detail 1 (authentication failure)")
                .contains("--chap-user")
        );
        assert!(
            refusal("login refused: status class 2 detail 2 (authorization failure)")
                .contains("ACL")
        );
    }
}
