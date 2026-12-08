# TODO

Full plan: /root/.claude/plans/hazy-enchanting-brook.md

Coverage on LIO: SBC-3 38 of 229, SPC-3 30 of 301. About 2,200 shall statements uncited (about 1,455 mandatory-candidate).

## Done

- SPC-3 6.31 SET TARGET PORT GROUPS: four cases on LIO. The zero parameter list length case fails as LIO deviation 19 (refused with 5/24/00, reproduced twice).

## Tier 1: cluster and ALUA (LIO)

2. SPC-3 6.25 REPORT TARGET PORT GROUPS (7 shalls, mandatory). LIO and stutest.
   LIO, done: TPGS refusal, supported group state, descriptor length, one descriptor per group, short allocation (8 bytes), reserved service action (fails as LIO deviation 20: 5/20/00 where 5/24/00 is required), NVM not ready and command timeout (recorded as not run: no lab target produces either).
   stutest, NOT RUN: iSCSI portal 10.100.7.202:3260 refuses connections now (ping works); needs the stutest service back before the stutest run.
3. SPC-3 5.8.2.5 transitions between asymmetric access states (10 shalls, mandatory). Builds on deviation 17.
4. SPC-3 5.8.2.4.4 Standby and 5.8.2.4.5 Unavailable (about 7 shalls, mandatory). DONE on LIO spit-aaa-ram: standby on LUN 2 portal 3 (57 cases pass, deviation 21 for MODE SENSE/SELECT); unavailable on LUN 1 portal 5 (group "unavail", state 3, 68 cases: 4 pass, INQUIRY qualifier 000b is deviation 15). Portal 5 returned to group nonopt afterwards.
5. SPC-3 5.6.7 registering and moving the reservation (9 shalls). DONE on LIO spit-pr-ram, three initiators: pr_move.rs implements PERSISTENT RESERVE OUT REGISTER AND MOVE. Checked against the final SPC-3 (INCITS 408-2005) on 2026-12-08: the parameter list matches table 117; the CDB now carries SCOPE LU_SCOPE and TYPE 3 (the reservation being moved), since table 116 marks TYPE valid while 5.6.7 b) says it is ignored, and the TYPE 0 sent before could be refused by a device server that checks it; the refusals follow table 36 (RESERVATION CONFLICT from an unregistered nexus while a reservation exists, and from a registered non-holder). All 14 pass on LIO (2026-12-08, three portals, A and B on relative port 15). Before that they were skipped whenever the 5.6.3 cases (CRH set) ran first and left B registered: the setup's CLEAR left RESERVATIONS PREEMPTED pending on B (SPC-3 5.6.10.6 e), so B's REGISTER only reported it and "B's registration is not listed apart from A's" was recorded; the unit attentions are now drained after the CLEAR. Table 113 does not say which service actions are mandatory, so a device that does not list REGISTER AND MOVE in REPORT SUPPORTED OPERATION CODES and refuses a valid move with INVALID FIELD IN CDB gets one informational "not implemented" case; a listed one that is refused fails. When the move itself is refused, the cases that check its result are not run (one informational case says so). Not in the Windows clustering verdict. Relative target ports come from READ FULL STATUS.
6. SPC-3 5.6.3 exceptions to SPC-2 RESERVE and RELEASE (7 shalls, mandatory). PARTLY DONE on LIO spit-pr-ram (CRH set): the holder's RESERVE(6) and RELEASE(6) pass, the unregistered nexus conflicts, and the registered non-holder's RESERVE(6) and RELEASE(6) fail (LIO deviation 22: RESERVATION CONFLICT, 5.6.3 b says GOOD). On tgt the registered non-holder cases are not run: tgt lists one nexus for B's name (same as READ KEYS), so the run says "not tested".
7. SPC-3 5.6.10.5 preempting and aborting (14 shalls, mandatory). PARTLY DONE: the observable PREEMPT AND ABORT results (keys, holder, the preempted nexus told, its writes refused) are tested in pr_handover.rs. Not tested: the ACA and TST rules (a) to e) and the task aborts, which need a task in flight from the preempted nexus, and nothing in the harness holds one.
8. SPC-3 6.2.1 CHANGE ALIASES (13 shalls, mandatory). DONE on LIO spit-pr-ram: two probes that change nothing (length 0 and a list shorter than its header). LIO refuses with 5/20/00. Only the refusal and no-change parts are tested; the alias list needs REPORT ALIASES, which spit does not send. Clause text from proposal 00-425r3 (7.xx), so the final SPC-3 number may differ.

