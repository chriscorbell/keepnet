//! First-start enrollment from the environment (container images), against
//! the fake hub.

mod support;

use keepnet_agent::AgentConfig;
use keepnet_agent::container::{
    Bootstrap, ENV_ALLOW_INSECURE_HTTP, ENV_CA_CERT, ENV_HUB_URL, ENV_JOIN_TOKEN, bootstrap,
};
use std::collections::HashMap;
use support::{FakeHub, JOIN_TOKEN, Sandbox, self_signed, within};

/// An environment lookup over a fixed set of variables.
fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |k| map.get(k).cloned()
}

fn joins(hub: &FakeHub) -> usize {
    hub.shared.joins.lock().unwrap().len()
}

#[tokio::test]
async fn enrolls_from_the_environment_once() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    let url = hub.url();
    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, JOIN_TOKEN),
        (ENV_ALLOW_INSECURE_HTTP, "true"),
    ];

    let first = within(30, "the first bootstrap", bootstrap(&config, env(&vars)))
        .await
        .unwrap();
    assert_eq!(
        first,
        Bootstrap::Enrolled {
            node_name: "node-a".into()
        }
    );
    let cfg = AgentConfig::load(&config).unwrap();
    assert_eq!(cfg.hub_url, url);
    assert_eq!(cfg.node_name, "node-a");
    assert!(cfg.allow_insecure_http);
    assert_eq!(joins(&hub), 1);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&config), 0o600);
        assert_eq!(mode(config.parent().unwrap()), 0o700);
    }
    let saved = std::fs::read(&config).unwrap();

    // The second start never re-enrolls, and says the token was ignored.
    let second = within(30, "the second bootstrap", bootstrap(&config, env(&vars)))
        .await
        .unwrap();
    assert_eq!(
        second,
        Bootstrap::AlreadyEnrolled {
            token_ignored: true
        }
    );
    assert_eq!(joins(&hub), 1, "the token must not be used again");
    assert_eq!(std::fs::read(&config).unwrap(), saved);

    // Without the token variable there is nothing to ignore.
    let only_url = [(ENV_HUB_URL, url.as_str())];
    let third = bootstrap(&config, env(&only_url)).await.unwrap();
    assert_eq!(
        third,
        Bootstrap::AlreadyEnrolled {
            token_ignored: false
        }
    );
    let blank_token = [(ENV_JOIN_TOKEN, "  ")];
    assert_eq!(
        bootstrap(&config, env(&blank_token)).await.unwrap(),
        Bootstrap::AlreadyEnrolled {
            token_ignored: false
        }
    );
    assert_eq!(joins(&hub), 1);
}

#[tokio::test]
async fn nothing_set_is_not_requested() {
    let sb = Sandbox::new();
    let config = sb.config_path();
    assert_eq!(
        bootstrap(&config, env(&[])).await.unwrap(),
        Bootstrap::NotRequested
    );
    // Empty values count as unset.
    let blanks = [(ENV_HUB_URL, ""), (ENV_JOIN_TOKEN, "")];
    assert_eq!(
        bootstrap(&config, env(&blanks)).await.unwrap(),
        Bootstrap::NotRequested
    );
    // The CA and insecure-http variables alone request nothing either.
    let others = [
        (ENV_CA_CERT, "/certs/hub.pem"),
        (ENV_ALLOW_INSECURE_HTTP, "true"),
    ];
    assert_eq!(
        bootstrap(&config, env(&others)).await.unwrap(),
        Bootstrap::NotRequested
    );
    assert!(!config.exists());
}

#[tokio::test]
async fn half_a_request_names_the_missing_variable() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    let url = hub.url();

    let err = bootstrap(&config, env(&[(ENV_HUB_URL, &url)]))
        .await
        .unwrap_err();
    assert!(err.to_string().contains(ENV_JOIN_TOKEN), "{err:#}");
    let err = bootstrap(&config, env(&[(ENV_JOIN_TOKEN, JOIN_TOKEN)]))
        .await
        .unwrap_err();
    assert!(err.to_string().contains(ENV_HUB_URL), "{err:#}");
    // An empty value is as good as none.
    let err = bootstrap(&config, env(&[(ENV_HUB_URL, &url), (ENV_JOIN_TOKEN, "")]))
        .await
        .unwrap_err();
    assert!(err.to_string().contains(ENV_JOIN_TOKEN), "{err:#}");
    assert_eq!(joins(&hub), 0);
    assert!(!config.exists());
}

