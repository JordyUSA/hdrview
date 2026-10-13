//! Background decoding with a memory-budgeted LRU cache and neighbour prefetch.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};

use crate::decode::{self, DecodeTarget, HdrImage};

/// Screen-size (fast first paint) or full resolution (zoomed in).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Level {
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
}

struct Done {
    key: Key,
    epoch: u64,
    result: Option<Result<HdrImage, String>>,
}

pub struct Loader {
    ctx: egui::Context,
    pool: rayon::ThreadPool,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    cache: HashMap<Key, Entry>,
    errors: HashMap<usize, String>,
    pending: HashSet<Key>,
    /// Keys still worth decoding; a queued job whose key left this set is skipped.
    wanted: Arc<Mutex<HashSet<Key>>>,
    /// Bumped to drop every result still in flight (new folder, new headroom).
    epoch: Arc<AtomicU64>,
    budget: usize,
    tick: u64,
    next_id: u64,
}

impl Loader {
    pub fn new(ctx: egui::Context, budget: usize) -> Loader {
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("decode-{i}"))
            .build()
            .expect("failed to start the decode threads");
        let (tx, rx) = channel();
        Loader {
            ctx,
            pool,
            tx,
            rx,
            cache: HashMap::new(),
            errors: HashMap::new(),
            pending: HashSet::new(),
            wanted: Arc::default(),
            epoch: Arc::default(),
            budget,
            tick: 0,
            next_id: 1,
        }
    }

    /// Decode results that arrived since the last call.
    pub fn poll(&mut self) {
        let epoch = self.epoch.load(Ordering::Acquire);
        while let Ok(done) = self.rx.try_recv() {
            if done.epoch != epoch {
                continue;
            }
            self.pending.remove(&done.key);
            match done.result {
                Some(Ok(image)) => {
                    self.tick += 1;
                    self.next_id += 1;
                    self.cache.insert(done.key, Entry { id: self.next_id, image: Arc::new(image), last_used: self.tick });
                    self.errors.remove(&done.key.index);
                }
                Some(Err(e)) => {
                    log::warn!("image {}: {e}", done.key.index);
                    self.errors.insert(done.key.index, e);
                }
                None => {} // skipped: no longer wanted
            }
        }
        self.evict();
    }

    /// Declare what the view needs now, most important first, and start what isn't there.
    pub fn want(&mut self, keys: &[(Key, PathBuf)], target: impl Fn(Level) -> DecodeTarget) {
        {
            let mut w = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
            w.clear();
            w.extend(keys.iter().map(|(k, _)| *k));
        }
        // anything queued but no longer wanted is skipped by its job; forget it here so a later
        // want() can queue it again
        let wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.pending.retain(|k| wanted.contains(k));
        for (key, path) in keys {
            if self.cache.contains_key(key) || self.pending.contains(key) || self.errors.contains_key(&key.index) {
                continue;
            }
            self.pending.insert(*key);
            let (key, path, target) = (*key, path.clone(), target(key.level));
            let (tx, ctx, wanted, epoch_now, epoch) = (self.tx.clone(), self.ctx.clone(), self.wanted.clone(), self.epoch.load(Ordering::Acquire), self.epoch.clone());
            self.pool.spawn_fifo(move || {
                let live = epoch.load(Ordering::Acquire) == epoch_now && wanted.lock().unwrap_or_else(PoisonError::into_inner).contains(&key);
                let result = live.then(|| decode::decode_file(&path, &target));
                if let Some(Ok(img)) = &result {
                    log::debug!("decoded {} ({:?}) {}x{} in {:.0} ms", path.display(), key.level, img.width, img.height, img.decode_ms);
                }
                let _ = tx.send(Done { key, epoch: epoch_now, result });
                ctx.request_repaint();
            });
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

    pub fn error(&self, index: usize) -> Option<&str> {
        self.errors.get(&index).map(String::as_str)
    }

    /// Drop cached images matching `pred` and every result in flight.
    pub fn invalidate(&mut self, pred: impl Fn(Key, &HdrImage) -> bool) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.cache.retain(|k, e| !pred(*k, &e.image));
        self.pending.clear();
    }

    /// Forget everything (a new list of files).
    pub fn clear(&mut self) {
        self.invalidate(|_, _| true);
        self.errors.clear();
    }

    /// Evict least recently used images that aren't wanted until the cache fits its budget.
    fn evict(&mut self) {
        let wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner).clone();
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
