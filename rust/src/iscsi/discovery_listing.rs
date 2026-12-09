//! What `spit --iscsi HOST` prints: every target the portals report (SendTargets), and for each LUN of each
//! target one row, as a host's multipath sees it: how many of the target's addresses reach it, its size,
//! block length, vendor, model, revision, authentication, digest, ALUA state, ID and serial. A target that
//! refuses the login says why. Different LUNs with one ID, or paths of one LUN that disagree, fail the listing.

use super::credentials::chap_from_config;
use super::identity::{Collected, collect_luns};
use super::path::Path;
use super::scsi::{self};
use crate::columns::print_columns;
use crate::{Result, cli::Config};

/// One LUN of a target, and what each address that reached it read.
struct Lun {
    lun: u16,
    paths: Vec<(String, Result<Collected>)>,
}

/// `--iscsi HOST [--iscsi HOST2 ...]` with no IQN: lists every target the portals report, merged, then logs
/// in to each at every address and prints a row per LUN.
pub fn discover(config: &Config) -> Result<()> {
    let initiator = config.iscsi_initiator.as_deref().unwrap_or_default();
    let secret = chap_from_config(config)?;
    let chap = secret.as_ref().map(|c| c.chap());
    let mut tally = Tally::default();
    // Every target any portal reports, with every address any of them gives, once.
    let mut targets: Vec<(String, Vec<String>)> = Vec::new();
    for host in &config.iscsi {
        let found = super::send_targets::discover_targets(host, initiator, chap)?;
        if found.is_empty() {
            tally.empty_portals.push(host.clone());
        }
        for t in found {
            match targets.iter_mut().find(|(name, _)| *name == t.target) {
                Some((_, addresses)) => {
                    for a in t.addresses {
                        if !addresses.contains(&a) {
                            addresses.push(a);
                        }
                    }
                }
                None => targets.push((t.target, t.addresses)),
            }
        }
    }
    tally.targets = targets.len();
    let mut rows = vec![DISCOVERY_COLUMNS.map(String::from).to_vec()];
    let mut seen: Vec<Seen> = Vec::new();
    let mut differ: Vec<String> = Vec::new();
    // What each multipath model in the table means, once each.
    let mut explained: Vec<String> = Vec::new();
    let mut first = None;
    for (target, addresses) in &targets {
        let mut luns: Vec<Lun> = Vec::new();
        let mut refused: Vec<String> = Vec::new();
        for address in addresses {
            let path = Path {
                portal: address.clone(),
                target: target.clone(),
                lun: 0,
            };
            match collect_luns(&path, initiator, chap) {
                Ok((login, found)) => {
                    tally.answered += 1;
                    if login.chap_algorithm.is_none() {
                        tally.open += 1;
                    }
                    for (lun, c) in found {
                        match luns.iter_mut().find(|l| l.lun == lun) {
                            Some(l) => l.paths.push((address.clone(), c)),
                            None => luns.push(Lun {
                                lun,
                                paths: vec![(address.clone(), c)],
                            }),
                        }
                    }
                }
                Err(e) => {
                    tally.refused += 1;
                    refused.push(refusal(&e));
                }
            }
        }
        let refused_note = (!refused.is_empty()).then(|| {
            format!(
                "{} of {} refused: {}",
                refused.len(),
                addresses.len(),
                refused[0]
            )
        });
        if luns.is_empty() {
            let mut row = vec![target.clone(), "-".into()];
            row.extend(std::iter::repeat_n(
                "-".to_string(),
                DISCOVERY_COLUMNS.len() - 3,
            ));
            row.push(refused_note.unwrap_or_else(|| "no LUNs".into()));
            rows.push(row);
            continue;
        }
        for lun in &luns {
            let good: Vec<(&String, &Collected)> = lun
                .paths
                .iter()
                .filter_map(|(a, c)| c.as_ref().ok().map(|c| (a, c)))
                .collect();
            let Some(&(first_address, c)) = good.first() else {
                let mut row = vec![target.clone(), lun.lun.to_string()];
                row.extend(std::iter::repeat_n(
                    "-".to_string(),
                    DISCOVERY_COLUMNS.len() - 3,
                ));
                let e = lun.paths.iter().find_map(|(_, c)| c.as_ref().err());
                row.push(e.map_or_else(String::new, |e| refusal(e)));
                rows.push(row);
                continue;
            };
            let reached: Vec<&str> = good.iter().map(|(a, _)| a.as_str()).collect();
            first.get_or_insert_with(|| (target.clone(), reached.join(","), lun.lun));
            tally.luns += 1;
            let mut note = refused_note.clone().unwrap_or_default();
            let mismatched: Vec<String> = good
                .iter()
                .filter(|(_, other)| identity(other) != identity(c))
                .map(|(a, other)| format!("{a} {} {}", lun_id(other), other.serial))
                .collect();
            if !mismatched.is_empty() {
                note = "PATHS DIFFER".into();
                differ.push(format!(
                    "{target} LUN {}: {first_address} {} {}, but {}",
                    lun.lun,
                    lun_id(c),
                    c.serial,
                    mismatched.join(", ")
                ));
            }
            seen.push(Seen {
                target: target.clone(),
                lun: lun.lun,
                id: lun_id(c),
                serial: c.serial.clone(),
                bytes: (u128::from(c.last_lba) + 1) * u128::from(c.block_len),
                block: c.block_len,
                rows: vec![rows.len()],
            });
            let multipath = Multipath::of(&good.iter().map(|(_, c)| *c).collect::<Vec<_>>());
            for (group, state) in &multipath.unreached {
                if !note.is_empty() {
                    note.push_str("; ");
                }
                note.push_str(&format!(
                    "no path to its {} group {group}",
                    short_state(*state)
                ));
            }
            for line in multipath.explained() {
                if !explained.contains(&line) {
                    explained.push(line);
                }
            }
            let states = |f: &dyn Fn(&Collected) -> String| {
                summary(good.iter().map(|(_, c)| f(c)).collect())
            };
            rows.push(vec![
                target.clone(),
                lun.lun.to_string(),
                crate::columns::human_bytes_u128(
                    (u128::from(c.last_lba) + 1) * u128::from(c.block_len),
                ),
                c.block_len.to_string(),
                c.inquiry.vendor.clone(),
                c.inquiry.product.clone(),
                c.inquiry.revision.clone(),
                format!("{}/{}", good.len(), addresses.len()),
                states(&|c| {
                    match (&c.login.chap_algorithm, &c.login.target_chap_name) {
                        (Some(_), Some(_)) => "mutual CHAP",
                        (Some(_), None) => "CHAP",
                        (None, _) => "none",
                    }
                    .into()
                }),
                states(&|c| {
                    if c.login.header_digest {
                        "CRC32C"
                    } else {
                        "none"
                    }
                    .into()
                }),
                multipath.to_string(),
                lun_id(c),
                c.serial.clone(),
                note,
            ]);
        }
    }
    let duplicates = duplicate_ids(&seen);
    for group in &duplicates {
        for &k in group {
            for &row in &seen[k].rows {
                if let Some(note) = rows[row].last_mut() {
                    *note = "DUPLICATE ID".into();
                }
            }
        }
    }
    print_columns(&rows);
    let (summary, mut notes) = tally.footer(initiator);
    notes.extend(explained);
    crate::columns::print_footer(&summary, &notes);
    if tally.open > 0 {
        super::credentials::warn_no_authentication(&format!(
            "{} of {} logins (AUTH none above)",
            tally.open, tally.answered
        ));
    }
    if let Some((target, portals, lun)) = first {
        let lun = if lun == 0 {
            String::new()
        } else {
            format!(" --lun {lun}")
        };
        println!(
            "# run a workload: spit --target {target} --portal {portals}{lun} -c rs0k4q32j4 -t 5"
        );
    }
    let mut problems = Vec::new();
    if !differ.is_empty() {
        problems.push(format!(
            "the paths of a LUN do not reach one LUN (ID, serial): {}",
            differ.join("; ")
        ));
    }
    if !duplicates.is_empty() {
        let each: Vec<String> = duplicates
            .iter()
            .map(|g| {
                let luns: Vec<String> = g
                    .iter()
                    .map(|&k| format!("{} LUN {}", seen[k].target, seen[k].lun))
                    .collect();
                format!("{} is reported by {}", seen[g[0]].id, luns.join(", "))
            })
            .collect();
        problems.push(format!(
            "different LUNs report the same ID (VPD 0x83): {}",
            each.join("; ")
        ));
    }
    if !problems.is_empty() {
        return Err(format!(
            "{}. A host's multipath would mix up these LUNs and their data",
            problems.join(". ")
        ));
    }
    Ok(())
}