#[tokio::test]
async fn an_existing_config_is_left_alone_even_when_broken() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "this is not toml = = =").unwrap();
    let url = hub.url();
    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, JOIN_TOKEN),
        (ENV_ALLOW_INSECURE_HTTP, "true"),
    ];
    let got = bootstrap(&config, env(&vars)).await.unwrap();
    assert_eq!(
        got,
        Bootstrap::AlreadyEnrolled {
            token_ignored: true
        }
    );
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        "this is not toml = = ="
    );
    assert_eq!(joins(&hub), 0);
    // `run` then reports what is wrong with the file.
    assert!(AgentConfig::load(&config).is_err());
}

#[tokio::test]
async fn refusals_leave_no_config_behind() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    let url = hub.url();

    // A wrong token: the hub's answer is the error.
    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, "kjt_wrong"),
        (ENV_ALLOW_INSECURE_HTTP, "1"),
    ];
    let err = bootstrap(&config, env(&vars)).await.unwrap_err();
    assert!(format!("{err:#}").contains("refused"), "{err:#}");
    assert!(!config.exists());

    // Plain http needs the flag.
    let vars = [(ENV_HUB_URL, url.as_str()), (ENV_JOIN_TOKEN, JOIN_TOKEN)];
    let err = bootstrap(&config, env(&vars)).await.unwrap_err();
    assert!(format!("{err:#}").contains("plain http"), "{err:#}");
    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, JOIN_TOKEN),
        (ENV_ALLOW_INSECURE_HTTP, "no"),
    ];
    let err = bootstrap(&config, env(&vars)).await.unwrap_err();
    assert!(format!("{err:#}").contains("plain http"), "{err:#}");

    // A flag that isn't a boolean is an error, not a silent default.
    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, JOIN_TOKEN),
        (ENV_ALLOW_INSECURE_HTTP, "maybe"),
    ];
    let err = bootstrap(&config, env(&vars)).await.unwrap_err();
    assert!(err.to_string().contains(ENV_ALLOW_INSECURE_HTTP), "{err:#}");
    assert!(!config.exists());
    assert_eq!(joins(&hub), 0, "no request reached the hub");
}

#[tokio::test]
async fn the_ca_certificate_variable_pins_the_hub() {
    let (acceptor, pem) = self_signed();
    let hub = FakeHub::start_with(Some(acceptor)).await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    let ca = sb.dir.path().join("hub-ca.pem");
    std::fs::write(&ca, pem).unwrap();
    let url = hub.url();
    let ca_path = ca.to_str().unwrap();

    // Without the CA the self-signed certificate is refused.
    let vars = [(ENV_HUB_URL, url.as_str()), (ENV_JOIN_TOKEN, JOIN_TOKEN)];
    assert!(bootstrap(&config, env(&vars)).await.is_err());
    assert!(!config.exists());

    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, JOIN_TOKEN),
        (ENV_CA_CERT, ca_path),
    ];
    let got = within(30, "the TLS bootstrap", bootstrap(&config, env(&vars)))
        .await
        .unwrap();
    assert!(matches!(got, Bootstrap::Enrolled { .. }), "{got:?}");
    let cfg = AgentConfig::load(&config).unwrap();
    assert_eq!(cfg.ca_cert.as_deref(), Some(ca.as_path()));
    assert!(!cfg.allow_insecure_http);
}

#[tokio::test]
async fn environment_overrides_are_not_written_into_the_file() {
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    let url = hub.url();
    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, JOIN_TOKEN),
        (ENV_ALLOW_INSECURE_HTTP, "true"),
    ];
    bootstrap(&config, env(&vars)).await.unwrap();
    let text = std::fs::read_to_string(&config).unwrap();
    assert!(!text.contains(JOIN_TOKEN), "the join token is not stored");
    // The overlay applies on load but never lands in the file.
    let backup = if cfg!(windows) {
        r"C:\srv\data\backup"
    } else {
        "/srv/data/backup"
    };
    let pairs = [("KEEPNET_READ_ONLY_PATHS", backup)];
    let overlay = env(&pairs);
    let cfg = AgentConfig::load_with(&config, overlay).unwrap();
    assert_eq!(cfg.read_only_paths, [backup]);
    assert!(
        AgentConfig::load_file(&config)
            .unwrap()
            .read_only_paths
            .is_empty()
    );
}

