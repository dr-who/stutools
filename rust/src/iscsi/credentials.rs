//! The CHAP credentials spit logs in with: both `--chap-user` and `--chap-secret-file`, or neither;
//! the secret is read from a file only its owner may read, never from the command line. A login that
//! may need them goes without security first and uses CHAP only when the target answers with an
//! authentication failure.

use super::login::{Negotiated, login};
use super::path::Path;
use super::session::Session;
use crate::{Result, cli::Config};
use std::path::Path as FsPath;

/// The environment variable the CHAP secret is read from when neither --chap-secret-file nor
/// --chap-secret-env is given.
pub const SECRET_ENV: &str = "SPIT_CHAP_SECRET";

/// The CHAP credentials: --chap-user, and the secret from --chap-secret-file or from an environment
/// variable (--chap-secret-env, else SPIT_CHAP_SECRET), never the command line. Says which it used.
pub fn chap_from_config(config: &Config) -> Result<Option<(String, Vec<u8>)>> {
    let Some(user) = &config.chap_user else {
        if config.chap_secret_file.is_some() || config.chap_secret_env.is_some() {
            return Err("a CHAP secret needs --chap-user NAME".into());
        }
        return Ok(None);
    };
    let (secret, from) = match (&config.chap_secret_file, &config.chap_secret_env) {
        (Some(_), Some(_)) => {
            return Err("give --chap-secret-file or --chap-secret-env, not both".into());
        }
        (Some(file), None) => (
            read_secret(file)?,
            format!("--chap-secret-file={}", file.display()),
        ),
        (None, named) => {
            let name = named.as_deref().unwrap_or(SECRET_ENV);
            (secret_from_env(name)?, format!("--chap-secret-env={name}"))
        }
    };
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| println!("# CHAP secret from {from}"));
    Ok(Some((user.clone(), secret)))
}

/// The CHAP secret in environment variable `name`.
fn secret_from_env(name: &str) -> Result<Vec<u8>> {
    let missing = || {
        format!(
            "--chap-user needs a secret: --chap-secret-file FILE, or the environment variable \
             {name} (--chap-secret-env NAME names another), which is not set"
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
/// CHAP credentials, so a no-auth target never sees CHAP. A target that wants CHAP when none was given,
/// or refuses the CHAP given, says so and what to do.
pub fn login_with_fallback(
    path: &Path,
    initiator: &str,
    chap: Option<(&str, &[u8])>,
    digest: &str,
) -> Result<Session> {
    match login(&path.portal, &path.target, initiator, None, digest) {
        Ok(session) => Ok(session.for_lun(path)),
        Err(e) if e.contains("authentication failure") => match chap {
            None => Err(format!("{e}: {NEEDS_CHAP}")),
            Some((user, _)) => login(&path.portal, &path.target, initiator, chap, digest)
                .map(|s| s.for_lun(path))
                .map_err(|e| {
                    if e.contains("authentication failure") {
                        format!("{e}: {} {user}; {CHECK_CHAP}", CHAP_REFUSED)
                    } else {
                        e
                    }
                }),
        },
        Err(e) => Err(e),
    }
}

/// What a login refused for want of CHAP says to do.
pub const NEEDS_CHAP: &str =
    "the target needs CHAP; give --chap-user NAME --chap-secret-file FILE (spit -h shows how)";
/// What a refused CHAP login says, before the user name.
pub const CHAP_REFUSED: &str = "the target refused CHAP as";
const CHECK_CHAP: &str = "check --chap-user and the secret in --chap-secret-file";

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
}
