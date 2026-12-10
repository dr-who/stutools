# Fault benches

spit against istgt with faults injected while it runs. Needs Docker with privileged containers.

    sh iscsi/faults/run.sh            # every bench, in parallel: ~7 min
    sh iscsi/faults/run.sh dm proxy   # some
    less iscsi/faults/out/faults-dm.txt

| bench | faults |
|---|---|
| reconnect | a path's server dies and comes back: the same; another LU under the same name; smaller; without the target. Four workers. A LUN reset. The 30 s side check. A reservation held by another initiator |
| nopath | the only path dies: back after 37 s; gone for good |
| dm | bad sectors, a disk that fails for 3 s, and one that holds every I/O for 8 s, under the target (device-mapper `linear`/`error` tables swapped live, or suspended): reads, writes |
| net | netem on one path: 20 ms delay; every packet lost for 42 s; 0.1% corrupt; an MTU black hole (packets of 2 KiB and more dropped) |
| ids | the listing (`spit --iscsi HOST`): one server, and two with the same target names, other LU files or one shared |
| proxy | `faultproxy.py` in front of the target: it logs spit out (Async Message 1), drops the connection (2), sends a SCSI event (0), closes the connection, flips a data byte, stops answering, refuses logins; answers 04/0A (ALUA transitioning) on every path for 4 s; holds the command window closed for 6 s; sends a Reject with no data; pings an idle path (NOP-In) and drops it unanswered |
| threads | `j64` over two paths: one session each; `--login-per-thread`: one per worker; `TARGET,3`; `-v` and `v` through shared sessions; a path drops under eight workers. Each portal's logins with their ISIDs |

What spit does:

| fault | spit |
|---|---|
| a path drops (closed, logged out, stalled, damaged data, MTU) | `*warning* … dropped: <why>`; its reads go to the other paths, its writes wait for its login (which ends them at the target), for up to 30 s; it logs in again every 3 s; `*note* … logged in again after N s: the same LUN (ID, serial), the same size` |
| a path or its storage is slow (commands past 3 s) | spit pings it (NOP-Out); answered, it waits for the commands, up to 30 s; unanswered in 3 s, the path drops |
| a port answers ALUA standby, unavailable or transitioning (04/0A–0C, either sense format) | `*warning* … cannot take I/O now`; its commands go to the other paths, or wait for one; spit asks its ALUA state every 1 s and puts it back; 120 s with none, the run fails |
| the command window closes | spit waits, pinging each second; 30 s closed, the path drops |
| an idle path is pinged (NOP-In) | answered between paced requests (rate, duty cycle) as in a run |
| a path comes back to another LUN, or smaller | the `THE LUN CHANGED` / `CHANGED SIZE UNDER SPIT` banner, at once; every worker stops |
| a path comes back without the target or LUN | `*warning*` at each new failure; back within 30 s, `*note* … logged in again`; still missing at 30 s, the `DISAPPEARED UNDER SPIT` banner |
| no path for 120 s | `*warning*` at once, the `DISAPPEARED` banner at 120 s |
| a failed read or write | `*error* READ(10) of N blocks at LBA L: <status in words>`; the check after the run says whether the LUN is still the same |
| IDs made from the name, counted serials, one file under two names, two servers under one name | the listing's NOTE: `HASHED ID`, `SERIAL NOT RANDOM`, `SAME DATA`, `DATA DIFFERS`, `DUPLICATE SERIAL`, each with a `*warning*` |
| writes the target cannot store | `*error* after the run, SYNCHRONIZE CACHE failed … data this run wrote may be lost` |
| many workers (`j`) | one session per path, counted on the target, and one login again after a drop; each session one ISID at every login of the run |