/// What makes two paths' LUNs one LUN: the ID, serial, size and block length.
fn identity(c: &Collected) -> (String, String, u64, u32) {
    (lun_id(c), c.serial.clone(), c.last_lba, c.block_len)
}

/// How a host's multipath can use a LUN, from INQUIRY TPGS and REPORT TARGET PORT GROUPS (SPC-6 5.16) as
/// each path read them: the model, how the active group moves (ALUA failover), the access state of each
/// path, and the port groups no path reached.
#[derive(Debug, PartialEq)]
struct Multipath {
    model: Model,
    /// For ALUA: who moves the active group, the target (implicit) or the host (explicit).
    failover: Option<&'static str>,
    /// Each state the paths are in, with how many, most first.
    states: Vec<(&'static str, usize)>,
    /// The port groups no path answered from: their IDs and states.
    unreached: Vec<(u16, u8)>,
}

/// The ways a LUN's paths can serve I/O.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Model {
    /// No ALUA (TPGS 0): the target makes every path alike.
    Symmetric,
    /// ALUA, and every group active/optimized.
    ActiveActive,
    /// ALUA, every group active, some non-optimized (often the other controller's ports).
    Asymmetric,
    /// ALUA, some groups standby, unavailable or offline: they serve no I/O until a failover.
    ActivePassive,
    /// ALUA, and no group active.
    NoneActive,
    /// TPGS says ALUA, but REPORT TARGET PORT GROUPS gave no group.
    NoGroups,
}

