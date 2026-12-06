//! What the indexer's throttling buys: a competing CPU-bound task's
//! throughput while a 100,000-file walk runs, with and without the walker's
//! low priority (nice 19, idle I/O class) and its small pauses.
//!
//! Method: the test pins itself to one CPU, so the walker and the competitor
//! must share it (on a machine with many CPUs the two would never meet). A
//! "competitor" thread counts iterations of a fixed loop at normal priority.
//! Its rate alone is the baseline; then the same tree is walked in four ways
//! while it keeps counting, and each walk reports how much of the baseline
//! rate the competitor kept, how long the walk took and how much CPU it used:
//!
//! * `unthrottled`: normal priority, no pauses
//! * `pauses only`: normal priority, `Throttle::gentle()`
//! * `priority only`: `priority::lower_current_thread()`, no pauses
//! * `production`: both, exactly what the indexer thread does
//!
//! Ignored by default; run it with `scripts/bench-agent.sh` (release build,
//! Linux). The walk here has no inotify watches (the agent adds those), so it
//! shows the walker's own cost.

#![cfg(target_os = "linux")]

use keepnet_agent::index::priority;
use keepnet_agent::index::scope::{Scope, ScopeSpec};
use keepnet_agent::index::walk::{Packer, Progress, Sink, Throttle, Walk};
use keepnet_agent::paths::Flavor;
use keepnet_proto::agent::index::{IndexChange, IndexSettings};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

const DIRS: usize = 1000;
const FILES_PER_DIR: usize = 100;

struct Discard;
impl Sink for Discard {
    fn submit(&mut self, _: Vec<IndexChange>) -> bool {
        true
    }
}

/// Pins the calling thread (and every thread it spawns later) to one CPU.
fn pin_to_one_cpu() -> usize {
    // SAFETY: plain syscalls on a zero-initialized cpu_set_t.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        assert_eq!(
            libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set),
            0
        );
        // The last allowed CPU: the lowest ones tend to take the interrupts.
        let cpu = (0..libc::CPU_SETSIZE as usize)
            .rev()
            .find(|c| libc::CPU_ISSET(*c, &set))
            .expect("an allowed CPU");
        let mut one: libc::cpu_set_t = std::mem::zeroed();
        libc::CPU_SET(cpu, &mut one);
        assert_eq!(
            libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &one),
            0
        );
        cpu
    }
}

fn thread_cpu_secs() -> f64 {
    // SAFETY: reads the calling thread's CPU clock into a local struct.
    unsafe {
        let mut ts: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts);
        ts.tv_sec as f64 + ts.tv_nsec as f64 / 1e9
    }
}

