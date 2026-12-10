# stutools 2.0 - spit, now with less C

> When you find yourself in blocks of trouble,<br>
> many devs come to me,<br>
> seeking words of wisdom,<br>
> don't write in C...

**spit** is Stu's powerful I/O tester: describe a storage workload, run it across
workers, measure throughput, and check what was written. It is also an iSCSI and
NVMe/TCP initiator of its own, for driving and testing storage targets over the
network ([iSCSI and NVMe/TCP testing](#iscsi-and-nvmetcp-testing)). Version 2.0 introduces
an independent Rust implementation, with Tokio coordinating workers, reusable
memory pools and no successful worker-loop heap allocations. The original C
suite lives on as **spitc**, alongside fsfiller and the other utilities.

## Download and install

The 2.0.0 release is not yet published on the
[GitHub releases page](https://github.com/dr-who/stutools/releases), so build
from source until it is. The packages it will provide, for Debian, Ubuntu, RHEL,
Fedora, macOS and Windows, are described in [the installation guide](rust/INSTALL.md).
Linux `stutools` installs Rust as `/usr/bin/spit`; the optional `stutools-c`
package supplies `/usr/bin/spitc`, fsfiller and the remaining C tools. These are
upstream GitHub packages, not packages in the official distro repositories.

## Take it for a spin

Start with a disposable file. **Writes overwrite data inside the selected range.**
The tool is called spit; that is not a backup strategy.

```sh
# Create a 16 MiB file, write it once with four workers, verify every write.
spit -f scratch.img -G 16MiB -c ws1k4q32j4x1 -v

# Read the same file in random order for five seconds.
spit -f scratch.img -c rs0k4q32j4 -t 5

# A random 50:50 mix, explicitly using Linux libaio.
spit -f scratch.img -c rws0k4q32j8 -t 10 --backend libaio
```

On Windows use `.\spit.exe` from the extracted directory. The first two examples
also work on macOS and Windows; both use direct (unbuffered) I/O by default.

Windows drive roots such as `E:` and `E:\` name a filesystem, not a test file.
`-F` makes one file per worker: `-F E:` or `-F DIR` puts `spit.0001`,
`spit.0002`, ... in it, and any other `-F PREFIX` makes `PREFIX.0001`, ...
Initialize disposable files before reading them:

```bat
spit -F E: -G 4GiB -c ws1k64q32j4x1
spit -F E: -G 4GiB -c rs0k4q32j4 -t 10
```

A new file is sparse, on Windows too: there a write past the written end of
a file that is not sparse waits while Windows writes zeros up to it, so random
writes to a new file would stall. Where a filesystem has no sparse files
(FAT32, exFAT), spit writes the file once, in order, before the run.

For a non-destructive raw **volume** read, run as Administrator:
`spit -f \\.\C: -c rs0 -G 1GiB`. Keep the two leading backslashes and omit
the trailing backslash. Spit reports the filesystem and sector size; raw Windows
writes are currently unsupported. A virtual filesystem may provide files without
exposing a raw block device; use `-F` in that case.

`-G 1M` tests a decimal megabyte; `-G 1` tests a decimal gigabyte. Neither shrinks
an existing file. Use a new prefix when comparing small and large files.
Zero IOPS with requests in flight means the OS/driver has not completed an I/O
within the measured window. Synchronous calls can delay exit beyond `-t`;
spit explains the pending requests and excludes late completions from rates.

The compact workload `ws1k4q32j4x1` means **w**rites, **s1** sequential,
**k4** = 4 KiB, **q32** queue depth, **j4** workers splitting the range, and
**x1** = one worker-range worth of bytes per worker. Quoted workloads may contain
spaces: `-c "w s1 k4 q32 j4 x1"`. `X1` instead means one position-table pass.

`spit --help` explains the tokens and shows the detected default backend.
`man spit` is the full reference. Output reports completed operations, elapsed
seconds, MiB/s, IOPS, verification counts and the hot-path allocation count.

## iSCSI and NVMe/TCP testing

spit speaks iSCSI and NVMe/TCP itself, over plain TCP: it needs no OS
initiator, nothing is mounted, and the target never becomes a local disk. It
lists a portal's targets, inspects a LUN, runs any workload over one or more
paths to it, and tests the target against RFC 7143, SAM-6, SPC and SBC.

| Option | What it names |
|---|---|
| `--target NAME` | The storage target: an `iqn.`, `eui.` or `naa.` name is iSCSI, an `nqn.` name an NVMe/TCP subsystem |
| `--portal HOST[:PORT]` | Where to connect; port 3260 for iSCSI, 4420 for NVMe/TCP. Without `--target`, lists every LUN the portals offer, a row per LUN with its paths |
| `--lun N` | The LUN within an iSCSI target (default 0) |
| `--nsid N` | The NVMe namespace (default: the subsystem's first active one) |
| `--initiator-iqn IQN` | spit's name, for the target's ACL. Default: `InitiatorName` in `/etc/iscsi/initiatorname.iscsi`, else `iqn.2026-11.spit:HOSTNAME`; `spit -h` shows it |
| `--chap-user NAME` | CHAP, when the target asks for it. The secret comes from `$SPIT_CHAP_SECRET`, `--chap-secret-env VAR` or `--chap-secret-file FILE` (mode 0600) |
| `--chap-target-user NAME` | Mutual CHAP: the target must answer as NAME with its own secret, from `$SPIT_CHAP_TARGET_SECRET`, `--chap-target-secret-env VAR` or `--chap-target-secret-file FILE`; else spit stops |

`--target` and `--portal` take comma lists and repeat, and they combine: every
target name at every portal, so two names and two portals are four paths.
`--iscsi HOST/IQN[/LUN]` adds one exact path instead. **A run uses one LUN**,
through all its paths: every path must reach the same LUN (the same VPD 0x83
logical unit identifiers, and the same size), or spit stops before any I/O.
For several LUNs, run one spit per LUN.

The listing fails when different LUNs report one ID, or a LUN's paths
disagree. It warns, with a tag in NOTE, of what can still mix LUNs up in a
host's multipath:

| NOTE | Meaning |
|---|---|
| `DATA DIFFERS` | paths of one LUN (one ID, serial, size) read different data: two servers sharing names and IDs |
| `SAME DATA` | two IDs read the same data: one volume under two names, or a clone |
| `DUPLICATE SERIAL` | different LUNs report one serial |
| `HASHED ID` | the ID is a CRC32C or CRC32 of the target name and LUN (istgt's is) |
| `ID NOT RANDOM`, `SERIAL NOT RANDOM` | a counter (IDs a digit apart), mostly zeros, or short |
| `NO NAA`, `NO SERIAL` | no NAA or EUI-64 ID (VPD 0x83), no serial (VPD 0x80) |

It reads 4 KiB at 7 places of each LUN through each path to compare data.

```sh
T=iqn.2026-10.com.example:lun I=iqn.2026-11.com.example

# Find targets, inspect one (no data read or written), then read it.
spit --iscsi 10.0.0.1                     # the targets an iSCSI portal reports
spit --nvme 10.0.0.5:8009                 # an NVMe/TCP discovery controller
spit --target $T --portal 10.0.0.1        # identity, ALUA state, digests
spit --target $T --portal 10.0.0.1 -c rs0k4q32j4 -t 5
spit --target nqn.2026-10.com.example:subsys --portal 10.0.0.5 -c rs0k4 -t 5

# One LUN through three portals, as a host sees an active/active/active target:
# inspect every path, then a verified mixed workload spread over them.
spit --target $T --portal 10.0.0.1,10.0.0.2,10.0.0.3
spit --target $T --portal 10.0.0.1,10.0.0.2,10.0.0.3 -c rws0k4q32j8 -t 60 -v
spit --target $T --portal 10.0.0.1,10.0.0.2 --policy fastest -c rs0k4 -t 30

# Other ways to name the paths; each command still opens one LUN.
spit --target $T,iqn.2026-10.com.example:alias --portal 10.0.0.1,10.0.0.2
spit --target $T --portal 10.0.0.1:3261 --lun 1 -c rs0k64 -t 10
spit --iscsi 10.0.0.1/$T/1 --iscsi 10.0.0.2:3261/$T/1 -c rs0k64 -t 10
spit --iscsi 10.0.0.1/$T,4 -c rs0k4q32j4 -t 30     # four sessions on one portal
spit --iscsi 10.0.0.1/$T -c rs0k4j8 -t 30 --login-per-thread   # eight logins

# CHAP, another initiator name, the first 20 commands.
export SPIT_CHAP_SECRET='the-secret'
spit --target $T --portal 10.0.0.1 --chap-user alice
spit --target $T --portal 10.0.0.1 --chap-user alice --chap-secret-file chap.secret
spit --iscsi 10.0.0.1 --chap-user alice
export SPIT_CHAP_TARGET_SECRET='its-secret'    # mutual CHAP
spit --target $T --portal 10.0.0.1 --chap-user alice --chap-target-user array
spit --target $T --portal 10.0.0.1 --initiator-iqn $I:host1
spit --target $T --portal 10.0.0.1 -c rs0k4 -t 1 -d 20
```

With `-c`, requests go to the paths in the best ALUA state (optimized, else
non-optimized, never standby) by `--policy`: `rr` round robin (the default),
`rrr` reverse round robin, `random` (seeded by `-R`), or `fastest` (the lowest
recent average latency). A path whose connection drops leaves the rotation:
its reads are sent again on another path at once, its writes once it logs in
again (which ends them at the target) or after 30 s, and it reconnects after
3 s. A port that answers ALUA standby, unavailable or transitioning (ASC
04/0A-0C) leaves it too, and spit asks its state every second. A path
down at the start is skipped and tried the same way; paths are opened at
once, so dead ones cost one timeout between them. Each drop and each login
again is said as it happens, with why (the target closed the connection or
logged spit out, a command had no answer, a digest failed). Every login again
checks the LUN's ID, serial and size, and one path is checked on the side every
30 s: a LUN that changed or shrank stops every worker at once with a
`THE LUN CHANGED UNDER SPIT` banner. A target or LUN missing at a login again
may be a target restarting: still missing after 30 s, it is
`THE LUN DISAPPEARED UNDER SPIT`. Paths are held to the LUN's ID; a serial per
controller is said, not refused, when the ID is random. After a run that wrote,
spit sends SYNCHRONIZE CACHE through a usable path; a target that answers it
cannot store what it accepted fails the run.

spit waits 15 s for a TCP connect and for each login answer (open-iscsi's
`login_timeout`). A command that takes 3 s while another path could take it
over has its path pinged (NOP-Out): a path that answers is slow, not lost, and
its commands get 30 s (the Linux SCSI disk default), as on a lone path; one that
does not answer in 3 s is reconnected and the commands sent again. Header and
data digests are offered CRC32C first (`--no-digest`: none). A PDU that stops for 3 s midway (an MTU black hole) takes its path
down. If no path has been usable for 120 s (open-iscsi's
`replacement_timeout`), the run fails with `THE LUN DISAPPEARED UNDER SPIT`.

```
sh rust/iscsi/faults/run.sh     # spit against istgt with each fault injected
```

`-v` reads back every block written once the workload ends, as C spit does, and
fails the run on a wrong block. Ctrl-C ends the workload and the check still
runs over what was written; a second Ctrl-C stops the check. The `v` workload
token instead reads each write back as soon as it completes.
`,N` after an `--iscsi` path opens N sessions on it, each with its own ISID. A
target's workers (`j`) share its sessions, one per path unless `,N` says more;
`--login-per-thread` gives each worker sessions of its own. Each session keeps
its ISID for the run, at every login again and in the checks before and after;
the 30 s side check logs in with an ISID of its own, so it never reinstates a
live session.

### Testing a target against the standards

`--compliance` runs the cases of RFC 7143, SAM-6, SPC and SBC (and the NVMe
base and NVMe-oF specifications), including every command Windows MPIO, NTFS
and Failover Clustering send, and scores each section. **Use test LUNs:** the
cases write data near the end of a LUN and try to put it back, reset the LUN,
take persistent reservations and move ALUA states. A bare portal tests LUN 0 of
every target it lists, at every address it lists.

```sh
spit --iscsi 10.0.0.1 --compliance
spit --target $T --portal 10.0.0.1,10.0.0.2 --compliance --scsilevel 3..6
spit --target $T --portal 10.0.0.1 --compliance --compliance-report r.adoc
spit --iscsi 10.0.0.1/$T --compliance --initiator-iqn $I:a,$I:b,$I:c
```

Three initiator names let the reservation cases act as three cluster nodes.
`--compliance-report` also writes an AsciiDoc report (`asciidoctor-pdf r.adoc`
makes a PDF), and `--scsilevel` judges the same answers at several SPC/SBC
levels. What each case checks, with its clause, is in
[rust/iscsi/STANDARDS.md](rust/iscsi/STANDARDS.md).

To see what survives a fault, hold a persistent reservation from one
initiator, break something (a portal, a session, the target), and look from
another. The holder reads `status`, `release` or `quit` from its input; a holder
that is killed leaves its reservation behind, as a crashed host would:

```sh
spit --target $T --portal 10.0.0.1 --initiator-iqn $I:a --hold 1
spit --target $T --portal 10.0.0.2 --initiator-iqn $I:b --hold-probe
```

`spit -h` lists these examples, and `man spit` describes every option.

## Backends, memory and speed

For camera-style recording with background preallocation, retention and flushed
minute/hour logs:

```sh
spit -F recordings/camera --cctv 100,5,24 -c k64 --filesizemb 16 -t 7d
```

This simulates 100 cameras at 5 Mbit/s each, using 64 KiB sequential writes into
16 MiB files and retaining 24 hours. `-s` defaults to one second. A completed
seven-day run produces 168 hourly data rows in `cctv-test-<UTC time>-cameras=N.hour`, with
average/max write latency in milliseconds. See [the CCTV guide](rust/CCTV.md)
for Linux/Windows examples, ownership rules and allocation behavior.

Direct I/O is the default on every platform: O_DIRECT on Linux and FreeBSD,
`F_NOCACHE` on macOS and `FILE_FLAG_NO_BUFFERING` on Windows. On Linux, direct
I/O uses **io_uring** when queue creation succeeds, otherwise **libaio**. You can
select `io_uring`, `libaio`, `direct` or `pagecache` (the OS page cache) explicitly.
`--backend auto` picks the platform's own default: io_uring or libaio on Linux,
pagecache on macOS and FreeBSD, and direct on Windows. Explicit backend choices
never silently fall back. A synchronous backend executes one I/O at a time per
worker; its `q` controls reusable batch storage.

File-system filling is a separate mode: `spit -F DIR --fsfiller` fills DIR with a
tree of files from 1 KiB to 16 MiB, using 150 writer threads by default. Its
options, including `--writes`, `--synconclose`, `--cantstopthis` and `--ratelimitmbps`,
are in `man spit`.

The automatic memory budget is half the available RAM, capped at 64 GiB
(half physical RAM on macOS; 512 MiB fallback if detection fails).
Linux cgroup-v2 limits are respected. `--memory SIZE` overrides this budget;
errors give a copyable value to use. This is not an RSS limit.
Stacks, Tokio, kernel queues and OS page cache are additional.
Memory is prepared before the worker clock starts and reused during I/O.

Progress uses C's `[seconds / workers / in-flight] read ... MB/s (... IOPS / bytes),
write ..., total ... GiB` layout. It appears every second; `-s 0.1` changes the
interval and `-s 0` disables it. Workload `R42` overrides the global random seed, for example
`-c wk4096s0j32G400R42` uses 4 MiB blocks, 32 workers and a 400 GiB range.
Timed progress and averages end at `-t`; pending I/O drains silently afterward.
Late completions and resource cleanup do not extend the measured window.
The asynchronous completion-stall limit is `-T 3600`, matching C. Use `-T 30`
for a shorter limit; a failed run does not establish a device's bandwidth limit.

If Linux disables io_uring, an administrator can enable it with:

```sh
sudo sh -c 'echo 0 > /proc/sys/kernel/io_uring_disabled'
spit --help
```

Value 0 enables the kernel interface; sandbox/security restrictions can still
prevent queue creation. The command changes the running host's policy. The help
reports whether spit can actually use it. Plain `sudo echo ... > ...` does not
elevate the shell redirection.

In three two-second RAM-device runs at 64 workers, Rust io_uring reached median
**968k read / 870k write IOPS**, versus C libaio's **403k / 395k**, with less
process CPU. Rust libaio also beat C in sequential tests. Random mixed I/O is
less flattering: io_uring needs more CPU, and some workloads trail C. Page-cache
numbers are not disk numbers. [Read the measurements and limitations](rust/performance/README.md).

> "Premature optimization is the root of all evil." - Donald Knuth,
> [Structured Programming with go to Statements](https://kohala.com/start/papers.others/knuth.dec74.html)

We measured anyway. The buffer is fixed; expectations may require tuning.

## C compatibility

Rust supports the common C workload syntax, multiple targets/workers, ranges,
variable block sizes, queue/submission limits, position modes, pass/time/rate
limits, preconditioning, verification and metadata/unique-seed modes. Linux runs
all 26 shared C safety/deep regressions as well as Rust tests and disposable
block-device checks.

**2.0 is not a complete C drop-in replacement.** Rust's data and simple position
file formats differ from C's; C spitchecker cannot verify Rust-written data.
NUMA policies, copy/trim/coverage/GC modes, changing rate schedules, position
output, benchmark logs and latency histograms remain C workflows. Unsupported
options fail explicitly. Use `spitc` for those features, and check
[the compatibility reference](rust/README.md) before replacing existing scripts.

## Build and contribute

```sh
cd rust
cargo build --release --locked
cargo test --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
```

Rust 1.90+ is required. Linux also needs a C linker and libaio development files;
`rust/install-deps.sh` installs distro prerequisites. See [the Rust guide](rust/README.md)
for native macOS/Windows build requirements and offline sources.
FreeBSD also builds Rust spit with Cargo and the portable C backend
with CMake. GitHub Actions tests both implementations in real BSD VMs, alongside
native Linux/macOS/Windows and Linux distribution container builds.

The repository has two independent trees: [`rust/`](rust/) for spit 2.0, and
[`c/`](c/) for the original suite (`make -C c`). The top-level Makefile delegates
to Rust. `make -C rust dist` builds/tests and creates a native package; Debian
recipes live in `rust/debian/`, the RPM spec and platform packaging in
`rust/packaging/`. `make -C c dist` builds the companion C package.

> "There is no Rule 6." - Rob Pike,
> [Notes on Programming in C](https://www.cs.tufts.edu/~nr/cs257/archive/rob-pike/notes-on-c.pdf)

Bring back Pluto as a planet.
