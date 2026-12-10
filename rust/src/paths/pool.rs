//! The shared multi-path scheduler. A `Pool` holds one open session per path and runs a queue's requests
//! across them: the policy picks the path, the pool bounds the commands in flight, and a path whose
//! connection drops is taken out of rotation, its commands are re-sent elsewhere, and it reconnects
//! later. A transport plugs in through two traits: `Fabric` opens a path, and `Transport` runs one session.

use std::{
    io,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use super::{
    lanes::{Lanes, Policy},
    shared::{Ask, Shared},
    stats::{PathStats, record_totals, take_dump},
};
use crate::Result;
use crate::io::{AsyncIo, Failure, Next, Request, StreamCtx};

/// How long a path stays down after its connection drops, before the pool connects it again.
const RECONNECT_AFTER: Duration = Duration::from_secs(3);
/// How often a waiting pool checks for a reconnect.
const RECONNECT_POLL: Duration = Duration::from_millis(20);
/// How long a wait on busy paths may last while a path is down: how soon a path back is taken up.
const PENDING_WAKE: Duration = Duration::from_millis(250);
/// How long a command may wait on a path before the pool asks whether the path is still there. Applies only
/// while another usable path exists, so a single path is never dropped for being slow. A path that has
/// carried nothing for this long is pinged (`Transport::probe`): one that answers is slow, not lost, and its
/// commands wait COMMAND_TIMEOUT; one that does not, within PROBE_WAIT, is taken down and its commands
/// re-sent elsewhere. A silently dropped path otherwise holds its commands for the whole session timeout
/// while the shared queue depth fills up behind them.
const FAILOVER_AFTER: Duration = Duration::from_secs(3);
/// How long a ping may go unanswered before its path counts as lost.
const PROBE_WAIT: Duration = Duration::from_secs(3);
/// How often a path that cannot take I/O (standby, unavailable, transitioning) is asked its ALUA state.
const ALUA_RECHECK: Duration = Duration::from_secs(1);
/// How long the writes in flight on a path that dropped wait for it to log in again before they go to
/// another path anyway. The target may still run them: re-sent at once, a stale copy could land after a
/// newer write to the same blocks. A login with the session's ISID reinstates the session, which ends the
/// old session's commands first (RFC 7143 6.3.5).
const WRITE_HOLD: Duration = Duration::from_secs(30);
/// How long the pool waits at a time for a target to open its command window, with nothing in flight.
const WINDOW_WAIT: Duration = Duration::from_millis(100);
/// How long a command may wait when no other path can take it over: the Linux SCSI disk and NVMe I/O default.
/// The path is then taken down; it reconnects and the command is sent again.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the pool waits for a path to come back when none can take I/O, before the run fails: open-iscsi's
/// default replacement_timeout.
pub const NO_PATH_LIMIT: Duration = Duration::from_secs(120);
/// How long logins again may find the target or LUN missing before the LUN counts as gone: a target that
/// restarts or fails over can answer logins before its targets and LUNs are back.
pub const GONE_LIMIT: Duration = Duration::from_secs(30);
/// Sense bytes kept for a finished command; the same size as the iSCSI session's.
pub const SENSE_CAPACITY: usize = 64;

/// The block geometry shared by every path of one LUN or namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Geometry {
    pub block_len: u32,
    pub capacity_bytes: u64,
}

/// What a fabric's error says when a path reaches a different LUN or namespace from the run's first path. A
/// reconnect that says it stops the run: the device changed under spit.
pub const DIFFERENT_LUN: &str = "reaches a different LUN";
/// What a fabric's error says when the target no longer has the LUN.
pub const LUN_GONE: &str = "the target has no LUN";
/// What a login refused because the target name is unknown says (RFC 7143 status 0203).
pub const TARGET_GONE: &str = "target not found";

/// How often a running pool logs in to one of its paths on the side to check that the LUN is still the one
/// the run opened, for a target that changes it without a word (no error, no UNIT ATTENTION).
const RECHECK_EVERY: Duration = Duration::from_secs(30);

/// The alarm's headlines.
pub const CHANGED: &str = "THE LUN CHANGED UNDER SPIT";
pub const RESIZED: &str = "THE LUN CHANGED SIZE UNDER SPIT";
pub const DISAPPEARED: &str = "THE LUN DISAPPEARED UNDER SPIT";

/// Says on stderr, at once and unmissably, that the LUN changed or disappeared under spit, and returns the
/// one-line error the run stops with. Said once per process, however many workers see it.
pub fn alarm(headline: &str, details: &[String]) -> String {
    let line = format!("{headline}: {}", details.join("; "));
    if ALARM.set(line.clone()).is_ok() {
        let rule = format!("*error* {}", "!".repeat(70));
        eprintln!("{rule}");
        eprintln!("*error* {headline}");
        for d in details {
            for (i, line) in wrapped(d, 92).iter().enumerate() {
                eprintln!("*error* {}{line}", if i == 0 { "  " } else { "    " });
            }
        }
        eprintln!("*error* spit stops at once: every worker, and no more I/O to the LUN");
        eprintln!("{rule}");
    }
    line
}

/// Whether this worker should say `event` (a drop, a login again) about a path: each is said once, by the
/// first worker that sees it, not again by every worker's own connection to the path within EVENT_WINDOW.
fn first_to_say(event: &str, label: &str) -> bool {
    const EVENT_WINDOW: Duration = Duration::from_secs(5);
    static SAID: std::sync::Mutex<Vec<(String, Instant)>> = std::sync::Mutex::new(Vec::new());
    let key = format!("{event} {label}");
    let Ok(mut said) = SAID.lock() else {
        return true;
    };
    said.retain(|(_, at)| at.elapsed() < EVENT_WINDOW);
    if said.iter().any(|(k, _)| *k == key) {
        return false;
    }
    said.push((key, Instant::now()));
    true
}

/// The first alarm said: every pool stops on it, not only the one that saw the change.
static ALARM: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Whether the LUN changed or disappeared during the run (`alarm`).
pub fn alarmed() -> bool {
    ALARM.get().is_some()
}

/// The side check is one per process, not one per worker: the seconds (since the first pool asked) of the
/// last one begun, and whether its first result was said.
static RECHECK_LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static RECHECK_SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this pool runs the next side check: true for one pool every RECHECK_EVERY.
fn claim_recheck() -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let now = START.get_or_init(Instant::now).elapsed().as_secs() + RECHECK_EVERY.as_secs();
    let last = RECHECK_LAST.load(Relaxed);
    now >= last + RECHECK_EVERY.as_secs()
        && RECHECK_LAST
            .compare_exchange(last, now, Relaxed, Relaxed)
            .is_ok()
}

/// `text` in lines of at most `width` characters, broken at spaces.
fn wrapped(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let line = lines.last_mut().expect("one line at least");
        if !line.is_empty() && line.len() + 1 + word.len() > width {
            lines.push(word.to_string());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

/// The alarm a failed login calls for: a different LUN, or one that is gone. None: an ordinary failure (no
/// answer, a refused connection), which the path's reconnects ride out.
pub fn alarm_for(label: &str, e: &str) -> Option<String> {
    alarm_headline(e).map(|headline| alarm(headline, &[format!("{label}: {e}")]))
}

/// Which alarm a failed login calls for, if any (`alarm_for`), without saying it.
pub fn alarm_headline(e: &str) -> Option<&'static str> {
    if e.contains(DIFFERENT_LUN) {
        Some(CHANGED)
    } else if e.contains(LUN_GONE) || e.contains(TARGET_GONE) {
        Some(DISAPPEARED)
    } else {
        None
    }
}

/// How many times in a row a path whose login just checked the LUN may answer UNIT ATTENTION before the
/// run stops: a fresh session's first commands can carry the target's reset notices, but not forever.
const ATTENTIONS_AFTER_LOGIN: u8 = 8;

/// Says, once per path and run, that a path could not be opened and is tried again in the background. The
/// engine opens the paths more than once (to plan, then in each worker).
fn say_down(label: &str, why: &str) {
    static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.iter().any(|l| l == label) {
        eprintln!(
            "*warning* {label} is down ({why}); spit goes on over the other paths and tries it again \
             every {} s",
            RECONNECT_AFTER.as_secs()
        );
        said.push(label.to_string());
    }
}

/// Where `compare_paths` and the listing read, as fractions of the LUN: its start, end and five places
/// between.
pub const SAMPLES: [(u64, u64); 7] = [(0, 1), (1, 7), (2, 7), (3, 7), (4, 7), (5, 7), (1, 1)];

/// One request on a path, in blocks of the namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Io {
    pub write: bool,
    pub lba: u64,
    pub blocks: u32,
}

/// A command that finished on a path. `status` is zero on success. A path that reports it cannot serve
/// I/O sets `unavailable`; the sense bytes, when there are any, say why.
#[derive(Debug, Clone, Copy)]
pub struct Done {
    pub tag: usize,
    pub status: u8,
    /// The transport's full status code, for messages: SCSI leaves it zero, NVMe sets the status field.
    pub code: u16,
    pub unavailable: bool,
    pub sense: [u8; SENSE_CAPACITY],
    pub sense_len: usize,
}

/// One open path: a session that sends reads and writes and reports when they finish.
pub trait Transport {
    /// Whether another command can be sent now.
    fn can_submit(&self) -> bool;
    /// Commands in flight on this path.
    fn inflight(&self) -> usize;
    /// The path's tier from its ALUA state: optimized, non-optimized, or standby (cannot take I/O). None
    /// when the target does not report ALUA.
    fn tier(&self) -> Option<u8> {
        None
    }
    /// Rejects a request this transport cannot express, before anything is sent.
    fn check(&self, io: Io) -> Result<()>;
    /// Sends one request for `tag`, moving its `len` bytes to or from `buf`.
    ///
    /// # Safety
    /// `buf` must stay valid and untouched until `poll` returns `tag`.
    unsafe fn submit(&mut self, tag: usize, io: Io, buf: *mut u8, len: usize) -> Result<()>;
    /// Waits for one command on this path to finish.
    fn poll(&mut self) -> Result<Done>;
    /// `poll`, giving up with an error once `wait` has passed. An error takes the path down.
    fn poll_within(&mut self, wait: Duration) -> Result<Done> {
        let _ = wait;
        self.poll()
    }
    /// The socket this path's replies arrive on, so the pool can wait on all its paths at once. None: the pool
    /// waits on this path alone, with `poll_within`.
    fn socket(&self) -> Option<super::wait::Socket> {
        None
    }
    /// Reads and handles the one reply that has started to arrive: Some when it finished a command.
    fn step(&mut self) -> Result<Option<Done>> {
        self.poll().map(Some)
    }
    /// Called on every pass of the scheduler, so a path the policy has stopped choosing still does its
    /// housekeeping (keep-alive). An error takes the path down.
    fn tick(&mut self) -> Result<()> {
        Ok(())
    }
    /// Describes a command that finished with an error.
    fn failure(&self, io: Io, done: &Done) -> String;
    /// Describes why a path reported that it cannot serve I/O.
    fn unavailable(&self, done: &Done) -> String;
    /// Whether a command that failed says the device may have changed since the path opened (a SCSI UNIT
    /// ATTENTION: a reset, new capacity, new LUN inventory or INQUIRY data). The command was not run; the
    /// pool logs in to the path again, which checks the LUN, before more I/O on it.
    fn changed(&self, done: &Done) -> bool {
        let _ = done;
        false
    }
    /// Asks the target to store every write it has accepted (SCSI SYNCHRONIZE CACHE), with nothing in
    /// flight. An error is the path's: the connection, not the answer.
    fn flush(&mut self) -> Result<Flushed> {
        Ok(Flushed::Unsupported)
    }
    /// Whether a command that failed says the LUN is no longer there (SCSI: LOGICAL UNIT NOT SUPPORTED,
    /// MEDIUM NOT PRESENT).
    fn gone(&self, done: &Done) -> bool {
        let _ = done;
        false
    }
    /// When the path last heard from the target: any PDU. None: the transport does not say, and a late
    /// command on it is failed over after FAILOVER_AFTER whatever the connection is doing.
    fn heard(&self) -> Option<Instant> {
        None
    }
    /// Sends a ping the target answers at once whatever its storage is doing (an iSCSI NOP-Out), so `heard`
    /// tells a slow LUN from a lost connection; its answer also carries the target's command window. False:
    /// the transport has no such ping.
    fn probe(&mut self) -> Result<bool> {
        Ok(false)
    }
    /// Whether the pool reads this path's socket while it has nothing in flight: an iSCSI target pings an
    /// idle connection, and drops it when the ping goes unanswered.
    fn watch_idle(&self) -> bool {
        false
    }
    /// The path's tier now, asked of the target while the path cannot take I/O (its ALUA state). None: the
    /// target does not say, and the path is tried with I/O again. Err: the connection failed.
    fn refresh_tier(&mut self) -> Result<Option<u8>> {
        Ok(None)
    }
}

