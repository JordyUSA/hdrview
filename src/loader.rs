//! Background decoding with a memory-budgeted LRU cache and neighbour prefetch.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use crate::decode::{self, DecodeTarget, HdrImage};

/// A RAW's embedded preview (shown while it develops), screen-size (fast first paint) or full
/// resolution (zoomed in).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Level {
    Preview,
    Fit,
    Full,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key {
    pub index: usize,
    pub level: Level,
}

struct Entry {
    /// Unique per decode: the presenter's texture key.
    id: u64,
    image: Arc<HdrImage>,
    last_used: u64,
    /// Decoded for settings since changed: still shown until its new decode arrives.
    stale: bool,
}

struct Done {
    key: Key,
    epoch: u64,
    result: Result<HdrImage, String>,
}

struct Job {
    key: Key,
    path: PathBuf,
    target: DecodeTarget,
    epoch: u64,
    /// The photo on screen's: keep a RAW's unpacked data.
    keep: bool,
}

/// Work shared with the decode threads.
#[derive(Default)]
struct Shared {
    /// Waiting jobs, most important first (rebuilt by every `want`).
    queue: VecDeque<Job>,
    /// Keys being decoded right now.
    running: HashSet<Key>,
}

/// Decodes at once: each can briefly hold several times its image in buffers, and decoders
/// parallelise internally anyway, so more would only raise the peak memory.
const DECODE_THREADS: usize = 2;

pub struct Loader {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    rx: Receiver<Done>,
    cache: HashMap<Key, Entry>,
    errors: HashMap<usize, String>,
    /// Images whose preview couldn't be had (not a RAW, or none embedded): not asked again.
    no_preview: HashSet<usize>,
    /// Keys the view wants now (never evicted).
    wanted: HashSet<Key>,
    /// Bumped to drop every result still in flight (a new folder or screen size).
    epoch: Arc<AtomicU64>,
    budget: usize,
    tick: u64,
    next_id: u64,
}

impl Loader {
    pub fn new(ctx: egui::Context, budget: usize) -> Loader {
        let shared: Arc<(Mutex<Shared>, Condvar)> = Arc::default();
        let (tx, rx) = channel();
        for i in 0..DECODE_THREADS {
            let (shared, tx, ctx) = (shared.clone(), tx.clone(), ctx.clone());
            let spawned = std::thread::Builder::new().name(format!("decode-{i}")).spawn(move || worker(&shared, &tx, &ctx));
            if let Err(e) = spawned {
                log::error!("decode thread: {e}");
            }
        }
        Loader {
            shared,
            rx,
            cache: HashMap::new(),
            errors: HashMap::new(),
            no_preview: HashSet::new(),
            wanted: HashSet::new(),
            epoch: Arc::default(),
            budget,
            tick: 0,
            next_id: 1,
        }
    }

    /// How much the cache may hold, bytes (what is over goes at the next [`Loader::poll`]).
    pub fn set_budget(&mut self, budget: usize) {
        self.budget = budget;
    }

    /// Decode results that arrived since the last call.
    pub fn poll(&mut self) {
        let epoch = self.epoch.load(Ordering::Acquire);
        while let Ok(done) = self.rx.try_recv() {
            if done.epoch != epoch {
                continue;
            }
            match done.result {
                Ok(image) => {
                    self.tick += 1;
                    self.next_id += 1;
                    self.cache.insert(done.key, Entry { id: self.next_id, image: Arc::new(image), last_used: self.tick, stale: false });
                    self.errors.remove(&done.key.index);
                }
                Err(e) if done.key.level == Level::Preview => {
                    log::debug!("preview {}: {e}", done.key.index);
                    self.no_preview.insert(done.key.index);
                }
                Err(e) => {
                    log::warn!("image {}: {e}", done.key.index);
                    self.errors.insert(done.key.index, e);
                }
            }
        }
        self.evict();
    }

    /// Declare what the view needs now, most important first: the queue becomes exactly the
    /// wanted images that aren't cached or being decoded (anything else queued is dropped).
    pub fn want(&mut self, keys: &[(Key, PathBuf)], target: impl Fn(Level) -> DecodeTarget) {
        self.wanted = keys.iter().map(|(k, _)| *k).collect();
        let epoch = self.epoch.load(Ordering::Acquire);
        let (lock, cv) = &*self.shared;
        let mut sh = lock.lock().unwrap_or_else(PoisonError::into_inner);
        sh.queue.clear();
        for (key, path) in keys {
            if self.cache.get(key).is_some_and(|e| !e.stale) || sh.running.contains(key) || self.errors.contains_key(&key.index)
                || (key.level == Level::Preview && self.no_preview.contains(&key.index))
            {
                continue;
            }
            let keep = keys.first().is_some_and(|(first, _)| first.index == key.index);
            sh.queue.push_back(Job { key: *key, path: path.clone(), target: target(key.level), epoch, keep });
        }
        if !sh.queue.is_empty() {
            cv.notify_all();
        }
    }

