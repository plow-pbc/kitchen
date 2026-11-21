//! Process-only host, compiled only for integration tests.
use crate::session::{Host, Launch};
use anyhow::Result;
use std::{
    collections::HashMap,
    process::{Child, Stdio},
};
#[derive(Default)]
pub struct ProcessHost {
    children: HashMap<String, Child>,
}
impl Host for ProcessHost {
    fn process(&self, handle: &str) -> Option<crate::platform::Process> {
        crate::platform::Process::capture(handle.parse().ok()?).ok()
    }
    fn start(&mut self, launch: &Launch) -> Result<String> {
        let child = launch
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let id = child.id().to_string();
        self.children.insert(id.clone(), child);
        Ok(id)
    }
    fn alive(&mut self, h: &str) -> bool {
        if let Some(c) = self.children.get_mut(h) {
            return matches!(c.try_wait(), Ok(None));
        }
        h.parse().is_ok_and(crate::platform::alive)
    }
    fn owns_hook(&self, h: &str, parent: u32) -> bool {
        h.parse()
            .is_ok_and(|pid| crate::platform::owned_hook(parent, pid))
    }
    fn stop(&mut self, h: &str) -> Result<()> {
        if let Some(mut c) = self.children.remove(h) {
            let _ = c.kill();
            c.wait()?;
        } else if let Ok(p) = h.parse() {
            crate::platform::stop(p);
        }
        Ok(())
    }
    fn attach(&self, h: &str) -> Result<Vec<String>> {
        if std::env::var_os("KITCHEN_TEST_ATTACH").is_none() {
            anyhow::bail!("UNSUPPORTED: host cannot attach");
        }
        Ok(vec!["echo".into(), format!("attached {h}")])
    }
    fn jump(&self, h: &str, viewer: &str) -> Result<Vec<String>> {
        let said = format!("jumped to {h} as {viewer}");
        // A viewer that keeps the terminal for a while, as a real one does.
        Ok(match std::env::var("KITCHEN_TEST_VIEW_SECONDS") {
            Ok(seconds) => {
                let seconds = seconds.parse::<u32>().unwrap_or(0);
                vec![
                    "sh".into(),
                    "-c".into(),
                    format!("sleep {seconds}; echo {said}"),
                ]
            }
            Err(_) => vec!["echo".into(), said],
        })
    }
    fn viewing(&self, _h: &str, _viewer: &str) -> Result<bool> {
        Ok(true)
    }
    fn tell(&self, _viewer: &str, _text: &str) -> Result<()> {
        Ok(())
    }
    fn end_view(&self, _viewer: &str) -> Result<()> {
        Ok(())
    }
    fn sweep_views(&self) -> Result<usize> {
        Ok(0)
    }
    fn attach_kitchen(&self) -> Result<Vec<String>> {
        Ok(vec!["echo".into(), "whole test kitchen".into()])
    }
    fn view(&self, h: &str) -> String {
        format!("test process {h}")
    }
    fn close(&mut self) -> Result<()> {
        let ids: Vec<_> = self.children.keys().cloned().collect();
        for id in ids {
            self.stop(&id)?;
        }
        Ok(())
    }
}