impl Model {
    fn name(self) -> &'static str {
        match self {
            Model::Symmetric => "active/active, no ALUA",
            Model::ActiveActive => "active/active",
            Model::Asymmetric => "active/active, asymmetric",
            Model::ActivePassive => "active/passive",
            Model::NoneActive => "no active path",
            Model::NoGroups => "ALUA, no port groups",
        }
    }

    fn meaning(self) -> &'static str {
        match self {
            Model::Symmetric => {
                "every path serves I/O alike; the target has no ALUA (INQUIRY TPGS 0)"
            }
            Model::ActiveActive => "every path is active/optimized and serves I/O alike",
            Model::Asymmetric => {
                "every path serves I/O, but non-optimized paths are slower (often through the \
                 other controller); multipath sends I/O to the optimized ones"
            }
            Model::ActivePassive => {
                "only the active paths serve I/O; standby or unavailable paths take over after a \
                 failover"
            }
            Model::NoneActive => "no path can serve I/O now",
            Model::NoGroups => "INQUIRY claims ALUA, but REPORT TARGET PORT GROUPS gives no group",
        }
    }
}

impl Multipath {
    fn of(paths: &[&Collected]) -> Multipath {
        let seen: Vec<(u8, &[scsi::PortGroup], Option<u16>)> = paths
            .iter()
            .map(|c| (c.inquiry.tpgs, c.groups.as_slice(), c.own_port))
            .collect();
        Multipath::from_paths(&seen)
    }

