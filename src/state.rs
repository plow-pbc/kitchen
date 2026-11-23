use crate::session::Handle;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    pub role: String,
    #[serde(default)]
    pub backend: crate::session::Backend,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    /// Resolved from settings at hire; an agent saved before settings existed resumes as `auto`.
    #[serde(default)]
    pub permissions: crate::settings::Permissions,
    pub cwd: PathBuf,
    pub execution: String,
    pub handle: Handle,
    pub socket: Option<PathBuf>,
    pub ready: bool,
    #[serde(default)]
    pub startup_deadline: Option<u64>,
    #[serde(default)]
    pub blocked: Option<Blocked>,
    pub busy: bool,
    pub prompt: Option<String>,
    pub active: Option<String>,
    #[serde(default)]
    pub paused: Option<String>,
    #[serde(default)]
    pub ticket_prompt: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub last_observed_turn: Option<String>,
    #[serde(default)]
    pub pause_until: Option<u64>,
    #[serde(default)]
    pub context: Option<crate::context::Usage>,
    #[serde(default)]
    pub transcript: Option<PathBuf>,
    /// Written by the Python-kitchen migration guide on agents it brings over. An imported Codex
    /// cook is saved as `Starting` with no turn, which a native hire only is when its role turn
    /// was cut off, so the marker tells resume this conversation is already set up.
    #[serde(default)]
    pub imported: bool,
    /// The agy backend's turn tracker, saved so a restarted supervisor continues from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy: Option<crate::agy::Track>,
}
impl Agent {
    /// The lifecycle label shown by `status` and `peek`; `alive` is the host's
    /// view of whether the session process is still running.
    pub fn state(&self, alive: bool) -> &'static str {
        if matches!(self.handle, Handle::Starting) {
            "starting"
        } else if !alive {
            "exited"
        } else if self.blocked.is_some() {
            "blocked"
        } else if self.paused.is_some() {
            "paused"
        } else if !self.ready {
            "starting"
        } else if self.busy {
            "busy"
        } else {
            "idle"
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Blocked {
    pub id: String,
    pub reason: String,
    pub since: u64,
    pub reported: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ticket {
    pub id: String,
    pub cook: String,
    pub text: String,
    pub status: String,
    #[serde(default)]
    pub origin: Option<PathBuf>,
    #[serde(default)]
    pub reply_to: Option<String>,
    /// When the ticket was queued, unix seconds; absent on tickets saved before it was recorded.
    #[serde(default)]
    pub queued_at: Option<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub id: String,
    pub cook: String,
    #[serde(default)]
    pub execution: Option<String>,
    pub ticket: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub context: Option<crate::context::Usage>,
    pub text: String,
    pub outcome: String,
    pub acknowledged: bool,
    pub sent_to: Option<String>,
    #[serde(default)]
    pub screen: Option<String>,
    /// When the report arrived, unix seconds; absent on reports saved before it was recorded.
    #[serde(default)]
    pub received_at: Option<u64>,
}
#[derive(Default, Debug, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub suspended: bool,
    pub agents: BTreeMap<String, Agent>,
    pub tickets: Vec<Ticket>,
    pub reports: Vec<Report>,
}
impl State {
    pub fn check_in(&mut self, name: &str) {
        let a = self.agents.get_mut(name).unwrap();
        a.ready = true;
        a.startup_deadline = None;
        if a.blocked.as_ref().is_some_and(|b| b.id == "startup") {
            a.blocked = None;
        }
    }
    /// A turn started with `prompt`; a ticket marker in `tickets` that names the active ticket
    /// marks it delivered.
    pub fn prompted(&mut self, name: &str, prompt: Option<&str>, tickets: &[&str]) {
        let a = self.agents.get_mut(name).unwrap();
        a.blocked = None;
        a.busy = true;
        a.paused = None;
        a.pause_until = None;
        a.prompt = prompt.map(String::from);
        if let Some(id) = &a.active
            && tickets
                .iter()
                .any(|marker| *marker == id || *marker == short(id))
            && let Some(t) = self.tickets.iter_mut().find(|t| t.id == *id)
        {
            if name == "sous" {
                t.status = "completed".into();
                a.active = None;
            } else {
                t.status = "delivered".into();
                a.ticket_prompt = a.prompt.clone();
            }
        }
    }
    pub fn block(&mut self, name: &str, id: String, reason: String) {
        if name == "sous" {
            return;
        }
        let a = self.agents.get_mut(name).unwrap();
        if a.blocked.as_ref().is_some_and(|b| b.id == id) {
            return;
        }
        a.blocked = Some(Blocked {
            id,
            reason,
            since: crate::pause::now(),
            reported: false,
        });
    }

    pub fn finish_turn(
        &mut self,
        name: &str,
        prompt: Option<&str>,
        text: String,
        outcome: &str,
        silent: bool,
    ) -> bool {
        let count = self.reports.len();
        let a = self.agents.get_mut(name).unwrap();
        let tracked = a.ticket_prompt.is_some() && a.ticket_prompt.as_deref() == prompt;
        if !tracked && a.prompt.as_deref() != prompt {
            return false;
        }
        if a.prompt.as_deref() == prompt {
            a.busy = false;
            a.prompt = None;
            a.blocked = None;
        }
        let report_key = format!(
            "{}:{}",
            a.session.as_deref().unwrap_or(&a.execution),
            prompt.unwrap_or("failed")
        );
        if tracked {
            a.ticket_prompt = None;
            if let Some(ticket) = a.active.take() {
                self.report(&ticket, text, outcome);
            }
        } else if name != "sous" && !matches!(a.handle, Handle::Starting) {
            self.untracked(name, report_key, text, outcome);
        }
        if let Some(report) = self.reports.get_mut(count) {
            report.acknowledged = silent;
        }
        true
    }
    pub fn untracked(&mut self, cook: &str, prompt: String, text: String, outcome: &str) {
        if self
            .reports
            .iter()
            .any(|r| r.cook == cook && r.prompt.as_deref() == Some(&prompt))
        {
            return;
        }
        self.reports.push(Report {
            id: uuid::Uuid::new_v4().simple().to_string(),
            cook: cook.into(),
            execution: self.agents.get(cook).map(|a| a.execution.clone()),
            ticket: None,
            prompt: Some(prompt),
            context: self.agents.get(cook).and_then(|a| a.context.clone()),
            text,
            outcome: outcome.into(),
            acknowledged: false,
            sent_to: None,
            screen: None,
            received_at: Some(crate::pause::now()),
        });
    }
    pub fn report(&mut self, ticket: &str, text: String, outcome: &str) {
        if self
            .reports
            .iter()
            .any(|r| r.ticket.as_deref() == Some(ticket))
        {
            return;
        }
        if let Some(t) = self.tickets.iter_mut().find(|t| t.id == ticket) {
            t.status = outcome.into();
            self.reports.push(Report {
                id: uuid::Uuid::new_v4().simple().to_string(),
                cook: t.cook.clone(),
                execution: self.agents.get(&t.cook).map(|a| a.execution.clone()),
                ticket: Some(t.id.clone()),
                prompt: None,
                context: self.agents.get(&t.cook).and_then(|a| a.context.clone()),
                text,
                outcome: outcome.into(),
                acknowledged: false,
                sent_to: None,
                screen: None,
                received_at: Some(crate::pause::now()),
            });
        }
    }
}

pub fn short_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_owned()
}
pub fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

impl Report {
    pub fn prefix<'a>(&'a self, reports: &[Report]) -> &'a str {
        let len = reports
            .iter()
            .filter(|r| r.id != self.id)
            .map(|r| {
                r.id.bytes()
                    .zip(self.id.bytes())
                    .take_while(|(a, b)| a == b)
                    .count()
                    + 1
            })
            .max()
            .unwrap_or(0)
            .max(8)
            .min(self.id.len());
        &self.id[..len]
    }
    pub fn public(&self, reports: &[Report]) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap();
        value["id"] = serde_json::json!(self.prefix(reports));
        value["ticket"] = serde_json::json!(self.ticket.as_deref().map(short));
        value
    }
}
impl Ticket {
    pub fn public(&self) -> serde_json::Value {
        let mut value = serde_json::to_value(self).unwrap();
        value["id"] = serde_json::json!(short(&self.id));
        value
    }
}