/// Sets `dir` to `mode` and returns true when that really stops this user
/// (reading it, or writing in it). When it doesn't, as for root, the folder
/// is put back to 0700 and false means "skip the test".
#[cfg(unix)]
fn with_mode(dir: &std::path::Path, mode: u32, probe_read: bool) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    let blocked = if probe_read {
        std::fs::read_dir(dir).is_err()
    } else {
        std::fs::File::create(dir.join(".can-write")).is_err()
    };
    if !blocked {
        let _ = std::fs::remove_file(dir.join(".can-write"));
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    blocked
}

#[cfg(unix)]
#[tokio::test]
async fn a_config_folder_of_another_user_is_not_taken_for_not_enrolled() {
    use std::os::unix::fs::PermissionsExt;
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let config = sb.config_path();
    let folder = config.parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(&config, "hub_url = \"x\"").unwrap();
    // As if the volume were owned by another uid: nothing inside is reachable.
    if !with_mode(&folder, 0o000, true) {
        eprintln!("skipped: this user can read any folder (root)");
        return;
    }
    let url = hub.url();
    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, JOIN_TOKEN),
        (ENV_ALLOW_INSECURE_HTTP, "true"),
    ];
    let err = bootstrap(&config, env(&vars)).await.unwrap_err();
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    let text = format!("{err:#}");
    assert!(text.contains(config.to_str().unwrap()), "{text}");
    assert!(text.contains("another user"), "{text}");
    assert!(text.contains("chown"), "{text}");
    assert_eq!(joins(&hub), 0, "the token must not be spent");
    // Back to normal, the existing config is found.
    assert_eq!(
        bootstrap(&config, env(&vars)).await.unwrap(),
        Bootstrap::AlreadyEnrolled {
            token_ignored: true
        }
    );
}

#[cfg(unix)]
#[tokio::test]
async fn an_unwritable_config_folder_fails_before_the_token_is_spent() {
    use std::os::unix::fs::PermissionsExt;
    let hub = FakeHub::start().await;
    let sb = Sandbox::new();
    let url = hub.url();
    let vars = [
        (ENV_HUB_URL, url.as_str()),
        (ENV_JOIN_TOKEN, JOIN_TOKEN),
        (ENV_ALLOW_INSECURE_HTTP, "true"),
    ];

    // The folder exists but is read-only (a root-owned bind mount).
    let folder = sb.dir.path().join("ro-existing");
    std::fs::create_dir(&folder).unwrap();
    let config = folder.join("agent.toml");
    if !with_mode(&folder, 0o500, false) {
        eprintln!("skipped: this user can write anywhere (root)");
        return;
    }
    let err = bootstrap(&config, env(&vars)).await.unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains(folder.to_str().unwrap()), "{text}");
    assert!(text.contains("uid"), "{text}");
    assert!(text.contains("chown"), "{text}");
    assert!(text.contains("unused"), "{text}");
    assert!(!config.exists());

    // The folder can't even be created under a read-only parent.
    let config = folder.join("keepnet").join("agent.toml");
    let err = bootstrap(&config, env(&vars)).await.unwrap_err();
    let text = format!("{err:#}");
    assert!(text.contains("chown"), "{text}");
    assert_eq!(joins(&hub), 0, "the token must not be spent");

    // Once writable, the same call enrolls, and leaves no probe file behind.
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).unwrap();
    let got = within(30, "the bootstrap", bootstrap(&config, env(&vars)))
        .await
        .unwrap();
    assert!(matches!(got, Bootstrap::Enrolled { .. }), "{got:?}");
    assert_eq!(joins(&hub), 1);
    let leftovers: Vec<_> = std::fs::read_dir(config.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers.len(), 1, "{leftovers:?}");
}
