//! Map tiles fetched and decoded on worker threads, kept in a bounded cache.
//!
//! `get` is the whole interface for a frame: it answers from the cache and
//! otherwise queues the tile, newest first, and the frame that finds it
//! there picks it up. Requests nobody repeats age out of the queue. Past its
//! bounds the cache lets go of the tiles least recently asked for, so a tile
//! the view uses every frame stays however early it came.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;

use crate::net::http::{self, Server};

/// A tile: source id, zoom, column and row.
pub type Key = (String, u8, u32, u32);

const WORKERS: usize = 6;
const QUEUE_MAX: usize = 640;
const RETRY_AFTER: Duration = Duration::from_secs(20);

type Decoder<T> = Arc<dyn Fn(&[u8]) -> Option<T> + Send + Sync>;

enum Slot<T> {
    Loading,
    /// The tile and when it was last asked for, as a count of asks.
    Ready(Arc<T>, u64),
    Failed(Instant),
}

struct Inner<T> {
    slots: HashMap<Key, Slot<T>>,
    /// Counts asks, for the least recently used.
    tick: u64,
    /// How many slots are `Ready`.
    ready: usize,
    queue: VecDeque<Key>,
    /// The weight of the tiles held, by `Shared::weigh`.
    bytes: usize,
    /// The pass of the views reading the cache, and the ask it began at.
    pass: u64,
    pass_start: u64,
    /// Tiles asked for from this ask on (the last pass and this one) are
    /// drawn now and stay up to twice the bounds. `u64::MAX` until a view
    /// says which pass it draws.
    keep_from: u64,
}

type PathOf = Arc<dyn Fn(&Key) -> String + Send + Sync>;

struct Shared<T> {
    weigh: fn(&T) -> usize,
    path: PathOf,
    retry: Duration,
    inner: Mutex<Inner<T>>,
    wake: Condvar,
    stop: AtomicBool,
    /// Counts every tile that came and every clear, so what was made from
    /// the tiles knows when it may be out of date.
    generation: AtomicU64,
}

/// A cache of decoded tiles of type `T`.
pub struct TileCache<T: Send + Sync + 'static> {
    shared: Arc<Shared<T>>,
    capacity: usize,
    max_bytes: usize,
    threads: Vec<JoinHandle<()>>,
}

