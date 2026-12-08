//! What a `--compliance` run prints: every case with its verdict at the lowest SCSI level asked, then
//! for each level the score per section and in total and its failures and warnings, and the targets
//! tested no further. The document form is `asciidoc`.

use super::case::{Case, Verdict};
use super::score::{Tally, by_section};
use super::scsi_level::ScsiLevel;

/// Prints the run; `views` holds the cases as judged at each level, lowest first.
pub fn print(views: &[(ScsiLevel, Vec<Case>)], untested: &[(String, String)], verbose: bool) {
    let Some((_, lowest)) = views.first() else {
        return;
    };
    // Case lines only with --verbose. Without it, the warnings and failures are listed once, in the summary.
    for c in lowest.iter().filter(|_| verbose) {
        println!(
            "{}  {:<10} {:<58} expect {:<22} got {}",
            c.verdict().word(),
            c.section,
            c.name,
            c.expected,
            c.actual
        );
    }
    let mut first = true;
    for (level, cases) in views {
        println!();
        println!("{level}");
        println!(
            "{:<12}{:>7}{:>7}{:>7}{:>7}{:>7}{:>9}",
            "section", "cases", "pass", "warn", "fail", "info", "score"
        );
        let row = |name: &str, t: &Tally| {
            println!(
                "{name:<12}{:>7}{:>7}{:>7}{:>7}{:>7}{:>8.1}%",
                t.scored(),
                t.passed,
                t.warned,
                t.failed,
                t.info,
                t.percent()
            );
        };
        for (section, t) in by_section(cases) {
            row(section.name, &t);
        }
        row("total", &Tally::of(cases.iter()));
        if first {
            println!(
                "score: 100 % less the share of the scored cases that failed; info is not scored"
            );
        }
        first = false;
        for (verdict, title) in [(Verdict::Fail, "failed cases"), (Verdict::Warn, "warnings")] {
            let of: Vec<&Case> = cases.iter().filter(|c| c.verdict() == verdict).collect();
            if of.is_empty() {
                continue;
            }
            let groups = by_clause(&of);
            println!();
            println!(
                "{title} at {level}: {}, under {}",
                of.len(),
                plural(groups.len(), "clause")
            );
            // One group per clause the cases cite, so the cases of one problem sit together however far
            // apart they ran, under the clause the reader looks up.
            for g in &groups {
                println!(
                    "  {} [{}], {}:",
                    g.clause
                        .as_deref()
                        .unwrap_or("no spec clause in the case names"),
                    g.sections.join(", "),
                    plural(g.cases.len(), "case")
                );
                for c in &g.cases {
                    println!(
                        "    {}: expected {}, got {}",
                        without(&c.name, g.clause.as_deref()),
                        c.expected,
                        c.actual
                    );
                }
            }
        }
    }
    if !untested.is_empty() {
        println!();
        println!("not tested past login:");
        for (name, why) in untested {
            println!("  {name}: {why}");
        }
    }
}

/// The cases that cite one clause, and the sections they ran in.
struct Group<'a> {
    clause: Option<String>,
    sections: Vec<&'static str>,
    cases: Vec<&'a Case>,
}

/// The cases grouped by the clause each cites first, in the order the clauses first appear. Cases that
/// cite none are grouped by their section.
fn by_clause<'a>(cases: &[&'a Case]) -> Vec<Group<'a>> {
    let mut groups: Vec<Group> = Vec::new();
    for &c in cases {
        let clause = spec_clause(&c.name);
        let same =
            |g: &Group| g.clause == clause && (clause.is_some() || g.sections == [c.section]);
        let at = match groups.iter().position(same) {
            Some(i) => i,
            None => {
                groups.push(Group {
                    clause,
                    sections: Vec::new(),
                    cases: Vec::new(),
                });
                groups.len() - 1
            }
        };
        let g = &mut groups[at];
        if !g.sections.contains(&c.section) {
            g.sections.push(c.section);
        }
        g.cases.push(c);
    }
    groups
}

