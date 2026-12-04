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
  sg3_utils on a fresh guest; it reproduces without UNMAP. CTL advertises GET LBA STATUS (SERVICE ACTION IN (16), opcode
  9Eh, service action 12h) in REPORT SUPPORTED OPERATION CODES (sg_opcodes, 2026-12-04), so the hang is a supported
  command that gets no answer:
  - Fresh guest, GET LBA STATUS (sg_get_lba_status --lba=0) alone: no answer. The process sat in uninterruptible sleep
    until the guest was restarted, and the session would not log out.
  - Fresh guest, UNMAP of one block (sg_unmap --lba=0 --num=1) alone: GOOD, and INQUIRY answers afterwards. UNMAP does not
    wedge the target by itself, although it is still accepted with GOOD while LBPU is 0 (a separate question).
  - The earlier spit run showed the same sequence: UNMAP GOOD, then GET LBA STATUS no answer, then every later command
    5/4e/00 (OVERLAPPED COMMANDS ATTEMPTED). The earlier wedge is therefore GET LBA STATUS, not UNMAP.
  - Two independent initiators (spit and sg3_utils) hang on the same command on the same guest.
  Not yet known: why CTL does not answer (the guest source is not on this machine), and whether the hang depends on the
  LBA or allocation length. The PR, tmf and later results of the runs before 2026-12-04 are not reliable. Since
  2026-12-04 spit sends GET LBA STATUS after every other command of a LUN, in a session of its own, so a run on one LUN is
  reliable to the end: the CTL run of LUN 0 now has no 5/4e/00 answers (146 before) and 34 of 800 cases fail (134 of 545
  before). The other LUNs of the target are still wedged after it, so each CTL LUN needs its own run on a fresh guest.
  Lab note: the guest was restarted twice on 2026-12-02 and before each run on 2026-12-04 to clear the hang. It runs in
  the spit-ctl namespace, as before.

## Found by the VAAI and 32-byte command cases (2026-12-04)

- **5. WRITE SAME (16) with NDOB 1 and UNMAP 0 is accepted.** SBC-3 5.44 table 122: for NDOB 1 and UNMAP 0 "the device
  server shall terminate the command with CHECK CONDITION status with the sense key set to ILLEGAL REQUEST and the
  additional sense code set to INVALID FIELD IN CDB". CTL answers GOOD. Reproduced in three runs on LUN 0 (2026-12-04).
  Test: `rust/src/iscsi/vaai.rs`, "SBC-3 5.44 table 122 WRITE SAME (16) with NDOB 1 and UNMAP 0 refused".

- **6. Every 32-byte CDB drops the connection.** READ (32), VERIFY (32), WRITE (32), WRITE AND VERIFY (32), WRITE SAME
  (32) and ORWRITE (32), each sent in an Extended CDB AHS on a session without digests, end the connection instead of
  being answered. CTL's LUN has type 0 protection (PROTECT 0), so SBC-3 4.22.2.2 requires the first five to be
  "terminated by the device server with CHECK CONDITION status with the sense key set to ILLEGAL REQUEST and the
  additional sense code set to INVALID COMMAND OPERATION CODE"; a dropped connection is no SCSI status at all. Reproduced
  in three runs on LUN 0 (2026-12-04). Test: the `sbc` section rows for the 32-byte commands
  (`rust/src/iscsi/command_probes.rs`). Not yet isolated: whether CTL rejects the Extended CDB AHS itself (an iSCSI
  question, RFC 7143 11.2.2.3) or the commands.

  The rest of CTL's offload set on LUN 0: COMPARE AND WRITE (with the two-host race), WRITE SAME (10) and (16) over a range
  and the other WRITE SAME error rules, and ODX (POPULATE TOKEN, RECEIVE ROD TOKEN INFORMATION, WRITE USING TOKEN) are
  correct. EXTENDED COPY (LID1) accepts an empty parameter list, but no copy could be sent: the LUN's VPD 83h designators
  are a 24-byte T10 vendor ID and a 44-byte SCSI name string, and an E4h target descriptor holds at most 20 bytes (SPC-3
  6.3.6.2). A lab LUN with an NAA designator (ctl.conf) would let the copy cases run; VMware's XCOPY needs one too.

## Reproduced, not yet a numbered deviation

- UNMAP is accepted with GOOD while VPD B2h says LBPU 0 ("indicates that the device server does not support the UNMAP
  command", SBC-3 6.6.4) and READ CAPACITY (16) says LBPME 0 (fully provisioned). REPORT SUPPORTED OPERATION CODES lists
  UNMAP, so CTL's two advertisements disagree. SBC-3 has no "shall" that a fully provisioned logical unit refuse UNMAP;
  4.7.2 says only that it "shall not cause any LBA ... to become unmapped", which a read after the UNMAP could check. Test:
  `rust/src/iscsi/provisioning.rs`, "UNMAP one block" (it expects the refusal LBPU 0 implies).

- The "reserve before LOGICAL UNIT RESET" refusal is the same wedge: the REGISTER and RESERVE before the reset answer
  5/4e/00 (see 4). Test: `rust/src/iscsi/task_management.rs`.

## Lab notes

- The guest had been silent for a day with tasks that never terminated after an earlier LOGICAL UNIT RESET run. It was
  restarted on 2026-11-25 with its original command line, run inside the spit-ctl network namespace (tap0 lives there).
