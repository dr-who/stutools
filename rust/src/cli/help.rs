//! The text printed by -h and --help all.

use super::Backend;

/// The iSCSI and NVMe/TCP examples, printed by -h and by --help all.
const NETWORK: &str = r#"iSCSI and NVMe/TCP: spit is the initiator; each run uses one LUN.
  --target NAME   iqn., eui. or naa. (iSCSI); nqn. (NVMe)
  --portal HOST[:PORT][,HOST...]   port 3260 (NVMe/TCP 4420)
  --lun N         iSCSI LUN (default 0); --nsid N for NVMe (default: first)
  --initiator-iqn IQN  spit's name, for the target's ACL (default: see Auth)
  --chap-user NAME   CHAP; the secret in $SPIT_CHAP_SECRET or --chap-secret-file
  T=iqn.2026-10.com.example:lun I=iqn.2026-11.com.example   # used below

Discover (a row per LUN: paths, active/active or active/passive, ID, serial):
  spit --iscsi 10.0.0.1
  spit --portal 10.0.0.1,10.0.0.2,10.0.0.3
  spit --nvme 10.0.0.5:8009

Log in and do nothing (prints the LUN and each path's authentication):
  spit --target $T --portal 10.0.0.1
  spit --target $T --portal 10.0.0.1,10.0.0.2,10.0.0.3

Log in and run a workload (-v reads back every block written, after the run):
  spit --target $T --portal 10.0.0.1 -c rs0k4q32j4 -t 5
  spit --target $T --portal 10.0.0.1,10.0.0.2,10.0.0.3 -c rws0k4q32j8 -t 60 -v
  spit --target $T --portal 10.0.0.1,10.0.0.2 --policy fastest -c rs0k4 -t 30
  spit --target nqn.2026-10.com.example:subsys --portal 10.0.0.5 -c rs0k4 -t 5
  spit --target $T --portal 10.0.0.1 -c rs0k4 -t 1 -d 20  # print 20 commands

Log in and test compliance (RFC 7143, SPC, SBC; test LUNs only, it writes):
  spit --target $T --portal 10.0.0.1 --compliance
  spit --target $T --portal 10.0.0.1,10.0.0.2 --compliance --scsilevel 3..6
  spit --iscsi 10.0.0.1 --compliance --compliance-report r.adoc
  spit --iscsi 10.0.0.1/$T --compliance --initiator-iqn $I:a,$I:b,$I:c

@AUTH@
  export SPIT_CHAP_SECRET='the-secret'
  spit --target $T --portal 10.0.0.1 --chap-user alice
  spit --target $T --portal 10.0.0.1 --chap-user alice --chap-secret-file FILE
  spit --iscsi 10.0.0.1 --chap-user alice
  export SPIT_CHAP_TARGET_SECRET='its-secret'    # mutual CHAP
  spit --target $T --portal 10.0.0.1 --chap-user alice --chap-target-user array
  spit --target $T --portal 10.0.0.1 --initiator-iqn $I:host1

Other ways to name the paths (every --target at every --portal; one LUN):
  spit --target $T,iqn.2026-10.com.example:alias --portal 10.0.0.1,10.0.0.2
  spit --target $T --portal 10.0.0.1:3261 --lun 1 -c rs0k64 -t 10
  spit --iscsi 10.0.0.1/$T/1 --iscsi 10.0.0.2:3261/$T/1 -c rs0k64 -t 10
  spit --iscsi 10.0.0.1/$T,4 -c rs0k4q32j4 -t 30     # 4 sessions on 1 portal
  spit --iscsi 10.0.0.1/$T -c rs0k4j8 -t 30 --login-per-thread   # 8 logins

Hold a reservation across a fault; probe it from a second initiator:
  spit --target $T --portal 10.0.0.1 --initiator-iqn $I:a --hold 1
  spit --target $T --portal 10.0.0.2 --initiator-iqn $I:b --hold-probe"#;

/// The short overview printed by -h and by a bare run.
pub(super) fn help() {
    println!("spit {} - Stu's I/O tester", env!("CARGO_PKG_VERSION"));
    println!(
        "Default backend: {} (--backend auto selects {} on this system)",
        Backend::Direct.name(),
        crate::io::default_backend().name()
    );
    println!(
        r#"
Run workloads on a block device or file (-c the workload, -t the seconds):
  spit -f /dev/nvme0n1 -c rs0k4q32j4 -t 5      # random 4 KiB reads
  spit -f /dev/sdb -c rws0k64q16j8 -t 30       # 64 KiB read/write: overwrites
  spit -f scratch.img -G 16MiB -c ws1k4q32j4x1 -v   # write once, verify

{NETWORK}

App modes (each prints its report when it ends, or on Ctrl-C):
  spit -F /mnt/cctv --cctv 100,5,24     # 100 cameras, 5 Mbit/s, kept 24 h
  spit -F /mnt/fs --fsfiller -G 50GiB   # fill with mixed file sizes

More help:
  spit --help all      every option, workload token and backend
  spit --version       print the version"#,
        NETWORK = network()
    );
}

/// The iSCSI and NVMe/TCP help, with the Auth section's heading naming this host's initiator name, the one
/// to admit on the target: alone at the end of its line, so it copies cleanly.
fn network() -> String {
    let (name, from) = crate::iscsi::initiator::default_name();
    NETWORK.replace(
        "@AUTH@",
        &format!(
            "Auth: spit's initiator name on this host (from {from}):\n  --initiator-iqn {name}"
        ),
    )
}
pub(super) fn help_all() {
    println!(
        "Default backend: {} (--backend auto selects {} on this system)",
        Backend::Direct.name(),
        crate::io::default_backend().name()
    );
    println!(
        "Default --memory on this system: {:.3} GiB (automatic)",
        crate::memory::default_budget() as f64 / 1073741824.
    );
    println!(
        "{}",
        ALL.replace("@VERSION@", env!("CARGO_PKG_VERSION"))
            .replace("@NETWORK@", &network())
    );
}

/// The long help, printed by --help all.
const ALL: &str = r#"spit @VERSION@ (Rust) - Stu's powerful I/O tester

USAGE
  spit -f TARGET -c WORKLOAD [options]

START HERE (writes overwrite the selected range)
  spit -f scratch.img -G 16MiB -c ws1k4q32j4x1 -v
  spit -f scratch.img -c rs0k4q32j4 -t 5
  spit -f scratch.img -c rws0k4q32j8 -t 10 --backend libaio

  ws1k4q32j4x1 = writes, sequential, 4 KiB, depth 32, 4 workers,
                  one worker-range worth of bytes per worker.

TARGETS AND RUN LIMITS
  -f FILE         file/device; repeat for several targets
  -F PREFIX       one file per worker: PREFIX.0001, PREFIX.0002, ...
                  -F DIR or -F E: puts DIR/spit.0001, ... in it
                  initialize new test files with -c ws1x1 before reading
  -G SIZE         bytes [0,SIZE); -G LOW-HIGH selects [LOW,HIGH)
                  bare numbers are decimal GB; KiB/MiB/GiB are exact
  -b BYTES        size in bytes (equivalent to -G with a byte suffix)
  -c WORKLOAD     workload string; repeat to run workloads together
  -t SECONDS      measured time limit (default 10); -1 unlimited; x/X override it
                  suffixes ms/s/m/h/d/w accepted, e.g. -t 7d
                  progress/counts stop at this boundary; queued I/O drains silently
  -s SECONDS      live progress interval (default 1); -s 0 disables progress
                  C layout: time / workers / in-flight, read/write MB/s and IOPS,
                  average bytes per I/O, cumulative GiB
  --recreate      permit enlargement of an existing writable regular file

NETWORK BLOCK DEVICES (iSCSI and NVMe/TCP, spoken by spit itself; one LUN per run)
  --target NAME[,NAME...]
                  the storage target: iqn., eui. and naa. names are iSCSI,
                  nqn. names NVMe/TCP subsystems; repeatable
  --portal HOST[:PORT][,HOST[:PORT]...]
                  where to connect; PORT defaults to 3260 (iSCSI) or 4420
                  (NVMe/TCP); IPv6 as [ADDR]:PORT, quoted in zsh; repeatable.
                  Every --target is opened at every --portal: two names and
                  two portals are four paths. Every path must reach the same
                  LUN (VPD 0x83 for iSCSI, and the same size) or spit stops
                  before any I/O; to pair names and portals, use --iscsi
  --lun N         the LUN within an iSCSI target (0 to 16383, default 0)
  --nsid N        the NVMe namespace ID (1 or more; default: the
                  subsystem's first active namespace)
  --iscsi HOST[:PORT]
                  list the targets a portal reports (SendTargets discovery)
  --iscsi HOST[:PORT]/IQN[/LUN][,N]
                  one exact path, opened as N sessions (each its own ISID
                  and one TCP connection); repeat for several paths; mixes
                  with --target and --portal. A target's workers (j) share
                  its sessions: one per path unless N says more
  --login-per-thread
                  each worker logs in to every path itself, with its own
                  ISIDs: j8 over 2 paths is 16 sessions. A session keeps
                  its ISID at every login of the run
  --no-digest     offer no iSCSI header or data digest (default: CRC32C
                  first, which a target that has it takes; each path's
                  line says what was agreed)
  --nvme HOST[:PORT]
                  list the subsystems a discovery controller reports; PORT
                  defaults to 4420, where Linux nvmet also answers
                  discovery; the standard NVMe/TCP discovery port is 8009
  --nvme HOST[:PORT]/NQN[/NSID][,N]
                  one exact NVMe/TCP path, opened as N connections
  --scsi, --nvmeof  the same as --iscsi and --nvme
                  with paths and no -c, spit inspects each path (identity,
                  ALUA state, digests; no data read or written) and says
                  whether they are one LUN
  --initiator-iqn IQN[,IQN2[,IQN3]]
                  spit's own name, the one to admit on the target; default:
                  InitiatorName in /etc/iscsi/initiatorname.iscsi, else
                  iqn.2026-11.spit:HOSTNAME (the same every run; printed);
                  --compliance tests reservations between two hosts with IQN2;
                  IQN3 is the unregistered port C, a different initiator from IQN2
                  (without it C shares IQN2's name and differs only by ISID)
  --chap-user NAME [--chap-secret-file FILE | --chap-secret-env VAR]
                  CHAP, when the target asks for it. The secret comes from
                  FILE (mode 0600), VAR or $SPIT_CHAP_SECRET; spit says which
  --chap-target-user NAME [--chap-target-secret-file FILE |
                           --chap-target-secret-env VAR]
                  mutual CHAP, for a target that requires it: the target
                  must answer as NAME with its own secret, from FILE (mode
                  0600), VAR or $SPIT_CHAP_TARGET_SECRET; else spit stops
  --chap-initiator-b NAME, --chap-secret-b-file FILE
                  a second initiator name and secret, to check a target
                  that keeps a different secret per initiator name
  --policy rr|rrr|random|fastest
                  how a workload picks each request's path, among the paths
                  in the best ALUA state (optimized, else non-optimized;
                  never standby, unavailable or transitioning; a target
                  without ALUA counts as optimized): rr round robin in the
                  order given (default), rrr round robin in reverse order,
                  random (seeded by -R), fastest (the lowest recent average
                  completion latency, after one request on each path). A
                  path whose connection drops leaves the rotation, its
                  reads are re-sent on another, its writes once it has logged
                  in again (ending them at the target) or after 30 s, and it
                  reconnects after 3 s. iSCSI waits: connect and each login
                  answer 15 s; a command 3 s when another path can take it,
                  then the path is pinged: one that answers in 3 s is slow,
                  not lost, and waits 30 s, as a lone path does; then it
                  reconnects. A port that says standby, unavailable or
                  transitioning is asked its ALUA state every second; no
                  usable path for 120 s ends the run
  --compliance    test every target the --iscsi and --nvme hosts report (or
                  each HOST/IQN, HOST/NQN given), and each -f /dev/... disk
                  (SAS or SCSI through SG_IO, opened O_EXCL; a multipath
                  device is tested through every path), against RFC 7143,
                  SAM-6, SPC, SBC and the NVMe and NVMe-oF specifications;
                  covers the commands Windows MPIO, NTFS and Failover
                  Clustering send, reservations included. Use test LUNs: it
                  writes near the end of each LUN (and puts the data back),
                  resets the LUN, takes reservations and moves ALUA states
  --scsilevel N|N..M|N,M
                  the SCSI levels --compliance judges at (default 3): level N
                  is SPC-N with SBC-N, level 6 SPC-6 with SBC-5; repeatable.
                  The device is probed once and judged at each level
  --verbose       with --compliance, list every case as it runs, the
                  passes too, and print a dot per command sent (by default
                  only the warnings and failures are listed)
  --compliance-report OUT
                  also write the report as AsciiDoc: title page, contents,
                  scores, a chapter per level (make a PDF with
                  asciidoctor-pdf OUT)
  -d N            print the first N commands sent to the paths
  --fault-lba LBA with --compliance: a block made unreadable on the backing
                  store (fault injection); each LUN tested must answer a READ
                  of it with MEDIUM ERROR (SBC-3 4.18.1)
  --hold TYPE     log in to the first path, register a key and take a
                  persistent reservation of TYPE (1 WE, 3 EA, 5 WE-RO, 6 EA-RO,
                  7 WE-AR, 8 EA-AR), then read commands from stdin: status,
                  release, quit (CLEAR, log out); a killed spit leaves the
                  reservation on the target, for fault scenarios; no CHAP
  --hold-probe    log in to the first path, print the reservation holder and
                  the registered keys, and log out; no CHAP
  --destructive, --power-cycle CMD
                  lab only, with --compliance, and only on the designated
                  test LUN (a target whose name ends in :spit-pr-ram, LUN 0):
                  the FORMAT UNIT cases; the APTPL and power-loss cases, CMD
                  being what restarts the target, e.g. 'systemctl restart target'

EXAMPLES: iSCSI AND NVMe/TCP
@NETWORK@

WORKLOAD TOKENS (whitespace allowed inside a quoted workload)
  r / w / rw      reads / writes / 50:50 mix; rrw means 2:1 reads:writes
  pPROB           read probability from 0 to 1 (p0.7 = 70% reads)
  s0 / s1 / s-1  random / sequential / reverse; s2 interleaves 2 stripes
  kN / MN         block size in KiB / MiB (default k4)
  kMIN-MAX        variable blocks in MIN-KiB steps; kMIN:MAX powers of 2
  qN / qMIN-MAX   queue depth / submission-group limit and depth (default q64)
  jN / JN         workers splitting the range / workers sharing the range
  Pn / P-n        first n positions / n random samples with replacement
  P+n / P.n       n spaced positions / alternating low-high positions
  Xn / xn / Yn    n table passes / n range-byte passes / n operations
  O / = / n / N   one table pass / alternate actions / shuffle / shift per pass
  z / F           start at zero / flush completed write batches
  m[COUNT]        metadata write/read checks; optional queue-depth cap
  u / U           per-position seeds / seeds plus checked read pairs (depth 1)
  SIOPS / TSEC    per-worker IOPS limit / duration (not the global -T timeout)
  RSEED           per-workload seed, overriding global -R
  WON:OFF         active/idle seconds, e.g. W1:0.5
  GLOW-HIGH       per-workload GiB range; bLOW-HIGH is a byte range
                  bare G uses the target range; G_ also splits J workers

APPLICATION MODES (instead of -c)
  --cctv COUNT,MBPS,HOURS -F PREFIX   open-loop camera simulation; see [cctv] above
  --fsfiller -F DIR           fill DIR with directories and files of 1 KiB to 16 MiB
                  --fsfiller-dirs TOP,SECOND  directory counts (default 100,100)
                  --fsfiller-threads N  parallel writers (default 150, 1 to 256)
                  --ratelimitmbps N  limit the fill to N Mbit/s, the same unit as --cctv
                  --cantstopthis  retry failed writes, including a full disk, with exponential back-off up to 10 min
                  -v  read each file back after writing and check it
                  --synconclose  flush each file to the device before closing it
                  --writes MODE  buffered, writethrough (default: each write reaches the device before it returns) or direct (bypasses the cache, like O_DIRECT)
                  -G SIZE caps the bytes written; -t SECONDS sets a time limit
                  runs until the file system is full, then reports; Ctrl-C reports early

VERIFICATION, RESOURCES AND DIAGNOSTICS
  -v              after the run, read back every block written and check it,
                  outside the measured time. Ctrl-C ends the workload and the
                  check still runs; a second Ctrl-C stops the check. The v
                  workload token reads each write back as soon as it completes
  -R SEED         repeatable random seed (default 1)
  -S FILE         positions: byte-offset R|W byte-length, one per line
  -p WORKLOAD     precondition first (one worker; defaults to ws1x1)
  -K READ,WRITE   require these completed workload counts, including drained I/O
  -E ERRORS       libaio submission-error stop threshold (default 1; 0 continues)
                  any submission error still makes the final exit nonzero
  -T SECONDS      async completion-stall timeout (default 3600, as in spitc; synchronous calls
                  and kernel queue destruction cannot guarantee this bound)
  --backend NAME  auto | io_uring | libaio | direct | pagecache
  --memory SIZE   buffer/table budget (automatic default shown above); excludes stacks,
                  runtime, kernel queues and OS page cache
  -h, --help      short help; --help all for everything; --version prints version

Linux auto probes io_uring queue creation, then uses libaio if unavailable.
Linux administrator enable command:
  sudo sh -c 'echo 0 > /proc/sys/kernel/io_uring_disabled'
macOS/Windows use page-cache positional I/O unless direct is requested. Explicit backends never fall back.
Windows: -f E:\ is a filesystem root; use -F E:\spit-test for file tests.
  spit -F E:\spit-test -G 1MiB -c ws1x1 -v
  spit -F E:\spit-test -G 1MiB -c rs0 -t 10
Administrator raw volume READS: spit -f \\.\C: -c rs0 -G 1GiB
Raw Windows writes are unsupported. Virtual filesystems may have no raw device.
-G limits the range; it never shrinks an existing file. If an I/O stalls beyond
-t, its late completion is excluded from IOPS; the driver must finish before exit.
Synchronous backends do one I/O at a time per worker; q sets reusable batch size.
Pools allocate at startup; successful worker I/O loops report hot_path_allocations=0.
Summary: completed reads/writes, elapsed seconds, MiB/s, IOPS and verified_ops.
Timed summaries count only completions observed within the measured window;
draining, verification cleanup and resource teardown do not extend that window.
Metadata checks pending at a limit finish before success, outside workload counts.
[cctv]
  --cctv COUNT,MBPS,HOURS  camera count (N or START..END/STEP, e.g. 10..100/10),
                           decimal Mbit/s EACH, retention hours
  --info DEVICE           describe a block device (identity, queue and transfer limits,
                          iSCSI negotiated values where the OS exposes them); no I/O
  --cctv-io MODE           direct (default on Linux/Windows) or pagecache
  --link-mbps RATE         link capacity in Mbit/s; drawn on the rate chart
  --cctv-floor-percent PERCENT     stop when the last 10 s average falls below PERCENT of the camera
                           rate (default 0, off); e.g. --cctv-floor-percent 75
  -F DIR/PREFIX           one independent sequential recording stream per camera
  -c k64                  fixed write block size (default 64 KiB; M sizes accepted)
  --filesizemb 16         preallocated recording file size in MiB (default 16)
                          files rotate when full; background worker prepares ahead
  -t 7d                   run for seven days (CCTV default: until Ctrl+C)
  -s SECONDS              normal progress interval (default 1; 0 disables it)
  spit -F recordings/camera --cctv 100,5,24 -c k64 --filesizemb 16 -t 7d
  Logs: cctv-test-UTC-DATETIME-cameras=N.log, .min and .hour, beside the recording prefix.
  A camera range writes one set of logs per count.
  .min/.hour are flushed CSV, with average/max write ms for each minute/hour.
  A completed seven-day run has 168 hourly data rows; final partial periods are labelled.
  Retention deletes only this prefix's owned recording files; logs are preserved.
  CCTV uses direct (no page cache) filesystem I/O on Linux and Windows by default;
  --cctv-io pagecache selects the page cache. Other systems use pagecache I/O.
C data/spitchecker formats and some advanced C modes are not supported; use spitc
for those workflows. See README.md and man spit. Invalid/incomplete I/O fails.

"Premature optimization is the root of all evil." - Donald Knuth
"There is no Rule 6." - Rob Pike
Bring back Pluto as a planet."#;

/// Every option the help names, for a hint to tell a typo from an option.
pub(super) fn options() -> impl Iterator<Item = &'static str> {
    [ALL, NETWORK].into_iter().flat_map(|text| {
        text.split(|c: char| c.is_whitespace() || "[](),|=".contains(c))
            .filter(|w| w.starts_with("--") && w.len() > 2)
            .map(|w| w.trim_end_matches(['.', ':', ';']))
    })
}
