# LIO deviations found by spit

Found by `spit --iscsi 127.0.0.2/iqn.2026-12.com.stutools:spit-pr-ram --compliance` (harness/lio-ram),
which runs the persistent reservation cases over three portals. Each entry names the clause, what the
standard requires, what LIO returned, and the control that separates a LIO fault from a spit fault.
These are findings to confirm with LIO's maintainers, not yet filed.

## 1. RELEASE of a reservation with a different TYPE or SCOPE, by the holder

- Clause: SPC-3 5.6.10.2. The holder's RELEASE whose TYPE or SCOPE does not match the reservation
  must complete with CHECK CONDITION, ILLEGAL REQUEST, INVALID RELEASE OF PERSISTENT RESERVATION
  (ASC 26h, ASCQ 04h, the code in the SPC-4 table INCITS 513), and the reservation is not altered.
- LIO: RESERVATION CONFLICT (status 18h).
- Seen in every reservation type (6 cases per run). The control is the holder's correct RELEASE, which
  gets GOOD in the same run, so the holder and the reservation are right.

## 2. Non-holder RELEASE by a registered sibling port (same initiator name, different ISID)

- Clause: SPC-3 5.6.10.2 (a registered nexus that is not the holder: GOOD, nothing released).
- LIO: RESERVATION CONFLICT.
- Control: a non-holder from a different initiator name (`spit-initiator-b`) gets GOOD for RELEASE in
  every type. So LIO handles the release when the initiator name differs.

## 3. Unregistered I_T nexus sharing a name with a registered port (different ISID)

- Clause: SPC-3 6.11.1 and table 13 (SBC-3 5.13 reservation rules): reads and writes from an
  unregistered nexus must conflict under registrants-only and all-registrants types.
- LIO, with the port named by B's initiator name and a different ISID: GOOD for READ and WRITE, and for
  SYNCHRONIZE CACHE, WRITE SAME, WRITE AND VERIFY and COMPARE AND WRITE.
- Control: the same port under its own initiator name (`spit-initiator-c`, passed as the third name of
  `--iscsi-initiator`): every case gets RESERVATION CONFLICT as the standard requires. So the conflict
  is applied when the initiator name differs, and LIO does not apply it when only the ISID differs.

## 4. A second path of the holder (same name, ISID differs in its qualifier) writes while the holder holds

- Clause: SPC-3 5.6.1 and table 13: a write from a nexus other than the holder must conflict.
- LIO: GOOD. Same cause as 3: the name matches, so LIO treats the path as the holder's nexus.

## Not yet explained

- READ FULL STATUS lists three distinct iSCSI TransportIDs with their ISIDs, so LIO keeps the
  registrations apart. What is not yet known is why the conflict check does not use the ISID the same
  way. A wire trace of the same run with the registrations is the next check.
- The wire trace shows the sessions carry distinct ISIDs (80a1, 80b2, 80c3, 80d4), and that the
  unregistered port's key is never registered, so spit sends what the test describes.

## Found by the CHAP credentialed run (spit-chap-ram, one-way and mutual CHAP)

Confirmed against the spec text:

- **5. VERIFY (10) and VERIFY (16) with BYTCHK 01b or 11b and one byte changed return GOOD.** SBC-3 5.29
  and 5.31: the compare must MISCOMPARE (CHECK CONDITION, MISCOMPARE, ASC 1Dh). The data-out buffer is sent
  (see the local path), so LIO does not compare the buffer. The same result came from the SATA drive, so
  it is not the SAT layer.
- **6. REQUEST SENSE with DESC=1 returns CHECK CONDITION 5/24/00.** SPC-3 6.27: DESC 1 returns descriptor
  format when supported and fixed format otherwise. No refusal is allowed.
- **7. SELECT REPORT 01h lists LUN 0.** SPC-3 6.21: SELECT REPORT 01h lists only well-known logical units.
- **8. Short block descriptor NUMBER OF LOGICAL BLOCKS is one less than the capacity** (2097151 for a
  2097152-block LUN). SBC-3 6.5.2.2 gives the number of logical blocks.

Candidates, the clause not yet checked against the text:

- **9. MODE SELECT with a header only (no pages) returns CHECK CONDITION 5/1A/00.** spit's cited clause (SPC-6
  6.12) says a header-only list sets nothing and is not an error.