## Tier 2: sense data, errors and mode pages (LIO, tgt, stutest)

9. SPC-3 4.5.5 deferred errors (14 shalls, mandatory). PARTLY DONE (media_fault_cases.rs, --fault-lba): a WRITE to the faulted block is judged on its error (MEDIUM ERROR). tgt answers a current error (70h), which 4.5.5 allows. LIO fileio answers 2/08h (LIO deviation 25) and does not reach the deferred path: its write fails synchronously. The deferred path needs a target whose write is accepted into a cache and whose later flush fails; none in the lab does that. Not tested: 4.5.5 b to e (deferred errors on other I_T nexuses, TST, ACA).
10. SPC-3 4.5.1 to 4.5.2.4.2 descriptor-format sense (about 20 shalls combined, mandatory). PARTLY DONE: sense_descriptors.rs checks the layout of any 72h/73h answer to REQUEST SENSE DESC 1 (header, length 244 limit, descriptor lengths, one of each type, VALID and SKSV set), with unit tests. Not exercised on any reachable target: LIO refuses DESC 1 with 5/24/00, tgt answers fixed format 70h, and the CTL VM was unreachable this session (see below). Clause 6.27: DESC 1 with support returns descriptor format; without support, the standard names no answer.
11. SPC-3 7.4.8 Disconnect-Reconnect mode page (15 shalls, mandatory). PARTLY DONE: added to the MODE SELECT page cases (mode_select_pages.rs). tgt LUN 1 (spit-tgt-64k-lun1): the page is returned; a non-changeable bit is refused with 5/26/00 and changes nothing (2 pass). LIO does not return the page (info only, no case). Not tested: changeable bits (tgt has none), and the bus timing fields, which only mean something on parallel SCSI.
12. SPC-3 6.23.3 one-command parameter data (8 shalls, mandatory). PARTLY DONE: a READ (10) usage-map case (operation code first, LBA and TRANSFER LENGTH bits all one, reserved SUPPORT values refused). Passes on LIO and tgt. Not tested: the usage bits of the other CDB fields, and other commands.
13. SBC-3 5.28.1 UNMAP command overview (7 shalls). BLOCKED: stutest (10.100.7.202:3260) refuses connections (ping works), so the stutest run cannot happen here. Needs the stutest iSCSI service started on the stutest side. Not run from here.
14. SBC-3 6.5.2.3 long LBA mode parameter block descriptor (22 shalls, mandatory). BLOCKED: no target in the lab returns the long descriptor (LIO and tgt answer LONGLBA 0; CTL answers the long descriptor only as the MODE SENSE 6523 info line, see the mode cases). Needs a target that implements LONGLBA 1 (stutest, once running).

## Tier 3: power and state (LIO or tgt)

