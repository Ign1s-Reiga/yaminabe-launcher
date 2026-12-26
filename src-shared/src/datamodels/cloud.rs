use serde::{Deserialize, Serialize};

/// How far the user's own Google Drive connection is set up.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum GoogleDriveStatus {
    /// No OAuth client is imported yet.
    NotSetUp,
    SignedOut,
    SignedIn,
}

/// The Google account behind a working sign-in, with its Drive's size in bytes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DriveAccount {
    pub email: String,
    pub used: u64,
    /// Absent for an account without a limit.
    pub limit: Option<u64>,
}
