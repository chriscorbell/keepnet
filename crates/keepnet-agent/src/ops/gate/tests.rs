use super::hang::Hang;
use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

fn gate(mounts: &[&str], quick: usize, long: usize, global: usize) -> Gate {
    Gate::new(
        Mounts::fixed(Flavor::Unix, mounts),
        Limits {
            quick,
            long,
            optional: 1,
            global,
        },
    )
}

/// Waits until `key` has `n` free slots in `class` (the blocking thread
/// gives its slot back a moment after its work returns).
async fn until_free(gate: &Gate, key: &MountKey, class: Class, n: usize) {
    let waited = tokio::time::timeout(Duration::from_secs(5), async {
        while gate.free(key, class) != n {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "slots never came back");
}

fn scope(gate: &Gate, class: Class, wires: &[&str]) -> Scope {
    Scope::paths_on(gate, class, wires)
}

fn key(s: &str) -> MountKey {
    MountKey::named(s)
}

#[test]
fn a_path_is_keyed_by_its_longest_mount_point() {
    let mounts = Mounts::fixed(
        Flavor::Unix,
        &["/", "/mnt/a", "/mnt/a/sub", "/mnt/b", "/mnt/with space"],
    );
    for (wire, want) in [
        ("/mnt/a/x/y", "/mnt/a"),
        ("/mnt/a", "/mnt/a"),
        ("/mnt/a/sub/f", "/mnt/a/sub"),
        ("/mnt/a/subway", "/mnt/a"),
        // A name that only starts like a mount point is not inside it.
        ("/mnt/ab/x", "/"),
        ("/mnt/b/", "/mnt/b"),
        ("//mnt//b///x", "/mnt/b"),
        ("/mnt/with space/f", "/mnt/with space"),
        ("/home/me", "/"),
        ("/", "/"),
        // Not a wire path the agent would serve: its own key.
        ("relative", "other"),
        ("/mnt/a/../b", "other"),
    ] {
        assert_eq!(mounts.key(wire), key(want), "{wire}");
    }
}

#[test]
fn without_a_mount_table_everything_shares_the_root_key() {
    let mounts = Mounts::fixed(Flavor::Unix, &[]);
    assert_eq!(mounts.key("/a/b"), key("/"));
}

#[test]
fn windows_paths_are_keyed_by_drive_or_share() {
    let mounts = Mounts::fixed(Flavor::Windows, &[]);
    for (wire, want) in [
        ("/C:/Users/me/a.txt", "/C:"),
        ("/c:/users", "/C:"),
        ("/C:", "/C:"),
        ("/D:/x", "/D:"),
        ("/UNC/server/share/dir/f", "/UNC/server/share"),
        ("/UNC/server/share", "/UNC/server/share"),
        ("/UNC/server", "other"),
        ("/", "other"),
        ("/etc/x", "other"),
    ] {
        assert_eq!(mounts.key(wire), key(want), "{wire}");
    }
}

#[test]
fn the_mount_table_of_the_kernel_is_parsed() {
    let text = "sysfs /sys sysfs rw,nosuid 0 0\n\
                /dev/sda1 / ext4 rw 0 0\n\
                srv:/export /mnt/media\\040share nfs4 rw 0 0\n\
                tmpfs /run/user/1000 tmpfs rw 0 0\n\
                \n\
                /dev/sdb1 /mnt/tab\\011x ext4 rw 0 0\n\
                weird /mnt/back\\134slash ext4 rw 0 0\n";
    assert_eq!(
        parse_proc_mounts(text),
        [
            "/sys",
            "/",
            "/mnt/media share",
            "/run/user/1000",
            "/mnt/tab\tx",
            "/mnt/back\\slash"
        ]
    );
    assert_eq!(unescape_mount("/plain"), "/plain");
    // A truncated or non-octal escape is left alone.
    assert_eq!(unescape_mount("/a\\04"), "/a\\04");
    assert_eq!(unescape_mount("/a\\zzz"), "/a\\zzz");
}

#[cfg(target_os = "linux")]
#[test]
fn this_machines_mount_table_has_a_root() {
    assert!(system_mounts().iter().any(|m| m == "/"));
}

/// Waits (in a plain test) until `cond` holds.
fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !cond() {
        assert!(Instant::now() < deadline, "never happened: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn the_mount_list_is_read_again_only_after_its_time() {
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let mounts = Mounts::new(Flavor::Unix, Duration::from_millis(80), move || {
        counted.fetch_add(1, Ordering::SeqCst);
        vec!["/mnt/a".to_string()]
    });
    for _ in 0..5 {
        assert_eq!(mounts.key("/mnt/a/x"), key("/mnt/a"));
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    std::thread::sleep(Duration::from_millis(120));
    // The lookup that finds the list old answers from it and starts the read
    // again in the background.
    assert_eq!(mounts.key("/mnt/a/x"), key("/mnt/a"));
    wait_until("the second read", || reads.load(Ordering::SeqCst) == 2);
}

#[test]
fn a_mount_list_read_that_hangs_never_holds_a_lookup_up() {
    let reads = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(AtomicBool::new(false));
    let (counted, released) = (Arc::clone(&reads), Arc::clone(&release));
    let mounts = Arc::new(Mounts::new(
        Flavor::Unix,
        Duration::from_millis(20),
        move || {
            let n = counted.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                return vec!["/mnt/a".to_string()];
            }
            // The kernel is busy unmounting something: this read waits.
            while !released.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            vec!["/mnt/a".to_string(), "/mnt/b".to_string()]
        },
    ));
    assert_eq!(mounts.key("/mnt/a/x"), key("/mnt/a"));
    std::thread::sleep(Duration::from_millis(40));
    // Many lookups, from several threads, all answer at once from the old
    // list while one background read hangs; none starts another read.
    let started = Instant::now();
    let askers: Vec<_> = (0..4)
        .map(|_| {
            let mounts = Arc::clone(&mounts);
            std::thread::spawn(move || {
                for _ in 0..50 {
                    assert_eq!(mounts.key("/mnt/a/x"), key("/mnt/a"));
                    assert_eq!(mounts.key("/mnt/b/x"), key("/"));
                }
            })
        })
        .collect();
    for asker in askers {
        asker.join().unwrap();
    }
    assert!(started.elapsed() < Duration::from_secs(2), "lookups waited");
    wait_until("the hung read to start", || {
        reads.load(Ordering::SeqCst) == 2
    });
    assert_eq!(reads.load(Ordering::SeqCst), 2, "one read at a time");
    // When it finishes, the new list is used.
    release.store(true, Ordering::SeqCst);
    wait_until("the new list", || mounts.key("/mnt/b/x") == key("/mnt/b"));
}

#[test]
fn a_refused_call_asks_for_the_mount_list_early() {
    let reads = Arc::new(AtomicUsize::new(0));
    let table = Arc::new(Mutex::new(vec!["/".to_string()]));
    let (counted, current) = (Arc::clone(&reads), Arc::clone(&table));
    // A list that is never old by the clock.
    let mounts = Mounts::new(Flavor::Unix, Duration::from_secs(3600), move || {
        counted.fetch_add(1, Ordering::SeqCst);
        current.lock().unwrap().clone()
    });
    let gate = Gate::new(
        mounts,
        Limits {
            quick: 0,
            long: 1,
            optional: 1,
            global: 10,
        },
    );
    assert_eq!(gate.key("/mnt/new/f"), key("/"));
    // A mount appears; until somebody notices, its files are charged to the
    // root, whose slots happen to be full (none at all here).
    table.lock().unwrap().push("/mnt/new".to_string());
    assert_eq!(gate.key("/mnt/new/f"), key("/"));
    let s = Scope::paths_on(&gate, Class::Quick, &["/mnt/new/f"]);
    assert!(gate.spawn(&s, || ()).is_err());
    // The refusal is the hint: the list is read again, soon.
    std::thread::sleep(MOUNTS_EARLY_REFRESH + Duration::from_millis(50));
    gate.key("/mnt/new/f");
    wait_until("the early read", || reads.load(Ordering::SeqCst) == 2);
    assert_eq!(gate.key("/mnt/new/f"), key("/mnt/new"));
}

#[tokio::test]
async fn stuck_work_holds_at_most_its_slots_and_the_next_call_fails_fast() {
    let gate = gate(&["/", "/mnt/a", "/mnt/b"], 2, 1, 50);
    let hang = Hang::new();
    let quick_a = scope(&gate, Class::Quick, &["/mnt/a/f"]);
    let stuck: Vec<_> = (0..2)
        .map(|_| gate.spawn(&quick_a, hang.work()).unwrap())
        .collect();
    hang.started(2).await;
    assert_eq!(gate.free(&key("/mnt/a"), Class::Quick), 0);

    // Every further call on the mount fails at once, whatever its path.
    for wire in ["/mnt/a/f", "/mnt/a/other/dir"] {
        let started = Instant::now();
        let scope = scope(&gate, Class::Quick, &[wire]);
        let err = gate.run(&scope, "test", || 1).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout);
        assert!(err.message.contains("/mnt/a"), "{}", err.message);
        assert!(started.elapsed() < Duration::from_secs(1), "it waited");
    }

    // Another mount and the root are unaffected.
    for wire in ["/mnt/b/f", "/home/me"] {
        let scope = scope(&gate, Class::Quick, &[wire]);
        assert_eq!(gate.run(&scope, "test", || 7).await.unwrap(), 7);
    }
    // Long work on the stuck mount has a pool of its own...
    let long_a = scope(&gate, Class::Long, &["/mnt/a/f"]);
    assert_eq!(gate.run(&long_a, "test", || 8).await.unwrap(), 8);
    // ...which stuck long work fills in the same way.
    let long_stuck = gate.spawn(&long_a, hang.work()).unwrap();
    hang.started(3).await;
    assert_eq!(
        gate.run(&long_a, "test", || 8).await.unwrap_err().code,
        ErrorCode::Timeout
    );
    // And quick work on the mount is still the same: full.
    assert_eq!(
        gate.run(&quick_a, "test", || 1).await.unwrap_err().code,
        ErrorCode::Timeout
    );

    // When the stuck threads return, the slots come back.
    hang.release_all().await;
    for handle in stuck {
        handle.await.unwrap();
    }
    long_stuck.await.unwrap();
    until_free(&gate, &key("/mnt/a"), Class::Quick, 2).await;
    until_free(&gate, &key("/mnt/a"), Class::Long, 1).await;
    assert_eq!(gate.run(&quick_a, "test", || 3).await.unwrap(), 3);
    assert_eq!(gate.free_global(), 50);
}

#[tokio::test]
async fn a_caller_that_gives_up_leaves_its_slot_taken_until_the_thread_returns() {
    let gate = Arc::new(gate(&["/"], 1, 1, 10));
    let hang = Hang::new();
    let scope = scope(&gate, Class::Quick, &["/x"]);
    let waiting = {
        let (gate, scope, work) = (Arc::clone(&gate), scope.clone(), hang.work());
        tokio::spawn(async move { gate.run(&scope, "test", work).await })
    };
    hang.started(1).await;
    // The request is cancelled (the task is aborted): the thread is still stuck.
    waiting.abort();
    let _ = waiting.await;
    assert_eq!(gate.free(&key("/"), Class::Quick), 0);
    assert_eq!(
        gate.run(&scope, "test", || 1).await.unwrap_err().code,
        ErrorCode::Timeout
    );
    hang.release_all().await;
    until_free(&gate, &key("/"), Class::Quick, 1).await;
}

#[tokio::test]
async fn work_on_two_mounts_holds_a_slot_on_each_and_fails_without_keeping_any() {
    let gate = gate(&["/", "/mnt/a", "/mnt/b"], 1, 1, 10);
    let hang = Hang::new();
    let both = scope(&gate, Class::Long, &["/mnt/a/src", "/mnt/b/dst"]);
    let first = gate.spawn(&both, hang.work()).unwrap();
    hang.started(1).await;
    assert_eq!(gate.free(&key("/mnt/a"), Class::Long), 0);
    assert_eq!(gate.free(&key("/mnt/b"), Class::Long), 0);
    // Two paths on one mount take one slot.
    let same = scope(&gate, Class::Long, &["/home/a", "/home/b"]);
    assert_eq!(same.keys().len(), 1);

    // A copy from the free root onto the stuck mount fails and gives back the
    // slot it took on the root.
    let from_root = scope(&gate, Class::Long, &["/home/f", "/mnt/b/dst"]);
    let err = gate.run(&from_root, "test", || 1).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Timeout);
    assert!(err.message.contains("/mnt/b"), "{}", err.message);
    assert_eq!(gate.free(&key("/"), Class::Long), 1);
    assert_eq!(gate.free_global(), 9);

    hang.release_all().await;
    first.await.unwrap();
    until_free(&gate, &key("/mnt/a"), Class::Long, 1).await;
    until_free(&gate, &key("/mnt/b"), Class::Long, 1).await;
}

#[tokio::test]
async fn the_ceiling_holds_when_many_mounts_hang() {
    let gate = gate(&["/", "/mnt/a", "/mnt/b", "/mnt/c"], 4, 4, 2);
    let hang = Hang::new();
    let held: Vec<_> = ["/mnt/a/f", "/mnt/b/f"]
        .into_iter()
        .map(|w| {
            let s = scope(&gate, Class::Quick, &[w]);
            gate.spawn(&s, hang.work()).unwrap()
        })
        .collect();
    hang.started(2).await;
    let third = scope(&gate, Class::Quick, &["/mnt/c/f"]);
    let err = gate.run(&third, "test", || 1).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Timeout);
    assert!(err.message.contains("this machine"), "{}", err.message);
    // The key it was refused on keeps all of its own slots.
    assert_eq!(gate.free(&key("/mnt/c"), Class::Quick), 4);
    hang.release_all().await;
    for h in held {
        h.await.unwrap();
    }
    until_free(&gate, &key("/mnt/a"), Class::Quick, 4).await;
    assert_eq!(gate.free_global(), 2);
    assert_eq!(gate.run(&third, "test", || 1).await.unwrap(), 1);
}