15. SPC-3 6.13 PREVENT ALLOW MEDIUM REMOVAL (10 shalls, mandatory). PARTLY DONE (prevent_removal_cases.rs, 2026-11-25): PREVENT 00b and 01b answered GOOD or not implemented (5/20/00, allowed by SBC-3 5.15); PREVENT 10b and 11b must be refused on a fixed disk (table 118 note: valid only when RMB and MCHNGR are one). LIO: not implemented, so the case passes as not implemented. tgt: answers 10b and 11b GOOD on a fixed disk (2 FAIL, a tgt deviation candidate). Not tested: the prevention itself (refusing a removal, which no lab target does), and the power-on, reset and nexus-loss clearing rules.
16. SBC-3 4.21.5.x SSU states, mandatory ones (about 13 shalls). PARTLY DONE: the stopped-state refusals (4.21.4 a, 2/04/02) and the START/STOP forms were already tested. Added SBC-3 5.25: POWER CONDITION 1h ignores START. LIO refuses the field (5/24/00, unsupported, allowed); tgt answers GOOD and stays ready. Not tested: the timers and the idle and standby transitions, which need Power Condition mode page timers that no lab target exposes to spit.
17. SPC-3 6.17.4 OPERATING PARAMETERS (12 shalls, mandatory). PARTLY DONE (operating_parameters_cases.rs): RECEIVE COPY RESULTS service action 03h, run when REPORT SUPPORTED OPERATION CODES lists EXTENDED COPY. LIO: GOOD, but byte 4 (reserved) is 01h: LIO deviation 23 (SPC-3 3.3.9). tgt: EXTENDED COPY not listed, service action refused, passes. Not tested: the rest of table 139 (the maximum counts, granularities and held data limit) against the standard's ranges; the copy operations themselves (item 29).

## Tier 4: security (blocked until a target implements access controls)

18. SPC-3 8.3.1.2 overview (8 shalls) and 8.3.1.7 verifying access rights (17 shalls). BLOCKED: no lab target implements SPC-3 access controls (LUN access rights, MANAGE ACL). LIO's initiator ACLs are not SPC-3 8.3 access controls. Needs a target with SPC-3 8.3 access controls.
19. SPC-3 8.3.1.10 access controls log (12 shalls) and 8.3.1.12 persistence (10 shalls). BLOCKED: same as 18.
20. SPC-3 8.3.2.3.2 REPORT LU DESCRIPTORS (28 shalls). BLOCKED: same as 18.
21. SPC-3 8.3.3.x MANAGE ACL, ACCESS ID ENROLL, DISABLE, CLEAR LOG, OVERRIDE LOCKOUT (about 60 shalls). BLOCKED: same as 18.

## Tier 5: failure and power cycles (needs your approval for a target restart)

22. SPC-3 5.6.4.1 preserving reservations through power loss (5 shalls, optional). DONE on LIO spit-pr-ram (power_cycle_cases.rs, --power-cycle 'systemctl restart target', 2026-11-25): a REGISTER and RESERVE with APTPL 1 survive the restart (READ KEYS and READ RESERVATION). The target was saved with targetctl save first.
23. SBC-3 4.15.9 power loss effects on caches (6 shalls, optional). DONE in part on LIO spit-pr-ram (same run): a block written and synchronized before the restart reads back as written. Not tested: data not synchronized before the power loss (the standard allows its loss).

## Tier 6: destructive or blocked (needs explicit confirmation)

