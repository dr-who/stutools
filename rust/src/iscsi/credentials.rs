//! The CHAP credentials spit logs in with: `--chap-user` and its secret, and for mutual CHAP
//! `--chap-target-user` and the target's secret. Secrets come from a file only its owner may read or from
//! an environment variable, never from the command line. A login that may need them goes without security
//! first and uses CHAP only when the target answers with an authentication failure.

use super::login::{CHAP_OFFER, Negotiated, login_as, login_chap_as, random_isid};
use super::path::Path;
use super::session::Session;
use crate::{Result, cli::Config};
use std::path::{Path as FsPath, PathBuf};

/// The environment variable the CHAP secret is read from when neither --chap-secret-file nor
/// --chap-secret-env is given.
pub const SECRET_ENV: &str = "SPIT_CHAP_SECRET";
/// The environment variable the target's secret for mutual CHAP is read from when neither
/// --chap-target-secret-file nor --chap-target-secret-env is given.
pub const TARGET_SECRET_ENV: &str = "SPIT_CHAP_TARGET_SECRET";

/// spit's CHAP name and secret, and for mutual CHAP the name the target must answer with and its secret.
/// CHAP is part of the login, so it covers the target's session and every LUN behind it.
#[derive(Clone, Copy)]
pub struct Chap<'a> {
    pub user: &'a str,
    pub secret: &'a [u8],
    pub target: Option<(&'a str, &'a [u8])>,
}

impl<'a> From<(&'a str, &'a [u8])> for Chap<'a> {
    /// One-way CHAP: spit proves itself and the target does not.
    fn from((user, secret): (&'a str, &'a [u8])) -> Self {
        Chap {
            user,
            secret,
            target: None,
        }
    }
}

/// `Chap`, owned: what `chap_from_config` read.
#[derive(Clone)]
pub struct ChapSecrets {
    pub user: String,
    pub secret: Vec<u8>,
    pub target: Option<(String, Vec<u8>)>,
}

impl ChapSecrets {
    pub fn chap(&self) -> Chap<'_> {
        Chap {
            user: &self.user,
            secret: &self.secret,
            target: self
                .target
                .as_ref()
                .map(|(user, secret)| (user.as_str(), secret.as_slice())),
        }
    }

    /// spit's half alone.
    pub fn one_way(&self) -> (&str, &[u8]) {
        (&self.user, &self.secret)
    }
}

impl From<Chap<'_>> for ChapSecrets {
    fn from(c: Chap<'_>) -> Self {
        ChapSecrets {
            user: c.user.to_string(),
            secret: c.secret.to_vec(),
            target: c.target.map(|(u, s)| (u.to_string(), s.to_vec())),
        }
    }
}

/// The CHAP credentials: --chap-user, and the secret from --chap-secret-file or from an environment
/// variable (--chap-secret-env, else SPIT_CHAP_SECRET), never the command line; with --chap-target-user,
/// mutual CHAP, the target's secret the same way (SPIT_CHAP_TARGET_SECRET). Says which it used.
pub fn chap_from_config(config: &Config) -> Result<Option<ChapSecrets>> {
    let target_secret_given =
        config.chap_target_secret_file.is_some() || config.chap_target_secret_env.is_some();
    if config.chap_target_user.is_none() && target_secret_given {
        return Err("a target CHAP secret needs --chap-target-user NAME".into());
    }
    let Some(user) = &config.chap_user else {
        if config.chap_secret_file.is_some() || config.chap_secret_env.is_some() {
            return Err("a CHAP secret needs --chap-user NAME".into());
        }
        if config.chap_target_user.is_some() {
            return Err(
                "mutual CHAP needs --chap-user NAME as well as --chap-target-user: the target \
                 checks spit, then spit checks the target"
                    .into(),
            );
        }
        return Ok(None);
    };
    let (secret, from) = secret_from(
        &config.chap_secret_file,
        &config.chap_secret_env,
        SECRET_ENV,
        "--chap-secret",
        "--chap-user needs a secret",
    )?;
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| println!("# CHAP secret from {from}"));
    let target = match &config.chap_target_user {
        None => None,
        Some(target_user) => {
            let (target_secret, from) = secret_from(
                &config.chap_target_secret_file,
                &config.chap_target_secret_env,
                TARGET_SECRET_ENV,
                "--chap-target-secret",
                "--chap-target-user needs the target's secret",
            )?;
            if target_secret == secret {
                return Err(
                    "the target's CHAP secret is spit's own: mutual CHAP needs a different \
                            secret each way (RFC 7143 9.2.1)"
                        .into(),
                );
            }
            static TARGET_SAID: std::sync::Once = std::sync::Once::new();
            TARGET_SAID.call_once(|| {
                println!(
                    "# mutual CHAP: the target must answer as {target_user}, with the secret from {from}"
                )
            });
            Some((target_user.clone(), target_secret))
        }
    };
    Ok(Some(ChapSecrets {
        user: user.clone(),
        secret,
        target,
    }))
}