#[tokio::test]
async fn a_panic_gives_the_slots_back() {
    let gate = gate(&["/"], 1, 1, 1);
    let s = scope(&gate, Class::Quick, &["/x"]);
    let err = gate
        .run(&s, "test", || -> i32 { panic!("boom") })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Internal);
    assert!(err.message.contains("the test task failed"));
    until_free(&gate, &key("/"), Class::Quick, 1).await;
    assert_eq!(gate.free_global(), 1);
}

#[tokio::test]
async fn forgotten_keys_make_room_but_keys_in_use_stay() {
    let gate = gate(&["/"], 1, 1, 10_000);
    let hang = Hang::new();
    let busy = Scope::named(Class::Quick, "busy");
    let stuck = gate.spawn(&busy, hang.work()).unwrap();
    hang.started(1).await;
    for i in 0..(MAX_KEYS + 10) {
        let s = Scope::named(Class::Quick, &format!("share-{i}"));
        gate.run(&s, "test", || ()).await.unwrap();
    }
    until_free(&gate, &key("share-0"), Class::Quick, 1).await;
    assert!(gate.pools.lock().unwrap().len() <= MAX_KEYS + 2);
    // The key with a stuck thread was not forgotten: it is still full.
    assert_eq!(
        gate.run(&busy, "test", || 1).await.unwrap_err().code,
        ErrorCode::Timeout
    );
    hang.release_all().await;
    stuck.await.unwrap();
}

