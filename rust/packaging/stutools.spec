%global debug_package %{nil}

Name:           stutools
Version:        3.0.14
Release:        1%{?dist}
Summary:        Stu's I/O tester, Rust implementation
License:        Apache-2.0 AND MIT
URL:            https://github.com/dr-who/stutools
Source0:        %{name}-%{version}.tar.gz
# Upstream release builds use the locked, offline vendor bundle. Keep these
# security-tracking Provides in sync with Cargo.lock, including in prebuilt RPMs.
Provides:       bundled(crate(bitflags)) = 2.13.2
Provides:       bundled(crate(cfg-if)) = 1.0.5
Provides:       bundled(crate(io-uring)) = 0.7.15
Provides:       bundled(crate(libc)) = 0.2.191
Provides:       bundled(crate(pin-project-lite)) = 0.2.17
Provides:       bundled(crate(tokio)) = 1.54.0
%if 0%{?prebuilt}
Source1:        spit
%else
BuildRequires:  rust >= 1.85
BuildRequires:  cargo >= 1.85
BuildRequires:  gcc
BuildRequires:  libaio-devel
BuildRequires:  python3
%endif

%description
A fixed-pool I/O benchmark with libaio, io_uring, direct and buffered backends.
This Rust migration currently supplies spit; use the C tree for the other tools.

%prep
%setup -q

%build
%if !0%{?prebuilt}
cargo build --release --locked --offline
%endif

%check
%if !0%{?prebuilt}
cargo test --locked --offline
%endif

%install
install -d %{buildroot}%{_bindir}
install -d %{buildroot}%{_mandir}/man1
%if 0%{?prebuilt}
install -m755 %{SOURCE1} %{buildroot}%{_bindir}/spit
install -m644 spit.1 %{buildroot}%{_mandir}/man1/spit.1
%else
install -m755 target/release/spit %{buildroot}%{_bindir}/spit
install -m644 packaging/spit.1 %{buildroot}%{_mandir}/man1/spit.1
%endif

%files
%license LICENSE THIRD_PARTY_LICENSES.txt
%doc README.md INSTALL.md CCTV.md
%{_bindir}/spit
%{_mandir}/man1/spit.1*

%changelog
* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.14-1
- iSCSI: a dropped path's reads go to another path at once; its writes wait for its login again (which ends them at the target), up to 30 s, so no write runs twice.
- iSCSI: a command late by 3 s pings its path (NOP-Out); a path that answers is slow, not lost, and keeps its commands up to 30 s.
- iSCSI: a port in ALUA standby, unavailable or transitioning (04/0A-0C, fixed or descriptor sense) leaves the rotation and is asked its state every second; with every port transitioning the run waits for one, up to 120 s.
- iSCSI: a closed command window waits, pinging each second, instead of failing the run; idle paths answer the target's pings (NOP-In), between paced requests too.
- iSCSI: StatSN and MaxCmdSN follow RFC 7143; a Reject with no data fails its command, not the process; a login failing for other reasons no longer counts toward DISAPPEARED.
- iSCSI: past 2 TiB, or over 65535 blocks, READ(16) and WRITE(16).
- iSCSI: one worker's overlapping request holds up only that worker.
- iSCSI: CRC32C in hardware (SSE 4.2, ARMv8); read data lands in its buffer, writes go in one gathered send; Linux path runs stream; --no-digest offers none.
- Runs over paths report in-flight counts and latency.
- Fault benches: ALUA transitioning, a closed window, a Reject with no data, an unanswered NOP-In, storage that holds I/O for 8 s.

* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.13-1
- The per-path table has a portal and a target column, each under its heading.
- A test runs -F writes, then reads, for -t 10 on every platform: about 10 s each, with I/O in every second (and a sparse file on Windows).

* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.12-1
- Windows: a new file is sparse (FSCTL_SET_SPARSE), as on Linux and macOS, so random writes run at once instead of waiting while Windows writes zeros up to them; written once, in order, only where the filesystem has no sparse files (FAT32, exFAT).

* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.11-1
- The per-path table puts the path last, so its columns line up.
- -f on a drive (E:) or directory says it is a filesystem and gives the -F and -G commands to run on it.
- -F with a directory or drive puts the files in it: E:\spit.0001, ...
- Windows: a new file is written once, in order, before the run; a random write past a new file's written end otherwise waits while Windows writes zeros up to it, and the run shows no I/O.

* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.10-1
- A command spit cannot run comes back put right: a bare target name, address, path or iscsi:// URL; iscsiadm's -m, -T, -p; fio's workload names; guessed and misspelt options (--iqn, --host, --protal). A CHAP secret is never repeated.

* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.9-1
- One ISID per session for the run: at each login again, and in the checks before and after it.
- The 30 s side check logs in with an ISID of its own.
- iscsi/faults: the threads bench lists each portal's ISIDs.
- Windows: an iSCSI run failed making an NVMe host ID (no /dev/urandom); only NVMe paths make one now, and random bytes come from BCryptGenRandom.

* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.8-1
- j adds threads, not logins: a target's workers share its sessions.
- One session and ISID per path (,N for more), on a thread of its own.
- --login-per-thread: each worker logs in itself, as before.
- A dropped path logs in again once, not once per worker.
- iscsi/faults: the threads bench counts sessions and logins on istgt.

* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.7-1
- A failed serial read is the path's failure, not a changed LUN.
- A missing target or LUN at a login again: 30 s grace, then the banner.
- Paths held to the LUN ID; a serial per controller is said, not refused.
- SYNCHRONIZE CACHE through a usable path; data loss only when it says so.
- One bad path no longer refuses the run at the start; paths open at once.
- Workers check the LUN size; -v blames the LUN only for most of what it read.

* Thu Dec 10 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.6-1
- The listing warns of IDs made from the target name (HASHED ID).
- Counters, zeros and short values: ID or SERIAL NOT RANDOM.
- DUPLICATE SERIAL; NO NAA; NO SERIAL.
- Data read through each path: DATA DIFFERS, SAME DATA (one volume, 2 IDs).
- iscsi/faults: the ids bench lists istgt with one and two servers.

* Wed Dec 09 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.5-1
- A LUN that changes, shrinks or disappears under spit: a banner, at once.
- Each path drop and login again is said, with why; dead paths are skipped.
- The target logging spit out (Async Message) is answered and said.
- After a run that wrote, SYNCHRONIZE CACHE; failure fails the run.
- iscsi/faults: benches with bad sectors, lost links, MTU, a fault proxy.

* Wed Dec 09 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.4-1
- Mutual CHAP for workloads, listings and inspect: --chap-target-user.
- A target that fails mutual CHAP stops spit.
- The listing's MULTIPATH column: active/active, asymmetric or active/passive.
- A LUN without ALUA says so: none (all active).

* Wed Dec 09 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.3-1
- The listing is a row per LUN, with its PATHS and ALUA state across them.
- --portal without --target lists every LUN the portals offer.

* Wed Dec 09 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.2-1
- The listing fails when LUNs share one ID or a LUN's paths disagree.
- CHAP for discovery; CHAP offers SHA3-256, SHA-256, SHA-1, then MD5.
- Refusals say why: CHAP needed or refused, initiator or address not admitted.

* Wed Dec 09 2026 Stuart Inglis <stuart.inglis@gmail.com> - 3.0.1-1
- One LUN through 1 to N portals: --target, --portal, --lun, --nsid, --policy.
- -v reads back every block written, after the run, and after Ctrl-C.
- Connecting prints the LUN and each path's authentication; none warns.
- CHAP secret from SPIT_CHAP_SECRET, --chap-secret-env or --chap-secret-file.
- Connecting says spit's initiator IQN and the portals; spit -h shows the IQN.
- Listings end with a count: 0 targets is said.
- iSCSI timeouts: 15 s login, 30 s command, 120 s with no path.
- Compliance: ALUA, reservations, COMPARE AND WRITE, offloads, by clause.
- Linux, macOS and Windows on x86_64 and arm64; FreeBSD.

* Fri Nov 06 2026 Stuart Inglis <stuart.inglis@gmail.com> - 2.3.0-1
- --scsilevel judges at SCSI levels 3 to 6 (SPC-n with SBC-n), each
  case citing that edition's clause; --compliance-report writes an
  AsciiDoc report with a compatibility matrix.
- --iscsi HOST/IQN/LUN tests a logical unit other than LUN 0.
- --compliance -f /dev/... tests a local SAS or SCSI disk through SG_IO,
  every path of a multipath device as its own I_T nexus.
- A coherence section: a write through each nexus is read back through
  every other.
* Fri Nov 06 2026 Stuart Inglis <stuart.inglis@gmail.com> - 2.2.0-1
- --compliance covers the commands Windows MPIO, NTFS and Failover
  Clustering send, on iSCSI and NVMe/TCP, reservations included.
* Thu Nov 05 2026 Stuart Inglis <stuart.inglis@gmail.com> - 2.1.0-1
- iSCSI SendTargets and NVMe/TCP discovery, with each LUN's details.
- --compliance tests every iSCSI and NVMe/TCP target against the standards.
- The initiator name defaults to the host's; spit -h fits 80 columns.
* Wed Oct 21 2026 Stuart Inglis <stuart.inglis@gmail.com> - 2.0.0-1
- Add the Rust spit implementation and offline source packaging.