    /// From each path's TPGS, port groups and answering port.
    fn from_paths(paths: &[(u8, &[scsi::PortGroup], Option<u16>)]) -> Multipath {
        let Some(&(tpgs, _, _)) = paths.iter().find(|(tpgs, _, _)| *tpgs != 0) else {
            return Multipath {
                model: Model::Symmetric,
                failover: None,
                states: Vec::new(),
                unreached: Vec::new(),
            };
        };
        let mut groups: Vec<&scsi::PortGroup> = Vec::new();
        for g in paths.iter().flat_map(|(_, gs, _)| gs.iter()) {
            if !groups.iter().any(|seen| seen.id == g.id) {
                groups.push(g);
            }
        }
        let any = |states: &[u8]| groups.iter().any(|g| states.contains(&g.state));
        let (optimized, non_optimized, passive) = (any(&[0]), any(&[1, 4]), any(&[2, 3, 0xe]));
        let model = if groups.is_empty() {
            Model::NoGroups
        } else if !optimized && !non_optimized {
            Model::NoneActive
        } else if passive {
            Model::ActivePassive
        } else if non_optimized {
            Model::Asymmetric
        } else {
            Model::ActiveActive
        };
        let mut states: Vec<(&'static str, usize)> = Vec::new();
        let mut reached: Vec<u16> = Vec::new();
        for (_, gs, port) in paths {
            let group = port.and_then(|p| gs.iter().find(|g| g.ports.contains(&p)));
            if let Some(g) = group {
                reached.push(g.id);
            }
            let state = group.map_or("in no group", |g| short_state(g.state));
            match states.iter_mut().find(|(s, _)| *s == state) {
                Some((_, n)) => *n += 1,
                None => states.push((state, 1)),
            }
        }
        states.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        Multipath {
            model,
            failover: match tpgs {
                1 => Some("implicit"),
                2 => Some("explicit"),
                _ => Some("implicit and explicit"),
            },
            states,
            unreached: groups
                .iter()
                .filter(|g| !reached.contains(&g.id))
                .map(|g| (g.id, g.state))
                .collect(),
        }
    }

    /// What the table's model and failover mean, a line each.
    fn explained(&self) -> Vec<String> {
        let mut lines = vec![format!("# {}: {}", self.model.name(), self.model.meaning())];
        match self.failover {
            Some("implicit") => {
                lines.push("# implicit ALUA: the target moves the active group itself".into())
            }
            Some("explicit") => lines.push(
                "# explicit ALUA: the host moves the active group (SET TARGET PORT GROUPS)".into(),
            ),
            Some(_) => lines.push(
                "# implicit and explicit ALUA: the target or the host (SET TARGET PORT GROUPS) \
                 moves the active group"
                    .into(),
            ),
            None => {}
        }
        lines
    }
}

impl std::fmt::Display for Multipath {
    /// "active/passive, implicit ALUA: 2 optimized, 2 standby"; the states only when the paths differ.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.model.name())?;
        if let Some(failover) = self.failover {
            write!(f, ", {failover} ALUA")?;
        }
        if self.states.len() > 1 {
            let each: Vec<String> = self
                .states
                .iter()
                .map(|(s, n)| format!("{n} {s}"))
                .collect();
            write!(f, ": {}", each.join(", "))?;
        }
        Ok(())
    }
}

/// An ALUA access state, short, for counting paths in it.
fn short_state(state: u8) -> &'static str {
    match state {
        0x0 => "optimized",
        0x1 => "non-optimized",
        other => scsi::state_name(other),
    }
}