fn build_tree(root: &std::path::Path) {
    for d in 0..DIRS {
        let dir = root.join(format!("d{d:04}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..FILES_PER_DIR {
            std::fs::write(dir.join(format!("file-{f:03}.dat")), b"x").unwrap();
        }
    }
}

#[derive(Clone, Copy)]
struct Variant {
    name: &'static str,
    pauses: bool,
    low_priority: bool,
}

const VARIANTS: [Variant; 4] = [
    Variant {
        name: "unthrottled",
        pauses: false,
        low_priority: false,
    },
    Variant {
        name: "pauses only",
        pauses: true,
        low_priority: false,
    },
    Variant {
        name: "priority only",
        pauses: false,
        low_priority: true,
    },
    Variant {
        name: "production (priority + pauses)",
        pauses: true,
        low_priority: true,
    },
];

struct Walked {
    wall: f64,
    cpu: f64,
    /// Competitor iterations per second during the walk.
    rate: f64,
}

/// Walks `root` on a fresh thread while `counter` keeps counting.
fn walk_once(root: &std::path::Path, v: Variant, counter: &Arc<AtomicU64>) -> Walked {
    let root = root.to_str().unwrap().to_string();
    let c0 = counter.load(Ordering::Relaxed);
    let started = Instant::now();
    let cpu = std::thread::spawn(move || {
        if v.low_priority {
            priority::lower_current_thread();
        }
        let settings = IndexSettings {
            ignore: vec![],
            network_mounts: vec![],
        };
        let roots = vec![root];
        let scope = Scope::build(ScopeSpec {
            flavor: Flavor::Unix,
            configured_roots: &roots,
            mounts: vec![],
            settings: &settings,
            home: None,
        });
        let progress = Progress::default();
        let (never, touch) = (|| false, || {});
        let mut walk = Walk {
            scope: &scope,
            watch: None,
            sweep: 0,
            cancelled: &never,
            progress: &progress,
            touch: &touch,
            throttle: if v.pauses {
                Throttle::gentle()
            } else {
                Throttle::none()
            },
        };
        let mut out = Packer::new(Discard);
        let t = thread_cpu_secs();
        walk.full(&mut out).unwrap();
        assert!(progress.entries.load(Ordering::Relaxed) as usize >= DIRS * FILES_PER_DIR);
        thread_cpu_secs() - t
    })
    .join()
    .unwrap();
    let wall = started.elapsed().as_secs_f64();
    let c1 = counter.load(Ordering::Relaxed);
    Walked {
        wall,
        cpu,
        rate: (c1 - c0) as f64 / wall,
    }
}

/// Spins at normal priority, counting batches of work.
fn spawn_competitor(stop: Arc<AtomicBool>, counter: Arc<AtomicU64>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut x = 1u64;
        while !stop.load(Ordering::Relaxed) {
            for _ in 0..10_000 {
                x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
            }
            counter.fetch_add(1, Ordering::Relaxed);
        }
    })
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

#[test]
#[ignore = "benchmark: run scripts/bench-agent.sh (release build, Linux)"]
fn the_throttle_leaves_a_competing_task_its_cpu() {
    let trials: usize = std::env::var("KEEPNET_BENCH_TRIALS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3);
    let dir = tempfile::tempdir().unwrap();
    build_tree(dir.path());
    // A first walk warms the page cache so no variant pays for the disk.
    let cpu = pin_to_one_cpu();

    let stop = Arc::new(AtomicBool::new(false));
    let counter = Arc::new(AtomicU64::new(0));
    let competitor = spawn_competitor(stop.clone(), counter.clone());
    std::thread::sleep(Duration::from_millis(200));
    walk_once(dir.path(), VARIANTS[0], &counter);

    let mut baselines = Vec::new();
    let mut results: Vec<(Vec<f64>, Vec<f64>, Vec<f64>)> =
        VARIANTS.iter().map(|_| Default::default()).collect();
    for _ in 0..trials {
        let c0 = counter.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_secs(2));
        let base = (counter.load(Ordering::Relaxed) - c0) as f64 / 2.0;
        baselines.push(base);
        for (i, v) in VARIANTS.iter().enumerate() {
            let w = walk_once(dir.path(), *v, &counter);
            results[i].0.push(w.rate / base * 100.0);
            results[i].1.push(w.wall);
            results[i].2.push(w.cpu);
        }
    }
    stop.store(true, Ordering::Relaxed);
    competitor.join().unwrap();

    let entries = (DIRS * FILES_PER_DIR + DIRS) as f64;
    println!(
        "\n## perf_throttle: walking {entries:.0} entries while a CPU-bound task shares CPU {cpu}\n"
    );
    println!(
        "competitor alone: {:.0} batches/s (median of {trials})\n",
        median(&mut baselines)
    );
    println!("| walker | competitor kept | walk wall time | walk CPU time | walk CPU share |");
    println!("|---|---:|---:|---:|---:|");
    for (v, (kept, wall, cpu)) in VARIANTS.iter().zip(results.iter_mut()) {
        let (k, w, c) = (median(kept), median(wall), median(cpu));
        println!(
            "| {} | {k:.0}% | {w:.2} s | {c:.2} s | {:.0}% |",
            v.name,
            c / w * 100.0
        );
    }
    // The production setting must leave the competitor nearly all of the CPU.
    let prod = median(&mut results[3].0);
    assert!(
        prod > 80.0,
        "the competitor kept only {prod:.0}% of its CPU"
    );
}
