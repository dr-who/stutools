//! What spit says to a command it cannot run: what is wrong, then the user's own command put right. A first
//! try is often a bare target name or address, a path or iscsi:// URL as other tools take them, iscsiadm's
//! options, fio's words, or a guessed or misspelt option.

use crate::iscsi::path::{is_iscsi_name, normalize_name};

/// The workload a command gets when it has none.
const SAMPLE: [&str; 2] = ["-c", "rs0k4q32j4"];
const SAMPLE_SECONDS: [&str; 2] = ["-t", "5"];
/// A disk in the examples.
const DISK: &str = if cfg!(windows) {
    r"\\.\PhysicalDrive1"
} else {
    "/dev/sdb"
};
/// Where a CHAP secret goes.
const SECRET: &str = "spit takes no CHAP secret on the command line, where ps and shell history \
                      show it: put it in SPIT_CHAP_SECRET, or a file for --chap-secret-file FILE";
/// Options the parser takes that the help does not name.
const UNLISTED: [&str; 5] = [
    "--iscsi-policy",
    "--cctv-drop-after",
    "--latency-out",
    "--help",
    "--version",
];

/// One of spit's long options.
fn known(flag: &str) -> bool {
    UNLISTED.contains(&flag) || super::help::options().any(|o| o == flag)
}

/// What a word on the command line looks like.
#[derive(Debug, PartialEq)]
enum Kind {
    /// `iscsi://[user[%secret]@]host[:port]/iqn[/lun]`: the `--iscsi` path it names.
    Url(String),
    /// HOST[:PORT]/IQN[/LUN], as `--iscsi` takes it.
    IscsiPath,
    IscsiName,
    NvmeName,
    Address,
    Workload,
    File,
    /// A word that may be a host name or a file name.
    HostOrFile,
    /// An iscsiadm mode or word: discovery, node, login...
    Iscsiadm,
    Help,
    Other,
}

fn kind(word: &str) -> Kind {
    let lower = word.to_ascii_lowercase();
    if lower.starts_with("iscsi://") {
        let rest = &word["iscsi://".len()..];
        let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
        return Kind::Url(rest.trim_end_matches('/').to_string());
    }
    if let Some((host, rest)) = word.split_once('/')
        && !host.is_empty()
        && is_iscsi_name(&normalize_name(rest.split('/').next().unwrap_or("")))
    {
        return Kind::IscsiPath;
    }
    if is_iscsi_name(&normalize_name(word)) {
        return Kind::IscsiName;
    }
    if lower.starts_with("nqn.") && word.len() > 4 {
        return Kind::NvmeName;
    }
    let iscsiadm = [
        "discovery",
        "discover",
        "sendtargets",
        "st",
        "node",
        "session",
        "login",
        "logout",
        "iface",
    ];
    if iscsiadm.contains(&lower.as_str()) {
        return Kind::Iscsiadm;
    }
    if ["help", "?", "/?", "usage"].contains(&lower.as_str()) {
        return Kind::Help;
    }
    if is_address(word) {
        return Kind::Address;
    }
    if is_file(word) {
        return Kind::File;
    }
    if word.starts_with(['r', 'w']) && super::workload::workload(word).is_ok() {
        return Kind::Workload;
    }
    if word.contains('.')
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Kind::HostOrFile;
    }
    Kind::Other
}

/// An IP address, `[IPv6]` or a host with a port, or localhost: a portal, not a file.
fn is_address(word: &str) -> bool {
    if word.parse::<std::net::IpAddr>().is_ok() || word.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if let Some(rest) = word.strip_prefix('[') {
        return rest.split_once(']').is_some_and(|(addr, port)| {
            addr.parse::<std::net::Ipv6Addr>().is_ok()
                && (port.is_empty() || port.strip_prefix(':').is_some_and(is_port))
        });
    }
    word.rsplit_once(':').is_some_and(|(host, port)| {
        is_port(port)
            && !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    })
}

fn is_port(text: &str) -> bool {
    !text.is_empty() && text.len() <= 5 && text.bytes().all(|b| b.is_ascii_digit())
}

/// A portal as `--portal` takes it: a bare IPv6 address in brackets.
fn portal(word: &str) -> String {
    if word.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{word}]")
    } else {
        word.to_string()
    }
}

/// A device or file: a path that exists, or that is written as one.
fn is_file(word: &str) -> bool {
    let b = word.as_bytes();
    word.starts_with(['/', '~', '\\'])
        || word.starts_with("./")
        || word.starts_with("../")
        || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b"\\/".contains(&b[2]))
        || std::path::Path::new(word).exists()
}