    /// The decoded image for `key` (and its texture id), marking it recently used.
    pub fn get(&mut self, key: Key) -> Option<(u64, Arc<HdrImage>)> {
        self.tick += 1;
        let tick = self.tick;
        self.cache.get_mut(&key).map(|e| {
            e.last_used = tick;
            (e.id, e.image.clone())
        })
    }

    /// Whether `key` is cached (up to date or not).
    pub fn has(&self, key: Key) -> bool {
        self.cache.contains_key(&key)
    }

    /// Whether `key`'s cached image is waiting to be replaced (see [`Loader::refresh`]).
    pub fn is_stale(&self, key: Key) -> bool {
        self.cache.get(&key).is_some_and(|e| e.stale)
    }

    pub fn error(&self, index: usize) -> Option<&str> {
        self.errors.get(&index).map(String::as_str)
    }

    /// Drop cached images matching `pred` and every result in flight.
    pub fn invalidate(&mut self, pred: impl Fn(Key, &HdrImage) -> bool) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.cache.retain(|k, e| !pred(*k, &e.image));
        let mut sh = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
        sh.queue.clear();
        // (running decodes finish; their results carry the old epoch and are dropped)
        sh.running.clear();
    }

    /// Decode images matching `pred` again, keeping the cached ones on screen meanwhile (a
    /// setting they were decoded for changed); results in flight are dropped.
    pub fn refresh(&mut self, pred: impl Fn(Key, &HdrImage) -> bool) {
        self.errors.clear(); // (they may decode with the new setting)
        self.epoch.fetch_add(1, Ordering::AcqRel);
        for (k, e) in &mut self.cache {
            e.stale |= pred(*k, &e.image);
        }
        let mut sh = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
        sh.queue.clear();
        sh.running.clear();
    }

    /// Forget every cached image but `index`'s (images in flight still arrive).
    pub fn keep_only(&mut self, index: usize) {
        self.cache.retain(|k, _| k.index == index);
    }

    /// Forget everything (a new list of files).
    pub fn clear(&mut self) {
        self.invalidate(|_, _| true);
        self.errors.clear();
        self.no_preview.clear();
        decode::forget_kept();
    }

    /// Full-resolution images go as soon as they aren't wanted, previews once their image has
    /// developed; then least recently used
    /// images that aren't wanted until the cache fits its budget.
    fn evict(&mut self) {
        let wanted = &self.wanted;
        let developed: HashSet<usize> = self.cache.iter().filter(|(k, e)| k.level == Level::Fit && !e.stale).map(|(k, _)| k.index).collect();
        self.cache.retain(|k, _| match k.level {
            Level::Fit => true,
            Level::Full => wanted.contains(k),
            Level::Preview => !developed.contains(&k.index),
        });
        let mut total: usize = self.cache.values().map(|e| e.image.bytes()).sum();
        while total > self.budget {
            let victim = self.cache.iter().filter(|(k, _)| !wanted.contains(k)).min_by_key(|(_, e)| e.last_used).map(|(k, _)| *k);
            let Some(k) = victim else { break };
            if let Some(e) = self.cache.remove(&k) {
                total -= e.image.bytes();
            }
        }
    }
}

/// A decode thread: the most important waiting job, one at a time.
fn worker(shared: &(Mutex<Shared>, Condvar), tx: &Sender<Done>, ctx: &egui::Context) {
    let (lock, cv) = shared;
    loop {
        let job = {
            let mut sh = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(job) = sh.queue.pop_front() {
                    sh.running.insert(job.key);
                    break job;
                }
                sh = cv.wait(sh).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let result = match job.key.level {
            Level::Preview => decode::decode_preview_file(&job.path, &job.target),
            _ => decode::decode_file_keeping(&job.path, &job.target, job.keep),
        };
        if let Ok(img) = &result {
            log::debug!("decoded {} ({:?}) {}x{} in {:.0} ms", job.path.display(), job.key.level, img.width, img.height, img.decode_ms);
        }
        // the decode's scratch buffers are freed; hand the memory back to the system
        trim_heap();
        lock.lock().unwrap_or_else(PoisonError::into_inner).running.remove(&job.key);
        if tx.send(Done { key: job.key, epoch: job.epoch, result }).is_err() {
            return; // the window is gone
        }
        ctx.request_repaint();
    }
}

/// Return freed heap pages to the OS (glibc keeps them otherwise, so the process looks as
/// large as its biggest decode ever was).
pub fn trim_heap() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: malloc_trim only walks the allocator's own free lists; it is thread-safe.
    unsafe {
        libc::malloc_trim(0);
    }
}