/// How a transport opens a path. `Path` names one target path; `Session` is what it opens.
pub trait Fabric: Send + Sync + 'static {
    type Path: Clone + Send + 'static;
    type Session: Transport + 'static;
    /// The label the path reports under in the totals.
    fn label(&self, path: &Self::Path) -> String;
    /// Connects one path and returns its session and the namespace's geometry.
    fn open(&self, path: &Self::Path) -> Result<(Self::Session, Geometry)>;
    /// The identity every path is held to (the LUN's IDs and serial), for the lines that say a path still
    /// reaches it.
    fn identity(&self) -> Option<String> {
        None
    }
    /// The path a login on the side uses while the path's own session is up (the LUN's check every
    /// `RECHECK_EVERY`): an iSCSI one with an ISID of its own, or the target would take it for the session
    /// logging in again and close the session.
    fn aside(&self, path: &Self::Path) -> Self::Path {
        path.clone()
    }
}

/// What a target answered SYNCHRONIZE CACHE.
#[derive(Debug, Clone, PartialEq)]
pub enum Flushed {
    /// Every write it accepted is stored.
    Stored,
    /// It has no SYNCHRONIZE CACHE.
    Unsupported,
    /// It could not store them (MEDIUM or HARDWARE ERROR, CHECK CONDITION with no sense): writes it
    /// accepted may be lost.
    Failed(String),
    /// It cannot take the command now (NOT READY on a standby port, UNIT ATTENTION, BUSY, a reservation):
    /// another path may.
    NotNow(String),
}

/// A reconnect's result, moved from its thread. A session is built on that thread and moved back whole with
/// nothing in flight, so no buffer pointer it holds is ever used from two threads at once.
struct SendOpen<S>(Result<(S, Geometry)>);
// SAFETY: see the type's comment: the session's raw buffer pointers are unused until it is owned by the pool.
unsafe impl<S> Send for SendOpen<S> {}

/// The queue's buffers: the base of the arena, the bytes per slot, and the progress counter.
#[derive(Clone, Copy)]
struct Arena<'a> {
    base: *mut u8,
    stride: usize,
    observer: Option<&'a crate::progress::Counter>,
}

/// One session per path, owned by the queue that runs over it.
pub struct Pool<F: Fabric> {
    fabric: Arc<F>,
    /// A reconnect running on its own thread, per path, so a path that does not answer does not hold up
    /// the others. None while the path is up or waiting for its next attempt.
    reconnecting: Vec<Option<mpsc::Receiver<SendOpen<F::Session>>>>,
    paths: Vec<F::Path>,
    /// One session per path. None while the path is down, until it reconnects.
    sessions: Vec<Option<F::Session>>,
    /// When each down path dropped. None while the path is up.
    down_at: Vec<Option<Instant>>,
    /// Per slot: whether a command is in flight on it, so a drop can re-queue it.
    slot_inflight: Vec<bool>,
    /// Commands in flight over time, for the progress line and the end-of-run report.
    stream_stats: crate::io::StreamStats,
    /// Per worker: set for write-verify, when a read-back may be sent while its write is still in flight.
    race: Vec<bool>,
    /// Per slot: the request, its buffer, when it was sent, and the path it went to. Reserved with the queue.
    slot_req: Vec<Request>,
    slot_buf: Vec<*mut u8>,
    slot_started: Vec<Instant>,
    slot_path: Vec<usize>,
    slot_dumped: Vec<bool>,
    /// Per slot, the worker whose request it holds; per worker, its slots. One worker unless the pool is
    /// shared (`shared`).
    owner_of: Vec<usize>,
    owned: Vec<(usize, usize)>,
    /// Per path: no later than its oldest command in flight was sent, None with nothing in flight. A bound,
    /// so a wait never scans every slot: when it runs out, the slots are looked at for the real one.
    path_oldest: Vec<Option<Instant>>,
    free: Vec<usize>,
    retry: Vec<usize>,
    /// The sockets of the busy paths, waited on together, and the path to look at first next time.
    watch: super::wait::Watch,
    next_wait: usize,
    in_flight: usize,
    /// Per worker: the path its last write used. Its verify reads avoid it.
    last_write_path: Vec<Option<usize>>,
    /// Since when no path could take I/O, and why the last path went down or failed to reconnect.
    no_path_since: Option<Instant>,
    last_error: Option<String>,
    labels: Vec<String>,
    stats: Vec<PathStats>,
    /// Paths taken out of rotation, with the reason. Reported when the pool closes.
    failed: Vec<(usize, String)>,
    /// Per path: the UNIT ATTENTIONs since its login checked the LUN, with no command finished since. Zero
    /// once a command finishes; None until the path's first login checked it.
    attentions: Vec<Option<u8>>,
    /// Why the run must stop: a path came back to a different LUN, or with a different geometry.
    stop: Option<String>,
    /// The side login that checks one path's LUN every `RECHECK_EVERY`: when the last began, and the one in
    /// progress (its path and result).
    recheck_at: Instant,
    rechecking: Option<(usize, mpsc::Receiver<SendOpen<F::Session>>)>,
    recheck_next: usize,
    /// Whether "no path can take I/O" has been said since a path last could.
    said_no_path: bool,
    /// Per path: when it dropped (None while up), and the last failed login again said, and when.
    dropped_at: Vec<Option<Instant>>,
    said_failure: Vec<Option<(String, Instant)>>,
    /// Per path: since when its logins find the target or LUN missing (`GONE_LIMIT`).
    gone_since: Vec<Option<Instant>>,
    /// Per path that cannot take I/O now (ALUA standby, unavailable or transitioning): when to ask its
    /// state again.
    alua_at: Vec<Option<Instant>>,
    /// Per path: when it was last pinged, to tell a slow LUN from a lost connection or to reopen a closed
    /// command window.
    probed_at: Vec<Option<Instant>>,
    /// Per slot: a write that was in flight on a path that dropped, held until the path logs in again or
    /// WRITE_HOLD passes; per path, since when it holds any; and how many there are.
    slot_parked: Vec<bool>,
    parked_since: Vec<Option<Instant>>,
    parked: usize,
    /// Slots whose requests wait for an overlapping request of their worker to finish, oldest first. A
    /// worker with one waiting sends nothing newer until it goes, so its requests keep their order; other
    /// workers sharing the pool go on. Per worker, how many wait; and a worker's mark for one look.
    blocked: Vec<usize>,
    worker_blocked: Vec<usize>,
    seen: Vec<bool>,
    /// Whether a blocked request may have become free to go since the blocked list was last looked at.
    blocked_changed: bool,
    /// Since when no path has had room for a request, with nothing in flight: closed command windows.
    window_since: Option<Instant>,
    lanes: Lanes,
    geometry: Geometry,
}

impl<F: Fabric> Pool<F> {
    /// Opens every path and checks that they all name the same namespace.
    /// A path that cannot be opened (no answer, a refused login) is left down and tried again in the
    /// background, as a path that drops is, and the run goes on over the others; with no path open, the open
    /// fails. A path that reaches a different LUN, a LUN or target its target does not have, or reports a
    /// different geometry, fails it at once: that is a mistake in the paths, not an outage.
    pub fn open(fabric: F, paths: &[F::Path], policy: Policy, seed: u64) -> Result<Self> {
        let mut sessions: Vec<Option<F::Session>> = Vec::with_capacity(paths.len());
        let mut down_at: Vec<Option<Instant>> = Vec::with_capacity(paths.len());
        let mut geometry: Option<Geometry> = None;
        let mut tiers: Vec<Option<u8>> = Vec::with_capacity(paths.len());
        let mut errors: Vec<String> = Vec::new();
        // The first path alone, so the LUN it reaches is the one the rest are held to; then the rest at
        // once, so paths that do not answer cost one connect timeout between them, not one each.
        let mut opened: Vec<Result<(F::Session, Geometry)>> = Vec::with_capacity(paths.len());
        if let Some(first) = paths.first() {
            opened.push(fabric.open(first));
        }
        if opened.first().is_none_or(|first| match first {
            Ok(_) => true,
            Err(e) => alarm_headline(e).is_none() && paths.len() > 1,
        }) {
            let fabric = &fabric;
            let rest: Vec<SendOpen<F::Session>> = std::thread::scope(|scope| {
                let started: Vec<_> = paths[1.min(paths.len())..]
                    .iter()
                    .map(|path| {
                        let path = path.clone();
                        scope.spawn(move || SendOpen(fabric.open(&path)))
                    })
                    .collect();
                started
                    .into_iter()
                    .map(|t| {
                        t.join()
                            .unwrap_or_else(|_| SendOpen(Err("its login panicked".into())))
                    })
                    .collect()
            });
            opened.extend(rest.into_iter().map(|SendOpen(r)| r));
        }
        for (path, result) in paths.iter().zip(opened) {
            let (session, found) = match result {
                Ok(opened) => opened,
                Err(e) if alarm_headline(&e).is_some() || paths.len() == 1 => {
                    let label = fabric.label(path);
                    return Err(if e.starts_with(&label) {
                        e
                    } else {
                        format!("{label}: {e}")
                    });
                }
                Err(e) => {
                    say_down(&fabric.label(path), &e);
                    errors.push(e);
                    sessions.push(None);
                    down_at.push(Some(Instant::now()));
                    tiers.push(None);
                    continue;
                }
            };
            tiers.push(session.tier());
            match geometry {
                None => geometry = Some(found),
                Some(first) if first != found => {
                    return Err(format!(
                        "paths report block size and capacity {first:?} and {found:?}; they are not one LUN"
                    ));
                }
                Some(_) => {}
            }
            sessions.push(Some(session));
            down_at.push(None);
        }
        let Some(geometry) = geometry else {
            return Err(match errors.len() {
                0 => "no paths".to_string(),
                1 => errors.remove(0),
                n => format!(
                    "none of the {n} paths could be opened: {}",
                    errors.join("; ")
                ),
            });
        };
        let lanes = Lanes::new(sessions.len(), policy, seed)?;
        for (path, down) in down_at.iter().enumerate() {
            if down.is_some() {
                lanes.mark_unavailable(path);
            }
        }
        let stats = tiers
            .iter()
            .map(|&alua| PathStats {
                alua,
                ..PathStats::default()
            })
            .collect();
        // A standby port is asked its state again from time to time: it may take I/O later.
        let alua_at = tiers
            .iter()
            .map(|t| {
                t.filter(|&t| t >= super::lanes::TIER_STANDBY)
                    .map(|_| Instant::now() + ALUA_RECHECK)
            })
            .collect();
        for (path, tier) in tiers.into_iter().enumerate() {
            lanes.set_tier(path, tier.unwrap_or(super::lanes::TIER_OPTIMIZED));
        }
        Ok(Self {
            labels: paths.iter().map(|p| fabric.label(p)).collect(),
            reconnecting: (0..paths.len()).map(|_| None).collect(),
            lanes,
            stream_stats: crate::io::StreamStats::new(),
            race: vec![false],
            slot_req: Vec::new(),
            slot_buf: Vec::new(),
            owner_of: Vec::new(),
            owned: Vec::new(),
            path_oldest: vec![None; paths.len()],
            slot_started: Vec::new(),
            slot_path: Vec::new(),
            slot_dumped: Vec::new(),
            free: Vec::new(),
            retry: Vec::new(),
            // A shared pool waits on its wake-up socket too.
            watch: super::wait::Watch::with_capacity(paths.len() + 1),
            next_wait: 0,
            in_flight: 0,
            paths: paths.to_vec(),
            down_at,
            slot_inflight: Vec::new(),
            sessions,
            last_write_path: vec![None],
            no_path_since: None,
            last_error: errors.pop(),
            stats,
            failed: Vec::with_capacity(paths.len()),
            attentions: vec![Some(0); paths.len()],
            stop: None,
            recheck_at: Instant::now(),
            rechecking: None,
            recheck_next: 0,
            said_no_path: false,
            dropped_at: vec![None; paths.len()],
            said_failure: vec![None; paths.len()],
            gone_since: vec![None; paths.len()],
            alua_at,
            probed_at: vec![None; paths.len()],
            slot_parked: Vec::new(),
            parked_since: vec![None; paths.len()],
            parked: 0,
            blocked: Vec::new(),
            worker_blocked: vec![0],
            seen: vec![false],
            blocked_changed: false,
            window_since: None,
            geometry,
            fabric: Arc::new(fabric),
        })
    }

    pub fn capacity_bytes(&self) -> u64 {
        self.geometry.capacity_bytes
    }

    pub fn fabric(&self) -> &F {
        &self.fabric
    }