/// A secret from `file`, else from the environment variable `env` names, else from `default`, and where it
/// came from. `flag` is the stem of the two flags (--chap-secret or --chap-target-secret); `missing`
/// starts the error when the variable is not set.
fn secret_from(
    file: &Option<PathBuf>,
    env: &Option<String>,
    default: &str,
    flag: &str,
    missing: &str,
) -> Result<(Vec<u8>, String)> {
    match (file, env) {
        (Some(_), Some(_)) => Err(format!("give {flag}-file or {flag}-env, not both")),
        (Some(file), None) => Ok((
            read_secret(file)?,
            format!("{flag}-file={}", file.display()),
        )),
        (None, named) => {
            let name = named.as_deref().unwrap_or(default);
            Ok((
                secret_from_env(name, flag, missing)?,
                format!("{flag}-env={name}"),
            ))
        }
    }
}

/// The secret in environment variable `name`.
fn secret_from_env(name: &str, flag: &str, missing: &str) -> Result<Vec<u8>> {
    let missing = || {
        format!(
            "{missing}: {flag}-file FILE, or the environment variable {name} ({flag}-env NAME \
             names another), which is not set"
        )
    };
    let value = std::env::var(name).map_err(|e| match e {
        std::env::VarError::NotPresent => missing(),
        std::env::VarError::NotUnicode(_) => format!("{name} is not valid UTF-8"),
    })?;
    let secret = value.trim_end_matches(['\n', '\r']).as_bytes().to_vec();
    if secret.is_empty() {
        return Err(format!("{name} is empty"));
    }
    Ok(secret)
}

/// The CHAP secret, read from a file that only its owner may read.
pub fn read_secret(path: &FsPath) -> Result<Vec<u8>> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(path)
            .map_err(|e| format!("{}: {e}", path.display()))?
            .permissions()
            .mode();
        if mode & 0o077 != 0 {
            return Err(format!("{} must be mode 0600 or stricter", path.display()));
        }
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let secret = text.trim_end_matches(['\n', '\r']).as_bytes().to_vec();
    if secret.is_empty() {
        return Err(format!("{} is empty", path.display()));
    }
    Ok(secret)
}

/// Logs in without security first. Only a target that answers with an authentication failure gets the
/// CHAP credentials, so a no-auth target never sees CHAP; with --chap-target-user the CHAP is mutual, and
/// the login fails unless the target proves itself too. A target that wants CHAP when none was given, or
/// refuses the CHAP given, says so and what to do.
pub fn login_with_fallback(
    path: &Path,
    initiator: &str,
    chap: Option<Chap<'_>>,
    digest: &str,
) -> Result<Session> {
    // The path's session keeps its ISID at every login; a path without one gets a new one.
    let isid = path.isid.unwrap_or_else(random_isid);
    let plain = login_as(
        &path.portal,
        &path.target,
        initiator,
        isid,
        None,
        digest,
        CHAP_OFFER,
    );
    match plain {
        Ok(session) => Ok(session.for_lun(path)),
        Err(e) if e.contains("authentication failure") => match chap {
            None => Err(format!("{e}: {NEEDS_CHAP}")),
            Some(chap) => login_chap_as(&path.portal, &path.target, initiator, isid, chap, digest)
                .map(|s| s.for_lun(path))
                .map_err(|e| chap_failure(&e, chap, "")),
        },
        Err(e) => Err(e),
    }
}

/// What a CHAP login that failed says, `what` (such as "discovery: ") before the advice: that the target
/// refused spit's CHAP, or its mutual CHAP, and what to check; or that the target did not prove itself.
pub fn chap_failure(e: &str, chap: Chap<'_>, what: &str) -> String {
    if e.starts_with(MUTUAL_FAILED) {
        return format!("{what}{e}: {TARGET_UNPROVEN}");
    }
    if !e.contains("authentication failure") {
        return e.to_string();
    }
    match chap.target {
        None => format!(
            "{e}: {what}{CHAP_REFUSED} {}; {CHECK_CHAP}, or if it requires mutual CHAP, {GIVE_MUTUAL}",
            chap.user
        ),
        Some((target, _)) => format!(
            "{e}: {what}{MUTUAL_REFUSED} {}, the target as {target}; {CHECK_MUTUAL}",
            chap.user
        ),
    }
}

