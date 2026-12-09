//! Whether each LUN of a listing can be told from every other, as a host's multipath must: an NAA or EUI-64
//! ID and a serial, each random rather than made from the target name or a counter, reported by no other
//! LUN, and the same data on each of its paths. Different LUNs with one ID fail the listing
//! (`duplicate_ids`); the rest are warnings: a tag in the row's NOTE and a line under the table (`findings`).

use super::crc32c::crc32c;
use super::identity::Sampled;
use crate::columns::count;

/// One LUN of one target as the listing saw it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Seen {
    pub target: String,
    pub lun: u16,
    /// The ID the table shows, "-" for none.
    pub id: String,
    /// Its own IDs (VPD 0x83, association 0): the designator type and the value in lower-case hex.
    pub ids: Vec<(u8, String)>,
    pub serial: String,
    pub bytes: u128,
    pub block: u32,
    /// What its first path read at the sampled blocks, if it could.
    pub sampled: Option<Sampled>,
    /// Two of its paths that read different data there.
    pub differs: Option<(String, String)>,
    /// The table row that shows it.
    pub rows: Vec<usize>,
}

impl Seen {
    fn name(&self) -> String {
        format!("{} LUN {}", self.target, self.lun)
    }

    /// Whether `self` and `other` are two LUNs, not one volume under two target names: two LUN numbers of
    /// one target, or two targets whose LUNs differ in size, block size or serial.
    fn other_lun(&self, other: &Seen) -> bool {
        self.target == other.target
            || self.bytes != other.bytes
            || self.block != other.block
            || self.serial != other.serial
    }
}

/// The groups of LUNs that report one ID but are not one LUN (`Seen::other_lun`). One volume exported under
/// two target names, the same in all of these, is one LUN. A host's multipath takes LUNs with one ID for one
/// device and mixes their data.
pub(super) fn duplicate_ids(seen: &[Seen]) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for i in 0..seen.len() {
        for j in i + 1..seen.len() {
            let (a, b) = (&seen[i], &seen[j]);
            if a.id == "-" || a.id != b.id || !a.other_lun(b) {
                continue;
            }
            group(&mut groups, seen, i, j, |s| &s.id);
        }
    }
    groups
}

