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
/// How long a command may wait on a path before the pool takes that path down and re-sends its commands
/// on another path. Applies only while another usable path exists, so a single path is never dropped for
/// being slow. A silently dropped path otherwise holds its commands for the whole session timeout while
/// the shared queue depth fills up behind them.
const FAILOVER_AFTER: Duration = Duration::from_secs(3);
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
    /// read a block now (standby, a UNIT ATTENTION, a bad sector, beyond READ(10)) is left out of that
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
                format!(
                    " ({missed} could not be read through two: beyond READ(10), standby, or an error)"
                )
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

    /// Takes a path down after its connection dropped. Its commands in flight go back on the retry list,
    /// and the path reconnects after `RECONNECT_AFTER`.
    fn disconnect(&mut self, path: usize, why: &str) {
        // Taking a path down is failover bookkeeping, not I/O: its allocations are not the hot path.
        crate::allocation::untracked(|| {
            let moved = (0..self.slot_inflight.len())
                .filter(|&s| self.slot_inflight[s] && self.slot_path[s] == path)
                .count();
            self.last_error = Some(format!("{}: {why}", self.labels[path]));
            self.dropped_at[path] = Some(Instant::now());
            self.take_down(path);
            let others = self.lanes.usable_count();
            if !first_to_say("dropped", &self.labels[path]) {
                return;
            }
            eprintln!(
                "*warning* {} dropped: {why}. {}; spit logs in again in {} s and checks the LUN (ID, \
                 serial, size) before it sends this path more I/O",
                self.labels[path],
                match (moved, others > 0) {
                    (0, _) => "Nothing was in flight on it".to_string(),
                    (1, true) => "Its 1 command in flight goes to the other paths".into(),
                    (1, false) => "Its 1 command in flight waits for a path".into(),
                    (n, true) => format!("Its {n} commands in flight go to the other paths"),
                    (n, false) => format!("Its {n} commands in flight wait for a path"),
                },
                RECONNECT_AFTER.as_secs()
            );
        });
    }

    fn take_down(&mut self, path: usize) {
        self.sessions[path] = None;
        self.path_oldest[path] = None;
        self.down_at[path] = Some(Instant::now());
        self.stats[path].disconnects += 1;
        self.lanes.mark_unavailable(path);
        for slot in 0..self.slot_inflight.len() {
            if self.slot_inflight[slot] && self.slot_path[slot] == path {
                self.slot_inflight[slot] = false;
                self.in_flight -= 1;
                self.stream_stats.change(Instant::now(), false);
                self.retry.push(slot);
            }
        }
    }

    /// How long the pool may wait on path `p`: the time left before the oldest command on `p` has waited
    /// `FAILOVER_AFTER`, when another path could take it over, or `COMMAND_TIMEOUT` when none could.
    fn failover_wait(&mut self, p: usize) -> Duration {
        let limit = if self.lanes.usable_count() < 2 {
            COMMAND_TIMEOUT
        } else {
            FAILOVER_AFTER
        };
        let left = |started: Instant| {
            limit
                .saturating_sub(started.elapsed())
                .max(Duration::from_millis(1))
        };
        // The bound's time left, while there is some: it is no more than the oldest command's.
        if let Some(bound) = self.path_oldest[p]
            && left(bound) > Duration::from_millis(1)
        {
            return left(bound);
        }
        let oldest = (0..self.slot_inflight.len())
            .filter(|&s| self.slot_inflight[s] && self.slot_path[s] == p)
            .map(|s| self.slot_started[s])
            .min();
        self.path_oldest[p] = oldest;
        oldest.map_or(limit, left)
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
                Some(_) => {
                    self.path_oldest[p] = None;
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
                let limit = if self.lanes.usable_count() < 2 {
                    COMMAND_TIMEOUT
                } else {
                    FAILOVER_AFTER
                };
                Ok(Some((
                    p,
                    Err(format!(
                        "the target did not answer a command within {:.1} s (a hung target, a lost \
                         link, or an MTU mismatch that passes small packets and drops large ones)",
                        limit.as_secs_f64()
                    )),
                )))
            }
            Err(e) => Err(Failure::from(e)),
        }
    }

    /// Whether `req` overlaps a request of its worker still in flight, where at least one of the two writes.
    /// Workers sharing the pool are not held apart, as they were not with a session each.
    fn overlaps_in_flight(&self, req: Request, owner: usize) -> bool {
        let (lo, hi) = self.owned[owner];
        self.slot_inflight[lo..hi]
            .iter()
            .enumerate()
            .any(|(at, &inflight)| {
                if !inflight {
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
                Ok(SendOpen(Err(e)))
                    if alarm_headline(&e).is_some()
                        && self.gone_since[path]
                            .get_or_insert_with(Instant::now)
                            .elapsed()
                            >= GONE_LIMIT =>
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
                            "*note* {} logged in again after {:.1} s: {lun}, {size}; it takes I/O again",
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
                    self.lanes
                        .set_tier(path, session.tier().unwrap_or(super::lanes::TIER_OPTIMIZED));
                    self.sessions[path] = Some(session);
                    self.down_at[path] = None;
                    self.stats[path].reconnects += 1;
                    self.lanes.mark_available(path);
                }
                Ok(SendOpen(Err(e))) => {
                    self.reconnecting[path] = None;
                    self.down_at[path] = Some(Instant::now());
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
        let mut held: Option<(usize, Request)> = None;
        let mut exhausted = false;
        loop {
            // Bring back any path whose wait is over, even while the others are busy.
            self.try_reconnect();
            crate::allocation::untracked(|| self.recheck_lun());
            self.stop_if_changed()?;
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
                    if let Some(slot) = self.retry.pop() {
                        held = Some((slot, self.slot_req[slot]));
                    } else if exhausted {
                        break;
                    } else if explicit {
                        match next() {
                            Offer::Request(slot, req) => {
                                self.slot_req[slot] = req;
                                // SAFETY: slot `slot` is `stride` bytes into the arena.
                                self.slot_buf[slot] = unsafe { base.add(slot * stride) };
                                held = Some((slot, req));
                            }
                            Offer::Asked(ask) => {
                                self.slot_req[ask.slot] = ask.req;
                                self.slot_buf[ask.slot] = ask.buf.0;
                                self.race[self.owner_of[ask.slot]] = ask.race;
                                held = Some((ask.slot, ask.req));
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
                                held = Some((slot, req));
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
                let Some((slot, req)) = held else {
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
                // flight (with either side a write) waits for it to complete.
                let owner = self.owner_of[slot];
                if self.overlaps_in_flight(req, owner) {
                    break;
                }
                let verify_read = req.verify && !req.write;
                let Some(path) = self.path_with_room(verify_read, owner) else {
                    if self.any_down() {
                        // The paths that are up are full: finish their commands, and a down path
                        // reconnects meanwhile.
                        if self.in_flight > 0 {
                            break;
                        }
                        // Nothing is usable: wait for a reconnect, then try again, for NO_PATH_LIMIT.
                        let since = *self.no_path_since.get_or_insert_with(Instant::now);
                        if !self.said_no_path {
                            self.said_no_path = true;
                            crate::allocation::untracked(|| {
                                eprintln!(
                                    "*warning* no path can take I/O now (the last error: {}); spit \
                                     tries each again every {} s, for up to {} s",
                                    self.last_error.as_deref().unwrap_or("none reported"),
                                    RECONNECT_AFTER.as_secs(),
                                    NO_PATH_LIMIT.as_secs()
                                )
                            });
                        }
                        if since.elapsed() >= NO_PATH_LIMIT {
                            return Err(Failure::from(io::Error::other(alarm(
                                DISAPPEARED,
                                &[
                                    format!(
                                        "no path could reach it for {} s",
                                        NO_PATH_LIMIT.as_secs()
                                    ),
                                    format!(
                                        "the last error: {}",
                                        self.last_error.as_deref().unwrap_or("none reported")
                                    ),
                                ],
                            ))));
                        }
                        std::thread::sleep(RECONNECT_POLL);
                        self.try_reconnect();
                        self.stop_if_changed()?;
                        continue;
                    }
                    if self.lanes.pick_available().is_none() {
                        return Err(Failure::from(io::Error::other(
                            "no path can take I/O: each is standby, unavailable or transitioning",
                        )));
                    }
                    break;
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
                self.no_path_since = None;
                self.stream_stats.change(now, true);
                if let Some(counter) = observer {
                    counter.submitted(1);
                }
                held = None;
            }
            if self.in_flight == 0 {
                if exhausted && self.retry.is_empty() {
                    return Ok(());
                }
                if held.is_some() {
                    return Err(Failure::from(io::Error::other(
                        "no path has room for a request",
                    )));
                }
                if let Some(bell) = bell {
                    self.idle(bell);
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
            self.stream_stats.change(Instant::now(), false);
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
                self.said_no_path = false;
                let nanos = self.slot_started[slot].elapsed().as_nanos() as u64;
                self.lanes.record(p, nanos);
                self.stats[p].record(req.write, req.len as u64, nanos);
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
                let reason = crate::allocation::untracked(|| {
                    self.sessions[p]
                        .as_ref()
                        .map_or_else(String::new, |s| s.unavailable(&done))
                });
                self.failed.push((p, reason));
                self.stats[p].failovers += 1;
                self.lanes.mark_unavailable(p);
                self.retry.push(slot);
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
    /// the LUN's check still run on time.
    fn idle(&mut self, bell: &Shared) {
        if !bell.sleep() {
            return;
        }
        let pending = self.rechecking.is_some()
            || self.reconnecting.iter().any(Option::is_some)
            || self.down_at.iter().any(Option::is_some);
        let wait = if pending { PENDING_WAKE } else { IDLE_WAKE };
        self.watch.clear();
        let waited = bell.socket().map(|socket| {
            self.watch.add(BELL, socket);
            self.watch.wait(wait, 0)
        });
        if !matches!(waited, Some(Ok(_))) {
            std::thread::sleep(RECONNECT_POLL);
        }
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
    }

    impl Transport for Disk {
        fn can_submit(&self) -> bool {
            true
        }
        fn inflight(&self) -> usize {
            self.done.len()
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
            self.done.push_back(Done {
                tag,
                status: if self.bad == Some(io.lba) { 2 } else { 0 },
                code: 0,
                unavailable: false,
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
        // Back the same: up, and the time it was missing forgotten.
        let back = Disks(vec![vec![7u8; 1 << 20]]).open(&0);
        answer(&mut pool, back);
        assert!(pool.sessions[1].is_some() && pool.gone_since[1].is_none());
    }
}
