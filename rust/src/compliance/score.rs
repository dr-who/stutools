//! The score of a `--compliance` run: per section and in total, how many cases passed, warned
//! (a "should" missed), failed (a "shall" missed) or only informed, and the score: 100 % less the
//! share of the scored cases that failed. Informational cases are not scored.

use super::case::{Case, Verdict};
use super::sections::{SECTIONS, Section};

/// The counts for one section or for the whole run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Tally {
    pub passed: usize,
    pub warned: usize,
    pub failed: usize,
    pub info: usize,
}

impl Tally {
    pub fn of<'a>(cases: impl Iterator<Item = &'a Case>) -> Tally {
        let mut t = Tally::default();
        for c in cases {
            match c.verdict() {
                Verdict::Pass => t.passed += 1,
                Verdict::Warn => t.warned += 1,
                Verdict::Fail => t.failed += 1,
                Verdict::Info => t.info += 1,
            }
        }
        t
    }

    /// The cases that count toward the score: all but the informational ones.
    pub fn scored(&self) -> usize {
        self.passed + self.warned + self.failed
    }

    /// The score in percent: 100 less the failed share of the scored cases, 100 - failed / scored *
    /// 100. Informational cases are neither a pass nor a miss, so they count on neither side, and a
    /// warning (a "should" missed) is not a failure. Nothing passed is never 100 %: a section with no
    /// passes, or with nothing scored, scores 0.
    pub fn percent(&self) -> f64 {
        match self.scored() {
            _ if self.passed == 0 => 0.0,
            n => 100.0 - self.failed as f64 / n as f64 * 100.0,
        }
    }
}

/// Each section that has cases, in run order, with its tally.
pub fn by_section(cases: &[Case]) -> Vec<(&'static Section, Tally)> {
    SECTIONS
        .iter()
        .filter_map(|section| {
            let t = Tally::of(cases.iter().filter(|c| c.section == section.name));
            (t.scored() + t.info > 0).then_some((section, t))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::case::{case, info, should};
    use super::*;

    #[test]
    fn warnings_and_information_do_not_fail_a_section() {
        let cases = vec![
            case("pr", "a".into(), "e".into(), "a".into(), true),
            should("pr", "b".into(), "e".into(), "a".into(), false),
            info("pr", "c".into(), "a".into()),
        ];
        let t = Tally::of(cases.iter());
        assert_eq!((t.passed, t.warned, t.failed, t.info), (1, 1, 0, 1));
        assert_eq!(t.scored(), 2);
        assert_eq!(t.percent(), 100.0);
        assert_eq!(by_section(&cases)[0].0.name, "pr");
    }

    #[test]
    fn nothing_passed_is_zero_percent() {
        assert_eq!(Tally::default().percent(), 0.0);
        let only_info = Tally {
            info: 6,
            ..Tally::default()
        };
        assert_eq!(only_info.percent(), 0.0);
        let only_warned = Tally {
            warned: 2,
            ..Tally::default()
        };
        assert_eq!(only_warned.percent(), 0.0);
        let half = Tally {
            passed: 1,
            failed: 1,
            ..Tally::default()
        };
        assert_eq!(half.percent(), 50.0);
    }

    #[test]
    fn information_does_not_lower_the_score() {
        // The Exaba sbc line: 31 passed and 99 informational is 100 %, not 23.8 %.
        let sbc = Tally {
            passed: 31,
            info: 99,
            ..Tally::default()
        };
        assert_eq!(sbc.percent(), 100.0);
        // Its vaai line: 5 passed, 1 failed and 10 informational is 83.3 %, not 31.2 %.
        let vaai = Tally {
            passed: 5,
            failed: 1,
            info: 10,
            ..Tally::default()
        };
        assert_eq!(format!("{:.1}", vaai.percent()), "83.3");
        // And its total: 16 of 719 scored cases failed.
        let total = Tally {
            passed: 701,
            warned: 2,
            failed: 16,
            info: 151,
        };
        assert_eq!(format!("{:.1}", total.percent()), "97.8");
    }
}