/// One value when every path agrees, else each value with its count, most first: "28 active/optimized, 4
/// standby".
fn summary(values: Vec<String>) -> String {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for v in values {
        match counts.iter_mut().find(|(seen, _)| *seen == v) {
            Some((_, n)) => *n += 1,
            None => counts.push((v, 1)),
        }
    }
    if counts.len() == 1 {
        return counts.remove(0).0;
    }
    counts.sort_by_key(|a| std::cmp::Reverse(a.1));
    counts
        .iter()
        .map(|(v, n)| format!("{n} {v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// What the discovery found, for the line under the table.
#[derive(Default)]
struct Tally {
    targets: usize,
    /// Logins: one per target at each address it gives, each to LUN 0.
    answered: usize,
    refused: usize,
    /// The LUNs that answered.
    luns: usize,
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
                count(self.luns, "LUN", "LUNs"),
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

/// The columns: the short ones first, so they line up, then the ID and serial, whose lengths vary.
pub(super) const DISCOVERY_COLUMNS: [&str; 14] = [
    "TARGET",
    "LUN",
    "SIZE",
    "BLOCK",
    "VENDOR",
    "MODEL",
    "REV",
    "PATHS",
    "AUTH",
    "DIGEST",
    "MULTIPATH",
    "ID",
    "SERIAL",
    "NOTE",
];

/// One LUN of one target as the listing saw it, for the check that different LUNs report different IDs.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    target: String,
    lun: u16,
    id: String,
    serial: String,
    bytes: u128,
    block: u32,
    /// The table row that shows it.
    rows: Vec<usize>,
}

/// The groups of LUNs that report one ID but are not one LUN: two LUN numbers of one target, or two targets
/// whose LUNs differ in size, block size or serial. One volume exported under two target names, the same in
/// all of these, is one LUN. A host's multipath takes LUNs with one ID for one device and mixes their data.
fn duplicate_ids(seen: &[Seen]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in 0..seen.len() {
        for j in i + 1..seen.len() {
            let (a, b) = (&seen[i], &seen[j]);
            if a.id == "-" || a.id != b.id {
                continue;
            }
            let different = a.target == b.target
                || a.bytes != b.bytes
                || a.block != b.block
                || a.serial != b.serial;
            if !different {
                continue;
            }
            match groups.iter_mut().find(|g| seen[g[0]].id == a.id) {
                Some(g) => {
                    for k in [i, j] {
                        if !g.contains(&k) {
                            g.push(k);
                        }
                    }
                }
                None => groups.push(vec![i, j]),
            }
        }
    }
    groups
}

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

/// Why a login was refused, in a few words, with what to do about it.
pub(super) fn refusal(error: &str) -> String {
    use super::credentials::{MUTUAL_REFUSED, TARGET_UNPROVEN};
    if error.contains(TARGET_UNPROVEN) {
        "target failed mutual CHAP: wrong target secret, or not the target".into()
    } else if error.contains(MUTUAL_REFUSED) {
        "mutual CHAP refused: check both users and secrets, or it has no mutual CHAP".into()
    } else if error.contains(super::credentials::CHAP_REFUSED) {
        "CHAP refused: check --chap-user and the secret, or it needs mutual CHAP (--chap-target-user)".into()
    } else if error.contains("authentication failure") {
        "needs CHAP: --chap-user, secret in SPIT_CHAP_SECRET".into()
    } else if error.contains("target not found") {
        "not found, or not admitted from this name or address".into()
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

    fn seen(target: &str, lun: u16, id: &str, bytes: u128, serial: &str) -> Seen {
        Seen {
            target: target.into(),
            lun,
            id: id.into(),
            serial: serial.into(),
            bytes,
            block: 512,
            rows: Vec::new(),
        }
    }

    #[test]
    fn different_luns_with_one_id_are_duplicates() {
        // Five LUNs of one target, all with one ID: one group of five.
        let five: Vec<Seen> = (0..5)
            .map(|l| seen("t", l, "naa.1", 1 << 30 << l, &format!("s{l}")))
            .collect();
        assert_eq!(duplicate_ids(&five), vec![vec![0, 1, 2, 3, 4]]);
        // Each LUN its own ID: none.
        let fine: Vec<Seen> = (0..5)
            .map(|l| seen("t", l, &format!("naa.{l}"), 1 << 30, "s"))
            .collect();
        assert!(duplicate_ids(&fine).is_empty());
        // One volume under two target names: one LUN, not a duplicate.
        let alias = [
            seen("a", 0, "naa.1", 1 << 30, "s"),
            seen("b", 0, "naa.1", 1 << 30, "s"),
        ];
        assert!(duplicate_ids(&alias).is_empty());
        // Two targets, one ID, different sizes or serials: duplicates.
        let sizes = [
            seen("a", 0, "naa.1", 1 << 30, "s"),
            seen("b", 0, "naa.1", 1 << 31, "s"),
        ];
        assert_eq!(duplicate_ids(&sizes), vec![vec![0, 1]]);
        let serials = [
            seen("a", 0, "naa.1", 1 << 30, "s1"),
            seen("b", 0, "naa.1", 1 << 30, "s2"),
        ];
        assert_eq!(duplicate_ids(&serials), vec![vec![0, 1]]);
        // No ID reported: nothing to compare.
        let none = [seen("t", 0, "-", 1, "s"), seen("t", 1, "-", 1, "s")];
        assert!(duplicate_ids(&none).is_empty());
    }

    #[test]
    fn multipath_models_from_tpgs_and_port_groups() {
        let group = |id, state, ports: &[u16]| scsi::PortGroup {
            id,
            state,
            status: 0,
            ports: ports.to_vec(),
        };
        // No ALUA: every path alike.
        let m = Multipath::from_paths(&[(0, &[], None), (0, &[], None)]);
        assert_eq!(m.to_string(), "active/active, no ALUA");
        // Two controllers: A's ports optimized, B's standby, a path to each port.
        let groups = [group(1, 0, &[1, 2]), group(2, 2, &[3, 4])];
        let paths: Vec<_> = (1..=4).map(|p| (1, &groups[..], Some(p))).collect();
        let m = Multipath::from_paths(&paths);
        assert_eq!(m.model, Model::ActivePassive);
        assert_eq!(
            m.to_string(),
            "active/passive, implicit ALUA: 2 optimized, 2 standby"
        );
        assert!(m.unreached.is_empty());
        // Only A's ports reached: B's standby group is the missing failover.
        let m = Multipath::from_paths(&paths[..2]);
        assert_eq!(m.to_string(), "active/passive, implicit ALUA");
        assert_eq!(m.unreached, [(2, 2)]);
        // B non-optimized, explicit failover.
        let groups = [group(1, 0, &[1, 2]), group(2, 1, &[3, 4])];
        let paths: Vec<_> = (1..=4).map(|p| (2, &groups[..], Some(p))).collect();
        assert_eq!(
            Multipath::from_paths(&paths).to_string(),
            "active/active, asymmetric, explicit ALUA: 2 optimized, 2 non-optimized"
        );
        // 32 nodes, each its own group, all optimized.
        let groups: Vec<_> = (1..=32).map(|n| group(n, 0, &[n])).collect();
        let paths: Vec<_> = (1..=32).map(|p| (3, &groups[..], Some(p))).collect();
        let m = Multipath::from_paths(&paths);
        assert_eq!(m.to_string(), "active/active, implicit and explicit ALUA");
        assert_eq!(m.states, [("optimized", 32)]);
    }

    #[test]
    fn path_states_are_one_value_or_counts() {
        let v = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(summary(v(&["active/optimized"; 32])), "active/optimized");
        let mut mixed = v(&["active/optimized"; 28]);
        mixed.extend(v(&["standby"; 4]));
        assert_eq!(summary(mixed), "28 active/optimized, 4 standby");
    }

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
            luns: 3,
            ..Tally::default()
        };
        let (summary, notes) = tally.footer("iqn.x");
        assert_eq!(
            summary,
            "2 targets, 3 LUNs, 10 paths: 9 answered, 1 refused"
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
        let chap = crate::iscsi::credentials::Chap {
            user: "alice",
            secret: b"s",
            target: Some(("array", b"t")),
        };
        let failed = |e: &str| crate::iscsi::credentials::chap_failure(e, chap, "");
        assert!(
            refusal(&failed(
                "login refused: status class 2 detail 1 (authentication failure)"
            ))
            .starts_with("mutual CHAP refused")
        );
        assert!(
            refusal(&failed(
                "mutual CHAP: the target's CHAP_R is wrong (16 bytes)"
            ))
            .starts_with("target failed mutual CHAP")
        );
    }
}