/// Words, quoted for a shell where they need it.
fn shell(words: &[String]) -> String {
    words
        .iter()
        .map(|w| {
            if !w.is_empty()
                && w.chars()
                    .all(|c| c.is_ascii_alphanumeric() || r"-_.,:/=@%+[]\".contains(c))
            {
                w.clone()
            } else {
                format!("'{}'", w.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Rows of a label and a command, the commands lined up so each copies cleanly.
fn rows(rows: &[(&str, String)]) -> String {
    let width = rows.iter().map(|(label, _)| label.len()).max().unwrap_or(0) + 1;
    rows.iter()
        .map(|(label, command)| format!("\n  {:<width$} {command}", format!("{label}:")))
        .collect()
}

fn words(list: &[&str]) -> Vec<String> {
    list.iter().map(|w| w.to_string()).collect()
}

/// The command with the option at `at` and its value replaced by `with`.
fn with(args: &[String], at: usize, with: &[&str]) -> Vec<String> {
    let mut out = args[..at].to_vec();
    out.extend(words(with));
    out.extend_from_slice(args.get(at + 2..).unwrap_or_default());
    out
}

/// A command's words, and what they reach.
struct Command(Vec<String>);

impl Command {
    fn position(&self, flags: &[&str]) -> Option<usize> {
        self.0.iter().position(|w| flags.contains(&w.as_str()))
    }

    fn value(&self, flags: &[&str]) -> Option<&str> {
        self.position(flags)
            .and_then(|i| self.0.get(i + 1))
            .map(String::as_str)
    }

    fn has(&self, flag: &str) -> bool {
        self.0.iter().any(|w| w == flag)
    }

    fn text(&self) -> String {
        format!("spit {}", shell(&self.0))
    }

    /// The command with the workload added, when it has none.
    fn running(&self) -> Command {
        let mut run = self.0.clone();
        if !self.has("-c") {
            run.extend(words(&SAMPLE));
            if !self.has("-t") {
                run.extend(words(&SAMPLE_SECONDS));
            }
        }
        Command(run)
    }

    /// The command without its workload (-c and -t): one that logs in and prints the LUN.
    fn logging_in(&self) -> Command {
        let mut kept = Vec::new();
        let mut words = self.0.iter();
        while let Some(w) = words.next() {
            if w == "-c" || w == "-t" {
                words.next();
            } else {
                kept.push(w.clone());
            }
        }
        Command(kept)
    }

    /// What the command with a workload does.
    fn runs(&self) -> &'static str {
        match (self.has("-c"), self.has("-t")) {
            (true, _) => "run it",
            (false, true) => "run random 4 KiB reads",
            (false, false) => "run 5 s of random 4 KiB reads",
        }
    }
}

/// The command as spit takes it: iscsiadm's options, and guessed or misspelt ones, put right; a secret left
/// out.
fn corrected(args: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut port = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let v = args
            .get(i + 1)
            .map(String::as_str)
            .filter(|v| !v.starts_with('-'));
        let k = v.map(kind);
        let with_value = 1 + usize::from(v.is_some());
        i += match a {
            // iscsiadm's mode, discovery type, iface and login: spit has no need of them.
            "-m" | "--mode" | "-I" | "--interface" => with_value,
            "-t" | "--type" if k == Some(Kind::Iscsiadm) => 2,
            "-l" | "--login" | "-u" | "--logout" | "--connect" | "--disconnect" | "-L"
            | "--loginall" => 1,
            "-T" | "--targetname" if k == Some(Kind::IscsiName) => {
                out.extend(words(&["--target", v.unwrap_or_default()]));
                2
            }
            "-p" if matches!(k, Some(Kind::Address | Kind::HostOrFile))
                && !is_precondition(v.unwrap_or_default()) =>
            {
                out.extend(["--portal".to_string(), portal(v.unwrap_or_default())]);
                2
            }
            "--port" if v.is_some_and(is_port) => {
                port = v;
                2
            }
            _ if a.starts_with("--") && !known(a) => match guess(a) {
                Some((_, _, meant)) if meant == SECRET => with_value,
                Some(("", _, _)) => with_value,
                Some((option, placeholder, _)) => {
                    out.push(option.into());
                    if v.is_none() && !placeholder.is_empty() {
                        out.push(placeholder.into());
                    }
                    1
                }
                None => {
                    out.push(typo(a).unwrap_or(a).into());
                    1
                }
            },
            _ => {
                out.push(a.into());
                1
            }
        };
    }
    if let Some(port) = port {
        let mut words = out.iter_mut().peekable();
        while let Some(w) = words.next() {
            if w == "--portal"
                && let Some(host) = words.next()
                && !host.contains(':')
            {
                host.push(':');
                host.push_str(port);
            }
        }
    }
    out
}

/// A value of spit's own -p (a precondition), not an address.
fn is_precondition(value: &str) -> bool {
    super::workload::workload(&format!("ws1x1{value}")).is_ok()
}

/// The closest of spit's options to a misspelt one.
fn typo(flag: &str) -> Option<&'static str> {
    let most = if flag.len() <= 7 { 1 } else { 2 };
    super::help::options()
        .chain(UNLISTED)
        .map(|o| (distance(flag, o), o))
        .filter(|(d, _)| *d <= most)
        .min_by_key(|(d, _)| *d)
        .map(|(_, o)| o)
}

/// Edits (insert, delete, change, or swap two letters side by side) from `a` to `b`.
fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut d = vec![vec![0; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let change = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + change);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// The commands to type: the command, with HOST where it has a target but no address, IQN where it has an
/// address and a workload but no target.
fn offer(args: Vec<String>) -> String {
    let mut c = Command(args);
    // --iscsi HOST is a portal: with a target or a workload, --portal HOST.
    if let Some(i) = c.position(&["--iscsi", "--scsi"])
        && c.0.get(i + 1).is_some_and(|v| !v.contains('/'))
        && (c.has("--target") || c.has("-c"))
    {
        c.0[i] = "--portal".into();
    }
    let target = c.has("--target")
        || c.value(&["--iscsi", "--scsi"])
            .is_some_and(|v| v.contains('/'));
    let address = c
        .value(&["--portal"])
        .or_else(|| c.value(&["--iscsi", "--scsi"]).filter(|v| !v.contains('/')));
    let first = address.map(|a| a.split(',').next().unwrap_or(a).to_string());
    let nvme = c
        .value(&["--target"])
        .is_some_and(|t| t.to_ascii_lowercase().starts_with("nqn."));
    let lister = if nvme { "--nvme" } else { "--iscsi" };
    if target {
        let mut list = None;
        if address.is_none()
            && let Some(i) = c.position(&["--target"])
        {
            let at = (i + 2).min(c.0.len());
            c.0.splice(at..at, words(&["--portal", "HOST"]));
            list = Some(format!("spit {lister} HOST"));
        }
        let mut out = if c.has("-c") {
            vec![("run it", c.text())]
        } else {
            vec![
                ("log in and print the LUN", c.logging_in().text()),
                (c.runs(), c.running().text()),
            ]
        };
        if let Some(list) = list {
            out.push(("list a portal's targets", list));
        }
        return rows(&out);
    }
    if let Some(first) = first {
        let listing = format!("spit {lister} {first}");
        if c.has("-c") {
            let at = c.position(&["--portal"]).unwrap_or(0);
            c.0.splice(at..at, words(&["--target", "IQN"]));
            return rows(&[("list its targets", listing), ("run on one", c.text())]);
        }
        let mut one = c.logging_in();
        if !one.has("--target") {
            let at = one
                .position(&["--portal", "--iscsi", "--scsi"])
                .unwrap_or(0);
            one.0[at] = "--portal".into();
            one.0.splice(at..at, words(&["--target", "IQN"]));
        }
        return rows(&[
            ("list its targets and LUNs", listing),
            ("log in to one, print the LUN", one.text()),
            (one.runs(), one.running().text()),
        ]);
    }
    if c.has("-f") || c.has("-F") {
        return rows(&[(c.runs(), c.running().text())]);
    }
    String::new()
}

/// Words given where an option belongs (`bare`), with the rest of the command (`others`).
pub(super) fn bare_words(bare: &[String], others: &[String]) -> String {
    let kinds: Vec<Kind> = bare.iter().map(|w| kind(w)).collect();
    let first = |want: &dyn Fn(&Kind) -> bool| bare.iter().zip(&kinds).find(|(_, k)| want(k));
    // The bare words as options, the user's own after them.
    let mut command = Vec::new();
    let mut said = Vec::new();
    let mut secret = false;
    for (word, k) in bare.iter().zip(&kinds) {
        let (option, value) = match k {
            Kind::Url(path) => {
                secret |= word.contains('@');
                // The URL is not repeated: it may carry a CHAP secret.
                said.push(
                    "an iscsi:// URL: spit takes its HOST[:PORT]/IQN[/LUN] with --iscsi".into(),
                );
                ("--iscsi", path.clone())
            }
            Kind::IscsiPath => {
                said.push(format!(
                    "{word} is an iSCSI path: spit takes it with --iscsi"
                ));
                ("--iscsi", word.clone())
            }
            Kind::IscsiName | Kind::NvmeName => {
                let what = if *k == Kind::NvmeName {
                    "an NVMe/TCP subsystem"
                } else {
                    "an iSCSI target"
                };
                said.push(format!(
                    "{word} is {what}: spit takes its name with --target"
                ));
                ("--target", word.clone())
            }
            Kind::Address => {
                said.push(format!("{word} is an address: spit takes it with --portal"));
                ("--portal", portal(word))
            }
            Kind::Workload => {
                said.push(format!("{word} is a workload: spit takes it with -c"));
                ("-c", word.clone())
            }
            Kind::File => {
                said.push(format!(
                    "{word}: spit takes a disk or file with -f (a w in the workload writes to it)"
                ));
                ("-f", word.clone())
            }
            _ => continue,
        };
        command.extend([option.to_string(), value]);
    }
    command.extend_from_slice(others);
    if !said.is_empty() {
        let mut out = said.join("; ");
        let offered = offer(corrected(&command));
        if offered.is_empty() {
            // A workload alone: on what?
            let run = |on: &[&str]| {
                let mut c = words(on);
                c.extend_from_slice(&command);
                Command(c).text()
            };
            out += &rows(&[
                (
                    "on an iSCSI LUN",
                    run(&["--target", "IQN", "--portal", "HOST"]),
                ),
                ("on a disk or file", run(&["-f", DISK])),
            ]);
        } else {
            out += &offered;
        }
        if secret {
            out += &format!("\n  CHAP: --chap-user NAME; {SECRET}");
        }
        return out;
    }
    if let Some((word, _)) = first(&|k| *k == Kind::HostOrFile) {
        let mut on_file = words(&["-f", word]);
        on_file.extend_from_slice(others);
        let on_file = Command(on_file);
        return format!("{word}: a target's address, or a file?")
            + &rows(&[
                (
                    "an address: list its targets",
                    format!("spit --iscsi {word}"),
                ),
                ("a file: run on it", on_file.running().text()),
            ]);
    }
    if let Some((word, _)) = first(&|k| *k == Kind::Iscsiadm) {
        return format!("{word}: {}", iscsiadm(others));
    }
    if first(&|k| *k == Kind::Help).is_some() {
        return "spit -h shows examples; spit --help all, every option".into();
    }
    format!(
        "{}: not an option (they start with -); spit -h shows examples",
        shell(bare)
    )
}

/// iscsiadm's command, as spit does it; its modes in general when the command names no target or portal.
fn iscsiadm(args: &[String]) -> String {
    let said = "spit is its own initiator, without iscsiadm's modes";
    let offered = offer(corrected(args));
    if !offered.is_empty() {
        return format!("{said}{offered}");
    }
    let sample = Command(words(&["--target", "IQN", "--portal", "HOST"]));
    format!("{said}; it does so")
        + &rows(&[
            (
                "discovery (-m discovery -t st -p HOST)",
                "spit --iscsi HOST".into(),
            ),
            ("log in (-m node -T IQN -p HOST --login)", sample.text()),
            (sample.runs(), sample.running().text()),
        ])
}

/// spit's option for one it does not have: (the option, a placeholder for its value, what it is). No
/// option: there is no one option for it.
fn guess(flag: &str) -> Option<(&'static str, &'static str, &'static str)> {
    Some(match flag {
        "--iqn" | "--target-iqn" | "--target-name" | "--tgt" | "--name" => {
            ("--target", "IQN", "the target's name")
        }
        "--host" | "--hostname" | "--ip" | "--address" | "--addr" | "--server" | "--target-ip"
        | "--portal-ip" | "--target-portal" | "--target-address" => {
            ("--portal", "HOST", "the target's address, HOST[:PORT]")
        }
        "--port" => (
            "",
            "",
            "the port goes on the address: --portal HOST:PORT (3260 by default)",
        ),
        "--initiator" | "--initiator-name" | "--initiatorname" | "--iname" => (
            "--initiator-iqn",
            "IQN",
            "spit's own iSCSI name, for the target's ACL",
        ),
        "--user"
        | "--username"
        | "--chap"
        | "--chap-name"
        | "--chap-username"
        | "--chapuser"
        | "--chap-initiator-user" => ("--chap-user", "NAME", "the CHAP name"),
        "--password" | "--pass" | "--passwd" | "--secret" | "--chap-secret" | "--chap-password"
        | "--chapsecret" | "--chap-pass" => ("", "", SECRET),
        "--discover" | "--discovery" | "--list" | "--scan" | "--sendtargets" | "--send-targets"
        | "--targets" => (
            "--iscsi",
            "HOST",
            "how spit lists a portal's targets and LUNs",
        ),
        "--workload" | "--io" | "--job" | "--rw" | "--readwrite" | "--pattern" => (
            "-c",
            "rs0k4q32j4",
            "the workload: rs0k4q32j4 is random 4 KiB reads, 32 deep, 4 workers",
        ),
        "--time" | "--duration" | "--seconds" | "--runtime" => {
            ("-t", "5", "the run's seconds (or 5m, 2h)")
        }
        "--device" | "--dev" | "--file" | "--filename" | "--disk" => ("-f", DISK, "a disk or file"),
        "--lun-id" | "--lunid" | "--lun-number" => ("--lun", "N", "the iSCSI LUN, 0 by default"),
        "--verify" => (
            "-v",
            "",
            "how spit reads back every block written, after the run",
        ),
        "--threads" | "--workers" | "--jobs" | "--numjobs" => (
            "",
            "",
            "workers are j in the workload, -c rs0k4j8; they share the target's sessions",
        ),
        "--iodepth" | "--qd" | "--queue-depth" | "--depth" => {
            ("", "", "the queue depth is q in the workload: -c rs0k4q32")
        }
        "--bs" | "--block-size" | "--blocksize" => (
            "",
            "",
            "the block size is k in the workload: -c rs0k64 for 64 KiB",
        ),
        _ => return None,
    })
}

/// An option spit does not have, at `at` in the command: what the user likely meant, and the command put
/// right. A secret given with it is not repeated.
pub(super) fn unknown_option(args: &[String], at: usize) -> String {
    let flag = args[at].as_str();
    let fixed = offer(corrected(args));
    match (flag, guess(flag)) {
        ("-m" | "--mode" | "-l" | "--login" | "-L" | "--loginall", _) => {
            format!("{flag}: {}", iscsiadm(args))
        }
        (_, Some(("", _, meant))) => format!("{flag} is not one of spit's options: {meant}{fixed}"),
        (_, Some((option, _, meant))) => {
            format!("{flag} is not one of spit's options: {option} is {meant}{fixed}")
        }
        (_, None) => match typo(flag).filter(|_| flag.starts_with("--")) {
            Some(meant) => format!("{flag} is not one of spit's options: {meant}?{fixed}"),
            None => format!(
                "{flag} is not one of spit's options; spit -h shows examples, spit --help all every option"
            ),
        },
    }
}

/// An option at the end of the command, given no value: what it takes, or what the user likely meant.
pub(super) fn no_value(args: &[String], at: usize) -> String {
    let flag = args[at].as_str();
    if flag.starts_with("--") && !known(flag) || guess(flag).is_some() || flag == "-m" {
        return unknown_option(args, at);
    }
    missing_value(flag)
}

/// An option given no value: what it takes.
pub(super) fn missing_value(flag: &str) -> String {
    let takes = match flag {
        "-c" => {
            "a workload, e.g. -c rs0k4q32j4: r reads (w writes, rw both), s0 random (s1 \
             sequential), k4 4 KiB, q32 deep, j4 workers"
        }
        "--target" => {
            "the target's name, e.g. --target iqn.2026-10.com.example:lun; spit --iscsi HOST lists them"
        }
        "--portal" => "the target's address, HOST[:PORT], e.g. --portal 10.0.0.1",
        "--iscsi" | "--scsi" => "HOST[:PORT], to list its targets, or HOST/IQN[/LUN], to log in",
        "--nvme" | "--nvmeof" => "HOST[:PORT], to list its subsystems, or HOST/NQN[/NSID]",
        "-f" => "a disk or file",
        "-t" => "the run's seconds, e.g. -t 30 (or 5m, 2h)",
        "--lun" => "the LUN's number, e.g. --lun 1",
        "--chap-user" => {
            "the CHAP name; the secret goes in SPIT_CHAP_SECRET or --chap-secret-file FILE"
        }
        _ => "a value; spit --help all says what",
    };
    format!("{flag} needs {takes}")
}

/// A value that belongs to another option, or to another tool's option of the same letter: what is wrong,
/// and the command put right.
pub(super) fn misplaced(args: &[String], at: usize) -> Option<String> {
    let (flag, value) = (args[at].as_str(), args.get(at + 1)?.as_str());
    let k = kind(value);
    let file = || !std::path::Path::new(value).exists();
    let swap = |other: &str, want: &dyn Fn(&Kind) -> bool| {
        let i = args.iter().position(|a| a == other)?;
        let v = args.get(i + 1).filter(|v| want(&kind(v)))?;
        let mut out = args.to_vec();
        out[at + 1] = v.clone();
        out[i + 1] = value.to_string();
        Some(out)
    };
    let (said, fixed) = match (flag, &k) {
        // The URL is not repeated: it may carry a CHAP secret.
        ("-f" | "-F" | "--iscsi" | "--scsi" | "--target" | "--portal", Kind::Url(path)) => (
            format!(
                "{flag} takes no iscsi:// URL: spit takes its HOST[:PORT]/IQN[/LUN] with --iscsi"
            ),
            with(args, at, &["--iscsi", path]),
        ),
        ("-f" | "-F", Kind::IscsiName | Kind::NvmeName) if file() => (
            format!("{flag} {value}: a target, not a disk or file: spit takes it with --target"),
            with(args, at, &["--target", value]),
        ),
        ("-f" | "-F", Kind::IscsiPath) if file() => (
            format!(
                "{flag} {value}: an iSCSI path, not a disk or file: spit takes it with --iscsi"
            ),
            with(args, at, &["--iscsi", value]),
        ),
        ("-T", Kind::IscsiName) => (
            format!(
                "-T {value}: spit's -T is the I/O timeout; a target (iscsiadm's -T) is --target"
            ),
            args.to_vec(),
        ),
        ("-p", Kind::Address | Kind::HostOrFile) if !is_precondition(value) => (
            format!(
                "-p {value}: spit's -p preconditions; a target's address (iscsiadm's -p) is --portal"
            ),
            args.to_vec(),
        ),
        ("-t", Kind::Iscsiadm) => (
            format!(
                "-t {value}: spit's -t is the run's seconds; iscsiadm's -t {value} is spit --iscsi"
            ),
            args.to_vec(),
        ),
        ("--iscsi" | "--scsi", Kind::IscsiName) => (
            format!("--iscsi {value}: a target name, without the address it is on"),
            with(args, at, &["--target", value]),
        ),
        ("--nvme" | "--nvmeof", Kind::NvmeName) => (
            format!("{flag} {value}: a subsystem name, without the address it is on"),
            with(args, at, &["--target", value]),
        ),
        ("--target", Kind::Address) => (
            format!(
                "--target {value} is an address: spit takes a target's name with --target, its address with --portal"
            ),
            swap("--portal", &|k| {
                matches!(k, Kind::IscsiName | Kind::NvmeName)
            })
            .unwrap_or_else(|| {
                // With an address of its own, the command wants a target name here.
                let name = if args.iter().any(|a| a == "--portal") {
                    ["--target", "IQN"]
                } else {
                    ["--portal", value]
                };
                with(args, at, &name)
            }),
        ),
        ("--target", Kind::IscsiPath) => (
            format!("--target {value}: a path with its address; spit takes it with --iscsi"),
            with(args, at, &["--iscsi", value]),
        ),
        ("--portal", Kind::IscsiName | Kind::NvmeName) => (
            format!(
                "--portal {value} is a target name: spit takes it with --target, the address with --portal"
            ),
            swap("--target", &|k| *k == Kind::Address).unwrap_or_else(|| {
                // With a target of its own, the command wants an address here.
                let address = if args.iter().any(|a| a == "--target") {
                    ["--portal", "HOST"]
                } else {
                    ["--target", value]
                };
                with(args, at, &address)
            }),
        ),
        _ => return None,
    };
    Some(said + &offer(corrected(&fixed)))
}

/// A workload spit could not read: fio's name for it, or how one is written.
pub(super) fn workload(value: &str, error: &str) -> String {
    let spit = match value.to_ascii_lowercase().as_str() {
        "read" | "seqread" | "sequential-read" => "rs1k4",
        "write" | "seqwrite" | "sequential-write" => "ws1k4",
        "randread" | "random-read" | "randomread" => "rs0k4",
        "randwrite" | "random-write" | "randomwrite" => "ws0k4",
        "rw" | "readwrite" => "rws1k4",
        "randrw" | "random" | "mixed" => "rws0k4",
        "4k" | "4kb" | "4kib" => "rs0k4",
        _ => "",
    };
    if !spit.is_empty() {
        return format!(
            "-c {value}: spit's is -c {spit}; add q32 for 32 deep, j4 for 4 workers \
             (r reads, w writes; s0 random, s1 sequential; k4 4 KiB)"
        );
    }
    format!(
        "-c {value}: {}. A workload is letters and numbers: -c rs0k4q32j4 is r reads (w writes, rw \
         both), s0 random (s1 sequential), k4 4 KiB, q32 deep, j4 workers; spit --help all lists \
         every letter",
        error.trim_end()
    )
}

/// A Windows drive root (`E:`, `E:\`) or a directory: a file system, not a disk or file.
pub(super) fn is_file_system(path: &std::path::Path) -> bool {
    let b = path.as_os_str().as_encoded_bytes();
    let drive = b.len() >= 2
        && b.len() <= 3
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && b.get(2).is_none_or(|c| b"\\/".contains(c));
    (cfg!(windows) && drive) || path.is_dir()
}

/// `-f` on a file system: spit runs on test files in it, made with -F and sized with -G.
pub(super) fn file_system(path: &str, args: &[String]) -> String {
    let b = path.as_bytes();
    let drive = cfg!(windows) && b.len() <= 3 && b.get(1) == Some(&b':');
    let what = if drive {
        "a drive with a filesystem"
    } else {
        "a directory"
    };
    // A drive's volume itself, read-only: Windows takes no raw writes from spit.
    let volume = drive.then(|| {
        (
            "or read the volume itself (Administrator)",
            format!(r"spit -f \\.\{} -c rs0k4q32j4 -t 5", &path[..2]),
        )
    });
    let mut c = Command(Vec::new());
    let mut given = args.iter();
    while let Some(w) = given.next() {
        match given.as_slice().first() {
            Some(v) if w == "-f" && v == path => {
                c.0.extend(["-F".to_string(), path.to_string()]);
                given.next();
            }
            _ => c.0.push(w.clone()),
        }
    }
    if !c.has("-G") {
        c.0.extend(words(&["-G", "4GiB"]));
    }
    let workload = c
        .value(&["-c"])
        .and_then(|v| super::workload::workload(v).ok());
    let workers = workload.as_ref().map_or(4, |w| w.workers);
    let writes_only = workload.as_ref().is_some_and(|w| w.read_probability == 0.);
    let mut out = format!(
        "{path} is {what}: spit runs on test files in it, -F {path} (spit.0001, ...), sized with -G"
    );
    if writes_only {
        return out + &rows(&[("run it", c.text())]);
    }
    let mut once = c.logging_in();
    let j = if workers > 1 {
        format!("j{workers}")
    } else {
        String::new()
    };
    once.0.extend(["-c".to_string(), format!("ws1k64q32{j}x1")]);
    let mut lines = vec![
        ("write them once, in order", once.text()),
        (c.runs(), c.running().text()),
    ];
    lines.extend(volume);
    out += &rows(&lines);
    out
}

/// Nothing to run on: no target, disk or file.
pub(super) fn nothing_to_run(others: &[String]) -> String {
    let on = |words_before: &[&str]| {
        let mut c = words(words_before);
        c.extend_from_slice(others);
        let c = Command(c);
        (c.runs(), c.running().text())
    };
    let (lun, disk) = (
        on(&["--target", "IQN", "--portal", "HOST"]),
        on(&["-f", DISK]),
    );
    "nothing to run on: give an iSCSI target, or a disk or file".to_string()
        + &rows(&[
            ("list a portal's targets", "spit --iscsi HOST".into()),
            (&format!("{} on a LUN", lun.0), lun.1),
            (&format!("{} on a disk", disk.0), disk.1),
        ])
}

/// A disk or file with no workload.
pub(super) fn no_workload(flag: &str, file: &str, args: &[String]) -> String {
    format!("{flag} {file} needs a workload, -c (a w in it writes to {file})")
        + &offer(args.to_vec())
}

/// An address with a workload, and no target on it.
pub(super) fn which_target(host: &str, args: &[String]) -> String {
    format!("{host}: which target? give it with --target, or --iscsi {host}/IQN")
        + &offer(args.to_vec())
}

/// A target with no address.
pub(super) fn no_portal(name: &str, args: &[String]) -> String {
    format!("--target {name} needs --portal HOST[:PORT], the address it is on")
        + &offer(args.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: &str = "iqn.2026-10.com.example:lun";

    fn split(text: &str) -> Vec<String> {
        text.split_whitespace().map(String::from).collect()
    }

    /// The hint for a command as parse gives it.
    fn hint(command: &str) -> String {
        super::super::parse(split(command))
            .err()
            .unwrap_or_default()
    }

    #[test]
    fn words_are_told_apart() {
        assert_eq!(kind(T), Kind::IscsiName);
        assert_eq!(kind("IQN.2026-10.COM.EXAMPLE:LUN"), Kind::IscsiName);
        assert_eq!(kind("nqn.2014-08.org.nvmexpress:x"), Kind::NvmeName);
        assert_eq!(kind(&format!("10.0.0.1/{T}")), Kind::IscsiPath);
        assert_eq!(kind(&format!("10.0.0.1:3260/{T}/1")), Kind::IscsiPath);
        assert_eq!(
            kind(&format!("iscsi://alice%pw@10.0.0.1:3260/{T}/0")),
            Kind::Url(format!("10.0.0.1:3260/{T}/0"))
        );
        for a in [
            "10.0.0.1",
            "10.0.0.1:3260",
            "fd00::1",
            "[fd00::1]:3260",
            "san:3260",
            "localhost",
        ] {
            assert_eq!(kind(a), Kind::Address, "{a}");
        }
        assert_eq!(kind("/dev/sdb"), Kind::File);
        assert_eq!(kind(r"\\.\PhysicalDrive1"), Kind::File);
        assert_eq!(kind(r"D:\data\x.img"), Kind::File);
        assert_eq!(kind("rs0k4q32j4"), Kind::Workload);
        assert_eq!(kind("san.lab"), Kind::HostOrFile);
        assert_eq!(kind("discovery"), Kind::Iscsiadm);
        assert_eq!(kind("hello"), Kind::Other);
    }

    #[test]
    fn every_option_the_parser_takes_is_known_and_no_guess_is_one() {
        let source = include_str!("../cli.rs");
        let parse =
            &source[source.find("pub fn parse(").unwrap()..source.find("#[cfg(test)]").unwrap()];
        for flag in parse.split('"').filter(|w| {
            w.starts_with("--")
                && w.len() > 2
                && w.bytes()
                    .all(|b| b.is_ascii_lowercase() || b"-0123456789".contains(&b))
        }) {
            assert!(known(flag), "{flag}: name it in the help, or in UNLISTED");
            assert_eq!(guess(flag), None, "{flag}");
        }
    }

    /// Each first try, and a line its hint must hold.
    #[test]
    fn a_first_try_comes_back_as_the_command_put_right() {
        let disk = format!("spit -f {DISK} -c rs0k4");
        for (command, says) in [
            (
                T.to_string(),
                format!("log in and print the LUN:      spit --target {T} --portal HOST\n"),
            ),
            (
                T.to_string(),
                "list a portal's targets:       spit --iscsi HOST".into(),
            ),
            (
                format!("{T} -c rs0k4"),
                format!("run it:                  spit --target {T} --portal HOST -c rs0k4\n"),
            ),
            (
                format!("{T} 10.0.0.1"),
                format!("spit --target {T} --portal 10.0.0.1 -c rs0k4q32j4 -t 5"),
            ),
            (
                format!("-t 30 {T} 10.0.0.1"),
                format!(
                    "run random 4 KiB reads:   spit --target {T} --portal 10.0.0.1 -t 30 -c rs0k4q32j4"
                ),
            ),
            (
                format!("-t 30 {T}"),
                format!("log in and print the LUN: spit --target {T} --portal HOST\n"),
            ),
            (
                format!("--iscsi 10.0.0.1 {T}"),
                format!("spit --target {T} --portal 10.0.0.1\n"),
            ),
            (
                format!("--iscsi 10.0.0.1 --target {T}"),
                format!("spit --portal 10.0.0.1 --target {T}\n"),
            ),
            (
                format!("10.0.0.1 {T} rs0k4q32"),
                format!("spit --portal 10.0.0.1 --target {T} -c rs0k4q32"),
            ),
            (
                format!("--portal 10.0.0.1 {T}"),
                format!("spit --target {T} --portal 10.0.0.1\n"),
            ),
            (
                format!("--target {T} fd00::1"),
                format!("spit --portal [fd00::1] --target {T}\n"),
            ),
            (
                format!("--target {T} --chap-user alice"),
                format!("spit --target {T} --portal HOST --chap-user alice\n"),
            ),
            (
                format!("--iqn {T} --portal 10.0.0.1"),
                format!("spit --target {T} --portal 10.0.0.1\n"),
            ),
            (
                format!("--taget {T} --portal 10.0.0.1"),
                "--taget is not one of spit's options: --target?".into(),
            ),
            (
                format!("--protal 10.0.0.1 --target {T}"),
                format!("spit --portal 10.0.0.1 --target {T}\n"),
            ),
            (
                format!("--host 10.0.0.1 --port 3261 --target {T}"),
                format!("spit --portal 10.0.0.1:3261 --target {T}\n"),
            ),
            (
                format!("--iscsi {T} --portal 10.0.0.1"),
                format!("spit --target {T} --portal 10.0.0.1\n"),
            ),
            (
                format!("-f {T}"),
                format!("spit --target {T} --portal HOST\n"),
            ),
            (
                format!("--target 10.0.0.1 --portal {T}"),
                format!("spit --target {T} --portal 10.0.0.1\n"),
            ),
            (
                format!("--target 10.0.0.1/{T}/1"),
                format!("spit --iscsi 10.0.0.1/{T}/1\n"),
            ),
            (
                format!("10.0.0.1/{T}"),
                format!("spit --iscsi 10.0.0.1/{T} -c rs0k4q32j4 -t 5"),
            ),
            (
                "10.0.0.1".into(),
                "list its targets and LUNs:     spit --iscsi 10.0.0.1\n".into(),
            ),
            (
                "10.0.0.1".into(),
                "spit --target IQN --portal 10.0.0.1 -c rs0k4q32j4 -t 5".into(),
            ),
            (
                "--portal 10.0.0.1 -c rs0k4".into(),
                "run on one:       spit --target IQN --portal 10.0.0.1 -c rs0k4".into(),
            ),
            (
                "--iscsi 10.0.0.1 -c rs0k4".into(),
                "spit --target IQN --portal 10.0.0.1 -c rs0k4".into(),
            ),
            ("-c rs0k4".into(), disk.clone()),
            ("rs0k4".into(), disk),
            (
                format!("-m node -T {T} -p 10.0.0.1 --login"),
                format!("spit --target {T} --portal 10.0.0.1\n"),
            ),
            (
                "-m discovery -t sendtargets -p 10.0.0.1".into(),
                "list its targets and LUNs:     spit --iscsi 10.0.0.1\n".into(),
            ),
            (
                format!("-T {T} -p 10.0.0.1"),
                format!("spit --target {T} --portal 10.0.0.1\n"),
            ),
            (
                "-m".into(),
                "discovery (-m discovery -t st -p HOST):  spit --iscsi HOST".into(),
            ),
            ("discovery".into(), "spit --iscsi HOST".into()),
            (
                format!("--target {T} --portal 10.0.0.1 -c randread"),
                "spit's is -c rs0k4;".into(),
            ),
            (
                "-c".into(),
                "-c needs a workload, e.g. -c rs0k4q32j4".into(),
            ),
            (
                "--frob".into(),
                "--frob is not one of spit's options; spit -h".into(),
            ),
            ("--target".into(), "--target needs the target's name".into()),
            ("--iqn".into(), "spit --target IQN --portal HOST\n".into()),
            (
                "--threads 8 -f /dev/sdb -c rs0k4".into(),
                "spit -f /dev/sdb -c rs0k4".into(),
            ),
            (
                "-f /dev/sdb".into(),
                "spit -f /dev/sdb -c rs0k4q32j4 -t 5".into(),
            ),
            (
                "/dev/sdb".into(),
                "spit -f /dev/sdb -c rs0k4q32j4 -t 5".into(),
            ),
            (
                "san.lab".into(),
                "an address: list its targets: spit --iscsi san.lab".into(),
            ),
            (
                "-f .".into(),
                ". is a directory: spit runs on test files in it, -F .".into(),
            ),
            (
                "-f .".into(),
                "write them once, in order:     spit -F . -G 4GiB -c ws1k64q32j4x1\n".into(),
            ),
            (
                "-f . -c rs0k4j8".into(),
                "spit -F . -G 4GiB -c ws1k64q32j8x1\n".into(),
            ),
            (
                "-f . -c ws0".into(),
                "run it: spit -F . -c ws0 -G 4GiB".into(),
            ),
        ] {
            let said = hint(&command);
            assert!(
                said.contains(&says),
                "spit {command}\n{said}\n(wanted {says:?})"
            );
        }
    }

    #[test]
    fn a_secret_is_never_repeated() {
        let url = format!("iscsi://alice%hunter2@10.0.0.1/{T}/0");
        for command in [
            url.clone(),
            format!("--iscsi {url}"),
            format!("-f {url}"),
            format!("--target {T} --portal 10.0.0.1 --chap-user alice --chap-secret hunter2"),
            format!("--password hunter2 --iqn {T} --portal 10.0.0.1"),
            format!("--iqn {T} --portal 10.0.0.1 --password hunter2"),
        ] {
            let said = hint(&command);
            assert!(!said.contains("hunter2"), "spit {command}\n{said}");
        }
        let said = hint(&url);
        assert!(
            said.contains(&format!("spit --iscsi 10.0.0.1/{T}/0"))
                && said.contains("SPIT_CHAP_SECRET"),
            "{said}"
        );
        let said = hint(&format!(
            "--target {T} --portal 10.0.0.1 --chap-user alice --chap-secret hunter2"
        ));
        assert!(
            said.contains(&format!(
                "spit --target {T} --portal 10.0.0.1 --chap-user alice\n"
            )),
            "{said}"
        );
    }

    #[test]
    fn a_drive_is_a_file_system_on_windows_only() {
        use std::path::Path;
        for drive in ["d:", "D:\\", "d:/"] {
            assert_eq!(is_file_system(Path::new(drive)), cfg!(windows), "{drive}");
        }
        assert!(!is_file_system(Path::new("d:x")));
        assert!(is_file_system(Path::new(".")));
        if cfg!(windows) {
            let said = file_system("d:", &split("-f d:"));
            assert!(
                said.contains("spit -F d: -G 4GiB -c rs0k4q32j4 -t 5\n"),
                "{said}"
            );
            assert!(
                said.ends_with(r"spit -f \\.\d: -c rs0k4q32j4 -t 5"),
                "{said}"
            );
        }
    }

    #[test]
    fn a_misspelt_option_is_the_closest_one() {
        assert_eq!(typo("--protal"), Some("--portal"));
        assert_eq!(typo("--taget"), Some("--target"));
        assert_eq!(typo("--chapuser"), Some("--chap-user"));
        assert_eq!(typo("--complaince"), Some("--compliance"));
        assert_eq!(typo("--frobnicate"), None);
        assert_eq!(distance("ab", "ba"), 1);
    }
}
