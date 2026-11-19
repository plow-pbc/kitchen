use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs::File,
    io::{BufRead, BufReader},
    path::Path,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub max: Option<u64>,
    pub percent: Option<u64>,
}
pub fn capacity(home: &Path, execution: &str) -> Option<u64> {
    let bytes = std::fs::read(
        home.join("agents")
            .join(execution)
            .join("context-window.json"),
    )
    .ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()?["max"].as_u64()
}
pub fn read(path: &Path, max: Option<u64>) -> Option<Usage> {
    let mut last = None;
    for line in BufReader::new(File::open(path).ok()?)
        .lines()
        .map_while(Result::ok)
    {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if value["type"] != "assistant" || !value["message"]["usage"].is_object() {
            continue;
        }
        let usage = &value["message"]["usage"];
        let input = [
            "input_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
        ]
        .iter()
        .map(|k| usage[k].as_u64().unwrap_or(0))
        .sum();
        last = Some(Usage {
            input,
            max,
            percent: max.filter(|m| *m > 0).map(|m| input * 100 / m),
        });
    }
    last
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn latest_assistant_context_includes_cache_not_output() {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), "{\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":1,\"cache_read_input_tokens\":19,\"output_tokens\":999}}}\n{\"type\":\"assistant\",\"message\":{\"usage\":{\"input_tokens\":2,\"cache_creation_input_tokens\":8,\"cache_read_input_tokens\":20}}}\n{unfinished").unwrap();
        let usage = read(file.path(), Some(100)).unwrap();
        assert_eq!(usage.input, 30);
        assert_eq!(usage.percent, Some(30));
    }
}
