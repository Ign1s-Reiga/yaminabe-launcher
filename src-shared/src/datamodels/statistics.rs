use serde::{Deserialize, Serialize};

/// One time that an instance was played on this computer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaySession {
    pub instance_id: String,
    /// Its name then, as the instance can be renamed or deleted later.
    pub name: String,
    /// When the game started, in milliseconds since the Unix epoch.
    pub started: i64,
    pub play_ms: u64,
}

impl PlaySession {
    /// How many milliseconds of it are in the time from `from` up to `to`.
    pub fn within(&self, from: i64, to: i64) -> u64 {
        let end = self.started.saturating_add_unsigned(self.play_ms);
        u64::try_from(end.min(to) - self.started.max(from)).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::PlaySession;

    #[test]
    fn a_session_counts_for_each_day_it_touches() {
        let session = PlaySession { instance_id: "1".into(), name: "Pack".into(), started: 90, play_ms: 30 };
        assert_eq!([(0, 100), (100, 200), (200, 300)].map(|(from, to)| session.within(from, to)), [10, 20, 0]);
        assert_eq!(session.within(0, 90), 0);
    }
}
