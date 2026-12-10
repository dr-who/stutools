//! One pool per target, shared by the run's workers: `j` adds threads, not logins. A thread of its own
//! drives the pool (one session per path, as `TARGET,N` asks), and each worker hands it requests and takes
//! back what finished. The target sees one initiator port per session, as it would from one host, however
//! many workers there are; `--login-per-thread` gives each worker sessions of its own instead.
//!
//! A worker fills its own buffers (the write patterns) and checks what it reads, so that work stays spread
//! over the workers; the pool's thread only sends and receives. Nothing here allocates once the run has
//! started: the request and reply lists are made at their largest up front.

use std::{
    collections::VecDeque,
    io::{self, Read, Write},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::Duration,
};

use super::{Fabric, Geometry, Pool, wait::Socket};
use crate::io::{AsyncIo, Failure, Next, Request, StreamCtx, StreamStats};

/// A worker's buffer, handed to the pool's thread with its request.
#[derive(Clone, Copy)]
pub(super) struct Buf(pub *mut u8);
// SAFETY: the worker leaves the buffer alone from when it hands the request over until the request comes back,
// and the pool's thread reads or writes it only in that time: after the pool fails it touches no buffer again.
unsafe impl Send for Buf {}

/// A request from a worker: its slot in the pool, its buffer, and whether its read-backs may overtake their
/// writes (`V`).
#[derive(Clone, Copy)]
pub(super) struct Ask {
    pub slot: usize,
    pub req: Request,
    pub buf: Buf,
    pub race: bool,
}

/// The requests waiting for the pool's thread, how many workers have finished, and whether the thread is
/// asleep (so a worker that hands it a request wakes it).
struct Inbox {
    asks: Vec<Ask>,
    closed: usize,
    sleeping: bool,
}

/// What finished for one worker: its slots and requests, and whether it waits for them.
struct Replies {
    done: VecDeque<(usize, Request)>,
    waiting: bool,
}

struct Mailbox {
    replies: Mutex<Replies>,
    ready: Condvar,
}

/// Wakes the pool's thread from its wait on the paths' sockets: a byte on a socket pair it waits on too.
struct Bell {
    rx: Stream,
    tx: Stream,
}

#[cfg(unix)]
type Stream = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
type Stream = std::net::TcpStream;

impl Bell {
    fn new() -> io::Result<Self> {
        let (rx, tx) = pair()?;
        rx.set_nonblocking(true)?;
        tx.set_nonblocking(true)?;
        Ok(Self { rx, tx })
    }

    /// A full socket already holds a byte, which wakes the thread just as well.
    fn ring(&self) {
        let _ = (&self.tx).write(&[1]);
    }

    fn drain(&self) {
        let mut buf = [0u8; 64];
        while let Ok(n) = (&self.rx).read(&mut buf) {
            if n < buf.len() {
                break;
            }
        }
    }

    fn socket(&self) -> Option<Socket> {
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            Some(self.rx.as_raw_fd())
        }
        #[cfg(not(unix))]
        {
            super::wait::socket_of(&self.rx)
        }
    }
}

#[cfg(unix)]
fn pair() -> io::Result<(Stream, Stream)> {
    Stream::pair()
}

/// A loopback TCP pair, where there are no Unix sockets. The accepted end is checked to be the one connected,
/// not another program's.
#[cfg(not(unix))]
fn pair() -> io::Result<(Stream, Stream)> {
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
    let tx = Stream::connect(listener.local_addr()?)?;
    tx.set_nodelay(true)?;
    loop {
        let (rx, from) = listener.accept()?;
        if from == tx.local_addr()? {
            return Ok((rx, tx));
        }
    }
}

