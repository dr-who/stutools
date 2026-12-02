# CTL deviations (FreeBSD 15.1 guest, ctl.conf)

Found by the compliance suite against CTL (spit-ctl-1, 10.80.0.2), 2026-11-25. The guest was reachable again after the
host route was checked (a stale ARP entry; the guest itself was not restarted).

## Found by the LOG SENSE cases

- **1. The supported log pages list is not in ascending order.** SPC-3 7.2.12 (INCITS 408-2005, Supported Log Pages page, 00h, "SUPPORTED PAGE
  LIST"): the list "shall contain a list of all log page codes implemented by the logical unit in ascending order beginning
  with page code 00h". CTL returns 00h 0Dh 0Ch 19h 2Fh. Test: `rust/src/iscsi/log_sense_cases.rs`, "LOG SENSE page 00h
  ascending".

- **2. Log parameters are not transferred in ascending order of parameter code.** SPC-3 6.6 (LOG SENSE): "Log parameters
  within the specified log page shall be transferred in ascending order according to parameter code." CTL returns the
  parameters of log page 0Ch out of order. Test: `rust/src/iscsi/log_sense_cases.rs`, "LOG SENSE parameters in ascending
  order of parameter code".

## Found by the UNMAP and GET LBA STATUS cases

- **3. LOGICAL UNIT RESET has no response.** RFC 7143 11.6: "For the functions ... LOGICAL UNIT RESET ... the target
  performs the requested task management function and sends a task management response back to the initiator." CTL drops
  the connection instead. Reproduced in two runs on the fresh guest (2026-11-25; the tmf section). This is a deviation.

- **4. UNMAP is accepted with GOOD while VPD B2h advertises no unmap (LBPU 0), and then GET LBA STATUS gets no answer.**
  In the fresh run, "UNMAP one block" returned GOOD (the case expects 5/20/00 for a device with no UNMAP), GET LBA STATUS
  (16) timed out (no response: EAGAIN on the socket), and every command after it returned 5/4e/00 (OVERLAPPED COMMANDS
  ATTEMPTED). The same wedge appears in the first run (146 overlapped answers) and the rerun. Not yet isolated: whether
  the UNMAP or the GET LBA STATUS is the cause. Until then the pr, tmf and later CTL results of these runs are not reliable.

## Reproduced, not yet a numbered deviation

- The "reserve before LOGICAL UNIT RESET" refusal is the same wedge: the REGISTER and RESERVE before the reset answer
  5/4e/00 (see 4). Test: `rust/src/iscsi/task_management.rs`.

## Lab notes

- The guest had been silent for a day with tasks that never terminated after an earlier LOGICAL UNIT RESET run. It was
  restarted on 2026-11-25 with its original command line, run inside the spit-ctl network namespace (tap0 lives there).
