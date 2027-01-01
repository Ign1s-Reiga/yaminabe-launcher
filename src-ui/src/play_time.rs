/// A play time in words, as `3 h 20 min`.
pub fn play_time_text(play_ms: u64) -> String {
    match (play_ms / 3_600_000, play_ms / 60_000 % 60) {
        (0, 0) => "under 1 min".to_string(),
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}
