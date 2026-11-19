use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf, process::Command};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Launch {
    pub program: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: PathBuf,
}
impl Launch {
    pub fn command(&self) -> Command {
        let mut c = Command::new(&self.program);
        c.args(&self.args)
            .env_clear()
            .envs(&self.env)
            .current_dir(&self.cwd);
        c
    }
}
pub trait Host {
    fn process(&self, _handle: &str) -> Option<crate::platform::Process> {
        None
    }
    fn prepare(&self, _launch: &mut Launch) {}
    fn start(&mut self, launch: &Launch) -> Result<String>;
    fn alive(&mut self, handle: &str) -> bool;
    fn owns_hook(&self, _handle: &str, _parent: u32) -> bool {
        false
    }
    fn stop(&mut self, handle: &str) -> Result<()>;
    fn view(&self, handle: &str) -> String;
    fn attach(&self, _handle: &str) -> Result<Vec<String>> {
        bail!("UNSUPPORTED: host cannot attach")
    }
    fn screen(&self, _handle: &str, _full: bool) -> Result<String> {
        bail!("UNSUPPORTED: host has no screen")
    }
    fn press(&self, _handle: &str, _key: &str) -> Result<()> {
        bail!("UNSUPPORTED: host has no keyboard")
    }
    fn close(&mut self) -> Result<()>;
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Handle {
    Hosted(String),
    Terminal(crate::platform::Process),
}
impl Handle {
    pub fn process(&self, host: &dyn Host) -> Option<crate::platform::Process> {
        match self {
            Self::Hosted(h) => host.process(h),
            Self::Terminal(p) => Some(p.clone()),
        }
    }
    pub fn owns_hook(&self, host: &dyn Host, parent: u32) -> bool {
        match self {
            Self::Hosted(h) => host.owns_hook(h, parent),
            Self::Terminal(p) => p.alive() && crate::platform::owned_hook(parent, p.pid),
        }
    }
    pub fn alive(&self, host: &mut dyn Host) -> bool {
        match self {
            Self::Hosted(h) => host.alive(h),
            Self::Terminal(p) => p.alive(),
        }
    }
    pub fn stop(&self, host: &mut dyn Host) -> Result<()> {
        match self {
            Self::Hosted(h) => host.stop(h),
            Self::Terminal(p) => {
                p.stop();
                Ok(())
            }
        }
    }
    pub fn view(&self, host: &dyn Host) -> String {
        match self {
            Self::Hosted(h) => host.view(h),
            Self::Terminal(p) => format!("user terminal (pid {})", p.pid),
        }
    }
    pub fn screen(&self, host: &dyn Host, full: bool) -> Result<String> {
        match self {
            Self::Hosted(h) => host.screen(h, full),
            _ => bail!("UNSUPPORTED: foreground terminal has no screen capture"),
        }
    }
}

pub fn wait_for_exit(processes: &[(String, crate::platform::Process)]) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        let running: Vec<_> = processes
            .iter()
            .filter(|(_, process)| process.alive())
            .collect();
        if running.is_empty() || std::time::Instant::now() >= deadline {
            return running
                .into_iter()
                .map(|(name, process)| {
                    format!(
                        "agent {name} (pid {}) is still running after shutdown",
                        process.pid
                    )
                })
                .collect();
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