#[tokio::test]
async fn blocking_uses_the_scope_of_the_request() {
    // Outside a request, work has a key of its own.
    let outside = Scope::current();
    assert_eq!(outside.keys(), [key("other")]);
    assert_eq!(outside.class(), Class::Long);
    assert_eq!(blocking("test", || 5).await.unwrap(), 5);

    let s = Scope::named(Class::Quick, "request");
    let seen = s
        .run(async {
            let inner = Scope::current();
            (
                inner.class(),
                inner.keys().to_vec(),
                blocking("test", || 6).await,
            )
        })
        .await;
    assert_eq!(seen.0, Class::Quick);
    assert_eq!(seen.1, [key("request")]);
    assert_eq!(seen.2.unwrap(), 6);
}

#[tokio::test]
async fn a_pool_a_caller_just_took_is_never_evicted_from_under_it() {
    let gate = gate(&["/"], 2, 2, 10_000);
    let target = key("watched");
    let taken = gate.pool(&target, Class::Quick);
    // Many other keys come and go; the pool of `watched` is idle but has been
    // handed out, so it must stay the one pool of its key.
    for i in 0..(MAX_KEYS + 50) {
        let s = Scope::named(Class::Quick, &format!("share-{i}"));
        gate.run(&s, "test", || ()).await.unwrap();
    }
    let again = gate.pool(&target, Class::Quick);
    assert!(Arc::ptr_eq(&taken, &again), "a second pool was made");
    // Both handles see one set of slots.
    let permit = taken.clone().try_acquire_owned().unwrap();
    assert_eq!(again.available_permits(), 1);
    drop(permit);
    // Once nobody holds it, an idle pool can go.
    drop((taken, again));
    for i in 0..(MAX_KEYS + 50) {
        let s = Scope::named(Class::Quick, &format!("more-{i}"));
        gate.run(&s, "test", || ()).await.unwrap();
    }
    assert!(gate.pools.lock().unwrap().len() <= MAX_KEYS + 2);
}

