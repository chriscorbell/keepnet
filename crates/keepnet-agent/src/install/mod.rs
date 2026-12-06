//! `keepnet-agent install` / `uninstall`. STUB: builder A replaces this module.

use anyhow::{Result, bail};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else if cfg!(windows) {
            Platform::Windows
        } else {
            Platform::Linux
        }
    }
}

#[derive(Debug, Clone)]
pub struct Context {
    pub platform: Platform,
    pub home: PathBuf,
    pub user: String,
    pub uid: Option<u32>,
    pub is_elevated: bool,
    pub sudo_user: Option<String>,
    pub xdg_config_home: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
}

impl Context {
    pub fn detect() -> Result<Self> {
        bail!("not implemented")
    }
}

#[derive(Debug, Clone, Default)]
pub struct InstallRequest {
    pub binary: PathBuf,
    pub config_path: Option<PathBuf>,
    pub system: bool,
    pub user: Option<String>,
    pub service: bool,
    pub service_account: Option<String>,
    pub allow_root: bool,
    pub start: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UninstallRequest {
    pub system: bool,
    pub user: Option<String>,
    pub service: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub path: PathBuf,
    pub contents: String,
    pub mode: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub ignore_failure: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub summary: String,
    pub files: Vec<PlannedFile>,
    pub remove: Vec<PathBuf>,
    pub commands: Vec<PlannedCommand>,
    pub notes: Vec<String>,
    pub warnings: Vec<String>,
}

pub fn plan_install(_ctx: &Context, _req: &InstallRequest) -> Result<Plan> {
    bail!("not implemented")
}

pub fn plan_uninstall(_ctx: &Context, _req: &UninstallRequest) -> Result<Plan> {
    bail!("not implemented")
}

pub fn apply(_plan: &Plan) -> Result<()> {
    bail!("not implemented")
}

pub fn render(_plan: &Plan, _dry_run: bool) -> String {
    String::new()
}

#[cfg(windows)]
pub fn run_windows_service(_config_path: PathBuf, _log_file: Option<PathBuf>) -> Result<()> {
    bail!("not implemented")
}