/// What the workers and the pool's thread share.
pub(super) struct Shared {
    inbox: Mutex<Inbox>,
    bell: Bell,
    mailboxes: Vec<Mailbox>,
    /// Each worker's first slot in the pool.
    first: Vec<usize>,
    /// Each slot's worker.
    owner: Vec<usize>,
    /// Why the pool stopped, said to every worker: its error, or that it closed.
    failed: OnceLock<String>,
    /// The paths that can take I/O now, for `V`.
    endpoints: AtomicUsize,
    /// Set when the run is over and the pool's thread should finish.
    quit: AtomicBool,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Shared {
    fn new(depths: &[usize]) -> io::Result<Self> {
        let total: usize = depths.iter().sum();
        let mut first = Vec::with_capacity(depths.len());
        let mut owner = Vec::with_capacity(total);
        for (worker, &depth) in depths.iter().enumerate() {
            first.push(owner.len());
            owner.extend(std::iter::repeat_n(worker, depth));
        }
        let shared = Self {
            inbox: Mutex::new(Inbox {
                asks: Vec::with_capacity(total),
                closed: 0,
                sleeping: false,
            }),
            bell: Bell::new()?,
            mailboxes: depths
                .iter()
                .map(|&depth| Mailbox {
                    replies: Mutex::new(Replies {
                        done: VecDeque::with_capacity(depth),
                        waiting: false,
                    }),
                    ready: Condvar::new(),
                })
                .collect(),
            first,
            owner,
            failed: OnceLock::new(),
            endpoints: AtomicUsize::new(0),
            quit: AtomicBool::new(false),
        };
        // A platform whose locks are made on first use makes them now, not in the run.
        drop(locked(&shared.inbox));
        for mailbox in &shared.mailboxes {
            let guard = locked(&mailbox.replies);
            let _ = mailbox.ready.wait_timeout(guard, Duration::ZERO);
            mailbox.ready.notify_one();
        }
        Ok(shared)
    }

    /// The pool's thread takes every request waiting into `batch`, which is empty. True when no more will
    /// come: every worker has finished, or the run is over.
    pub(super) fn take(&self, batch: &mut Vec<Ask>) -> bool {
        let mut inbox = locked(&self.inbox);
        std::mem::swap(&mut inbox.asks, batch);
        batch.is_empty()
            && (inbox.closed == self.mailboxes.len() || self.quit.load(Ordering::Relaxed))
    }

    /// Before the pool's thread waits: false when a request has come since it last took them, so it should
    /// not wait; otherwise a worker that hands it one now rings the bell.
    pub(super) fn sleep(&self) -> bool {
        let mut inbox = locked(&self.inbox);
        if !inbox.asks.is_empty() || self.quit.load(Ordering::Relaxed) {
            return false;
        }
        inbox.sleeping = true;
        true
    }

    /// After the pool's thread waited.
    pub(super) fn woke(&self) {
        locked(&self.inbox).sleeping = false;
        self.bell.drain();
    }

    pub(super) fn socket(&self) -> Option<Socket> {
        self.bell.socket()
    }

    pub(super) fn set_endpoints(&self, n: usize) {
        self.endpoints.store(n, Ordering::Relaxed);
    }

    /// The pool's thread gives a finished request back to its worker.
    pub(super) fn reply(&self, slot: usize, req: Request) {
        let worker = self.owner[slot];
        let mailbox = &self.mailboxes[worker];
        let mut replies = locked(&mailbox.replies);
        replies.done.push_back((slot - self.first[worker], req));
        if std::mem::take(&mut replies.waiting) {
            mailbox.ready.notify_one();
        }
    }

    /// The pool stopped: every worker is told why, at once.
    fn fail(&self, why: String) {
        let _ = self.failed.set(why);
        for mailbox in &self.mailboxes {
            let _guard = locked(&mailbox.replies);
            mailbox.ready.notify_all();
        }
    }

    fn ask(&self, asks: &[Ask]) {
        let ring = {
            let mut inbox = locked(&self.inbox);
            inbox.asks.extend_from_slice(asks);
            std::mem::take(&mut inbox.sleeping)
        };
        if ring {
            self.bell.ring();
        }
    }

    fn close(&self) {
        let ring = {
            let mut inbox = locked(&self.inbox);
            inbox.closed += 1;
            std::mem::take(&mut inbox.sleeping)
        };
        if ring {
            self.bell.ring();
        }
    }

    /// Waits for the worker's replies and moves them into `into`, which is empty; Err once the pool has
    /// stopped and nothing more will come.
    fn collect(&self, worker: usize, into: &mut VecDeque<(usize, Request)>) -> Result<(), String> {
        let mailbox = &self.mailboxes[worker];
        let mut replies = locked(&mailbox.replies);
        loop {
            if !replies.done.is_empty() {
                std::mem::swap(&mut replies.done, into);
                return Ok(());
            }
            if let Some(why) = self.failed.get() {
                return Err(why.clone());
            }
            replies.waiting = true;
            replies = mailbox
                .ready
                .wait(replies)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Tells every worker the pool's thread has stopped, however it stops: a panic too. The first word said
/// stands, so the thread says its own first.
struct Stopped<'a>(&'a Shared);

impl Drop for Stopped<'_> {
    fn drop(&mut self) {
        self.0.fail("the thread that runs the paths stopped".into());
    }
}

/// The pool's thread, for the engine: ended when the run is over.
pub struct Hub {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<u64>>,
}

impl Hub {
    /// Waits for the pool's thread once every worker has finished, and returns the allocations its loop made
    /// (none, as the workers' loops make none).
    pub fn finish(mut self) -> u64 {
        self.stop()
    }

    fn stop(&mut self) -> u64 {
        self.shared.quit.store(true, Ordering::Relaxed);
        self.shared.bell.ring();
        self.thread
            .take()
            .map_or(0, |thread| thread.join().unwrap_or(0))
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Opens the target's paths on a thread of their own and runs them for workers of the queue depths given:
/// the hub, one client per worker, and the LUN's geometry and the paths that can take I/O. Fails as the
/// pool's open fails.
pub fn share<F: Fabric>(
    open: impl FnOnce() -> crate::Result<Pool<F>> + Send + 'static,
    depths: &[usize],
) -> crate::Result<(Hub, Vec<Client>, Geometry)> {
    let shared =
        Arc::new(Shared::new(depths).map_err(|e| format!("the paths' wake-up socket: {e}"))?);
    let (tx, rx) = mpsc::channel();
    let thread = {
        let shared = Arc::clone(&shared);
        let depths = depths.to_vec();
        std::thread::Builder::new()
            .name("spit-paths".into())
            .spawn(move || {
                let _stopped = Stopped(&shared);
                let mut pool = match open() {
                    Ok(pool) => pool,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return 0;
                    }
                };
                shared.set_endpoints(pool.endpoints());
                let _ = tx.send(Ok(Geometry {
                    block_len: pool.block_len(),
                    capacity_bytes: pool.capacity_bytes(),
                }));
                pool.reserve_for(&depths);
                let guard = crate::allocation::Guard::start();
                let served = pool.serve(&shared);
                let allocations = guard.count();
                drop(guard);
                shared.fail(match served {
                    Ok(()) => "the run's paths are closed".into(),
                    Err(e) => e.to_string(),
                });
                allocations
            })
            .map_err(|e| format!("start the paths' thread: {e}"))?
    };
    let mut hub = Hub {
        shared: Arc::clone(&shared),
        thread: Some(thread),
    };
    let geometry = match rx.recv() {
        Ok(Ok(geometry)) => geometry,
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            hub.stop();
            return Err("the paths' thread ended before it opened them".into());
        }
    };
    let clients = depths
        .iter()
        .enumerate()
        .map(|(worker, &depth)| Client {
            shared: Arc::clone(&shared),
            worker,
            first: shared.first[worker],
            free: Vec::with_capacity(depth),
            outbox: Vec::with_capacity(depth),
            replies: VecDeque::with_capacity(depth),
            depth,
            in_flight: 0,
            race: false,
            closed: false,
            stats: StreamStats::new(),
            sent_at: vec![std::time::Instant::now(); depth],
        })
        .collect();
    Ok((hub, clients, geometry))
}

/// One worker's end of the shared pool.
pub struct Client {
    shared: Arc<Shared>,
    worker: usize,
    first: usize,
    depth: usize,
    free: Vec<usize>,
    outbox: Vec<Ask>,
    replies: VecDeque<(usize, Request)>,
    in_flight: usize,
    race: bool,
    closed: bool,
    /// This worker's in-flight depth and latencies, as it sees them (the pool's thread included), and when
    /// each slot's request was handed over.
    stats: StreamStats,
    sent_at: Vec<std::time::Instant>,
}

impl Client {
    /// The paths requests can be sent to now: standby paths do not count.
    pub fn endpoints(&self) -> usize {
        self.shared.endpoints.load(Ordering::Relaxed)
    }

    /// Lets this worker's read-backs run while their writes are in flight (write-verify), or holds them apart.
    pub fn set_race(&mut self, on: bool) {
        self.race = on;
    }

    fn send(&mut self) {
        if !self.outbox.is_empty() {
            self.shared.ask(&self.outbox);
            self.outbox.clear();
        }
    }

    fn ask(&mut self, ctx: &StreamCtx<'_>, slot: usize, req: Request) {
        // SAFETY: the arena holds `depth` slots of `stride` bytes, and `slot` is one of them.
        let buf = unsafe { ctx.ptr.add(slot * ctx.stride) };
        self.outbox.push(Ask {
            slot: self.first + slot,
            req,
            buf: Buf(buf),
            race: self.race,
        });
        self.in_flight += 1;
        let now = std::time::Instant::now();
        self.sent_at[slot] = now;
        self.stats.change(now, true);
        if let Some(counter) = ctx.observer {
            counter.submitted(1);
        }
    }

    /// Why the pool stopped, once it has: a worker's next request gets the pool's error, not its own.
    fn stopped(&self) -> Result<(), Failure> {
        match self.shared.failed.get() {
            Some(why) => Err(Failure::from(io::Error::other(why.clone()))),
            None if self.in_flight > 0 => Err(Failure::from(io::Error::other(
                "a worker's earlier requests are still in flight",
            ))),
            None => Ok(()),
        }
    }

    /// Waits for what finished. A worker that has nothing in flight would wait forever: it does not wait.
    fn collect(&mut self) -> Result<(), Failure> {
        self.shared
            .collect(self.worker, &mut self.replies)
            .map_err(|e| Failure::from(io::Error::other(e)))?;
        let now = std::time::Instant::now();
        for &(slot, _) in &self.replies {
            self.stats.change(now, false);
            self.stats
                .latency(now.duration_since(self.sent_at[slot]).as_nanos() as u64);
        }
        Ok(())
    }

    /// Finishes the worker's part: whatever it still has in flight (after an error or a panic) is waited
    /// for, so its buffers outlive the requests that use them, then the pool's thread is told.
    pub fn close(&mut self) {
        while self.in_flight > 0 && self.collect().is_ok() {
            self.in_flight -= self.replies.len();
            self.replies.clear();
        }
        if !std::mem::replace(&mut self.closed, true) {
            self.shared.close();
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close();
    }
}

impl AsyncIo for Client {
    fn take_stats(&mut self) -> Option<StreamStats> {
        Some(self.stats.take())
    }

    fn stream<N, P, C>(
        &mut self,
        ctx: StreamCtx<'_>,
        mut next: N,
        mut prepare: P,
        mut complete: C,
    ) -> Result<(), Failure>
    where
        N: FnMut() -> Next,
        P: FnMut(Request, &mut [u8]),
        C: FnMut(usize, Request),
    {
        self.stopped()?;
        self.free.clear();
        self.free.extend((0..self.depth).rev());
        let mut exhausted = false;
        loop {
            while !exhausted {
                let Some(&slot) = self.free.last() else {
                    break;
                };
                match next() {
                    Next::Request(req) => {
                        self.free.pop();
                        if req.write {
                            // SAFETY: slot `slot` is `stride` bytes into the arena and req.len <= stride.
                            let buf = unsafe {
                                std::slice::from_raw_parts_mut(
                                    ctx.ptr.add(slot * ctx.stride),
                                    req.len,
                                )
                            };
                            prepare(req, buf);
                        }
                        self.ask(&ctx, slot, req);
                    }
                    Next::Wait => break,
                    Next::Done => exhausted = true,
                }
            }
            self.send();
            if self.in_flight == 0 {
                if exhausted {
                    return Ok(());
                }
                continue;
            }
            self.collect()?;
            while let Some((slot, req)) = self.replies.pop_front() {
                self.in_flight -= 1;
                if let Some(counter) = ctx.observer {
                    counter.completed(1);
                }
                complete(slot, req);
                self.free.push(slot);
            }
        }
    }

    fn execute<C>(&mut self, ctx: StreamCtx<'_>, mut complete: C) -> Result<(), Failure>
    where
        C: FnMut(usize, Request),
    {
        self.stopped()?;
        for (slot, &req) in ctx.requests.iter().enumerate() {
            self.ask(&ctx, slot, req);
        }
        self.send();
        while self.in_flight > 0 {
            self.collect()?;
            while let Some((slot, req)) = self.replies.pop_front() {
                self.in_flight -= 1;
                if let Some(counter) = ctx.observer {
                    counter.completed(1);
                }
                complete(slot, req);
            }
        }
        Ok(())
    }
}
