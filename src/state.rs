use crate::session::Handle;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    pub role: String,
    pub cwd: PathBuf,
    pub execution: String,
    pub handle: Handle,
    pub socket: Option<PathBuf>,
    pub ready: bool,
    pub busy: bool,
    pub prompt: Option<String>,
    pub active: Option<String>,
    pub binary: Option<String>,
    #[serde(default)]
    pub paused: Option<String>,
    #[serde(default)]
    pub ticket_prompt: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ticket {
    pub id: String,
    pub cook: String,
    pub text: String,
    pub status: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Report {
    pub id: String,
    pub cook: String,
    pub ticket: String,
    pub text: String,
    pub outcome: String,
    pub acknowledged: bool,
    pub sent_to: Option<String>,
}
#[derive(Default, Debug, Serialize, Deserialize)]
pub struct State {
    pub agents: BTreeMap<String, Agent>,
    pub tickets: Vec<Ticket>,
    pub reports: Vec<Report>,
}
impl State {
    pub fn report(&mut self, ticket: &str, text: String, outcome: &str) {
        if self.reports.iter().any(|r| r.ticket == ticket) {
            return;
        }
        if let Some(t) = self.tickets.iter_mut().find(|t| t.id == ticket) {
            t.status = outcome.into();
            self.reports.push(Report {
                id: uuid::Uuid::new_v4().to_string(),
                cook: t.cook.clone(),
                ticket: t.id.clone(),
                text,
                outcome: outcome.into(),
                acknowledged: false,
                sent_to: None,
            });
        }
    }
}
