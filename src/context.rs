use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Usage {
    pub percent: Option<f64>,
}

pub fn read(home: &Path, execution: &str) -> Option<Usage> {
    serde_json::from_slice(
        &std::fs::read(home.join("agents").join(execution).join("context.json")).ok()?,
    )
    .ok()
}