24. SBC-3 5.3.2.2 FORMAT UNIT parameter list header (34 shalls, mandatory). RUN on the designated LUN (spit-pr-ram, LUN 0, --destructive): LIO does not implement FORMAT UNIT (5/20/00, RSOC agrees). LIO deviation 24. The LUN was not formatted. Not tested on CTL or tgt (not designated).
25. SBC-3 5.3.2.3 initialization pattern descriptor (12 shalls). RUN on the designated LUN with --destructive: all cases refused (5/20/00) by LIO, which has no FORMAT UNIT (deviation 24). Not confirmed on a target that implements FORMAT UNIT.
26. SPC-3 6.5 LOG SELECT (18 shalls) and 6.6 LOG SENSE (12 shalls). PARTLY DONE: LOG SENSE is implemented by CTL (spit-ctl-1), and two LOG SENSE shalls fail there (page list and parameter order, CTL-DEVIATIONS.md). LOG SELECT is optional and no lab target implements it (LIO and tgt refuse LOG SENSE; CTL does not list LOG SELECT), so its shalls are not testable here.
27. SPC-3 6.34 WRITE ATTRIBUTE (28 shalls) and 6.14.1 READ ATTRIBUTE (9 shalls). BLOCKED: both are optional (SPC-3 table: O). LIO, tgt and CTL refuse or do not list them; READ ATTRIBUTE answers 5/20/00 on LIO and tgt. Needs a target that implements attributes (SMC-type or tape devices).
28. SPC-3 6.35.7 and 6.35.8 download microcode with offsets (28 shalls). BLOCKED: WRITE BUFFER is conditional (SPC-3 table: C). The designated LUN (LIO spit-pr-ram) does not list WRITE BUFFER, and CTL and tgt are not designated for destructive writes. Needs a designated target that implements WRITE BUFFER download.
29. SPC-3 6.3.3 segment descriptor errors (29 shalls) and 6.3.7.5 block-to-block operations (21 shalls). DONE on LIO (vaai.rs, 2026-12-04): EXTENDED COPY (LID1) with an E4h target descriptor naming the LUN by a VPD 83h designator (NAA preferred); a four-block copy read back, a zero-block segment, reserved target (F0h, 26h/07h) and segment (BFh, 26h/09h) types, an unreachable copy target (COPY ABORTED), a list cut short (1Ah/00h), one descriptor over each limit (26h/06h, 26h/08h), and the OPERATING PARAMETERS list. All pass on LIO. CTL: no copy can be described (no designator of 20 bytes or less in VPD 83h). tgt: not implemented. Not tested: the stream and offset segment types, which a block device need not support.
30. SBC-3 6.5.9 Verify Error Recovery (5 shalls). DONE on CTL (spit-ctl-1): the page is returned, the changeable bit is changed and restored, and the non-changeable bit and the EER/DCR and DTE/PER combinations are refused (all pass). LIO and tgt do not return the page (info only).

## Multi-LUN, multi-portal ALUA target (spit-aaa-ram, 2026-11-24)

- LIO target iqn.2026-12.com.stutools:spit-aaa-ram: five portals (127.0.0.21 to .25), three LUNs (fileio spitaaa0 to spitaaa2, 1 GiB each in /dev/shm), one initiator ACL set per portal for spit-initiator, -b and -c.
- ALUA: LUN 0 active/optimized on all five portals (5 active/active/active/active/active). LUN 1: portals 1 to 3 active/optimized, 4 and 5 active/non-optimized (group nonopt). LUN 2: portals 1 and 2 active/optimized, 3 to 5 standby (group standby).
- Created by hand in configfs (`mkdir` under alua/, `tg_pt_gp_id`, `alua_tg_pt_gp` per TPG LUN). Not saved to /etc/target; a LIO restart loses it.
- Clean runs (nothing else on the target): LUN 0 single 210 of 3250 failed, LUN 0 three initiators 305 of 4635 failed. LUN 1 and LUN 2 single ran on the same build.
- The coherence and PR broken-pipe failures seen in an overlapping run came from two spit jobs on one LUN at once, not from LIO. Clean runs have none.
- Three-initiator failures beyond the single run are all LIO deviations 1 to 4 (RELEASE type mismatch, registrants-only conflicts for an unregistered nexus with a shared name, same-name second path). The same cases fail on spit-pr-ram.
- CTL now has three LUNs (ctl.conf: lun 0, 1, 2, 1 GiB each). LUN 1 and LUN 2 single: 131 of 532 failed each, the same cases as LUN 0.
- gotgt: its daemon panics (nil pointer at pkg/scsi/backingstore.go:78, InSDBBuffer nil, reached through SBCReadWrite) on the variable-length CDB cases at the end of a target section, and every session drops. Seen at 11:00:20 on 2026-11-24.
- spit bugs fixed: REPORT LUNS "lists LUN 0" and the Windows allocation-16 check assumed LUN 0 comes first in the list; SPC-3 6.21 does not order it. Both now judge the shape of the list.
- LIO deviation 21 recorded: standby port refuses MODE SENSE and MODE SELECT with 2/04/0Bh (SPC-3 5.8.2.4.4 requires them).
- Item 3 (transitions): the refusal cases (5/26/00 for 0Fh and for an unsupported state, no change after) pass on all three ALUA LUNs. The explicit transition runs on spit-alua-ram, LUN 1 and LUN 2. The other nexus 2Ah/06h is missing: deviation 17, the same on every target.