    /// SYNCHRONIZE CACHE, and what the target answered, through which path. The cache is the LUN's, so one
    /// path stores what every path wrote: a usable path first, optimized before non-optimized and standby.
    /// A path that cannot take it now (standby, a UNIT ATTENTION, a dropped connection) passes it on to the
    /// next; Err when no path could, with why for each.
    pub fn flush(&mut self) -> Result<(String, Flushed)> {
        let mut order: Vec<usize> = (0..self.sessions.len())
            .filter(|&p| self.sessions[p].is_some())
            .collect();
        order.sort_by_key(|&p| {
            let tier = self.sessions[p].as_ref().and_then(|s| s.tier());
            (
                !self.lanes.is_usable(p),
                tier.unwrap_or(super::lanes::TIER_OPTIMIZED),
            )
        });
        let mut why: Vec<String> = Vec::new();
        for p in order {
            let label = self.labels[p].clone();
            match self.sessions[p].as_mut().map(|s| s.flush()) {
                Some(Ok(Flushed::NotNow(e))) | Some(Err(e)) => why.push(format!("{label}: {e}")),
                Some(Ok(answer)) => return Ok((label, answer)),
                None => {}
            }
        }
        Err(if why.is_empty() {
            "no path has a session".into()
        } else {
            why.join("; ")
        })
    }

    /// The paths with a session now.
    pub fn open_count(&self) -> usize {
        self.sessions.iter().filter(|s| s.is_some()).count()
    }

    /// The alarm for path `path` reporting `found` where the run opened `self.geometry`.
    fn resized(&self, path: usize, found: Geometry) -> String {
        alarm(
            RESIZED,
            &[
                format!(
                    "{}: {} bytes in blocks of {}",
                    self.labels[path], found.capacity_bytes, found.block_len
                ),
                format!(
                    "the run opened {} bytes in blocks of {}",
                    self.geometry.capacity_bytes, self.geometry.block_len
                ),
            ],
        )
    }

    /// Every `RECHECK_EVERY`, logs in to the next path on its own thread, as a reconnect does, which checks
    /// the LUN behind it (its ID and serial) and its geometry; a different or missing LUN stops the run.
    /// Any other failure is left to the path's own session.
    fn recheck_lun(&mut self) {
        if let Some((path, rx)) = &self.rechecking {
            let path = *path;
            match rx.try_recv() {
                Ok(SendOpen(Ok((_, found)))) => {
                    if found != self.geometry {
                        self.stop = Some(self.resized(path, found));
                    } else if !RECHECK_SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        eprintln!(
                            "*info* every {} s spit logs in to a path on the side and checks the LUN is \
                             the one the run opened; the first check, through {}: {}, the same size. \
                             Only a change is said from now on",
                            RECHECK_EVERY.as_secs(),
                            self.labels[path],
                            self.fabric.identity().map_or_else(
                                || "the same LUN".to_string(),
                                |id| format!("the same LUN ({id})")
                            )
                        );
                    }
                    self.rechecking = None;
                }
                Ok(SendOpen(Err(e))) => {
                    self.rechecking = None;
                    if alarm_headline(&e) == Some(DISAPPEARED) {
                        // Perhaps a target restarting: the path logs in again, and says it, until
                        // GONE_LIMIT.
                        self.gone_since[path].get_or_insert_with(Instant::now);
                        if self.sessions[path].is_some() {
                            self.disconnect(path, &format!("a login on the side found {e}"));
                        }
                    } else if self.stop.is_none() {
                        self.stop = alarm_for(&self.labels[path], &e);
                    }
                }
                Err(mpsc::TryRecvError::Disconnected) => self.rechecking = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
            return;
        }
        if self.recheck_at.elapsed() < RECHECK_EVERY || !claim_recheck() {
            return;
        }
        self.recheck_at = Instant::now();
        let count = self.sessions.len();
        let Some(path) = (0..count)
            .map(|i| (self.recheck_next + i) % count)
            .find(|&p| self.sessions[p].is_some())
        else {
            return;
        };
        self.recheck_next = path + 1;
        let (tx, rx) = mpsc::channel();
        let fabric = Arc::clone(&self.fabric);
        let spec = self.fabric.aside(&self.paths[path]);
        std::thread::spawn(move || {
            let _ = tx.send(SendOpen(fabric.open(&spec)));
        });
        self.rechecking = Some((path, rx));
    }

    /// Stops the run when a path came back changed.
    fn stop_if_changed(&mut self) -> std::result::Result<(), Failure> {
        match self.stop.take() {
            Some(why) => Err(Failure::from(io::Error::other(why))),
            None => match ALARM.get() {
                Some(why) => Err(Failure::from(io::Error::other(why.clone()))),
                None => Ok(()),
            },
        }
    }

    /// Reads the same blocks through every path and compares them, before any I/O, so paths that report
    /// one LUN but reach different storage (a server that reuses another's target names and IDs) stop the
    /// run. A block that differs is read again, in case another host wrote it meanwhile. A path that cannot
    /// read a block now (standby, a UNIT ATTENTION, a bad sector) is left out of that
    /// block; a path whose connection fails is taken down and logs in again, as in the run. Returns what it
    /// compared, for the line spit prints.
    pub fn compare_paths(&mut self) -> Result<String> {
        let block = self.geometry.block_len as u64;
        let blocks = self.geometry.capacity_bytes / block.max(1);
        let per = (4096 / block).clamp(1, blocks.max(1));
        let lbas: Vec<u64> = SAMPLES
            .iter()
            .map(|&(n, d)| blocks.saturating_sub(per) * n / d)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let len = (per * block) as usize;
        let mut paths_read: Vec<usize> = Vec::new();
        let mut compared = 0;
        let mut all_zero = true;
        for &lba in &lbas {
            let io = Io {
                write: false,
                lba,
                blocks: per as u32,
            };
            let mut reference: Option<(usize, Vec<u8>)> = None;
            let mut alike = 0;
            for p in 0..self.sessions.len() {
                let Some(data) = self.read_for_compare(p, io, len) else {
                    continue;
                };
                if !paths_read.contains(&p) {
                    paths_read.push(p);
                }
                all_zero &= data.iter().all(|&b| b == 0);
                let Some((first, want)) = &reference else {
                    reference = Some((p, data));
                    alike = 1;
                    continue;
                };
                let first = *first;
                let mut same = Some(*want == data);
                // Another host may have written the block between the two reads: read both again. A read
                // again that fails leaves the block uncompared (None), not different.
                for _ in 0..2 {
                    if same != Some(false) {
                        break;
                    }
                    same = match (
                        self.read_for_compare(first, io, len),
                        self.read_for_compare(p, io, len),
                    ) {
                        (Some(w), Some(g)) => Some(w == g),
                        _ => None,
                    };
                }
                if same == Some(true) {
                    alike += 1;
                } else if same == Some(false) {
                    return Err(format!(
                        "{} and {} report one LUN but read different data at LBA {lba}: they reach \
                         different storage (a target that reuses names and IDs across servers?), so \
                         spit stopped before any I/O; a host's multipath would mix their data",
                        self.labels[first], self.labels[p]
                    ));
                }
            }
            if alike >= 2 {
                compared += 1;
            }
        }
        if paths_read.len() < 2 {
            return Ok(String::new());
        }
        let missed = lbas.len() - compared;
        Ok(format!(
            "{compared} of {} places, {len} bytes each, read alike through {} paths{}{}",
            lbas.len(),
            paths_read.len(),
            if missed > 0 {
                format!(" ({missed} could not be read through two: standby, or an error)")
            } else {
                String::new()
            },
            if all_zero {
                " (all zero, so a copy of the LUN elsewhere would read alike too)"
            } else {
                ""
            }
        ))
    }

    /// One read on path `p` for `compare_paths`: None when the path is down or cannot read the block now. A
    /// connection that fails takes the path down.
    fn read_for_compare(&mut self, p: usize, io: Io, len: usize) -> Option<Vec<u8>> {
        let session = self.sessions[p].as_mut()?;
        session.check(io).ok()?;
        let mut buf = vec![0u8; len];
        // SAFETY: `buf` outlives the command: poll_within returns it before `buf` is dropped.
        let done = unsafe { session.submit(0, io, buf.as_mut_ptr(), len) }
            .and_then(|()| session.poll_within(COMMAND_TIMEOUT));
        match done {
            Ok(done) if done.status == 0 => Some(buf),
            Ok(_) => None,
            Err(e) => {
                self.disconnect(p, &e);
                None
            }
        }
    }

    pub fn block_len(&self) -> u32 {
        self.geometry.block_len
    }

    /// Reserves the per-slot state for a queue of `depth` slots. Called once, before the timed loop.
    pub fn reserve(&mut self, depth: usize) {
        self.reserve_for(&[depth]);
    }

    /// Reserves the per-slot state for workers of the queue depths given, which share the pool: each
    /// worker's slots follow the one before's.
    pub fn reserve_for(&mut self, depths: &[usize]) {
        let depth: usize = depths.iter().sum();
        self.slot_req = vec![Request::default(); depth];
        self.slot_buf = vec![std::ptr::null_mut(); depth];
        self.slot_started = vec![Instant::now(); depth];
        self.slot_path = vec![0; depth];
        self.slot_dumped = vec![false; depth];
        self.slot_inflight = vec![false; depth];
        self.slot_parked = vec![false; depth];
        self.blocked = Vec::with_capacity(depth);
        self.worker_blocked = vec![0; depths.len()];
        self.seen = vec![false; depths.len()];
        self.owner_of = Vec::with_capacity(depth);
        self.owned = Vec::with_capacity(depths.len());
        for (worker, &n) in depths.iter().enumerate() {
            self.owned
                .push((self.owner_of.len(), self.owner_of.len() + n));
            self.owner_of.extend(std::iter::repeat_n(worker, n));
        }
        self.race = vec![false; depths.len()];
        self.last_write_path = vec![None; depths.len()];
        self.free = (0..depth).rev().collect();
        self.retry = Vec::with_capacity(depth);
    }

    /// The path for the next request: the policy's choice if it has room, otherwise the next one that
    /// does. A verify read avoids the path its worker last wrote through.
    fn path_with_room(&self, verify_read: bool, owner: usize) -> Option<usize> {
        let first = if verify_read {
            self.lanes
                .pick_available_avoiding(self.last_write_path[owner].unwrap_or(usize::MAX))
        } else {
            self.lanes.pick_available()
        }?;
        (0..self.sessions.len())
            .map(|k| (first + k) % self.sessions.len())
            .find(|&p| {
                self.lanes.is_usable(p) && self.sessions[p].as_ref().is_some_and(|s| s.can_submit())
            })
    }

    /// Takes a path down after its connection dropped. Its reads in flight go back on the retry list, its
    /// writes wait for it to log in again (`take_down`), and the path reconnects after `RECONNECT_AFTER`.
    fn disconnect(&mut self, path: usize, why: &str) {
        // Taking a path down is failover bookkeeping, not I/O: its allocations are not the hot path.
        crate::allocation::untracked(|| {
            let on_path = |s: &usize| self.slot_inflight[*s] && self.slot_path[*s] == path;
            let writes = (0..self.slot_inflight.len())
                .filter(|s| on_path(s) && self.slot_req[*s].write)
                .count();
            let reads = (0..self.slot_inflight.len()).filter(on_path).count() - writes;
            self.last_error = Some(format!("{}: {why}", self.labels[path]));
            self.dropped_at[path] = Some(Instant::now());
            self.take_down(path);
            let others = self.lanes.usable_count() > 0;
            if !first_to_say("dropped", &self.labels[path]) {
                return;
            }
            let count =
                |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
            let mut fate = Vec::new();
            if reads > 0 {
                fate.push(format!(
                    "its {} in flight {}",
                    count(reads, "read"),
                    if others {
                        "go to the other paths"
                    } else {
                        "wait for a path"
                    }
                ));
            }
            if writes > 0 {
                fate.push(format!(
                    "its {} in flight wait for it to log in again, which ends them at the target, \
                     for up to {} s, so no stale copy lands after a newer write",
                    count(writes, "write"),
                    WRITE_HOLD.as_secs()
                ));
            }
            let fate = if fate.is_empty() {
                "Nothing was in flight on it".to_string()
            } else {
                let fate = fate.join("; ");
                fate[..1].to_uppercase() + &fate[1..]
            };
            eprintln!(
                "*warning* {} dropped: {why}. {fate}; spit logs in again in {} s and checks the LUN (ID, \
                 serial, size) before it sends this path more I/O",
                self.labels[path],
                RECONNECT_AFTER.as_secs()
            );
        });
    }

    /// Takes a path down. Its reads in flight go back on the retry list. Its writes are parked: the target
    /// may still run them, and one re-sent at once on another path could be overtaken by its stale first
    /// copy. They go again once the path has logged in again (with its ISID, which ends the old session's
    /// commands) or WRITE_HOLD has passed (`release_parked`).
    fn take_down(&mut self, path: usize) {
        self.sessions[path] = None;
        self.path_oldest[path] = None;
        self.down_at[path] = Some(Instant::now());
        self.probed_at[path] = None;
        self.alua_at[path] = None;
        self.stats[path].disconnects += 1;
        self.lanes.mark_unavailable(path);
        for slot in 0..self.slot_inflight.len() {
            if self.slot_inflight[slot] && self.slot_path[slot] == path {
                self.slot_inflight[slot] = false;
                self.in_flight -= 1;
                self.stream_stats.change(Instant::now(), false);
                if self.slot_req[slot].write {
                    self.slot_parked[slot] = true;
                    self.parked += 1;
                    self.parked_since[path].get_or_insert_with(Instant::now);
                } else {
                    self.retry.push(slot);
                }
            }
        }
        self.blocked_changed = true;
    }

