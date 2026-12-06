//! `keepnet-agent doctor`. STUB: builder B replaces this module.

use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct DoctorEnv {
    pub os: &'static str,
    pub is_elevated: bool,
    pub home: Option<PathBuf>,
    pub inotify_limit_path: PathBuf,
    pub now_ms: i64,
}

impl DoctorEnv {
    pub fn detect() -> Self {
        DoctorEnv {
            os: std::env::consts::OS,
            is_elevated: false,
            home: dirs::home_dir(),
            inotify_limit_path: PathBuf::from("/proc/sys/fs/inotify/max_user_watches"),
            now_ms: 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub config_path: PathBuf,
    pub timeout: Duration,
    pub env: DoctorEnv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Ok,
    Warn,
    Fail,
    Skip,
}

#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: String,
    pub title: String,
    pub status: Status,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fix: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub agent_version: String,
    pub config_path: String,
    pub checks: Vec<Check>,
}

impl Report {
    pub fn failed(&self) -> bool {
        self.checks.iter().any(|c| c.status == Status::Fail)
    }
}

pub async fn run(opts: &DoctorOptions) -> Report {
    Report {
        agent_version: env!("CARGO_PKG_VERSION").into(),
        config_path: opts.config_path.display().to_string(),
        checks: Vec::new(),
    }
}

pub fn render_text(_report: &Report, _color: bool) -> String {
    String::new()
}
