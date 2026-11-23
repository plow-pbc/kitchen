use chrono::Utc;

pub fn now() -> u64 {
    Utc::now().timestamp().max(0) as u64
}