/// What a login refused for want of CHAP says to do.
pub const NEEDS_CHAP: &str = "the target needs CHAP; give --chap-user NAME, and the secret in SPIT_CHAP_SECRET or --chap-secret-file FILE";
/// What a refused CHAP login says, before the user name.
pub const CHAP_REFUSED: &str = "the target refused CHAP as";
pub const CHECK_CHAP: &str = "check --chap-user and the secret";
const GIVE_MUTUAL: &str =
    "give --chap-target-user NAME and the target's secret in SPIT_CHAP_TARGET_SECRET";
/// What a refused mutual CHAP login says, before the user names.
pub const MUTUAL_REFUSED: &str = "the target refused mutual CHAP as";
const CHECK_MUTUAL: &str = "check --chap-user, --chap-target-user and both secrets, and that the \
    target has mutual CHAP set up";
/// How the errors of the target's half of mutual CHAP start.
pub const MUTUAL_FAILED: &str = "mutual CHAP:";
/// Why spit stops when the target's half of mutual CHAP fails.
pub const TARGET_UNPROVEN: &str = "the target did not prove itself, so spit did not log in: it may \
    not be the target it claims to be, or --chap-target-user or the target's secret is wrong";

/// How a login authenticated, for the `authentication:` spit prints for every path: none, or CHAP, its
/// algorithm and user, and the target's name when it proved itself too (mutual CHAP).
pub fn authentication(negotiated: &Negotiated, chap_user: Option<&str>) -> String {
    match (negotiated.chap_algorithm, chap_user) {
        (Some(algorithm), user) => {
            let user = user.unwrap_or("?");
            let algorithm = algorithm_name(algorithm);
            match &negotiated.target_chap_name {
                Some(target) => {
                    format!("mutual CHAP ({algorithm}) as {user}, the target as {target}")
                }
                None => format!("CHAP ({algorithm}) as {user}"),
            }
        }
        (None, Some(_)) => {
            "none (the target did not ask for CHAP, so --chap-user was not used)".into()
        }
        (None, None) => "none".into(),
    }
}

/// Warns, on stderr, that spit logged in to `what` with no authentication.
pub fn warn_no_authentication(what: &str) {
    eprintln!("*warning* {what}: {NO_AUTHENTICATION}");
}

/// Why a login with no authentication is a warning.
pub const NO_AUTHENTICATION: &str = "spit logged in with no authentication. This is extremely bad: \
    anyone who can reach the portal can read and overwrite the LUN. Require CHAP on the target";

/// The name of a CHAP algorithm (CHAP_A, RFC 7143 12.1.3; 6 to 8 are later additions).
pub fn algorithm_name(algorithm: u32) -> String {
    match algorithm {
        5 => "MD5".into(),
        6 => "SHA-1".into(),
        7 => "SHA-256".into(),
        8 => "SHA3-256".into(),
        n => format!("CHAP_A {n}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authentication_says_none_or_which_chap() {
        let mut n = Negotiated::default();
        assert_eq!(authentication(&n, None), "none");
        assert!(
            authentication(&n, Some("alice")).starts_with("none (the target did not ask for CHAP")
        );
        n.chap_algorithm = Some(5);
        assert_eq!(authentication(&n, Some("alice")), "CHAP (MD5) as alice");
        n.chap_algorithm = Some(7);
        n.target_chap_name = Some("array".into());
        assert_eq!(
            authentication(&n, Some("alice")),
            "mutual CHAP (SHA-256) as alice, the target as array"
        );
    }

    #[test]
    fn chap_failures_say_what_to_check() {
        let one_way = Chap::from(("alice", &b"s"[..]));
        let refused = "login refused: status class 2 detail 1 (authentication failure)";
        let e = chap_failure(refused, one_way, "");
        assert!(
            e.contains("refused CHAP as alice") && e.contains("--chap-target-user"),
            "{e}"
        );
        let mutual = Chap {
            target: Some(("array", &b"t"[..])),
            ..one_way
        };
        let e = chap_failure(refused, mutual, "discovery: ");
        assert!(
            e.contains("discovery: the target refused mutual CHAP as alice, the target as array"),
            "{e}"
        );
        let e = chap_failure(
            "mutual CHAP: the target's CHAP_R is wrong (16 bytes)",
            mutual,
            "",
        );
        assert!(e.contains("did not prove itself"), "{e}");
        assert_eq!(
            chap_failure("connection reset", mutual, ""),
            "connection reset"
        );
    }
}