- **10. Unlisted LUN INQUIRY returns CHECK CONDITION 5/25/00.** SPC-3 6.4.2 may require GOOD with qualifier 011b.
- **11. Unknown target at login returns status 0301 and closes.** RFC 7143 11.13.5 gives 0203h (target not found).
- **12. WRITE SAME (16) with UNMAP on a LUN that does not advertise LBPWS returns invalid opcode.** The
  expectation in spit (GOOD or CHECK CONDITION 5/24/00) may be the wrong one for this LUN.
- **13. Caching and Control page and VPD B0h framing: "length 16" disagrees with the standard page length.**
  To check against SBC-3 6.6.3.

## Found by the standby run (spit-alua-ram, TPG2 on 127.0.0.8, LUN in the standby group)

- **14. MODE SENSE (10) and MODE SELECT (10) of the Caching page return CHECK CONDITION 2/04/0Bh
  (TARGET PORT IN STANDBY STATE) on a standby port.** SPC-3 5.8.2.4.4 (d) and (e): a standby port shall
  support MODE SELECT and MODE SENSE, as it does in active/optimized. LIO supports both on the active port
  (the same run passes them there), so the refusal is a deviation. Control: TEST UNIT READY and READ (10) on the
  same port do return 2/04/0Bh, and the same run passes INQUIRY, REPORT LUNS, REPORT TARGET PORT GROUPS,
  REQUEST SENSE and the PR commands, which SPC-3 also lists.
- Spit gap, not LIO: LOG SENSE, SEND DIAGNOSTIC and the echo-buffer modes are accepted as a refusal on
  standby. The clause requires them to work when the active port supports them. The case should compare
  with the active port's REPORT SUPPORTED OPERATION CODES answer.

## Found by the unavailable-state cases (spit-alua-ram, default group set to unavailable)

- **15. INQUIRY on a port in the unavailable state returns peripheral qualifier 000b.** SPC-3 5.8.2.4.5 a): the
  qualifier shall be 001b. The same run passes REPORT LUNS, REPORT TARGET PORT GROUPS, REQUEST SENSE, and the
  refusals of TEST UNIT READY and READ (10) with NOT READY, TARGET PORT IN UNAVAILABLE STATE (04h, 0Ch), so the
  state itself is recognised. Control: the same INQUIRY on an active/optimized port returns 000b correctly.

## Found by the ATS race (spit-pr-ram, two hosts, 100 rounds)

- **16. COMPARE AND WRITE is not atomic across initiators: in 13 of 100 rounds both hosts get GOOD.** SBC-3 5.2:
  COMPARE AND WRITE performs its read, compare and write "as an uninterrupted sequence of actions (see 4.27)". With
  both hosts comparing the same expected block, only one may win each round; LIO lets both succeed, so the second
  host's compare ran before the first host's write. Control: the single-host cases on the same target all pass
  (compare matches, compare fails, miscompare offset, zero length, over the limit, past the last LBA).

## Found by the explicit ALUA transition (spit-alua-ram, SET TARGET PORT GROUPS of group 1, two runs)

- **17. An explicit ALUA change does not report ASYMMETRIC ACCESS STATE CHANGED (2Ah/06h) to the other I_T nexus.**
  SPC-3 5.8.2.5: after an explicit change, a unit attention with that code is established "for the initiator port
  associated with every I_T nexus other than the I_T nexus on which the SET TARGET GROUPS command was received".
  The watcher session (a different ISID) gets nothing, in both runs. The SET TARGET PORT GROUPS itself is GOOD and
  REPORT TARGET PORT GROUPS shows the new state, so the change happened; only the attention is missing. Control: the
  same LUN reports the other nexus's unit attention for a task management reset (29h/03h), so delivery to other
  nexuses works in general.

## Found by the transition window probe (spit-alua-ram, both portals in one run, 2026-11-13)

- **18. The explicit change's unit attention reaches the nexus on the moving group's portal, not the other nexus on the sending portal.**
  SPC-4 5.15.2.5: after an explicit change, "a unit attention condition ... for the initiator port associated with every
  I_T nexus other than the I_T nexus on which the SET TARGET PORT GROUPS command was received". spit sent SET TARGET PORT
  GROUPS on 127.0.0.7 (group 0). A reader on 127.0.0.8 (group 1, the group that moved) got CHECK CONDITION 6/2A/06 on its
  first read after the change. A watcher on 127.0.0.7 with another ISID got nothing (deviation 17 again, same run).
  Reproduced in four runs (the probe run plus three repeats, 2026-11-13): the reader got 6/2A/06 every time and the
  watcher got nothing every time. The watcher is the only nexus on the sending portal. Test: `rust/src/iscsi/alua_window.rs`,
  case "transition window" in the mpio section. Control: the reader's answers before the change were the standby
  refusal (2/04/0Bh) and after it GOOD, so the change itself was seen at once.