## Sources

- SPC-3: /root/INCITS 408-2005[R2010].pdf (the final standard; the 08-309r1 FDIS compilation was used before it was found).
- SBC-3: /root/INCITS+514-2014.pdf. Use these for the clause text, not the T10 proposals.

## Findings from this session (not yet LIO deviations)

- CTL: deviations 3 (LOGICAL UNIT RESET has no response) and 4 (GET LBA STATUS gets no answer and the target then wedges with overlapped-command answers). Deviation 4 is isolated: GET LBA STATUS alone hangs a fresh guest (sg3_utils and spit), UNMAP alone does not. Listed in rust/iscsi/CTL-DEVIATIONS.md. CTL advertises GET LBA STATUS, so the hang is a supported command with no answer. Since 2026-12-04 spit sends GET LBA STATUS last for each LUN, so a CTL run of one LUN is reliable to the end (no 5/4e/00 answers; 34 of 800 fail). Each CTL LUN still needs its own run on a fresh guest.
- VAAI and ODX verdicts (vaai.rs, 2026-12-04): spit now ends each LUN with one verdict per offloaded operation (COMPARE AND WRITE, WRITE SAME (10)/(16)/(32), EXTENDED COPY, UNMAP, GET LBA STATUS, POPULATE TOKEN, WRITE USING TOKEN, RECEIVE ROD TOKEN INFORMATION): not implemented, implemented and correct, implemented but wrong, advertised but refused, or no answer. New findings: LIO deviation 26 (WRITE SAME (32) processed without type 2 protection); CTL deviations 5 (WRITE SAME (16) NDOB 1 with UNMAP 0 accepted) and 6 (every 32-byte CDB drops the connection); tgt answers WRITE SAME (16) NDOB 1 with UNMAP 0 with MEDIUM ERROR 3/11/00 and lists UNMAP but refuses it (TGT-64K-TRIAGE.md). Each confirmed in three runs, except tgt's on two LUNs in one run.
- LIO spit-pr-ram drops the connection, instead of answering, for QUERY TASK, QUERY TASK SET and QUERY ASYNCHRONOUS EVENT when iSCSIProtocolLevel is below 2 (tmf section; three runs). tgt and gotgt answer function rejected (255). Needs the RFC 7143 11.6.1 and RFC 7144 6.3 text to decide whether it is a deviation.
- tgt spit-tgt-64k-lun1 answers PREVENT ALLOW MEDIUM REMOVAL 10b and 11b GOOD on a fixed disk (SPC-3 table 118 note). 2 FAIL in the run of 2026-11-25.
- CTL VM (spit-ctl, 10.80.0.2): restarted 2026-11-25 (it had stopped answering, with tasks stuck after a LUN reset). See rust/iscsi/CTL-DEVIATIONS.md.
- Older note, now resolved: CTL VM (spit-ctl, 10.80.0.2) was unreachable. The namespace address was missing and was restored, but the VM's console (/var/tmp/spit-ctl-vm/console.log) shows repeated header digest failures and dropped connections, and ARP for 10.80.0.2 stays incomplete. A VM restart needs approval.
- tgt CHAP: spit-tgt-64k had no account bound, so every login was refused. spit-chap-user is now bound to target 1 (tgtadm, 2026-11-25).

## Open questions

- Approve a restart of LIO or tgt for Tier 5? Answered: restart done on 2026-11-25 (saved config first).
- Confirm a LUN for FORMAT UNIT and microcode (Tier 6)? Answered: the designated RAM LUN (spit-pr-ram, LUN 0) is used.
- Is any target available that implements access controls (Tier 4)? Still no. Blocked items 18 to 21.

## Still open from earlier

- stutest: five failures predate this work (duplicate-key login, four STOP UNIT cases).
- Sequential clean runs of LUN 0 (single then three-initiator) start after no other run is active: earlier overlapping runs on the same LUN (single rerun and three-initiator at the same time) caused false coherence and PR failures; do not run two spit jobs on one LUN.
