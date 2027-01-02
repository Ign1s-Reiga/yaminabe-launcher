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
    /// How long it ran while the computer was awake.
    pub play_ms: u64,
    /// When the computer slept meanwhile.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slept: Vec<Sleep>,
}

/// A time in which the computer slept, in milliseconds since the Unix epoch.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Sleep {
    pub from: i64,
    pub to: i64,
}

impl PlaySession {
    /// How many milliseconds of it are in the time from `from` up to `to`.
    pub fn within(&self, from: i64, to: i64) -> u64 {
        let common = |start: i64, end: i64| u64::try_from(end.min(to).saturating_sub(start.max(from))).unwrap_or(0);
        let asleep: u64 = self.slept.iter().map(|s| common(s.from, s.to)).sum();
        let all_asleep: i64 = self.slept.iter().map(|s| s.to - s.from).sum();
        let end = self.started.saturating_add_unsigned(self.play_ms).saturating_add(all_asleep);
        common(self.started, end).saturating_sub(asleep)
    }
}

#[cfg(test)]
mod tests {
    use super::{PlaySession, Sleep};

    #[test]
    fn a_session_counts_for_each_day_it_touches() {
        let mut session = PlaySession { instance_id: "1".into(), name: "Pack".into(), started: 90, play_ms: 30, slept: vec![] };
        assert_eq!([(0, 100), (100, 200), (200, 300)].map(|(from, to)| session.within(from, to)), [10, 20, 0]);
        assert_eq!(session.within(0, 90), 0);
        session.slept = vec![Sleep { from: 95, to: 210 }];
        assert_eq!([(0, 100), (100, 200), (200, 300)].map(|(from, to)| session.within(from, to)), [5, 0, 25]);
        assert_eq!(session.within(i64::MIN, i64::MAX), 30);
    }
}