- **Window observation (same run):** the standby answers (2/04/0Bh), then 6/2A/06, then GOOD. No BUSY and no
  CHECK CONDITION 2/04/0Ah were seen, so LIO changes the state atomically (SPC-4 5.15.2.5 a and b do not apply).

## Found by the SET TARGET PORT GROUPS parameter list length of zero (spit-pr-ram, 2026-11-17)

- **19. A parameter list length of zero is refused with INVALID FIELD IN CDB.**
  SPC-3 6.31: "A parameter list length of zero specifies that no data shall be transferred, and that no change shall be
  made in the asymmetric access state of any target port groups." The length is valid, so the command shall not be refused
  for it. LIO refuses it with CHECK CONDITION 5/24/00. The state is unchanged (active/optimized before and after), so the
  refusal is harmless, but the command does not complete as the standard says. Reproduced in two runs (2026-11-17). Test:
  `rust/src/iscsi/alua.rs`, case "SPC-3 6.31 SET TARGET PORT GROUPS with a parameter list length of zero" in the mpio
  section. Control: the state check after it ("no state change for a parameter list length of zero") passes.

## Found by the MAINTENANCE IN reserved service action (spit-pr-ram, 2026-11-17)

- **20. A reserved service action is refused with INVALID COMMAND OPERATION CODE, not INVALID FIELD IN CDB.**
  SPC-3 4.3.1: "If a logical unit receives a reserved CDB code value in a field other than the OPERATION CODE field, then
  the logical unit shall terminate the command with CHECK CONDITION status ... INVALID FIELD IN CDB." Service action 1Fh of
  MAINTENANCE IN (opcode A3h) is reserved, so the answer shall be 5/24/00. LIO answers 5/20/00. Reproduced in two runs
  (2026-11-17). Test: `rust/src/iscsi/alua.rs`, case "SPC-3 6.25 MAINTENANCE IN with reserved service action 1Fh refused"
  in the mpio section. Control: the REPORT TARGET PORT GROUPS case with the valid service action passes.

## Found by the standby port cases (spit-alua-ram and spit-aaa-ram LUN 2, 2026-11-24)

- **21. MODE SENSE (10) and MODE SELECT (10) through a standby port are refused with 2/04/0Bh.**
  SPC-3 5.8.2.4.4 lists MODE SELECT (d) and MODE SENSE (e) among the commands the device server "shall support" in the
  standby state, when it supports them in active/optimized. LIO serves them in the active state and refuses them in
  standby with NOT READY, LOGICAL UNIT NOT ACCESSIBLE, TARGET PORT IN STANDBY STATE (04h/0Bh). Reproduced on
  spit-alua-ram (LUN 0, group standby) and spit-aaa-ram (LUN 2, portals 127.0.0.23 to .25 in standby). Test:
  `rust/src/iscsi/standby_cases.rs`, "standby: MODE SENSE (10)" and "standby: SPC-3 6.8 MODE SELECT (10) of the current
  Caching page" in the mpio section. Controls: INQUIRY, REPORT LUNS, REPORT TARGET PORT GROUPS, REQUEST SENSE and the
  PERSISTENT RESERVE commands pass on the same standby port.

## Found by the SPC-3 5.6.3 exceptions (spit-pr-ram, three initiators, 2026-11-25)

- **22. RESERVE(6) and RELEASE(6) from a registered non-holder under a registrants only reservation return RESERVATION
  CONFLICT.** SPC-3 5.6.3 b): a RESERVE(6) or RELEASE(6) from "an I_T nexus that is registered if a registrants only or
  all registrants type persistent reservation is present" shall complete with GOOD status and change nothing (CRH set).
  LIO conflicts. Reproduced on spit-pr-ram: B registered (checked by READ KEYS first), A holds type 5, RESERVE(6) and
  RELEASE(6) from B return RESERVATION CONFLICT, and the holder stays A. The holder's own RESERVE(6) and RELEASE(6) pass,
  as does C's (unregistered) RESERVE(6) conflict. Test: `rust/src/iscsi/pr_move.rs`, `spc2_exceptions`, called from
  `reservations.rs` when CRH is set.

