//! One iSCSI path: the portal to connect to, the target name and the logical unit, from
//! `HOST[:PORT]/IQN[/LUN]`. An IQN never contains a slash, so slashes separate the three; the port
//! defaults to 3260 at login and the LUN to 0. A LUN other than 0 is for targets that keep LUN 0 for
//! themselves (tgt's controller LUN). A local disk (`-f /dev/...` with `--compliance`) is a path with
//! no portal.

use crate::Result;

/// One target path: the portal to connect to, the target name and the logical unit, and the ISID of the
/// session on it.
#[derive(Debug, Clone)]
pub struct Path {
    pub portal: String,
    pub target: String,
    pub lun: u16,
    /// The ISID every login of this path's session uses, the run through: the first, each login again, and
    /// the checks before and after the run. None: a new one at each login (the listing, --compliance).
    pub isid: Option<[u8; 6]>,
}

/// Paths are the same place whatever their sessions' ISIDs.
impl PartialEq for Path {
    fn eq(&self, other: &Self) -> bool {
        self.portal == other.portal && self.target == other.target && self.lun == other.lun
    }
}

impl Path {
    /// A local disk: no portal, and the device in place of the target name.
    #[cfg(target_os = "linux")]
    pub fn local(device: &str) -> Path {
        Path {
            portal: String::new(),
            target: device.to_string(),
            lun: 0,
            isid: None,
        }
    }

    /// Whether this is a local disk rather than an iSCSI target.
    pub fn is_local(&self) -> bool {
        self.portal.is_empty()
    }

    /// The 8-byte LUN field of a PDU (SAM-6 4.7.7): peripheral device addressing below 256, flat space
    /// addressing above.
    pub fn lun_field(&self) -> u64 {
        let first_level = if self.lun < 256 {
            self.lun
        } else {
            0x4000 | (self.lun & 0x3fff)
        };
        u64::from(first_level) << 48
    }
}

/// The highest LUN a path can name: flat space addressing (SAM-6 4.7.7) carries 14 bits.
pub const MAX_LUN: u16 = 0x3fff;

/// Whether `name` is an iSCSI name: an iqn., eui. or naa. name (RFC 7143 4.2.7.1).
pub fn is_iscsi_name(name: &str) -> bool {
    ["iqn.", "eui.", "naa."]
        .iter()
        .any(|p| name.len() > p.len() && name.starts_with(p))
}

/// An iSCSI name as targets compare it: names are case-insensitive (RFC 3722 stringprep folds case; RFC 7143
/// 4.2.7.1), so `IQN.2026-10.COM.EXAMPLE:LUN` is `iqn.2026-10.com.example:lun`. An eui. or naa. name keeps
/// its hex digits as given, which is how they are usually written (`EUI.02004567A425678D` is
/// `eui.02004567A425678D`). Other text is unchanged.
pub fn normalize_name(name: &str) -> String {
    let Some(prefix) = name.get(..4).map(str::to_lowercase) else {
        return name.to_string();
    };
    match prefix.as_str() {
        "iqn." => name.to_lowercase(),
        "eui." | "naa." => format!("{prefix}{}", &name[4..]),
        _ => name.to_string(),
    }
}

/// Parses `HOST[:PORT]/IQN[/LUN]`. An iSCSI name never contains a slash, so slashes separate the parts.
pub fn parse_path(text: &str) -> Result<Path> {
    let refused = || format!("--iscsi takes HOST[:PORT]/IQN[/LUN], not {text}");
    let (portal, rest) = text.split_once('/').ok_or_else(refused)?;
    let (target, lun) = match rest.split_once('/') {
        Some((target, lun)) => (target, lun.parse::<u16>().map_err(|_| refused())?),
        None => (rest, 0),
    };
    let target = normalize_name(target);
    if portal.is_empty() || !is_iscsi_name(&target) {
        return Err(refused());
    }
    if lun > MAX_LUN {
        return Err(format!(
            "{text}: LUN {lun} is past {MAX_LUN}, the highest LUN spit can address"
        ));
    }
    Ok(Path {
        portal: portal.to_string(),
        target,
        lun,
        isid: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iscsi_names_are_case_insensitive() {
        let p = parse_path("10.0.0.5/IQN.2026-11.X:Disk/1").unwrap();
        assert_eq!(p.target, "iqn.2026-11.x:disk");
        assert_eq!(normalize_name("nqn.2014-08.X:Sub"), "nqn.2014-08.X:Sub");
        assert_eq!(
            normalize_name("EUI.02004567A425678D"),
            "eui.02004567A425678D"
        );
    }

    #[test]
    fn a_path_may_name_a_logical_unit() {
        let p = parse_path("10.0.0.5:3261/iqn.2026-11.x:disk/1").unwrap();
        assert_eq!(
            (p.portal.as_str(), p.target.as_str(), p.lun),
            ("10.0.0.5:3261", "iqn.2026-11.x:disk", 1)
        );
        assert_eq!(p.lun_field(), 0x0001_0000_0000_0000);
        assert_eq!(parse_path("h/iqn.a").unwrap().lun, 0);
        let big = Path {
            lun: 300,
            ..p.clone()
        };
        assert_eq!(big.lun_field(), 0x412c_0000_0000_0000);
        assert!(parse_path("h/iqn.a/x").is_err());
        assert!(parse_path("h/iqn.a/70000").is_err());
        assert!(parse_path("h/iqn.a/16384").is_err());
        assert_eq!(parse_path("h/iqn.a/16383").unwrap().lun, MAX_LUN);
    }

    #[test]
    fn eui_and_naa_names_are_iscsi_names() {
        assert!(parse_path("h/eui.02004567A425678D").is_ok());
        assert!(parse_path("h/naa.52004567BA64678D").is_ok());
        assert!(parse_path("h/nqn.2014-08.org.nvmexpress:x").is_err());
        assert!(parse_path("h/iqn.").is_err());
    }
}