/// Adds the pair `i`, `j` to the group whose members share `key`, or starts one.
fn group(
    groups: &mut Vec<Vec<usize>>,
    seen: &[Seen],
    i: usize,
    j: usize,
    key: fn(&Seen) -> &String,
) {
    match groups
        .iter_mut()
        .find(|g| key(&seen[g[0]]) == key(&seen[i]))
    {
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

/// LUNs a finding names, each with what it says of them.
type Hits = Vec<(Vec<usize>, String)>;

/// What the checks found: the tags for each LUN's row, in the order of `seen`, and a line for each kind.
#[derive(Debug, Default)]
pub(super) struct Findings {
    pub tags: Vec<Vec<&'static str>>,
    pub warnings: Vec<String>,
}

impl Findings {
    /// Tags the LUNs of `hits` and says `lead: examples. why`, the examples cut to three.
    fn add(&mut self, tag: &'static str, hits: Hits, lead: &str, why: &str) {
        if hits.is_empty() {
            return;
        }
        let mut luns: Vec<usize> = Vec::new();
        for (ks, _) in &hits {
            for &k in ks {
                if !self.tags[k].contains(&tag) {
                    self.tags[k].push(tag);
                }
                if !luns.contains(&k) {
                    luns.push(k);
                }
            }
        }
        let mut examples: Vec<String> = hits.iter().take(3).map(|(_, e)| e.clone()).collect();
        if hits.len() > 3 {
            examples.push(format!("and {} more", hits.len() - 3));
        }
        self.warnings.push(format!(
            "{tag}: {} {lead}: {}. {why}",
            count(luns.len(), "LUN", "LUNs"),
            examples.join("; ")
        ));
    }
}

/// Everything about the LUNs' IDs, serials and data that can mix them up, short of one ID for two LUNs.
pub(super) fn findings(seen: &[Seen]) -> Findings {
    let mut f = Findings {
        tags: vec![Vec::new(); seen.len()],
        warnings: Vec::new(),
    };
    let pairs = || (0..seen.len()).flat_map(|i| (i + 1..seen.len()).map(move |j| (i, j)));

    let differs = seen
        .iter()
        .enumerate()
        .filter_map(|(k, s)| {
            let (a, b) = s.differs.as_ref()?;
            Some((vec![k], format!("{} at {a} and at {b}", s.name())))
        })
        .collect();
    f.add(
        "DATA DIFFERS",
        differs,
        "read different data through paths that report one LUN (one ID, serial and size)",
        "Two servers share the target name and the IDs (IDs made from the name), or the LUN was \
         written while spit read it. A host's multipath would mix two LUNs' data",
    );

    let same = pairs()
        .filter(|&(i, j)| {
            let (a, b) = (&seen[i], &seen[j]);
            (a.id != b.id || a.id == "-")
                && a.bytes == b.bytes
                && a.block == b.block
                && match (&a.sampled, &b.sampled) {
                    (Some(x), Some(y)) => x.varied && x == y,
                    _ => false,
                }
        })
        .map(|(i, j)| {
            let (a, b) = (&seen[i], &seen[j]);
            let e = format!("{} ({}) and {} ({})", a.name(), a.id, b.name(), b.id);
            (vec![i, j], e)
        })
        .collect();
    f.add(
        "SAME DATA",
        same,
        "read the same data under different IDs",
        "One volume exported under two names with an ID made from each name, or a clone. A host takes \
         them for two disks, and writing through both corrupts the volume",
    );

    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (i, j) in pairs() {
        let (a, b) = (&seen[i], &seen[j]);
        // Two IDs with one serial are two LUNs, or one volume with two IDs: wrong either way. One ID is
        // `duplicate_ids`' to judge; with no ID, the size, block size and target judge.
        let two = if a.id == b.id {
            a.id == "-" && a.other_lun(b)
        } else {
            true
        };
        if !a.serial.is_empty() && a.serial == b.serial && two {
            group(&mut groups, seen, i, j, |s| &s.serial);
        }
    }
    let serials = groups
        .into_iter()
        .map(|g| {
            let luns: Vec<String> = g
                .iter()
                .map(|&k| format!("{} ({})", seen[k].name(), seen[k].id))
                .collect();
            let e = format!("'{}' by {}", seen[g[0]].serial, luns.join(", "));
            (g, e)
        })
        .collect();
    f.add(
        "DUPLICATE SERIAL",
        serials,
        "report a serial another LUN reports (VPD 0x80)",
        "A serial names one LUN: hosts and spit that check it cannot tell these apart",
    );

    // Counters first: two LUNs whose values differ in a digit or two say more than either alone.
    let (mut counted, id_pairs) = counters(seen, |s| s.id.as_str());
    let mut hashed: Hits = Vec::new();
    for (k, s) in seen.iter().enumerate() {
        let made = name_hashes(&s.target, s.lun);
        let unique = s.ids.iter().filter(|(kind, _)| matches!(kind, 2 | 3));
        for (kind, value) in unique {
            let shown = format!("{}.{value}", if *kind == 3 { "naa" } else { "eui" });
            let run = zero_run(chosen(*kind, value));
            if let Some((_, how)) = made.iter().find(|(h, _)| value.contains(h.as_str())) {
                hashed.push((vec![k], format!("{shown} holds {how}")));
            } else if run >= 6 && !id_pairs[k] {
                counted.push((vec![k], format!("{shown} has {run} zeros in a row")));
            }
        }
    }
    f.add(
        "HASHED ID",
        hashed,
        "have an ID made from the target name and LUN number, not at random",
        "Another server or array with these names reports these IDs too, and a host's multipath takes \
         its LUNs and these for one disk: two volumes' data under one ID",
    );
    f.add(
        "ID NOT RANDOM",
        counted,
        "have an ID that is a counter or a short hash, not random",
        "Another array, or this one rebuilt, can report it again, and a host's multipath takes two LUNs \
         with one ID for one disk",
    );

    let (mut serials, serial_pairs) = counters(seen, |s| s.serial.as_str());
    for (k, s) in seen.iter().enumerate() {
        let serial = s.serial.to_lowercase();
        let made = name_hashes(&s.target, s.lun);
        let run = zero_run(&serial);
        let why = if let Some((_, how)) = made.iter().find(|(h, _)| serial.contains(h.as_str())) {
            format!("holds {how}")
        } else if serial_pairs[k] || serial.is_empty() {
            continue;
        } else if run >= 6 {
            format!("has {run} zeros in a row")
        } else if serial.len() < 8 {
            format!("has {}", count(serial.len(), "character", "characters"))
        } else {
            continue;
        };
        serials.push((vec![k], format!("'{}' ({}) {why}", s.serial, s.name())));
    }
    f.add(
        "SERIAL NOT RANDOM",
        serials,
        "have a serial that is a counter, a hash of the name or short, not random",
        "Another array, or this one rebuilt, can report it again, so it cannot tell their LUNs apart",
    );

    let no_id = seen
        .iter()
        .enumerate()
        .filter(|(_, s)| !s.ids.iter().any(|(kind, _)| matches!(kind, 2 | 3)))
        .map(|(k, s)| (vec![k], s.name()))
        .collect();
    f.add(
        "NO NAA",
        no_id,
        "report no NAA or EUI-64 ID (VPD 0x83)",
        "Linux multipath and Windows MPIO name a disk by that ID; without it they fall back to weaker \
         ones, often not unique",
    );
    let no_serial = seen
        .iter()
        .enumerate()
        .filter(|(_, s)| s.serial.is_empty())
        .map(|(k, s)| (vec![k], s.name()))
        .collect();
    f.add(
        "NO SERIAL",
        no_serial,
        "report no serial (VPD 0x80)",
        "spit and hosts check a LUN by its ID and serial; without a serial, by its ID alone",
    );
    f
}

/// The pairs of LUNs whose `value`s are one counter's (`in_sequence`), said, and which LUNs are in one.
fn counters(seen: &[Seen], value: fn(&Seen) -> &str) -> (Hits, Vec<bool>) {
    let mut out = Vec::new();
    let mut paired = vec![false; seen.len()];
    for i in 0..seen.len() {
        for j in i + 1..seen.len() {
            let (a, b) = (value(&seen[i]), value(&seen[j]));
            if a == "-" {
                continue;
            }
            if let Some(n) = in_sequence(a, b) {
                let quote = |v: &str| {
                    if v.contains('.') {
                        v.to_string()
                    } else {
                        format!("'{v}'")
                    }
                };
                let e = format!(
                    "{} and {} differ in {}",
                    quote(a),
                    quote(b),
                    count(n, "digit", "digits")
                );
                out.push((vec![i, j], e));
                paired[i] = true;
                paired[j] = true;
            }
        }
    }
    (out, paired)
}

/// Whether `ids` (VPD 0x83, association 0: type and lower-case hex) hold an NAA or EUI-64 ID that tells the
/// LUN from every other: 32 bits or more chosen by its maker, not made from the target name and LUN number,
/// and not mostly zeros. Paths with one
/// such ID and different serials are one LUN with a serial per controller, as SPC allows the serial to be.
pub(super) fn strong(target: &str, lun: u16, ids: &[(u8, String)]) -> bool {
    let made = name_hashes(target, lun);
    ids.iter().any(|(kind, value)| {
        matches!(kind, 2 | 3)
            && chosen(*kind, value).len() >= 8
            && !made.iter().any(|(h, _)| value.contains(h.as_str()))
            && zero_run(chosen(*kind, value)) < 6
    })
}

/// What a target could make an ID or serial from: CRC32C and CRC32 of the target name, alone and with the
/// LUN number, also NUL-padded to a multiple of 4 bytes (istgt's NAA is the CRC32C of "NAME,LUN" padded so),
/// each in lower-case hex and byte-swapped. Each with what it is, in words.
fn name_hashes(target: &str, lun: u16) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for text in [
        target.to_string(),
        format!("{target},{lun}"),
        format!("{target}:{lun}"),
        format!("{target}/{lun}"),
        format!("{target}{lun}"),
    ] {
        let mut padded = text.clone().into_bytes();
        padded.push(0);
        padded.resize(padded.len().next_multiple_of(4), 0);
        for bytes in [text.as_bytes(), &padded] {
            for (name, h) in [("CRC32C", crc32c(bytes)), ("CRC32", crc32(bytes))] {
                for v in [h, h.swap_bytes()] {
                    out.push((format!("{v:08x}"), format!("the {name} of '{text}'")));
                }
            }
        }
    }
    out
}

/// CRC-32 (IEEE 802.3, as zlib computes it).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// The part of an ID its maker chooses: after the NAA type and the IEEE company ID (OUI) of NAA 2, 5 and
/// 6, after the type of NAA 3 (locally assigned), after an EUI-64's company ID.
fn chosen(kind: u8, value: &str) -> &str {
    let skip = match (kind, value.as_bytes().first()) {
        (3, Some(b'5' | b'6')) => 7,
        (3, Some(b'2')) => 10,
        (3, _) => 1,
        (2, _) => 6,
        _ => 0,
    };
    value.get(skip..).unwrap_or("")
}

/// The most zeros in a row in `text`. Six in a random hex value come about once in a million.
fn zero_run(text: &str) -> usize {
    text.split(|c| c != '0').map(str::len).max().unwrap_or(0)
}

/// How many characters two values of one counter differ in: the same length (8 or more), differing in at
/// most 4 places, all within 6 characters. Random values differ almost everywhere.
fn in_sequence(a: &str, b: &str) -> Option<usize> {
    if a.len() != b.len() || a.len() < 8 || a == b {
        return None;
    }
    let at: Vec<usize> = a
        .bytes()
        .zip(b.bytes())
        .enumerate()
        .filter(|(_, (x, y))| x != y)
        .map(|(i, _)| i)
        .collect();
    (at.len() <= 4 && at[at.len() - 1] - at[0] < 6).then_some(at.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(target: &str, lun: u16, id: &str, bytes: u128, serial: &str) -> Seen {
        Seen {
            target: target.into(),
            lun,
            id: id.into(),
            ids: id
                .strip_prefix("naa.")
                .map(|v| vec![(3, v.to_string())])
                .unwrap_or_default(),
            serial: serial.into(),
            bytes,
            block: 512,
            sampled: None,
            differs: None,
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

    /// What istgt reported for the bench's targets: NAA 3 holding the CRC32C of "NAME,LUN" padded, and
    /// serials counted from 10000001.
    fn istgt() -> Vec<Seen> {
        let t = "iqn.2026-10.com.example";
        vec![
            seen(
                &format!("{t}:lun"),
                0,
                "naa.30000000bb49ac1e",
                1 << 26,
                "10000001",
            ),
            seen(
                &format!("{t}:lun"),
                1,
                "naa.30000000660c06a6",
                1 << 26,
                "10000001L1",
            ),
            seen(
                &format!("{t}:alias"),
                0,
                "naa.30000000490c95ab",
                1 << 26,
                "10000002",
            ),
        ]
    }

    #[test]
    fn an_id_made_from_the_target_name_is_found() {
        let f = findings(&istgt());
        assert_eq!(f.tags[0], ["HASHED ID", "SERIAL NOT RANDOM"]);
        assert_eq!(f.tags[1], ["HASHED ID", "SERIAL NOT RANDOM"]);
        let hashed = f
            .warnings
            .iter()
            .find(|w| w.starts_with("HASHED ID"))
            .unwrap();
        assert!(
            hashed.starts_with(
                "HASHED ID: 3 LUNs have an ID made from the target name and LUN number, not at \
                 random: naa.30000000bb49ac1e holds the CRC32C of 'iqn.2026-10.com.example:lun,0'"
            ),
            "{hashed}"
        );
        let serial = f.warnings.iter().find(|w| w.starts_with("SERIAL")).unwrap();
        assert!(
            serial.contains(
                "3 LUNs have a serial that is a counter, a hash of the name or short, not random: \
                 '10000001' and '10000002' differ in 1 digit; '10000001L1' \
                 (iqn.2026-10.com.example:lun LUN 1) has 6 zeros in a row. "
            ),
            "{serial}"
        );
        // Nothing missing, nothing duplicated, no data read.
        assert_eq!(f.warnings.len(), 2, "{:?}", f.warnings);
    }

    #[test]
    fn random_ids_and_serials_pass() {
        let luns = [
            seen(
                "a",
                0,
                "naa.6001405a3c1f9e2b7d4c8e6f1a2b3c4d",
                1 << 30,
                "a3c1f9e2b7d44c8e",
            ),
            seen(
                "a",
                1,
                "naa.6001405f02b9c7e1d3a5468b9c0d1e2f",
                1 << 30,
                "f02b9c7e1d3a5468",
            ),
        ];
        let f = findings(&luns);
        assert!(f.warnings.is_empty(), "{:?}", f.warnings);
    }

    #[test]
    fn counters_duplicates_and_missing_ids_are_said() {
        // A 3PAR-like ID (company ID, then mostly zeros) and IDs one apart.
        let luns = [
            seen(
                "a",
                0,
                "naa.60002ac0000000000000000a0001b5b8",
                1 << 30,
                "S1",
            ),
            seen(
                "a",
                1,
                "naa.6001405f02b9c7e1d3a5468b9c0d1e20",
                1 << 30,
                "S1",
            ),
            seen("a", 2, "naa.6001405f02b9c7e1d3a5468b9c0d1e21", 1 << 30, ""),
            seen("b", 0, "-", 1 << 30, "a3c1f9e2b7d44c8e"),
        ];
        let f = findings(&luns);
        let tags = |k: usize| f.tags[k].clone();
        assert_eq!(
            tags(0),
            ["DUPLICATE SERIAL", "ID NOT RANDOM", "SERIAL NOT RANDOM"]
        );
        assert_eq!(
            tags(1),
            ["DUPLICATE SERIAL", "ID NOT RANDOM", "SERIAL NOT RANDOM"]
        );
        assert_eq!(tags(2), ["ID NOT RANDOM", "NO SERIAL"]);
        assert_eq!(tags(3), ["NO NAA"]);
        let has = |text: &str| f.warnings.iter().any(|w| w.contains(text));
        assert!(has(
            "naa.60002ac0000000000000000a0001b5b8 has 16 zeros in a row"
        ));
        assert!(has(
            "naa.6001405f02b9c7e1d3a5468b9c0d1e20 and naa.6001405f02b9c7e1d3a5468b9c0d1e21 differ in \
             1 digit"
        ));
        assert!(has(
            "'S1' by a LUN 0 (naa.60002ac0000000000000000a0001b5b8), a LUN 1"
        ));
        assert!(has("'S1' (a LUN 0) has 2 characters"));
        // Two targets, one serial, IDs made from each name (istgt's LUN 1 of two LUs): duplicates.
        let named = [
            seen("a", 1, "naa.30000000660c06a6", 1 << 26, "10000001L1"),
            seen("b", 1, "naa.300000005aae0ddc", 1 << 26, "10000001L1"),
        ];
        assert_eq!(findings(&named).tags[0][0], "DUPLICATE SERIAL");
        // One volume under two target names (one ID, one serial): not a duplicate serial.
        let alias = [
            seen(
                "a",
                0,
                "naa.6001405a3c1f9e2b7d4c8e6f1a2b3c4d",
                1 << 30,
                "a3c1f9e2b7d44c8e",
            ),
            seen(
                "b",
                0,
                "naa.6001405a3c1f9e2b7d4c8e6f1a2b3c4d",
                1 << 30,
                "a3c1f9e2b7d44c8e",
            ),
        ];
        assert!(findings(&alias).warnings.is_empty());
    }

    #[test]
    fn data_read_through_paths_and_luns_is_compared() {
        let data = |crc: u32, varied| Sampled {
            crcs: vec![crc; 7],
            varied,
        };
        let mut luns = istgt();
        // The same file behind two target names: one volume, two IDs.
        luns[0].sampled = Some(data(1, true));
        luns[2].sampled = Some(data(1, true));
        // Paths of one LUN that read different data.
        luns[1].differs = Some(("10.0.0.1:3260".into(), "10.0.0.4:3260".into()));
        let f = findings(&luns);
        assert_eq!(f.tags[0][0], "SAME DATA");
        assert_eq!(f.tags[1][0], "DATA DIFFERS");
        assert!(f.warnings[0].starts_with(
            "DATA DIFFERS: 1 LUN read different data through paths that report one LUN (one ID, \
             serial and size): iqn.2026-10.com.example:lun LUN 1 at 10.0.0.1:3260 and at 10.0.0.4:3260"
        ));
        assert!(f.warnings[1].contains(
            "iqn.2026-10.com.example:lun LUN 0 (naa.30000000bb49ac1e) and \
             iqn.2026-10.com.example:alias LUN 0 (naa.30000000490c95ab)"
        ));
        // Blank LUNs read alike without being one volume.
        luns[0].sampled = Some(data(0, false));
        luns[2].sampled = Some(data(0, false));
        assert!(
            !findings(&luns)
                .warnings
                .iter()
                .any(|w| w.starts_with("SAME DATA"))
        );
    }

    #[test]
    fn counters_differ_in_a_few_digits_together() {
        assert_eq!(in_sequence("10000001", "10000002"), Some(1));
        assert_eq!(in_sequence("10000009", "10000010"), Some(2));
        assert_eq!(in_sequence("a3c1f9e2b7d44c8e", "f02b9c7e1d3a5468"), None);
        // Two digits far apart: not one counter.
        assert_eq!(in_sequence("1000000110", "2000000100"), None);
        assert_eq!(in_sequence("S1", "S2"), None);
        assert_eq!(zero_run("30000000bb49ac1e"), 7);
        assert_eq!(chosen(3, "30000000bb49ac1e"), "0000000bb49ac1e");
        assert_eq!(
            chosen(3, "60002ac0000000000000000a0001b5b8"),
            "0000000000000000a0001b5b8"
        );
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }
}