impl<T: Send + Sync + 'static> TileCache<T> {
    /// Fetches through `server` and decodes with `decode`; repaints `ctx`
    /// whenever a tile lands. Trimmed to at most `capacity` tiles and
    /// `max_bytes` of decoded tiles as `weigh` counts them, whatever size the
    /// tiles come in.
    pub fn weighed(
        ctx: &egui::Context,
        server: &Server,
        capacity: usize,
        weigh: fn(&T) -> usize,
        max_bytes: usize,
        decode: impl Fn(&[u8]) -> Option<T> + Send + Sync + 'static,
    ) -> TileCache<T> {
        let mut c = TileCache::build(
            ctx,
            server,
            capacity,
            weigh,
            |k| format!("/api/tiles/{}/{}/{}/{}.png", k.0, k.1, k.2, k.3),
            RETRY_AFTER,
            decode,
        );
        c.max_bytes = max_bytes;
        c
    }

    /// A cache of anything addressed by `(name, z, x, y)` with a decoded byte budget.
    #[allow(clippy::too_many_arguments)]
    pub fn weighed_with_path(
        ctx: &egui::Context,
        server: &Server,
        capacity: usize,
        weigh: fn(&T) -> usize,
        max_bytes: usize,
        path: impl Fn(&Key) -> String + Send + Sync + 'static,
        retry: Duration,
        decode: impl Fn(&[u8]) -> Option<T> + Send + Sync + 'static,
    ) -> TileCache<T> {
        let mut c = TileCache::build(ctx, server, capacity, weigh, path, retry, decode);
        c.max_bytes = max_bytes;
        c
    }

    fn build(
        ctx: &egui::Context,
        server: &Server,
        capacity: usize,
        weigh: fn(&T) -> usize,
        path: impl Fn(&Key) -> String + Send + Sync + 'static,
        retry: Duration,
        decode: impl Fn(&[u8]) -> Option<T> + Send + Sync + 'static,
    ) -> TileCache<T> {
        let shared = Arc::new(Shared {
            weigh,
            path: Arc::new(path),
            retry,
            inner: Mutex::new(Inner {
                slots: HashMap::new(),
                tick: 0,
                ready: 0,
                queue: VecDeque::new(),
                bytes: 0,
                pass: 0,
                pass_start: 0,
                keep_from: u64::MAX,
            }),
            wake: Condvar::new(),
            stop: AtomicBool::new(false),
            generation: AtomicU64::new(0),
        });
        let decode = Arc::new(decode);
        let threads = (0..WORKERS)
            .filter_map(|i| {
                let (sh, srv, ctx, dec) = (shared.clone(), server.clone(), ctx.clone(), decode.clone());
                std::thread::Builder::new()
                    .name(format!("tiles-{i}"))
                    .spawn(move || worker(sh, srv, ctx, dec))
                    .ok()
            })
            .collect();
        TileCache {
            shared,
            capacity,
            max_bytes: usize::MAX,
            threads,
        }
    }

    /// The tile when it is here; queues it when it is not.
    pub fn get(&self, key: &Key) -> Option<Arc<T>> {
        let mut g = self.shared.inner.lock().ok()?;
        g.tick += 1;
        let now = g.tick;
        match g.slots.get_mut(key) {
            Some(Slot::Ready(t, used)) => {
                *used = now;
                return Some(t.clone());
            }
            Some(Slot::Loading) => {
                if let Some(i) = g.queue.iter().position(|k| k == key) {
                    let k = g.queue.remove(i).expect("position is in range");
                    g.queue.push_back(k);
                }
                return None;
            }
            Some(Slot::Failed(at)) if at.elapsed() < self.shared.retry => return None,
            _ => {}
        }
        g.slots.insert(key.clone(), Slot::Loading);
        g.queue.push_back(key.clone());
        while g.queue.len() > QUEUE_MAX {
            if let Some(old) = g.queue.pop_front() {
                g.slots.remove(&old);
            }
        }
        drop(g);
        self.shared.wake.notify_one();
        None
    }

    /// Every tile asked for and not here yet.
    #[cfg(test)]
    pub fn queued(&self) -> Vec<Key> {
        self.shared.inner.lock().map_or(Vec::new(), |g| {
            g.slots
                .iter()
                .filter(|(_, s)| matches!(s, Slot::Loading))
                .map(|(k, _)| k.clone())
                .collect()
        })
    }

    /// The tile when it is here, never queueing it.
    pub fn peek(&self, key: &Key) -> Option<Arc<T>> {
        let mut g = self.shared.inner.lock().ok()?;
        g.tick += 1;
        let now = g.tick;
        match g.slots.get_mut(key) {
            Some(Slot::Ready(t, used)) => {
                *used = now;
                Some(t.clone())
            }
            _ => None,
        }
    }

    /// The tile when it is here, neither queueing it nor counting it as
    /// asked for: looking whether something changed does not keep it.
    pub fn probe(&self, key: &Key) -> Option<Arc<T>> {
        let g = self.shared.inner.lock().ok()?;
        match g.slots.get(key) {
            Some(Slot::Ready(t, _)) => Some(t.clone()),
            _ => None,
        }
    }

    /// How long until a failed tile is retried, if it is still waiting.
    pub fn next_retry(&self, key: &Key) -> Option<Duration> {
        let g = self.shared.inner.lock().ok()?;
        match g.slots.get(key) {
            Some(Slot::Failed(at)) => {
                let elapsed = at.elapsed();
                (elapsed < self.shared.retry).then(|| self.shared.retry - elapsed)
            }
            _ => None,
        }
    }

    /// How many tiles the backend could not give, within the retry time.
    pub fn failures(&self) -> usize {
        let Ok(g) = self.shared.inner.lock() else {
            return 0;
        };
        g.slots
            .values()
            .filter(|s| matches!(s, Slot::Failed(at) if at.elapsed() < self.shared.retry))
            .count()
    }

    /// Says which egui pass the views reading the cache draw now; every view
    /// calls it, the first of a pass moves it on. What the last pass and this
    /// one asked for is then not trimmed away while the bounds allow twice
    /// themselves: two views over more ground than the bounds hold would
    /// otherwise evict each other's tiles every frame, and what was evicted
    /// comes back as a new image the GPU uploads again, which flickers.
    pub fn begin_pass(&self, pass: u64) {
        let Ok(mut g) = self.shared.inner.lock() else { return };
        if g.keep_from == u64::MAX || pass != g.pass {
            // An ask counts on first and is stamped with the new count.
            let next = g.tick.saturating_add(1);
            g.keep_from = if g.keep_from == u64::MAX { next } else { g.pass_start };
            g.pass_start = next;
            g.pass = pass;
        }
    }

    /// Drops every tile, for a changed source.
    pub fn clear(&self) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.slots.clear();
            g.ready = 0;
            g.queue.clear();
            g.bytes = 0;
        }
        self.shared.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Moves on whenever a tile arrives or the cache is cleared. Tiles
    /// trimmed away do not move it: what was made from them stays right.
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Relaxed)
    }

    /// What the tiles held weigh, as `weigh` counts them.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.shared.inner.lock().map_or(0, |g| g.bytes)
    }

    /// How many decoded tiles are held.
    #[cfg(test)]
    pub fn held(&self) -> usize {
        self.shared.inner.lock().map_or(0, |g| g.ready)
    }

    /// Inserts a ready item into the cache for unit tests.
    #[cfg(test)]
    pub fn insert_ready(&self, key: Key, value: T) {
        if let Ok(mut g) = self.shared.inner.lock() {
            g.bytes += (self.shared.weigh)(&value);
            g.tick += 1;
            let now = g.tick;
            if !matches!(
                g.slots.insert(key, Slot::Ready(Arc::new(value), now)),
                Some(Slot::Ready(..))
            ) {
                g.ready += 1;
            }
        }
    }

    /// Evicts expired failure slots, excess failure slots, and least recently asked
    /// for ready tiles past the capacity and the byte budget.
    pub fn trim(&self) {
        let Ok(mut g) = self.shared.inner.lock() else { return };
        let retry = self.shared.retry;
        g.slots
            .retain(|_, s| !matches!(s, Slot::Failed(at) if at.elapsed() >= retry));
        let failed_cap = self.capacity.max(32);
        let failed_count = g.slots.values().filter(|s| matches!(s, Slot::Failed(_))).count();
        if failed_count > failed_cap {
            let mut by_age: Vec<(Instant, Key)> = g
                .slots
                .iter()
                .filter_map(|(k, s)| match s {
                    Slot::Failed(at) => Some((*at, k.clone())),
                    _ => None,
                })
                .collect();
            by_age.sort_unstable_by_key(|(at, _)| *at);
            for (_, key) in by_age.into_iter().take(failed_count - failed_cap) {
                g.slots.remove(&key);
            }
        }
        let over = |g: &Inner<T>, k: usize| {
            g.ready > self.capacity.saturating_mul(k) || (g.bytes > self.max_bytes.saturating_mul(k) && g.ready > 1)
        };
        if over(&g, 1) {
            let keep_from = g.keep_from;
            let mut by_age: Vec<(u64, Key)> = g
                .slots
                .iter()
                .filter_map(|(k, s)| match s {
                    Slot::Ready(_, used) => Some((*used, k.clone())),
                    _ => None,
                })
                .collect();
            by_age.sort_unstable_by_key(|(used, _)| *used);
            for (used, key) in by_age {
                if !over(&g, 1) {
                    break;
                }
                // Oldest first: from here on every tile is drawn now, and goes
                // only past twice the bounds.
                if used >= keep_from && !over(&g, 2) {
                    break;
                }
                if let Some(Slot::Ready(t, _)) = g.slots.remove(&key) {
                    g.bytes = g.bytes.saturating_sub((self.shared.weigh)(&t));
                    g.ready -= 1;
                }
            }
        }
        if g.slots.capacity() > (self.capacity.saturating_mul(4)).max(64)
            && g.slots.len() <= self.capacity.saturating_mul(2)
        {
            g.slots.shrink_to_fit();
        }
    }
}