    /// Sends the writes parked for `path` again: it has logged in again, or they waited WRITE_HOLD. Returns
    /// how many.
    fn unpark(&mut self, path: usize) -> usize {
        let mut n = 0;
        for slot in 0..self.slot_parked.len() {
            if self.slot_parked[slot] && self.slot_path[slot] == path {
                self.slot_parked[slot] = false;
                self.retry.push(slot);
                n += 1;
            }
        }
        self.parked -= n;
        self.parked_since[path] = None;
        self.blocked_changed = true;
        n
    }

    /// Sends again, on the other paths, the writes parked for a path that has not logged in again within
    /// WRITE_HOLD, and says so: the target may still run their first copies.
    fn release_parked(&mut self) {
        if self.parked == 0 {
            return;
        }
        for path in 0..self.sessions.len() {
            if self.parked_since[path].is_some_and(|since| since.elapsed() >= WRITE_HOLD) {
                let n = self.unpark(path);
                crate::allocation::untracked(|| {
                    eprintln!(
                        "*warning* {} has not logged in again in {} s: its {n} write{} in flight when it \
                         dropped go to the other paths now, though the target may still run their first \
                         copies (one landing after a newer write would read back as a miscompare)",
                        self.labels[path],
                        WRITE_HOLD.as_secs(),
                        if n == 1 { "" } else { "s" }
                    )
                });
            }
        }
    }

    /// The oldest command in flight on path `p`: when it was sent, or no later. None with nothing in flight.
    fn oldest(&mut self, p: usize, limit: Duration) -> Option<Instant> {
        // The bound, while its time is not up: it is no later than the oldest command's.
        if let Some(bound) = self.path_oldest[p]
            && bound.elapsed() < limit
        {
            return Some(bound);
        }
        let oldest = (0..self.slot_inflight.len())
            .filter(|&s| self.slot_inflight[s] && self.slot_path[s] == p)
            .map(|s| self.slot_started[s])
            .min();
        self.path_oldest[p] = oldest;
        oldest
    }

    /// How long the pool may wait on busy path `p` before it gives the path up. With no other path to take its
    /// commands over, until its oldest command has waited COMMAND_TIMEOUT. With one, until FAILOVER_AFTER;
    /// past that, a transport that can be pinged is asked whether its connection is still there. A path that
    /// carried a PDU within FAILOVER_AFTER, or answers the ping within PROBE_WAIT, is slow, not lost: its
    /// commands wait COMMAND_TIMEOUT as on a lone path, so a LUN slow behind every path (a pause in the array)
    /// drops nothing. Sends that ping when it is due. 1 ms: give the path up now.
    fn failover_wait(&mut self, p: usize) -> Duration {
        const NOW: Duration = Duration::from_millis(1);
        let alternative = self.lanes.usable_count() >= 2;
        let limit = if alternative {
            FAILOVER_AFTER
        } else {
            COMMAND_TIMEOUT
        };
        let Some(oldest) = self.oldest(p, limit) else {
            return limit;
        };
        let left = |limit: Duration| limit.saturating_sub(oldest.elapsed()).max(NOW);
        if left(limit) > NOW || !alternative {
            return left(limit);
        }
        // Late, and another path could take its commands: is the connection still there?
        let Some(heard) = self.sessions[p].as_ref().and_then(|s| s.heard()) else {
            return NOW;
        };
        let total = left(COMMAND_TIMEOUT);
        let quiet = heard.elapsed();
        if total == NOW || quiet < FAILOVER_AFTER {
            return total.min(FAILOVER_AFTER.saturating_sub(quiet).max(NOW));
        }
        match self.probed_at[p] {
            // Pinged since the path last spoke: wait out the ping, then give up.
            Some(at) if at > heard => total.min(PROBE_WAIT.saturating_sub(at.elapsed()).max(NOW)),
            _ => {
                let sent = self.sessions[p].as_mut().map(|s| s.probe());
                self.probed_at[p] = Some(Instant::now());
                match sent {
                    Some(Ok(true)) => total.min(PROBE_WAIT),
                    // No ping on this transport, or it could not be sent: give the path up as before.
                    _ => NOW,
                }
            }
        }
    }

    /// Why the pool gives up on busy path `p` (`failover_wait` ran out).
    fn gave_up(&mut self, p: usize) -> String {
        let alternative = self.lanes.usable_count() >= 2;
        let limit = if alternative {
            FAILOVER_AFTER
        } else {
            COMMAND_TIMEOUT
        };
        let waited = self
            .oldest(p, limit)
            .map_or(limit, |o| o.elapsed())
            .as_secs_f64();
        let pinged = self.probed_at[p].filter(|at| {
            self.sessions[p]
                .as_ref()
                .and_then(|s| s.heard())
                .is_some_and(|heard| heard < *at)
        });
        match pinged {
            Some(at) if alternative && waited < COMMAND_TIMEOUT.as_secs_f64() => format!(
                "the target answered neither a command in {waited:.1} s nor a ping (NOP-Out) in {:.1} \
                 s (a lost link, a hung target, or an MTU mismatch that passes small packets and drops \
                 large ones)",
                at.elapsed().as_secs_f64()
            ),
            _ => format!(
                "the target did not answer a command within {waited:.1} s (a hung target, a lost \
                 link, or an MTU mismatch that passes small packets and drops large ones)"
            ),
        }
    }

    /// Waits for the next reply on any path with commands in flight, and reads it: the path, and what it said
    /// (Some when a command finished; an error takes the path down). None when the wait ended with nothing to
    /// read. All the busy paths are waited on together: waiting on one alone stalls the others (see
    /// `paths::wait`). A transport that cannot be waited on that way is waited on alone, the first busy one.
    /// With `bell`, a shared pool that could send more also wakes for a worker's request (None then).
    #[allow(clippy::type_complexity)]
    fn next_reply(
        &mut self,
        bell: Option<&Shared>,
    ) -> std::result::Result<Option<(usize, Result<Option<Done>>)>, Failure> {
        let Some(first) = (0..self.sessions.len())
            .find(|&i| self.sessions[i].as_ref().is_some_and(|s| s.inflight() > 0))
        else {
            return Err(Failure::from(io::Error::other(
                "requests in flight on no path",
            )));
        };
        // The busy path whose oldest command runs out of time first, and how soon.
        let mut soonest = (first, self.failover_wait(first));
        let mut together = super::wait::SUPPORTED;
        self.watch.clear();
        for p in 0..self.sessions.len() {
            let socket = match self.sessions[p].as_ref() {
                Some(session) if session.inflight() > 0 => session.socket(),
                // An idle path is read too, where its target pings it (`Transport::watch_idle`).
                Some(session) => {
                    self.path_oldest[p] = None;
                    if session.watch_idle()
                        && let Some(socket) = session.socket()
                    {
                        self.watch.add(p, socket);
                    }
                    continue;
                }
                None => continue,
            };
            let wait = self.failover_wait(p);
            if wait < soonest.1 {
                soonest = (p, wait);
            }
            match socket {
                Some(socket) => self.watch.add(p, socket),
                None => together = false,
            }
        }
        if !together {
            let wait = self.failover_wait(first);
            let polled = self.sessions[first].as_mut().map_or_else(
                || Err("path has no session".into()),
                |s| s.poll_within(wait).map(Some),
            );
            return Ok(Some((first, polled)));
        }
        // While a path is down or being checked, wake often enough to take it up the moment it is back,
        // rather than after the busy paths' wait (up to COMMAND_TIMEOUT).
        let pending = self.rechecking.is_some()
            || self.reconnecting.iter().any(Option::is_some)
            || self.down_at.iter().any(Option::is_some);
        let mut wait = if pending {
            soonest.1.min(PENDING_WAKE)
        } else {
            soonest.1
        };
        // A worker's request that came meanwhile is sent first: the sockets are only looked at.
        let bell = bell.and_then(|bell| {
            if !bell.sleep() {
                wait = Duration::ZERO;
                return None;
            }
            let socket = bell.socket();
            if let Some(socket) = socket {
                self.watch.add(BELL, socket);
            }
            Some(bell)
        });
        let waited = self.watch.wait(wait, self.next_wait);
        if let Some(bell) = bell {
            bell.woke();
        }
        match waited {
            Ok(Some(BELL)) => Ok(None),
            Ok(Some(p)) => {
                self.next_wait = p + 1;
                let polled = self.sessions[p]
                    .as_mut()
                    .map_or_else(|| Err("path has no session".into()), |s| s.step());
                Ok(Some((p, polled)))
            }
            Ok(None) => {
                // Nothing arrived in time. A wait cut short (a signal) just waits again; otherwise the path whose
                // oldest command has waited its limit is taken down, and its commands are sent again.
                let (p, _) = soonest;
                if self.failover_wait(p) > Duration::from_millis(1) {
                    return Ok(None);
                }
                let why = crate::allocation::untracked(|| self.gave_up(p));
                Ok(Some((p, Err(why))))
            }
            Err(e) => Err(Failure::from(e)),
        }
    }

    /// Whether `req` overlaps a request of its worker still in flight, where at least one of the two writes.
    /// Workers sharing the pool are not held apart, as they were not with a session each.
    fn overlaps_in_flight(&self, req: Request, owner: usize) -> bool {
        let (lo, hi) = self.owned[owner];
        // A write parked after its path dropped counts as in flight: the target may still run it.
        self.slot_inflight[lo..hi]
            .iter()
            .zip(&self.slot_parked[lo..hi])
            .enumerate()
            .any(|(at, (&inflight, &parked))| {
                if !inflight && !parked {
                    return false;
                }
                let other = self.slot_req[lo + at];
                // Write-verify sends a read-back while its own write is in flight: that race is what it must
                // catch. Only such a read-back is exempt, since a write waits for the read-back of its extent.
                let own_read_back = self.race[owner] && req.verify && !req.write && other.write;
                !own_read_back
                    && (other.write || req.write)
                    && other.offset < req.offset + req.len as u64
                    && req.offset < other.offset + other.len as u64
            })
    }

    /// The number of paths requests can be sent to: standby paths do not count.
    pub fn endpoints(&self) -> usize {
        self.lanes.usable_count()
    }

    /// Lets a verify read-back run while its write is in flight (write-verify), or holds them apart.
    pub fn set_race(&mut self, on: bool) {
        self.race.fill(on);
    }

    fn any_down(&self) -> bool {
        self.sessions.iter().any(|s| s.is_none())
    }

    /// Connects again every down path whose wait is over. Each attempt runs on its own thread: a path that
    /// does not answer holds up only its own reconnect, not the commands on the others. A failed attempt
    /// waits another round.
    fn try_reconnect(&mut self) {
        // Starting a reconnect thread allocates; that is failover bookkeeping, not I/O.
        crate::allocation::untracked(|| self.reconnect_due_paths());
    }