#[tokio::test]
async fn a_refusal_names_the_system_drive_naturally() {
    let gate = gate(&["/", "/mnt/a"], 0, 0, 10);
    for (wire, says) in [("/home/me/f", "the system drive"), ("/mnt/a/f", "/mnt/a")] {
        let s = scope(&gate, Class::Quick, &[wire]);
        let err = gate.run(&s, "test", || 1).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout);
        assert!(err.message.contains(says), "{}", err.message);
        assert!(!err.message.contains("stuck on / "), "{}", err.message);
    }
}

/// Records which thread dropped it.
struct DropProbe(Arc<Mutex<Option<std::thread::ThreadId>>>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        *self.0.lock().unwrap() = Some(std::thread::current().id());
    }
}

#[tokio::test]
async fn work_a_full_key_refuses_is_dropped_off_the_async_worker() {
    // The test runs on this thread (a current-thread runtime), like an async
    // worker: what the refused closure owns must not be dropped here.
    let here = std::thread::current().id();
    let gate = gate(&["/"], 0, 0, 10);
    let s = scope(&gate, Class::Quick, &["/x"]);
    let dropped = Arc::new(Mutex::new(None));
    let probe = DropProbe(Arc::clone(&dropped));
    let err = gate
        .run(&s, "test", move || {
            let _probe = &probe;
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Timeout);
    let waited = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(thread) = *dropped.lock().unwrap() {
                return thread;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the closure was never dropped");
    assert_ne!(waited, here, "dropped on the async worker");
}

mod gated_file {
    use super::*;
    use crate::ops::gate::file::GatedFile;
    use bytes::Bytes;
    use futures_util::StreamExt;
    use std::io::Write;

    /// The wire path the gate keys the files by. These gates have a Unix
    /// mount table, so it is a Unix path on every OS; the file itself is in a
    /// temp folder, which the gate never looks at.
    const WIRE: &str = "/data/f";

    fn open_new(path: &std::path::Path) -> std::fs::File {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .unwrap()
    }

    #[tokio::test]
    async fn writes_and_reads_round_trip_through_the_gate() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.bin");
        let wire = WIRE.to_string();
        let gate = Arc::new(gate(&["/"], 2, 2, 10));
        let data: Vec<u8> = (0..=255u8).cycle().take(3 * 1024 * 1024 + 17).collect();

        let mut out = GatedFile::new(Arc::clone(&gate), &wire, open_new(&path));
        for piece in data.chunks(100_000) {
            out.write(Bytes::copy_from_slice(piece)).await.unwrap();
        }
        // The last write may still be running; the sync waits for it.
        out.sync_all().await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), data);
        drop(out);

        let input = GatedFile::new(
            Arc::clone(&gate),
            &wire,
            std::fs::File::open(&path).unwrap(),
        );
        let mut got = Vec::new();
        let mut stream = std::pin::pin!(input.into_stream(data.len() as u64));
        let mut chunks = 0;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.unwrap();
            assert!(chunk.len() <= crate::ops::gate::file::READ_CHUNK);
            got.extend_from_slice(&chunk);
            chunks += 1;
        }
        assert_eq!(got, data);
        assert!(chunks >= 12, "{chunks} chunks");
        // Everything went back: no slot is held, whatever thread held it.
        until_free(&gate, &key("/"), Class::Long, 2).await;
        assert_eq!(gate.free_global(), 10);
    }

    #[tokio::test]
    async fn a_length_bounds_the_stream_and_a_short_file_ends_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::File::create(&path)
            .unwrap()
            .write_all(&[9; 1000])
            .unwrap();
        let wire = WIRE.to_string();
        let gate = Arc::new(gate(&["/"], 2, 2, 10));
        for (ask, want) in [(10u64, 10usize), (1000, 1000), (5000, 1000), (0, 0)] {
            let file = GatedFile::new(
                Arc::clone(&gate),
                &wire,
                std::fs::File::open(&path).unwrap(),
            );
            let total: usize = file
                .into_stream(ask)
                .map(|c| c.unwrap().len())
                .collect::<Vec<_>>()
                .await
                .iter()
                .sum();
            assert_eq!(total, want, "{ask}");
        }
    }

    #[tokio::test]
    async fn reads_and_writes_of_an_open_file_fail_fast_when_the_mount_is_stuck() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, [1u8; 4096]).unwrap();
        let wire = WIRE.to_string();
        let gate = Arc::new(gate(&["/"], 2, 2, 10));
        // Open succeeded (so a quick slot sufficed), then the mount hung and
        // two long calls are stuck in it.
        let mut reader = GatedFile::new(
            Arc::clone(&gate),
            &wire,
            std::fs::File::open(&path).unwrap(),
        );
        let mut writer = GatedFile::new(
            Arc::clone(&gate),
            &wire,
            std::fs::OpenOptions::new().write(true).open(&path).unwrap(),
        );
        let hang = Hang::new();
        let long = scope(&gate, Class::Long, &[&wire]);
        let stuck: Vec<_> = (0..2)
            .map(|_| gate.spawn(&long, hang.work()).unwrap())
            .collect();
        hang.started(2).await;
        for _ in 0..10 {
            let started = Instant::now();
            assert_eq!(
                reader.read(1024).await.unwrap_err().code,
                ErrorCode::Timeout
            );
            assert_eq!(
                writer
                    .write(Bytes::from_static(b"x"))
                    .await
                    .unwrap_err()
                    .code,
                ErrorCode::Timeout
            );
            assert_eq!(
                writer.sync_all().await.unwrap_err().code,
                ErrorCode::Timeout
            );
            assert!(started.elapsed() < Duration::from_secs(1), "it waited");
        }
        // Nothing but the two stuck calls holds a slot, so the pool of
        // threads can't fill up with retries.
        assert_eq!(gate.free_global(), 8);
        // Quick work (browsing) on the same mount is a different pool.
        let quick = scope(&gate, Class::Quick, &[&wire]);
        assert_eq!(gate.run(&quick, "test", || 5).await.unwrap(), 5);
        hang.release_all().await;
        for h in stuck {
            h.await.unwrap();
        }
        until_free(&gate, &key("/"), Class::Long, 2).await;
        assert_eq!(reader.read(1024).await.unwrap().len(), 1024);
        writer.write(Bytes::from_static(b"ok")).await.unwrap();
        writer.sync_all().await.unwrap();
        assert_eq!(&std::fs::read(&path).unwrap()[..2], b"ok");
    }

    #[tokio::test]
    async fn a_read_on_a_busy_mount_waits_for_a_slot_instead_of_failing() {
        // Every long slot is busy with work that finishes (a healthy but
        // busy mount): a read of an open file queues for a moment and then
        // succeeds, so a download isn't cut short.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, [7u8; 4096]).unwrap();
        let wire = WIRE.to_string();
        let gate = Arc::new(gate(&["/"], 2, 1, 10).with_file_wait(Duration::from_secs(5)));
        let mut reader = GatedFile::new(
            Arc::clone(&gate),
            &wire,
            std::fs::File::open(&path).unwrap(),
        );
        let hang = Hang::new();
        let long = scope(&gate, Class::Long, &[&wire]);
        let busy = gate.spawn(&long, hang.work()).unwrap();
        hang.started(1).await;
        let read = tokio::spawn(async move { reader.read(1024).await.map(|b| b.len()) });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!read.is_finished(), "the read should wait for the slot");
        hang.release_all().await;
        busy.await.unwrap();
        assert_eq!(read.await.unwrap().unwrap(), 1024);
    }

    #[tokio::test]
    async fn dropping_a_refused_file_gives_back_nothing_it_never_held() {
        // A write refused on a full mount took no slot, and dropping the file
        // must not free the stuck call's.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let wire = WIRE.to_string();
        let gate = Arc::new(gate(&["/"], 2, 1, 10));
        let mut file = GatedFile::new(Arc::clone(&gate), &wire, open_new(&path));
        let hang = Hang::new();
        // Stand in for the stuck write with a hung call on the same slot.
        let long = scope(&gate, Class::Long, &[&wire]);
        let stuck = gate.spawn(&long, hang.work()).unwrap();
        hang.started(1).await;
        assert!(file.write(Bytes::from_static(b"abc")).await.is_err());
        drop(file);
        assert_eq!(gate.free(&key("/"), Class::Long), 0);
        hang.release_all().await;
        stuck.await.unwrap();
        until_free(&gate, &key("/"), Class::Long, 1).await;
    }
}
