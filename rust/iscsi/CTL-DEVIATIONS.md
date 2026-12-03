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

- **4. GET LBA STATUS gets no answer, and the target then stops answering every command.** Isolated on 2026-12-02 with
  sg3_utils on a fresh guest; it reproduces without UNMAP. Whether CTL advertises GET LBA STATUS in REPORT SUPPORTED
  OPERATION CODES was not checked, so a hang on a command the target says it does not support is not ruled out yet:
  - Fresh guest, GET LBA STATUS (sg_get_lba_status --lba=0) alone: no answer. The process sat in uninterruptible sleep
    until the guest was restarted, and the session would not log out.
  - Fresh guest, UNMAP of one block (sg_unmap --lba=0 --num=1) alone: GOOD, and INQUIRY answers afterwards. UNMAP does not
    wedge the target by itself, although it is still accepted with GOOD while LBPU is 0 (a separate question).
  - The earlier spit run showed the same sequence: UNMAP GOOD, then GET LBA STATUS no answer, then every later command
    5/4e/00 (OVERLAPPED COMMANDS ATTEMPTED). The earlier wedge is therefore GET LBA STATUS, not UNMAP.
  - Two independent initiators (spit and sg3_utils) hang on the same command on the same guest.
  Not yet known: why CTL does not answer (the guest source is not on this machine), and whether the hang depends on the
  LBA or allocation length. The PR, tmf and later CTL results of the earlier runs are therefore not reliable until the
  guest is rerun with GET LBA STATUS skipped or fixed.
  Lab note: the guest was restarted twice on 2026-12-02 to clear the hang. It runs in the spit-ctl namespace, as before.

## Reproduced, not yet a numbered deviation

- The "reserve before LOGICAL UNIT RESET" refusal is the same wedge: the REGISTER and RESERVE before the reset answer
  5/4e/00 (see 4). Test: `rust/src/iscsi/task_management.rs`.

## Lab notes

- The guest had been silent for a day with tasks that never terminated after an earlier LOGICAL UNIT RESET run. It was
  restarted on 2026-11-25 with its original command line, run inside the spit-ctl network namespace (tap0 lives there).