impl<T: Send + Sync + 'static> Drop for TileCache<T> {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.wake.notify_all();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn worker<T: Send + Sync + 'static>(shared: Arc<Shared<T>>, server: Server, ctx: egui::Context, decode: Decoder<T>) {
    loop {
        let key = {
            let Ok(mut g) = shared.inner.lock() else {
                return;
            };
            loop {
                if shared.stop.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(k) = g.queue.pop_back() {
                    break k;
                }
                g = match shared.wake.wait_timeout(g, Duration::from_millis(250)) {
                    Ok((g, _)) => g,
                    Err(_) => return,
                };
            }
        };
        let path = (shared.path)(&key);
        let tile = http::get_bytes(&server, &path).and_then(|b| decode(&b));
        if let Ok(mut g) = shared.inner.lock() {
            if g.slots.contains_key(&key) {
                match tile {
                    Some(t) => {
                        g.bytes += (shared.weigh)(&t);
                        g.tick += 1;
                        let now = g.tick;
                        if !matches!(
                            g.slots.insert(key, Slot::Ready(Arc::new(t), now)),
                            Some(Slot::Ready(..))
                        ) {
                            g.ready += 1;
                        }
                        shared.generation.fetch_add(1, Ordering::Relaxed);
                    }
                    None => {
                        g.slots.insert(key, Slot::Failed(Instant::now()));
                    }
                }
            }
        }
        ctx.request_repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn a_tile_is_fetched_once_decoded_and_then_served_from_the_cache() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server::local(listener.local_addr().unwrap().port());
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let h2 = hits.clone();
        std::thread::spawn(move || {
            while let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                h2.fetch_add(1, Ordering::SeqCst);
                let body = if head.contains("/api/tiles/sat/3/1/2.png") {
                    "abc"
                } else {
                    ""
                };
                let status = if body.is_empty() { "404 Not Found" } else { "200 OK" };
                let _ = s.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
            }
        });
        let ctx = egui::Context::default();
        let cache: TileCache<usize> = TileCache::weighed(&ctx, &server, 10, |_| 0, usize::MAX, |b| Some(b.len()));
        let key: Key = ("sat".into(), 3, 1, 2);
        assert!(cache.get(&key).is_none(), "the first ask only queues it");
        let deadline = Instant::now() + Duration::from_secs(3);
        let tile = loop {
            if let Some(t) = cache.peek(&key) {
                break t;
            }
            assert!(Instant::now() < deadline, "the tile did not arrive");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(*tile, 3);
        assert_eq!(cache.generation(), 1, "one tile came");
        assert!(cache.get(&key).is_some());
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let missing: Key = ("sat".into(), 9, 9, 9);
        cache.get(&missing);
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            cache.get(&missing).is_none(),
            "a tile the backend does not have stays failed"
        );
        assert_eq!(hits.load(Ordering::SeqCst), 2, "and is not asked for again at once");
    }

    #[test]
    fn a_byte_budget_trims_the_oldest_tiles_whatever_their_count() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server::local(listener.local_addr().unwrap().port());
        std::thread::spawn(move || {
            while let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789");
            }
        });
        let ctx = egui::Context::default();
        let cache: TileCache<Vec<u8>> = TileCache::weighed(&ctx, &server, 100, |t| t.len(), 25, |b| Some(b.to_vec()));
        for x in 0..5 {
            let key: Key = ("sat".into(), 3, x, 0);
            cache.get(&key);
            let deadline = Instant::now() + Duration::from_secs(3);
            while cache.peek(&key).is_none() {
                assert!(Instant::now() < deadline, "tile {x} did not arrive");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(cache.bytes(), 50);
        cache.trim();
        assert_eq!((cache.held(), cache.bytes()), (2, 20));
        assert!(cache.peek(&("sat".into(), 3, 4, 0)).is_some(), "the newest stays");
        assert!(cache.peek(&("sat".into(), 3, 0, 0)).is_none(), "the oldest goes");
        let before = cache.generation();
        cache.clear();
        assert_eq!((cache.held(), cache.bytes()), (0, 0));
        assert!(cache.generation() > before, "a clear is a change too");
    }

    #[test]
    fn what_two_views_draw_now_is_not_trimmed_away_up_to_twice_the_bound() {
        let ctx = egui::Context::default();
        let cache: TileCache<Vec<u8>> = TileCache::weighed(
            &ctx,
            &Server::local(9),
            3,
            |t| t.len(),
            usize::MAX,
            |b| Some(b.to_vec()),
        );
        let key = |x: u32| -> Key { ("sat".into(), 17, x, 0) };
        cache.insert_ready(key(99), vec![0]);
        // Two views draw five tiles in one pass: more than the bound of three.
        cache.begin_pass(10);
        for x in 0..5 {
            cache.insert_ready(key(x), vec![0]);
        }
        cache.trim();
        assert_eq!(cache.held(), 5, "one tile nobody draws went, the five drawn stay");
        assert!(cache.peek(&key(99)).is_none());
        // The next pass draws them again: they stay.
        cache.begin_pass(11);
        for x in 0..5 {
            assert!(cache.peek(&key(x)).is_some());
        }
        cache.trim();
        assert_eq!(cache.held(), 5);
        // Two passes that draw none of them: back to the bound.
        cache.begin_pass(12);
        cache.begin_pass(13);
        cache.trim();
        assert_eq!(cache.held(), 3);
        // Never past twice the bound, whatever is drawn.
        cache.begin_pass(14);
        for x in 10..20 {
            cache.insert_ready(key(x), vec![0]);
        }
        cache.trim();
        assert_eq!(cache.held(), 6);
    }

    #[test]
    fn a_pass_said_twice_by_two_views_moves_nothing() {
        let ctx = egui::Context::default();
        let cache: TileCache<Vec<u8>> = TileCache::weighed(
            &ctx,
            &Server::local(9),
            1,
            |t| t.len(),
            usize::MAX,
            |b| Some(b.to_vec()),
        );
        let key = |x: u32| -> Key { ("sat".into(), 17, x, 0) };
        cache.begin_pass(5);
        cache.insert_ready(key(0), vec![0]);
        cache.begin_pass(6);
        cache.insert_ready(key(1), vec![0]);
        cache.begin_pass(6);
        cache.trim();
        assert_eq!(
            cache.held(),
            2,
            "the main view's tile of the last pass and the small window's of this one"
        );
    }

    #[test]
    fn a_tile_in_use_stays_however_early_it_came() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Server::local(listener.local_addr().unwrap().port());
        std::thread::spawn(move || {
            while let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf);
                let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789");
            }
        });
        let ctx = egui::Context::default();
        let cache: TileCache<Vec<u8>> =
            TileCache::weighed(&ctx, &server, 3, |t| t.len(), usize::MAX, |b| Some(b.to_vec()));
        let key = |x: u32| -> Key { ("dem".into(), 18, x, 0) };
        let fetch = |k: &Key| {
            cache.get(k);
            let deadline = Instant::now() + Duration::from_secs(3);
            while cache.peek(k).is_none() {
                assert!(Instant::now() < deadline, "{k:?} did not arrive");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        fetch(&key(0));
        for x in 1..8 {
            fetch(&key(x));
            assert!(
                cache.get(&key(0)).is_some(),
                "the tile the view keeps using, after {x} others"
            );
            cache.trim();
            assert!(cache.held() <= 3);
        }
        assert!(cache.peek(&key(1)).is_none(), "one nobody asked for again went");
        let generation = cache.generation();
        for _ in 0..20 {
            assert!(cache.get(&key(0)).is_some());
            cache.trim();
        }
        assert_eq!(
            cache.generation(),
            generation,
            "nothing is fetched again while it is used"
        );
    }
}