    fn reconnect_due_paths(&mut self) {
        for path in 0..self.sessions.len() {
            let got = match &self.reconnecting[path] {
                Some(rx) => rx.try_recv(),
                None => {
                    let Some(since) = self.down_at[path] else {
                        continue;
                    };
                    if since.elapsed() < RECONNECT_AFTER {
                        continue;
                    }
                    let (tx, rx) = mpsc::channel();
                    let fabric = Arc::clone(&self.fabric);
                    let spec = self.paths[path].clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(SendOpen(fabric.open(&spec)));
                    });
                    self.reconnecting[path] = Some(rx);
                    continue;
                }
            };
            match got {
                Ok(SendOpen(Ok((_, found)))) if found != self.geometry => {
                    self.reconnecting[path] = None;
                    self.stop = Some(self.resized(path, found));
                }
                Ok(SendOpen(Err(e))) if alarm_headline(&e).is_some_and(|h| h != DISAPPEARED) => {
                    self.reconnecting[path] = None;
                    self.stop = alarm_for(&format!("{} logged in again", self.labels[path]), &e);
                }
                // The target or LUN missing at every login since the first that found it so: a login
                // that failed otherwise (a refused connection while the target restarts) starts the count
                // again, below.
                Ok(SendOpen(Err(e)))
                    if alarm_headline(&e).is_some()
                        && self.gone_since[path]
                            .is_some_and(|since| since.elapsed() >= GONE_LIMIT) =>
                {
                    self.reconnecting[path] = None;
                    self.stop = alarm_for(
                        &format!("{} logged in again", self.labels[path]),
                        &format!("{e}, at every login for {} s", GONE_LIMIT.as_secs()),
                    );
                }
                Ok(SendOpen(Ok((session, _)))) => {
                    self.reconnecting[path] = None;
                    self.attentions[path] = Some(0);
                    self.said_failure[path] = None;
                    self.gone_since[path] = None;
                    // The login ended the old session's commands: its parked writes can go again.
                    let held = if self.parked_since[path].is_some() {
                        self.unpark(path)
                    } else {
                        0
                    };
                    let held = match held {
                        0 => String::new(),
                        1 => "; the 1 write held since it dropped goes again".to_string(),
                        n => format!("; the {n} writes held since it dropped go again"),
                    };
                    let lun = self.fabric.identity().map_or_else(
                        || "the same LUN".to_string(),
                        |id| format!("the same LUN ({id})"),
                    );
                    let size = format!(
                        "the same size ({} bytes in blocks of {})",
                        self.geometry.capacity_bytes, self.geometry.block_len
                    );
                    let at = self.dropped_at[path].take();
                    match at.filter(|_| first_to_say("up", &self.labels[path])) {
                        Some(at) => eprintln!(
                            "*note* {} logged in again after {:.1} s: {lun}, {size}; it takes I/O \
                             again{held}",
                            self.labels[path],
                            at.elapsed().as_secs_f64()
                        ),
                        None if at.is_none() && first_to_say("up", &self.labels[path]) => {
                            eprintln!(
                                "*note* {} is up: logged in; {lun}, {size}; it takes I/O from now",
                                self.labels[path]
                            )
                        }
                        None => {}
                    }
                    let tier = session.tier().unwrap_or(super::lanes::TIER_OPTIMIZED);
                    self.lanes.set_tier(path, tier);
                    self.stats[path].alua = session.tier();
                    self.alua_at[path] =
                        (tier >= super::lanes::TIER_STANDBY).then(|| Instant::now() + ALUA_RECHECK);
                    self.sessions[path] = Some(session);
                    self.down_at[path] = None;
                    self.stats[path].reconnects += 1;
                    self.lanes.mark_available(path);
                }
                Ok(SendOpen(Err(e))) => {
                    self.reconnecting[path] = None;
                    self.down_at[path] = Some(Instant::now());
                    if alarm_headline(&e).is_some() {
                        self.gone_since[path].get_or_insert_with(Instant::now);
                    } else {
                        self.gone_since[path] = None;
                    }
                    // Each failure is said when it is new, and again every half minute while it lasts.
                    let say = match &self.said_failure[path] {
                        Some((said, at)) => *said != e || at.elapsed() >= Duration::from_secs(30),
                        None => true,
                    };
                    // Said once across the workers, but every worker waits out the half minute.
                    if say {
                        if first_to_say(&e, &self.labels[path]) {
                            let gone = if alarm_headline(&e).is_some() {
                                format!(
                                    " (a target restarting can say so for a moment; still so after \
                                     {} s, spit stops: {DISAPPEARED})",
                                    GONE_LIMIT.as_secs()
                                )
                            } else {
                                String::new()
                            };
                            eprintln!(
                                "*warning* {}: logging in again failed: {e}{gone}; spit tries again \
                                 every {} s",
                                self.labels[path],
                                RECONNECT_AFTER.as_secs()
                            );
                        }
                        self.said_failure[path] = Some((e.clone(), Instant::now()));
                    }
                    self.last_error = Some(format!("{}: {e}", self.labels[path]));
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.reconnecting[path] = None;
                    self.down_at[path] = Some(Instant::now());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    /// Runs requests with up to `depth` in flight across the paths. With `explicit`, each request names its
    /// slot, which is also its buffer (execute), or brings its slot and buffer (a shared pool, `bell`, whose
    /// workers' requests come as `Offer::Asked`). Otherwise slots are handed out from a free list and
    /// `prepare` fills write buffers (stream).
    #[allow(clippy::too_many_arguments)]
    fn drive<N, P, C>(
        &mut self,
        arena: Arena<'_>,
        explicit: bool,
        mut next: N,
        mut prepare: P,
        mut complete: C,
        bell: Option<&Shared>,
    ) -> std::result::Result<(), Failure>
    where
        N: FnMut() -> Offer,
        P: FnMut(Request, &mut [u8]),
        C: FnMut(usize, Request),
    {
        let Arena {
            base,
            stride,
            observer,
        } = arena;
        let block = self.geometry.block_len as u64;
        // The request to send next, and whether it is new from the source (not one sent before, or one that
        // waited for an overlapping request): a new one also waits behind its worker's blocked requests.
        let mut held: Option<(usize, Request, bool)> = None;
        let mut exhausted = false;
        loop {
            // Bring back any path whose wait is over, even while the others are busy.
            self.try_reconnect();
            crate::allocation::untracked(|| self.recheck_lun());
            self.stop_if_changed()?;
            self.recheck_alua();
            self.release_parked();
            if let Some(bell) = bell {
                bell.set_endpoints(self.lanes.usable_count());
            }
            for path in 0..self.sessions.len() {
                let mark = crate::allocation::count_now();
                let failed = match self.sessions[path].as_mut() {
                    Some(session) => session.tick().err(),
                    None => None,
                };
                if let Some(e) = failed {
                    crate::allocation::forgive_since(mark);
                    self.disconnect(path, &e);
                }
            }
            // Send as much as the paths will take.
            loop {
                if held.is_none() {
                    held = self.next_ready().map(|(slot, req)| (slot, req, false));
                }
                if held.is_none() {
                    if exhausted {
                        break;
                    } else if explicit {
                        match next() {
                            Offer::Request(slot, req) => {
                                self.slot_req[slot] = req;
                                // SAFETY: slot `slot` is `stride` bytes into the arena.
                                self.slot_buf[slot] = unsafe { base.add(slot * stride) };
                                held = Some((slot, req, true));
                            }
                            Offer::Asked(ask) => {
                                self.slot_req[ask.slot] = ask.req;
                                self.slot_buf[ask.slot] = ask.buf.0;
                                self.race[self.owner_of[ask.slot]] = ask.race;
                                held = Some((ask.slot, ask.req, true));
                            }
                            Offer::Wait => break,
                            Offer::Done => exhausted = true,
                        }
                    } else {
                        if self.free.is_empty() {
                            break;
                        }
                        match next() {
                            Offer::Request(_, req) => {
                                let slot = self.free.pop().unwrap_or(0);
                                self.slot_req[slot] = req;
                                // SAFETY: slot `slot` is `stride` bytes into the arena.
                                self.slot_buf[slot] = unsafe { base.add(slot * stride) };
                                if req.write {
                                    // SAFETY: slot `slot` is `stride` bytes into the arena and req.len <= stride.
                                    let buf = unsafe {
                                        std::slice::from_raw_parts_mut(self.slot_buf[slot], req.len)
                                    };
                                    prepare(req, buf);
                                }
                                held = Some((slot, req, true));
                            }
                            Offer::Asked(_) => {
                                return Err(Failure::from(io::Error::other(
                                    "a shared pool's request in a worker's own pool",
                                )));
                            }
                            Offer::Wait => break,
                            Offer::Done => exhausted = true,
                        }
                    }
                    if held.is_none() {
                        continue;
                    }
                }
                let Some((slot, req, new)) = held else {
                    continue;
                };
                if req.offset % block != 0 || !(req.len as u64).is_multiple_of(block) {
                    return Err(Failure::from(io::Error::other(format!(
                        "request at {} of {} bytes is not aligned to the {block}-byte block size",
                        req.offset, req.len
                    ))));
                }
                let io = io_of(req, block).map_err(|e| Failure::from(io::Error::other(e)))?;
                // Commands on different queues have no mutual order, so a request that overlaps one still in
                // flight (with either side a write) waits for it to complete, and its worker's newer requests
                // wait behind it. Other workers sharing the pool go on.
                let owner = self.owner_of[slot];
                let behind = new && self.worker_blocked[owner] > 0;
                if behind || self.overlaps_in_flight(req, owner) {
                    if new {
                        self.blocked.push(slot);
                    } else {
                        // Sent before, so older than anything its worker has blocked.
                        self.blocked.insert(0, slot);
                    }
                    self.worker_blocked[owner] += 1;
                    held = None;
                    if self.owned.len() == 1 {
                        break;
                    }
                    continue;
                }
                let verify_read = req.verify && !req.write;
                let Some(path) = self.path_with_room(verify_read, owner) else {
                    // The paths that can take I/O are full: finish their commands, and a down path
                    // reconnects meanwhile.
                    if self.in_flight > 0 {
                        break;
                    }
                    if self.lanes.pick_available().is_some() {
                        // A path can take I/O but none has room, with nothing in flight: the target
                        // closed its command window.
                        self.wait_for_window()?;
                    } else {
                        // No path can take I/O: down, or standby, unavailable or transitioning.
                        self.wait_for_a_path()?;
                    }
                    continue;
                };
                if let Some(Some(session)) = self.sessions.get(path).map(|s| s.as_ref()) {
                    session
                        .check(io)
                        .map_err(|e| Failure::from(io::Error::other(e)))?;
                }
                let buf = self.slot_buf[slot];
                // SAFETY: the buffer stays valid and untouched until `poll` returns this slot's tag.
                let mark = crate::allocation::count_now();
                let sent = match self.sessions[path].as_mut() {
                    Some(session) => unsafe { session.submit(slot, io, buf, req.len) },
                    None => Err("path has no session".into()),
                };
                if let Err(e) = sent {
                    crate::allocation::forgive_since(mark);
                    // The connection dropped while sending: take the path down and send elsewhere.
                    self.disconnect(path, &e);
                    continue;
                }
                self.slot_inflight[slot] = true;
                let depth = self.sessions[path].as_ref().map_or(0, |s| s.inflight()) as u64;
                self.stats[path].inflight_max = self.stats[path].inflight_max.max(depth);
                self.slot_dumped[slot] = take_dump();
                if self.slot_dumped[slot] {
                    eprintln!(
                        "dump: send path {path} {} lba {} blocks {} offset {} verify {}",
                        if req.write { "write" } else { "read" },
                        io.lba,
                        io.blocks,
                        req.offset,
                        req.verify
                    );
                }
                let now = Instant::now();
                self.slot_started[slot] = now;
                self.slot_path[slot] = path;
                self.path_oldest[path].get_or_insert(now);
                self.in_flight += 1;
                self.window_since = None;
                self.stream_stats.change(now, true);
                if let Some(counter) = observer {
                    counter.submitted(1);
                }
                held = None;
            }
            if self.in_flight == 0 {
                let waiting = !self.retry.is_empty() || !self.blocked.is_empty() || self.parked > 0;
                if exhausted && held.is_none() && !waiting {
                    return Ok(());
                }
                if let Some(bell) = bell {
                    self.idle(bell);
                } else if self.parked > 0 && self.retry.is_empty() {
                    // Requests wait for writes parked on a path that dropped: wait for its login.
                    std::thread::sleep(RECONNECT_POLL);
                }
                continue;
            }
            // Wait for the next reply on any path with commands in flight; a shared pool that could send more
            // wakes for its workers' requests too.
            let mark = crate::allocation::count_now();
            let ready = bell.filter(|_| held.is_none() && !exhausted);
            let Some((p, polled)) = self.next_reply(ready)? else {
                continue;
            };
            let done = match polled {
                Ok(Some(done)) => done,
                // A reply that finished nothing (an R2T answered, a NOP-In, part of a read's data).
                Ok(None) => continue,
                Err(e) => {
                    // The connection dropped, or its oldest command waited too long: take the path down;
                    // its commands are re-sent.
                    crate::allocation::forgive_since(mark);
                    self.disconnect(p, &e);
                    continue;
                }
            };
            self.slot_inflight[done.tag] = false;
            self.in_flight -= 1;
            self.blocked_changed = true;
            let now = Instant::now();
            self.stream_stats.change(now, false);
            if let Some(counter) = observer {
                counter.completed(1);
            }
            let slot = done.tag;
            let req = self.slot_req[slot];
            if self.slot_dumped[slot] {
                eprintln!(
                    "dump: done path {p} {} status {:#04x}",
                    if req.write { "write" } else { "read" },
                    done.status
                );
            }
            if done.status == 0 {
                self.attentions[p] = None;
                // A command that finished, not one sent: a port that answers each command with
                // "transitioning" must not hold the run forever.
                self.said_no_path = false;
                self.no_path_since = None;
                let nanos = now.duration_since(self.slot_started[slot]).as_nanos() as u64;
                self.lanes.record(p, nanos);
                self.stats[p].record(req.write, req.len as u64, nanos);
                self.stream_stats.latency(nanos);
                if req.write {
                    self.last_write_path[self.owner_of[slot]] = Some(p);
                }
                complete(slot, req);
                if !explicit {
                    self.free.push(slot);
                }
            } else if self.sessions[p].as_ref().is_some_and(|s| s.gone(&done)) {
                let io = io_of(req, block).unwrap_or(Io {
                    write: req.write,
                    lba: 0,
                    blocks: 0,
                });
                let why = self.sessions[p]
                    .as_ref()
                    .map_or_else(String::new, |s| s.failure(io, &done));
                return Err(Failure::from(io::Error::other(alarm(
                    DISAPPEARED,
                    &[format!("{}: {why}", self.labels[p])],
                ))));
            } else if self.sessions[p].as_ref().is_some_and(|s| s.changed(&done)) {
                // The command was not run. Send it again; first log in to the path again, which checks
                // the LUN, unless this login checked it moments ago and nothing has finished since.
                self.retry.push(slot);
                let why = crate::allocation::untracked(|| {
                    let io = io_of(req, block).unwrap_or(Io {
                        write: req.write,
                        lba: 0,
                        blocks: 0,
                    });
                    self.sessions[p]
                        .as_ref()
                        .map_or_else(String::new, |s| s.failure(io, &done))
                });
                match self.attentions[p] {
                    Some(n) if n >= ATTENTIONS_AFTER_LOGIN => {
                        return Err(Failure::from(io::Error::other(format!(
                            "{}: {n} UNIT ATTENTIONs in a row since its login checked the LUN; the \
                             last: {why}",
                            self.labels[p]
                        ))));
                    }
                    Some(n) => self.attentions[p] = Some(n + 1),
                    None => {
                        let why = crate::allocation::untracked(|| {
                            format!("{why}: the device may have changed")
                        });
                        self.disconnect(p, &why);
                    }
                }
            } else if done.unavailable {
                // The port cannot take I/O now (ALUA standby, unavailable, transitioning): the command was not
                // run. It goes to another path, or waits for one, and the port is asked its state again.
                self.retry.push(slot);
                self.stats[p].failovers += 1;
                if self.alua_at[p].is_none() {
                    crate::allocation::untracked(|| self.out_of_rotation(p, &done));
                }
            } else {
                let io = io_of(req, block).unwrap_or(Io {
                    write: req.write,
                    lba: 0,
                    blocks: 0,
                });
                let message = self.sessions[p].as_ref().map_or_else(
                    || format!("status {:#04x}", done.status),
                    |s| s.failure(io, &done),
                );
                return Err(Failure::from(io::Error::other(message)));
            }
        }
    }

    /// With nothing to send (a paced wait between batches), what each pass of the drive loop does besides
    /// I/O: down paths log in again, ports out of rotation are asked their state, and idle paths read what
    /// the target sent (its pings).
    pub fn tend(&mut self) {
        self.try_reconnect();
        self.recheck_alua();
        for path in 0..self.sessions.len() {
            let failed = self.sessions[path]
                .as_mut()
                .and_then(|session| session.tick().err());
            if let Some(e) = failed {
                self.disconnect(path, &e);
            }
        }
    }

    /// The next request held back that can go: one to send again (a failover, a port that could not take
    /// it), or the oldest blocked request of a worker whose overlapping request has finished.
    fn next_ready(&mut self) -> Option<(usize, Request)> {
        if let Some(slot) = self.retry.pop() {
            return Some((slot, self.slot_req[slot]));
        }
        if !self.blocked_changed {
            return None;
        }
        self.seen.fill(false);
        for i in 0..self.blocked.len() {
            let slot = self.blocked[i];
            let owner = self.owner_of[slot];
            if self.seen[owner] {
                continue;
            }
            // Only a worker's oldest blocked request may go: the rest keep their order behind it.
            self.seen[owner] = true;
            if !self.overlaps_in_flight(self.slot_req[slot], owner) {
                self.blocked.remove(i);
                self.worker_blocked[owner] -= 1;
                return Some((slot, self.slot_req[slot]));
            }
        }
        self.blocked_changed = false;
        None
    }

    /// Takes path `p` out of rotation after it answered that it cannot take I/O, and says so once.
    fn out_of_rotation(&mut self, p: usize, done: &Done) {
        let reason = self.sessions[p]
            .as_ref()
            .map_or_else(String::new, |s| s.unavailable(done));
        self.lanes.mark_unavailable(p);
        self.alua_at[p] = Some(Instant::now() + ALUA_RECHECK);
        self.last_error = Some(format!("{}: {reason}", self.labels[p]));
        if !self.failed.iter().any(|(path, _)| *path == p) {
            self.failed.push((p, reason.clone()));
        }
        if first_to_say("unavailable", &self.labels[p]) {
            eprintln!(
                "*warning* {} cannot take I/O now ({reason}); its commands go to {}, and spit {} every {} s",
                self.labels[p],
                if self.lanes.pick_available().is_some() {
                    "the other paths"
                } else {
                    "a path that can"
                },
                if self.stats[p].alua.is_some() {
                    "asks its ALUA state"
                } else {
                    "tries it again (it reports no ALUA state)"
                },
                ALUA_RECHECK.as_secs()
            );
        }
    }

    /// Asks each port out of rotation for its ALUA state (`Transport::refresh_tier`) when it is due, with
    /// nothing in flight on it: one that can take I/O again goes back in, at its tier. A target that does not
    /// say is tried with I/O again.
    fn recheck_alua(&mut self) {
        let now = Instant::now();
        for p in 0..self.sessions.len() {
            if self.alua_at[p].is_none_or(|at| at > now) {
                continue;
            }
            let Some(session) = self.sessions[p].as_mut() else {
                self.alua_at[p] = None;
                continue;
            };
            if session.inflight() > 0 {
                continue;
            }
            let mark = crate::allocation::count_now();
            let asked = session.refresh_tier();
            crate::allocation::forgive_since(mark);
            match asked {
                Err(e) => {
                    let why =
                        crate::allocation::untracked(|| format!("asking its ALUA state: {e}"));
                    self.disconnect(p, &why);
                }
                Ok(tier) => {
                    if let Some(tier) = tier {
                        self.lanes.set_tier(p, tier);
                        self.stats[p].alua = Some(tier);
                    }
                    let usable = tier.is_none_or(|t| t < super::lanes::TIER_STANDBY);
                    self.alua_at[p] = (!usable).then(|| now + ALUA_RECHECK);
                    let unavailable = self.lanes.is_unavailable(p);
                    self.lanes.mark_available(p);
                    self.blocked_changed = true;
                    if usable
                        && unavailable
                        && tier.is_some()
                        && first_to_say("available", &self.labels[p])
                    {
                        crate::allocation::untracked(|| {
                            eprintln!(
                                "*note* {} can take I/O again: its ALUA state is {}",
                                self.labels[p],
                                super::lanes::tier_name(tier.unwrap_or_default())
                            )
                        });
                    }
                }
            }
        }
    }

    /// With nothing in flight, a path can take I/O but none has room: the target closed its command window
    /// (MaxCmdSN) on every one. Its PDUs open it again, and with nothing in flight it sends none unasked, so
    /// spit pings each such path (an immediate NOP-Out, which the window does not hold back) and reads what
    /// comes. A window closed for COMMAND_TIMEOUT takes its path down: it logs in again with a new one.
    fn wait_for_window(&mut self) -> std::result::Result<(), Failure> {
        let since = *self.window_since.get_or_insert_with(Instant::now);
        let closed: Vec<usize> = crate::allocation::untracked(|| {
            (0..self.sessions.len())
                .filter(|&p| {
                    self.lanes.is_usable(p)
                        && self.sessions[p].as_ref().is_some_and(|s| !s.can_submit())
                })
                .collect()
        });
        if since.elapsed() >= COMMAND_TIMEOUT {
            self.window_since = None;
            for p in closed {
                let why = crate::allocation::untracked(|| {
                    format!(
                        "the target kept its command window closed (MaxCmdSN below the next CmdSN) for \
                         {} s with nothing in flight",
                        COMMAND_TIMEOUT.as_secs()
                    )
                });
                self.disconnect(p, &why);
            }
            return self.stop_if_changed();
        }
        for &p in &closed {
            if self.probed_at[p].is_some_and(|at| at.elapsed() < Duration::from_secs(1)) {
                continue;
            }
            self.probed_at[p] = Some(Instant::now());
            let mark = crate::allocation::count_now();
            let sent = self.sessions[p].as_mut().map(|s| s.probe());
            if let Some(Err(e)) = sent {
                crate::allocation::forgive_since(mark);
                self.disconnect(p, &e);
            }
        }
        self.read_idle(WINDOW_WAIT, None);
        self.try_reconnect();
        self.stop_if_changed()
    }

    /// Waits up to `wait` for a PDU on any path with a session (or `bell`), and handles one: what a path
    /// with nothing in flight hears unasked (a ping, its command window, an Async Message). True when the
    /// bell rang. Without sockets to wait on, sleeps; `tick` reads the paths.
    fn read_idle(&mut self, wait: Duration, bell: Option<&Shared>) -> bool {
        self.watch.clear();
        for p in 0..self.sessions.len() {
            if let Some(socket) = self.sessions[p]
                .as_ref()
                .filter(|s| s.watch_idle() || s.inflight() > 0)
                .and_then(|s| s.socket())
            {
                self.watch.add(p, socket);
            }
        }
        if let Some(socket) = bell.and_then(Shared::socket) {
            self.watch.add(BELL, socket);
        }
        if self.watch.is_empty() || !super::wait::SUPPORTED {
            std::thread::sleep(wait.min(RECONNECT_POLL));
            return false;
        }
        match self.watch.wait(wait, self.next_wait) {
            Ok(Some(BELL)) => true,
            Ok(Some(p)) => {
                self.next_wait = p + 1;
                let mark = crate::allocation::count_now();
                let step = self.sessions[p].as_mut().map(|s| s.step());
                match step {
                    Some(Err(e)) => {
                        crate::allocation::forgive_since(mark);
                        self.disconnect(p, &e);
                    }
                    Some(Ok(Some(_))) => {
                        crate::allocation::forgive_since(mark);
                        self.disconnect(p, "the target finished a command that was not in flight");
                    }
                    _ => {}
                }
                false
            }
            Ok(None) => false,
            Err(_) => {
                std::thread::sleep(RECONNECT_POLL);
                false
            }
        }
    }

    /// No path can take I/O, with nothing in flight: every path is down, or answers that it is standby,
    /// unavailable or transitioning. Waits a moment for a path to come back (a reconnect, an ALUA state
    /// asked again), for NO_PATH_LIMIT in all; then the run stops.
    fn wait_for_a_path(&mut self) -> std::result::Result<(), Failure> {
        let since = *self.no_path_since.get_or_insert_with(Instant::now);
        let last = || {
            self.last_error
                .as_deref()
                .unwrap_or("none reported")
                .to_string()
        };
        if !self.said_no_path {
            self.said_no_path = true;
            crate::allocation::untracked(|| {
                eprintln!(
                    "*warning* no path can take I/O now (the last error: {}); spit tries each again \
                     every {} s, for up to {} s",
                    last(),
                    if self.any_down() {
                        RECONNECT_AFTER.as_secs()
                    } else {
                        ALUA_RECHECK.as_secs()
                    },
                    NO_PATH_LIMIT.as_secs()
                )
            });
        }
        if since.elapsed() >= NO_PATH_LIMIT {
            let details = crate::allocation::untracked(|| {
                [
                    format!("no path could reach it for {} s", NO_PATH_LIMIT.as_secs()),
                    format!("the last error: {}", last()),
                ]
            });
            return Err(Failure::from(io::Error::other(if self.any_down() {
                alarm(DISAPPEARED, &details)
            } else {
                format!(
                    "no path could take I/O for {} s: each is standby, unavailable or transitioning \
                     (ALUA); {}",
                    NO_PATH_LIMIT.as_secs(),
                    details[1]
                )
            })));
        }
        self.read_idle(RECONNECT_POLL, None);
        self.try_reconnect();
        self.recheck_alua();
        self.release_parked();
        self.stop_if_changed()
    }
}

impl<F: Fabric> Pool<F> {
    /// Runs the requests of the workers sharing this pool (`paths::shared`) until every one has finished.
    pub(super) fn serve(&mut self, shared: &Shared) -> std::result::Result<(), Failure> {
        // Made before the run, as the slots are: the loop below allocates nothing.
        let mut batch: Vec<Ask> =
            crate::allocation::untracked(|| Vec::with_capacity(self.slot_req.len()));
        let mut at = 0;
        self.drive(
            Arena {
                base: std::ptr::null_mut(),
                stride: 0,
                observer: None,
            },
            true,
            || {
                if at == batch.len() {
                    batch.clear();
                    at = 0;
                    let done = shared.take(&mut batch);
                    if batch.is_empty() {
                        return if done { Offer::Done } else { Offer::Wait };
                    }
                }
                at += 1;
                Offer::Asked(batch[at - 1])
            },
            |_, _| {},
            |slot, req| shared.reply(slot, req),
            Some(shared),
        )
    }

    /// A shared pool with nothing in flight waits for a worker's request, or `IDLE_WAKE`, so a reconnect and
    /// the LUN's check still run on time, and reads what its paths hear meanwhile.
    fn idle(&mut self, bell: &Shared) {
        if !bell.sleep() {
            return;
        }
        let pending = self.rechecking.is_some()
            || self.reconnecting.iter().any(Option::is_some)
            || self.down_at.iter().any(Option::is_some);
        // Parked writes and ports out of rotation are looked at again soon too.
        let pending = pending || self.parked > 0 || self.alua_at.iter().any(Option::is_some);
        let wait = if pending { PENDING_WAKE } else { IDLE_WAKE };
        // The paths are read meanwhile: a target pings an idle connection.
        self.read_idle(wait, Some(bell));
        bell.woke();
    }
}

/// What the drive loop's source offers: a request for a slot, a shared pool's worker's request, a wait for a
/// completion, or the end.
enum Offer {
    Request(usize, Request),
    Asked(Ask),
    Wait,
    Done,
}

/// The pool's wait-key for the wake-up socket of a shared pool.
const BELL: usize = usize::MAX;
/// How long a shared pool with nothing in flight waits for a worker's request before it looks at its paths
/// again (a reconnect, the LUN's check).
const IDLE_WAKE: Duration = Duration::from_secs(1);

/// The request in blocks of the namespace.
fn io_of(req: Request, block: u64) -> Result<Io> {
    let blocks = u32::try_from(req.len as u64 / block)
        .map_err(|_| "transfer beyond the 32-bit block count of this transport".to_string())?;
    Ok(Io {
        write: req.write,
        lba: req.offset / block,
        blocks,
    })
}

impl<F: Fabric> Drop for Pool<F> {
    fn drop(&mut self) {
        for (path, reason) in &self.failed {
            eprintln!(
                "*info* path {path} cannot serve I/O ({reason}); requests moved to the other paths"
            );
        }
        for (label, stats) in self.labels.iter().zip(&self.stats) {
            // A path that carried nothing is still reported when its ALUA state keeps it from I/O.
            if !stats.is_idle()
                || stats
                    .alua
                    .is_some_and(|t| t != super::lanes::TIER_OPTIMIZED)
            {
                record_totals(label, stats);
            }
        }
    }
}

impl<F: Fabric> AsyncIo for Pool<F> {
    fn take_stats(&mut self) -> Option<crate::io::StreamStats> {
        Some(self.stream_stats.take())
    }

    fn stream<N, P, C>(
        &mut self,
        ctx: StreamCtx<'_>,
        mut next: N,
        prepare: P,
        complete: C,
    ) -> std::result::Result<(), Failure>
    where
        N: FnMut() -> Next,
        P: FnMut(Request, &mut [u8]),
        C: FnMut(usize, Request),
    {
        self.drive(
            Arena {
                base: ctx.ptr,
                stride: ctx.stride,
                observer: ctx.observer,
            },
            false,
            || match next() {
                Next::Request(r) => Offer::Request(0, r),
                Next::Wait => Offer::Wait,
                Next::Done => Offer::Done,
            },
            prepare,
            complete,
            None,
        )
    }

    fn execute<C>(&mut self, ctx: StreamCtx<'_>, complete: C) -> std::result::Result<(), Failure>
    where
        C: FnMut(usize, Request),
    {
        let count = ctx.requests.len();
        let mut i = 0usize;
        let requests = ctx.requests;
        self.drive(
            Arena {
                base: ctx.ptr,
                stride: ctx.stride,
                observer: ctx.observer,
            },
            true,
            || {
                if i < count {
                    i += 1;
                    Offer::Request(i - 1, requests[i - 1])
                } else {
                    Offer::Done
                }
            },
            |_, _| {},
            complete,
            None,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::shared::Ask;
    use super::*;
    use std::collections::VecDeque;

    /// A path to an in-memory LUN of 512-byte blocks: every command finishes at once. `bad` is an LBA that
    /// answers CHECK CONDITION, `broken` a connection that fails every command, `flushed` what
    /// SYNCHRONIZE CACHE answers.
    struct Disk {
        data: Vec<u8>,
        done: VecDeque<Done>,
        bad: Option<u64>,
        broken: bool,
        flushed: Result<Flushed>,
        /// When the target last sent anything, for a transport that says (`Transport::heard`); pings sent.
        heard: Option<Instant>,
        probes: usize,
        /// A command window that stays closed until the path is pinged.
        closed: bool,
        /// Commands answered "transitioning" before the port takes I/O again.
        transitioning: usize,
        /// The tags submitted, in order.
        sent: Vec<usize>,
    }

    impl Transport for Disk {
        fn can_submit(&self) -> bool {
            !self.closed
        }
        fn inflight(&self) -> usize {
            self.done.len()
        }
        fn heard(&self) -> Option<Instant> {
            self.heard
        }
        fn probe(&mut self) -> Result<bool> {
            self.probes += 1;
            self.closed = false;
            Ok(self.heard.is_some())
        }
        fn check(&self, _: Io) -> Result<()> {
            Ok(())
        }
        unsafe fn submit(&mut self, tag: usize, io: Io, buf: *mut u8, len: usize) -> Result<()> {
            if self.broken {
                return Err("the target closed the connection".into());
            }
            let at = io.lba as usize * 512;
            // SAFETY: the caller gives a buffer of `len` bytes.
            unsafe { std::ptr::copy_nonoverlapping(self.data[at..at + len].as_ptr(), buf, len) };
            self.sent.push(tag);
            let unavailable = self.transitioning > 0;
            self.transitioning = self.transitioning.saturating_sub(1);
            self.done.push_back(Done {
                tag,
                status: if self.bad == Some(io.lba) || unavailable {
                    2
                } else {
                    0
                },
                code: 0,
                unavailable,
                sense: [0; SENSE_CAPACITY],
                sense_len: 0,
            });
            Ok(())
        }
        fn poll(&mut self) -> Result<Done> {
            self.done
                .pop_front()
                .ok_or_else(|| "nothing in flight".into())
        }
        fn failure(&self, _: Io, _: &Done) -> String {
            String::new()
        }
        fn unavailable(&self, _: &Done) -> String {
            String::new()
        }
        fn flush(&mut self) -> Result<Flushed> {
            self.flushed.clone()
        }
    }

    /// Path i reaches LUN contents `self.0[i]`; an empty one does not answer, and one of two bytes answers
    /// after 300 ms that it timed out.
    struct Disks(Vec<Vec<u8>>);

    impl Fabric for Disks {
        type Path = usize;
        type Session = Disk;
        fn label(&self, p: &usize) -> String {
            format!("path{p}")
        }
        fn open(&self, p: &usize) -> Result<(Disk, Geometry)> {
            let data = self.0[*p].clone();
            if data.is_empty() {
                return Err(format!("path{p}: connection refused"));
            }
            if data.len() == 2 {
                std::thread::sleep(Duration::from_millis(300));
                return Err(format!("path{p}: connect timed out"));
            }
            // One byte: a target without the LUN.
            if data.len() == 1 {
                return Err(format!("path{p}: {LUN_GONE} 7; it has LUN 0"));
            }
            let geometry = Geometry {
                block_len: 512,
                capacity_bytes: data.len() as u64,
            };
            Ok((
                Disk {
                    data,
                    done: VecDeque::with_capacity(4096),
                    bad: None,
                    broken: false,
                    flushed: Ok(Flushed::Stored),
                    heard: None,
                    probes: 0,
                    closed: false,
                    transitioning: 0,
                    sent: Vec::with_capacity(1 << 16),
                },
                geometry,
            ))
        }
    }

    fn compare(luns: Vec<Vec<u8>>) -> Result<String> {
        let paths: Vec<usize> = (0..luns.len()).collect();
        let mut pool = Pool::open(Disks(luns), &paths, Policy::RoundRobin, 1)?;
        pool.compare_paths()
    }

    #[test]
    fn paths_to_one_storage_read_alike() {
        let lun: Vec<u8> = (0..1 << 20).map(|i: u32| (i * 7 + i / 512) as u8).collect();
        let said = compare(vec![lun.clone(), lun.clone(), lun]).unwrap();
        assert!(said.contains("read alike through 3 paths"), "{said}");
        let said = compare(vec![vec![0; 1 << 20]; 2]).unwrap();
        assert!(said.contains("all zero"), "{said}");
    }

    #[test]
    fn a_dead_path_is_skipped_at_the_start_and_only_all_dead_fails() {
        let lun = vec![7u8; 1 << 20];
        let paths = [0, 1, 2];
        let pool = Pool::open(
            Disks(vec![lun.clone(), Vec::new(), lun]),
            &paths,
            Policy::RoundRobin,
            1,
        )
        .unwrap();
        assert!(pool.sessions[1].is_none() && pool.down_at[1].is_some());
        assert_eq!(pool.lanes.usable_count(), 2);
        let e = Pool::open(
            Disks(vec![Vec::new(), Vec::new()]),
            &paths[..2],
            Policy::RoundRobin,
            1,
        )
        .err()
        .unwrap();
        assert!(e.contains("none of the 2 paths could be opened"), "{e}");
        // A path to a LUN its target does not have is a mistake in the paths, not an outage: refused.
        let lun = vec![7u8; 1 << 20];
        let e = Pool::open(
            Disks(vec![lun.clone(), vec![0], lun]),
            &paths,
            Policy::RoundRobin,
            1,
        )
        .err()
        .unwrap();
        assert!(e.contains("path1: the target has no LUN 7"), "{e}");
    }

    #[test]
    fn a_path_to_other_storage_with_the_same_identity_stops_the_run() {
        let lun: Vec<u8> = (0..1 << 20).map(|i: u32| (i * 13) as u8).collect();
        let mut clone = lun.clone();
        // A copy that differs only in its last block.
        let end = clone.len() - 1;
        clone[end] ^= 0xff;
        let e = compare(vec![lun.clone(), lun, clone]).unwrap_err();
        assert!(
            e.contains("path0 and path2 report one LUN but read different data at LBA 2040"),
            "{e}"
        );
    }

    #[test]
    fn a_path_that_cannot_read_a_block_is_left_out_of_it_not_refused() {
        let lun: Vec<u8> = (0..1 << 20).map(|i: u32| (i * 7 + i / 512) as u8).collect();
        let paths = [0, 1, 2];
        let mut pool = Pool::open(Disks(vec![lun; 3]), &paths, Policy::RoundRobin, 1).unwrap();
        // Path 1's connection fails: taken down, to log in again. Path 2 has a bad first block.
        pool.sessions[1].as_mut().unwrap().broken = true;
        pool.sessions[2].as_mut().unwrap().bad = Some(0);
        let said = pool.compare_paths().unwrap();
        assert!(
            said.starts_with(
                "6 of 7 places, 4096 bytes each, read alike through 2 paths (1 could not"
            ),
            "{said}"
        );
        assert!(pool.sessions[1].is_none() && pool.down_at[1].is_some());
    }

    #[test]
    fn flush_goes_to_a_path_that_can_take_it() {
        let lun = vec![7u8; 1 << 20];
        let paths = [0, 1, 2];
        let mut pool = Pool::open(Disks(vec![lun; 3]), &paths, Policy::RoundRobin, 1).unwrap();
        // Path 0 cannot serve I/O (standby): the others are asked first.
        pool.lanes.mark_unavailable(0);
        pool.sessions[1].as_mut().unwrap().flushed = Ok(Flushed::NotNow("NOT READY".into()));
        assert_eq!(pool.flush().unwrap(), ("path2".into(), Flushed::Stored));
        // One path's connection fails: the next answers, and its answer is the LUN's.
        pool.sessions[2].as_mut().unwrap().flushed = Err("the target closed the connection".into());
        pool.sessions[0].as_mut().unwrap().flushed = Ok(Flushed::Failed("MEDIUM ERROR".into()));
        assert_eq!(
            pool.flush().unwrap(),
            ("path0".into(), Flushed::Failed("MEDIUM ERROR".into()))
        );
        // No path can take it: why, for each.
        pool.sessions[0].as_mut().unwrap().flushed = Ok(Flushed::NotNow("BUSY".into()));
        let e = pool.flush().unwrap_err();
        assert_eq!(
            e,
            "path1: NOT READY; path2: the target closed the connection; path0: BUSY"
        );
    }

    #[test]
    fn paths_that_do_not_answer_cost_one_timeout_between_them() {
        let lun = vec![7u8; 1 << 20];
        let mut luns = vec![lun];
        luns.extend(std::iter::repeat_n(vec![0u8; 2], 6));
        let paths: Vec<usize> = (0..luns.len()).collect();
        let started = Instant::now();
        let pool = Pool::open(Disks(luns), &paths, Policy::RoundRobin, 1).unwrap();
        // One at a time, six would take 1.8 s.
        assert!(
            started.elapsed() < Duration::from_millis(1200),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(pool.open_count(), 1);
    }

    /// Streams `count` one-block reads through a shared pool's client, each of block `start + i`, and checks
    /// each comes back to its own slot with that block's data (byte = block number).
    fn read_through(
        mut client: super::super::Client,
        depth: usize,
        start: u64,
        count: u64,
    ) -> std::result::Result<u64, String> {
        let mut arena = vec![0u8; depth * 512];
        let base = arena.as_mut_ptr();
        let mut requests = vec![Request::default(); depth];
        let mut errors = 0;
        let ctx = StreamCtx {
            fd: -1,
            ptr: base,
            stride: 512,
            requests: &mut requests,
            timeout: Duration::from_secs(5),
            error_limit: 0,
            errors: &mut errors,
            submit_batch: depth,
            observer: None,
        };
        let (mut sent, mut right) = (0u64, 0u64);
        client
            .stream(
                ctx,
                || {
                    if sent == count {
                        return Next::Done;
                    }
                    sent += 1;
                    Next::Request(Request {
                        offset: ((start + sent) % 2048) * 512,
                        len: 512,
                        ..Request::default()
                    })
                },
                |_, _| {},
                |slot, req| {
                    // SAFETY: the slot's 512 bytes, back from the pool.
                    let got = unsafe { std::slice::from_raw_parts(base.add(slot * 512), 512) };
                    let want = (req.offset / 512) as u8;
                    if got.iter().all(|&b| b == want) {
                        right += 1;
                    }
                },
            )
            .map_err(|e| e.to_string())?;
        drop(client);
        drop(arena);
        Ok(right)
    }

    fn by_block() -> Vec<u8> {
        (0..1u32 << 20).map(|i| (i / 512) as u8).collect()
    }

    #[test]
    fn workers_sharing_a_pool_each_get_their_own_requests_back() {
        let depths = [4, 8, 2, 16];
        let (hub, clients, geometry) = super::super::share(
            || {
                let lun = by_block();
                Pool::open(
                    Disks(vec![lun.clone(), lun]),
                    &[0, 1],
                    Policy::RoundRobin,
                    1,
                )
            },
            &depths,
        )
        .unwrap();
        assert_eq!(geometry.capacity_bytes, 1 << 20);
        let workers: Vec<_> = clients
            .into_iter()
            .zip(depths)
            .enumerate()
            .map(|(w, (client, depth))| {
                std::thread::spawn(move || read_through(client, depth, w as u64 * 300, 500))
            })
            .collect();
        for worker in workers {
            assert_eq!(worker.join().unwrap(), Ok(500));
        }
        assert_eq!(hub.finish(), 0);
    }

    #[test]
    fn a_shared_pool_that_fails_tells_every_worker() {
        let (hub, clients, _) = super::super::share(
            || {
                let lun = by_block();
                let mut pool = Pool::open(Disks(vec![lun]), &[0], Policy::RoundRobin, 1)?;
                // A block that answers CHECK CONDITION: the run's error.
                pool.sessions[0].as_mut().unwrap().bad = Some(1000);
                Ok(pool)
            },
            &[4, 4, 4],
        )
        .unwrap();
        let workers: Vec<_> = clients
            .into_iter()
            .enumerate()
            .map(|(w, client)| {
                // Only the first reads the bad block; all of them hear of it.
                std::thread::spawn(move || read_through(client, 4, w as u64 * 4000, 2000))
            })
            .collect();
        let ended: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
        assert!(ended.iter().any(Result::is_err), "{ended:?}");
        hub.finish();
    }

    #[test]
    fn a_shared_pool_that_cannot_open_says_why() {
        let e = super::super::share(
            || Pool::open(Disks(vec![Vec::new()]), &[0], Policy::RoundRobin, 1),
            &[4, 4],
        )
        .err()
        .unwrap();
        assert!(e.contains("connection refused"), "{e}");
    }

    #[test]
    fn a_missing_lun_on_a_login_again_is_a_down_path_for_a_while() {
        let lun = vec![7u8; 1 << 20];
        let paths = [0, 1];
        let mut pool =
            Pool::open(Disks(vec![lun.clone(), lun]), &paths, Policy::RoundRobin, 1).unwrap();
        pool.take_down(1);
        let answer = |pool: &mut Pool<Disks>, result: Result<(Disk, Geometry)>| {
            let (tx, rx) = mpsc::channel();
            tx.send(SendOpen(result)).unwrap();
            pool.reconnecting[1] = Some(rx);
            pool.reconnect_due_paths();
        };
        // A target restarting answers that it has no such LUN: the path stays down, the run goes on.
        answer(&mut pool, Err(format!("path1: {LUN_GONE} 0; it has LUN 1")));
        assert!(pool.stop.is_none() && pool.sessions[1].is_none());
        assert!(pool.gone_since[1].is_some());
        // A login that fails otherwise (the target restarting refuses it) starts the count again: the LUN
        // was not missing at every login since.
        answer(&mut pool, Err("path1: connection refused".into()));
        assert!(pool.gone_since[1].is_none());
        answer(&mut pool, Err(format!("path1: {LUN_GONE} 0; it has LUN 1")));
        assert!(pool.stop.is_none() && pool.gone_since[1].is_some());
        // Back the same: up, and the time it was missing forgotten.
        let back = Disks(vec![vec![7u8; 1 << 20]]).open(&0);
        answer(&mut pool, back);
        assert!(pool.sessions[1].is_some() && pool.gone_since[1].is_none());
    }

    /// A pool over two paths to one in-memory LUN, with slots for workers of `depths`.
    fn two_paths(depths: &[usize]) -> Pool<Disks> {
        let lun = by_block();
        let mut pool = Pool::open(
            Disks(vec![lun.clone(), lun]),
            &[0, 1],
            Policy::RoundRobin,
            1,
        )
        .unwrap();
        pool.reserve_for(depths);
        pool
    }

    /// Puts `req` in flight on `path` in `slot`, as the drive loop does.
    fn in_flight(pool: &mut Pool<Disks>, slot: usize, path: usize, req: Request) {
        pool.slot_req[slot] = req;
        pool.slot_inflight[slot] = true;
        pool.slot_path[slot] = path;
        pool.slot_started[slot] = Instant::now();
        pool.in_flight += 1;
        pool.stream_stats.change(Instant::now(), true);
    }

    fn write_at(offset: u64) -> Request {
        Request {
            offset,
            len: 512,
            write: true,
            ..Request::default()
        }
    }

    #[test]
    fn writes_on_a_dropped_path_wait_for_its_login_and_reads_go_at_once() {
        let mut pool = two_paths(&[4]);
        let read = Request {
            offset: 4096,
            len: 512,
            ..Request::default()
        };
        in_flight(&mut pool, 0, 1, write_at(0));
        in_flight(&mut pool, 1, 1, read);
        pool.take_down(1);
        assert_eq!(pool.retry, vec![1]);
        assert!(pool.slot_parked[0] && pool.parked == 1);
        // A later request that overlaps the parked write waits for it: the target may still run it.
        assert!(pool.overlaps_in_flight(write_at(0), 0));
        assert!(!pool.overlaps_in_flight(write_at(8192), 0));
        // The path logs in again: the old session's commands are over, so the write goes again.
        let (tx, rx) = mpsc::channel();
        tx.send(SendOpen(Disks(vec![by_block()]).open(&0))).unwrap();
        pool.reconnecting[1] = Some(rx);
        pool.reconnect_due_paths();
        assert_eq!(pool.retry, vec![1, 0]);
        assert!(!pool.slot_parked[0] && pool.parked == 0);
        // Parked, and its path never back: it goes elsewhere once WRITE_HOLD has passed.
        pool.retry.clear();
        pool.in_flight = 0;
        in_flight(&mut pool, 2, 1, write_at(0));
        pool.take_down(1);
        pool.release_parked();
        assert!(pool.retry.is_empty());
        pool.parked_since[1] = Some(Instant::now() - WRITE_HOLD);
        pool.release_parked();
        assert_eq!(pool.retry, vec![2]);
    }

    #[test]
    fn a_late_path_that_answers_a_ping_keeps_its_commands() {
        let mut pool = two_paths(&[4]);
        let long_ago = Instant::now() - FAILOVER_AFTER - Duration::from_millis(500);
        in_flight(&mut pool, 0, 0, write_at(0));
        pool.slot_started[0] = long_ago;
        // A transport that cannot be pinged is given up at FAILOVER_AFTER, as before.
        assert_eq!(pool.failover_wait(0), Duration::from_millis(1));
        // One that has said nothing since is pinged, and waited on for PROBE_WAIT.
        pool.sessions[0].as_mut().unwrap().heard = Some(long_ago);
        pool.path_oldest[0] = None;
        let wait = pool.failover_wait(0);
        assert!(
            wait > Duration::from_secs(2) && wait <= PROBE_WAIT,
            "{wait:?}"
        );
        assert_eq!(pool.sessions[0].as_ref().unwrap().probes, 1);
        // Asked again meanwhile, it is not pinged again.
        pool.failover_wait(0);
        assert_eq!(pool.sessions[0].as_ref().unwrap().probes, 1);
        // It answers: slow, not lost. Its command waits on, toward COMMAND_TIMEOUT.
        pool.sessions[0].as_mut().unwrap().heard = Some(Instant::now());
        assert!(pool.failover_wait(0) > Duration::from_secs(2));
        // Silent for PROBE_WAIT after a ping: given up, and why.
        pool.sessions[0].as_mut().unwrap().heard = Some(long_ago);
        pool.probed_at[0] = Some(Instant::now() - PROBE_WAIT);
        assert_eq!(pool.failover_wait(0), Duration::from_millis(1));
        let why = pool.gave_up(0);
        assert!(why.contains("nor a ping (NOP-Out)"), "{why}");
    }

    /// Runs `requests` through the pool as one batch.
    fn run_batch(
        pool: &mut Pool<Disks>,
        requests: &mut [Request],
    ) -> std::result::Result<(), String> {
        let mut arena = vec![0u8; requests.len() * 512];
        let mut errors = 0;
        let ctx = StreamCtx {
            fd: -1,
            ptr: arena.as_mut_ptr(),
            stride: 512,
            requests,
            timeout: Duration::from_secs(5),
            error_limit: 0,
            errors: &mut errors,
            submit_batch: 4,
            observer: None,
        };
        pool.execute(ctx, |_, _| {}).map_err(|e| e.to_string())
    }

    #[test]
    fn every_port_transitioning_waits_for_one_back_and_a_closed_window_for_a_ping() {
        let mut pool = two_paths(&[4]);
        pool.sessions[0].as_mut().unwrap().transitioning = 2;
        pool.sessions[1].as_mut().unwrap().transitioning = 2;
        let started = Instant::now();
        let mut requests: Vec<Request> = (0..4).map(|i| write_at(i * 512)).collect();
        run_batch(&mut pool, &mut requests).unwrap();
        // Out of rotation, both, then asked again after ALUA_RECHECK and back.
        assert!(started.elapsed() >= ALUA_RECHECK, "{:?}", started.elapsed());
        assert_eq!(pool.lanes.usable_count(), 2);
        assert!(pool.stats[0].failovers + pool.stats[1].failovers >= 4);
        // Both windows closed, with nothing in flight: pinged open, not failed.
        pool.sessions[0].as_mut().unwrap().closed = true;
        pool.sessions[1].as_mut().unwrap().closed = true;
        run_batch(&mut pool, &mut requests).unwrap();
        let pinged = |p: usize| pool.sessions[p].as_ref().unwrap().probes;
        assert!(pinged(0) + pinged(1) >= 1);
        // The batch's latencies and depth are the run's, for --latency-out and the in-flight line.
        let stats = pool.take_stats().unwrap();
        assert_eq!(stats.latencies_us.len(), 8);
        assert!(stats.max_in_flight >= 1);
    }

    #[test]
    fn a_workers_overlapping_request_holds_up_only_that_worker() {
        let lun = by_block();
        let mut pool = Pool::open(Disks(vec![lun]), &[0], Policy::RoundRobin, 1).unwrap();
        pool.reserve_for(&[2, 1]);
        let mut arena = vec![0u8; 3 * 512];
        let base = arena.as_mut_ptr();
        let ask = |slot: usize, req: Request| {
            Offer::Asked(Ask {
                slot,
                req,
                // SAFETY: slot `slot` is 512 bytes into the arena.
                buf: super::super::shared::Buf(unsafe { base.add(slot * 512) }),
                race: false,
            })
        };
        // Worker 0 writes block 0 twice; worker 1 reads block 8, after.
        let mut offers = VecDeque::from([
            ask(0, write_at(0)),
            ask(1, write_at(0)),
            ask(
                2,
                Request {
                    offset: 4096,
                    len: 512,
                    ..Request::default()
                },
            ),
        ]);
        let arena_ctx = Arena {
            base: std::ptr::null_mut(),
            stride: 0,
            observer: None,
        };
        pool.drive(
            arena_ctx,
            true,
            || offers.pop_front().unwrap_or(Offer::Done),
            |_, _| {},
            |_, _| {},
            None,
        )
        .unwrap();
        // Worker 1's read went before worker 0's second write, which waited for its first.
        assert_eq!(pool.sessions[0].as_ref().unwrap().sent, vec![0, 2, 1]);
        drop(arena);
    }
}
