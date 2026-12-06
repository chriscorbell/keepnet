//! The Windows service entry point (`keepnet-agent service`), started by the
//! service control manager.

use anyhow::{Context as _, Result};
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

static CONFIG_PATH: OnceLock<PathBuf> = OnceLock::new();

define_windows_service!(ffi_service_main, service_main);

/// Hands this process to the service control manager and blocks until the
/// service stops. Logging is already set up by the caller (`--log-file`).
pub fn run_windows_service(config_path: PathBuf, _log_file: Option<PathBuf>) -> Result<()> {
    CONFIG_PATH
        .set(config_path)
        .map_err(|_| anyhow::anyhow!("the service was already started"))?;
    service_dispatcher::start(super::SERVICE_NAME, ffi_service_main)
        .context("cannot connect to the Windows service manager (run this only as a service)")?;
    Ok(())
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(err) = run_service() {
        tracing::error!("the service failed: {err:#}");
    }
}

fn status(state: ServiceState, exit: u32) -> ServiceStatus {
    let accepts = if state == ServiceState::Running {
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
    } else {
        ServiceControlAccept::empty()
    };
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accepts,
        exit_code: ServiceExitCode::Win32(exit),
        checkpoint: 0,
        wait_hint: Duration::default(),
        process_id: None,
    }
}

fn run_service() -> Result<()> {
    let config_path = CONFIG_PATH
        .get()
        .cloned()
        .context("no config path was set for the service")?;
    let shutdown = CancellationToken::new();
    let stop = shutdown.clone();
    let handle = service_control_handler::register(super::SERVICE_NAME, move |event| match event {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            stop.cancel();
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    })
    .context("cannot register the service control handler")?;
    handle
        .set_service_status(status(ServiceState::Running, 0))
        .context("cannot report the service as running")?;

    let result = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(128)
        .thread_keep_alive(Duration::from_secs(5))
        .enable_all()
        .build()
        .context("cannot start the async runtime")
        .and_then(|rt| {
            let out = rt.block_on(crate::run(&config_path, shutdown));
            // Don't wait on threads stuck in a dead network mount.
            rt.shutdown_timeout(Duration::from_secs(2));
            out
        });
    if let Err(err) = &result {
        tracing::error!("the agent stopped: {err:#}");
    }
    let exit = if result.is_ok() { 0 } else { 1 };
    handle
        .set_service_status(status(ServiceState::Stopped, exit))
        .context("cannot report the service as stopped")?;
    result
}