/// A case name without the clause its group header already gives.
fn without(name: &str, clause: Option<&str>) -> String {
    match clause {
        Some(clause) => name.replacen(&format!("{clause} "), "", 1),
        None => name.to_string(),
    }
}

fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// The first spec citation in a case name: an edition, then a clause ("SPC-3 6.4.1", "SBC-5 5.21.2"),
/// or an RFC, its number and a section ("RFC 7143 6.3"). A citation may sit in brackets.
fn spec_clause(name: &str) -> Option<String> {
    let words: Vec<&str> = name
        .split_whitespace()
        .map(|w| {
            w.trim_start_matches('(')
                .trim_end_matches([',', ':', ';', ')'])
        })
        .collect();
    let numeric = |w: &&&str| w.starts_with(|c: char| c.is_ascii_digit());
    for (i, edition) in words.iter().enumerate() {
        let Some(clause) = words.get(i + 1).filter(numeric) else {
            continue;
        };
        if *edition == "RFC" {
            return Some(match words.get(i + 2).filter(numeric) {
                Some(section) => format!("RFC {clause} {section}"),
                None => format!("RFC {clause}"),
            });
        }
        if ["SPC-", "SBC-", "SAM-", "ZBC-", "SCC-"]
            .iter()
            .any(|p| edition.starts_with(p))
        {
            return Some(format!("{edition} {clause}"));
        }
    }
    None
}

#[cfg(test)]
mod clause_tests {
    use super::*;
    use crate::compliance::case::case;

    #[test]
    fn spec_clause_is_the_first_citation() {
        assert_eq!(
            spec_clause("SPC-3 6.4.1 INQUIRY with EVPD 0").as_deref(),
            Some("SPC-3 6.4.1")
        );
        assert_eq!(
            spec_clause("SBC-3 5.13, 5.42 1000 random").as_deref(),
            Some("SBC-3 5.13")
        );
        assert_eq!(spec_clause("disk.sys enumeration"), None);
        assert_eq!(
            spec_clause("vol1 RFC 7143 6.3 a key offered twice refused").as_deref(),
            Some("RFC 7143 6.3")
        );
        assert_eq!(
            spec_clause("vol1 header digest over the Extended CDB AHS (RFC 7143 11.2.3)")
                .as_deref(),
            Some("RFC 7143 11.2.3")
        );
    }

    #[test]
    fn the_cases_of_one_clause_are_one_group_across_sections() {
        let named = |section: &'static str, name: &str| {
            case(section, name.into(), "e".into(), "a".into(), false)
        };
        let cases = [
            named("io", "vol1 SBC-3 5.44 WRITE SAME (16) of one block"),
            named("disk", "vol1 SBC-3 4.21.4 TEST UNIT READY after the STOP"),
            named("vaai", "vol1 SBC-3 5.44 WRITE SAME (16) of 8 blocks"),
            named("login", "vol1 a key offered twice refused"),
            named("tmf", "vol1 ABORT TASK of a task that does not exist"),
            named("login", "vol1 a second key offered twice refused"),
        ];
        let refs: Vec<&Case> = cases.iter().collect();
        let groups = by_clause(&refs);
        let shape: Vec<(Option<&str>, Vec<&str>, usize)> = groups
            .iter()
            .map(|g| (g.clause.as_deref(), g.sections.clone(), g.cases.len()))
            .collect();
        assert_eq!(
            shape,
            vec![
                (Some("SBC-3 5.44"), vec!["io", "vaai"], 2),
                (Some("SBC-3 4.21.4"), vec!["disk"], 1),
                (None, vec!["login"], 2),
                (None, vec!["tmf"], 1),
            ]
        );
        assert_eq!(
            without(&cases[2].name, groups[0].clause.as_deref()),
            "vol1 WRITE SAME (16) of 8 blocks"
        );
        assert_eq!(plural(1, "clause"), "1 clause");
        assert_eq!(plural(4, "case"), "4 cases");
    }
}
