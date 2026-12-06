use super::hang::Hang;
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

fn gate(mounts: &[&str], quick: usize, long: usize, global: usize) -> Gate {
    Gate::new(
        Mounts::fixed(Flavor::Unix, mounts),
        Limits {
            quick,
            long,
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
    mounts.key("/mnt/a/x");
    assert_eq!(reads.load(Ordering::SeqCst), 2);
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