## Found by the RECEIVE COPY RESULTS OPERATING PARAMETERS cases (spit-pr-ram, 2026-11-25)

- **23. OPERATING PARAMETERS data has a non-zero reserved byte.** SPC-3 6.17.4 and table 139 define bytes 4 to 7 as
  reserved. SPC-3 3.3.9: "A reserved bit, byte, word or field shall be set to zero". LIO returns byte 4 as 01h (bytes 4
  to 7 are 01 00 00 00), with CHECK CONDITION absent and GOOD status. Reproduced in two runs (2026-11-25). Test:
  `rust/src/iscsi/operating_parameters_cases.rs`, case "SPC-3 6.17.4 OPERATING PARAMETERS data (table 139)" in the disk
  section. Controls: the command is GOOD (the EXTENDED COPY listed branch runs because LIO lists EXTENDED COPY), and the
  AVAILABLE DATA check passes. tgt refuses the service action (EXTENDED COPY not listed), so the case passes there.

## Found by the destructive cases on the designated LUN (spit-pr-ram, 2026-11-25)

- **24. FORMAT UNIT is not implemented.** SBC-3 table 34 (command 04h) lists FORMAT UNIT as mandatory for direct access
  devices, and SBC-3 5.3.1 defines it. LIO refuses every form (no parameter data, a short header of zeros, a LONGLIST
  header, a PROTECTION FIELD USAGE and an initialization pattern) with CHECK CONDITION 5/20/00 (INVALID COMMAND OPERATION
  CODE). REPORT SUPPORTED OPERATION CODES also says it is not supported (one_command SUPPORT 001b). The designated RAM LUN
  was not formatted. Reproduced in two runs (2026-11-25). Test: `rust/src/iscsi/format_cases.rs` (run with `--destructive`
  on the designated LUN), and the existing "SBC-3 53 FORMAT UNIT" row (RSOC agrees).

- **25. A medium error on a fileio backstore is reported as NOT READY 2/08/00, not MEDIUM ERROR.** SBC-3 4.18.1 requires a
  MEDIUM ERROR (3) for an unrecovered medium error. A LUN fileio backstore on /dev/mapper/spit-fault (a dm error region at
  LBA 2048 to 2175) answers both READ (10) and WRITE (10) of LBA 2048 with CHECK CONDITION 2/08/00 (LOGICAL UNIT
  COMMUNICATION FAILURE). The tgt LUN on the same device answers 3/11/00. Reproduced in two runs (2026-11-25, target
  spit-wce-fault, `--fault-lba 2048`). Test: `rust/src/iscsi/media_fault_cases.rs`.

## Found by the VAAI and 32-byte command cases (spit-pr-ram, 2026-12-04)

- **26. WRITE SAME (32) is processed on a logical unit without type 2 protection.** SBC-3 4.22.2.2: "If type 0 protection
  is enabled, then the following medium access commands are invalid and shall be terminated by the device server with
  CHECK CONDITION status with the sense key set to ILLEGAL REQUEST and the additional sense code set to INVALID COMMAND
  OPERATION CODE: ... e) WRITE SAME (32)." SBC-3 5.45 also says the device server "shall process a WRITE SAME (32)
  command only if type 2 protection is enabled". spit-pr-ram has PROTECT 0 (type 0), lists WRITE SAME (32) in REPORT
  SUPPORTED OPERATION CODES, and answers it GOOD. Reproduced in three runs (2026-12-04). Test: the "SBC-3 5.45 WRITE SAME
  (32)" row of the `sbc` section (`rust/src/iscsi/command_probes.rs`); the `vaai` verdict reports it as implemented but
  wrong.

  The rest of LIO's offload set is correct on spit-pr-ram: COMPARE AND WRITE, WRITE SAME (10) and (16) over a range and
  their error rules (NDOB without UNMAP, ANCHOR without UNMAP, zero blocks with WSNZ 1, a range past the last LBA), and
  EXTENDED COPY (LID1) with an E4h target descriptor: a four-block copy, a zero-block segment, reserved target (F0h) and
  segment (BFh) types, an unreachable copy target (COPY ABORTED 0Dh/02h), a list cut short (1Ah/00h), and one descriptor
  over each limit (26h/06h, 26h/08h). UNMAP, GET LBA STATUS and the ODX token commands are not implemented and are refused
  cleanly. WRITE SAME (16) with UNMAP is deviation 12.
