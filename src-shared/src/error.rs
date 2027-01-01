use serde::Serialize;
use std::io;
use std::path::PathBuf;

#[derive(thiserror::Error, Debug)]
pub enum Error {
    /// Provided JSON data is invalid format.
    #[error("Failed to parse JSON data: {0}")]
    ParseJson(#[from] serde_json::Error),
    /// Directory or file is not exists.
    #[error("{0} is not exists.")]
    NotExists(String),
    /// No instance has the id, but `folder` could not be read and may be it.
    #[error("Instance '{id}' was not found, but the folder '{folder}' could not be read. {reason}")]
    InstanceUnreadable { id: String, folder: String, reason: String },
    /// Error occurred while I/O operation.
    #[error("{}", io_message(.0))]
    IO(#[from] io::Error),
    #[error("Unexpected or malformed data: {0}")]
    Invalid(String),
    /// Failure to connect, resolve DNS, or request timeout.
    #[error("Failed to fetch resource: {0}")]
    NetworkError(#[from] reqwest::Error),
    /// HTTP Request rejected by server.
    #[error("Server rejected request: {0} {1}")]
    HttpRequestRejected(u16, String),
    /// Server returned HTTP 429 — too many requests. Kept distinct from
    /// `HttpRequestRejected` so callers and the UI can message a rate limit
    /// specifically (e.g. "slow down / try again later").
    #[error("Rate limit exceeded for {0}")]
    RateLimitExceeded(String),
    /// Server returned invalid response.
    #[error("Malformed server response: {0}")]
    InvalidResponse(reqwest::Error),
    /// Checksum validation is failed.
    #[error("SHA1 mismatch for {resource}: expected {sha1}, got {hex}")]
    ChecksumMismatch {
        resource: String,
        sha1: String,
        hex: String,
    },
    /// Child process has exit with non-zero exit code.
    #[error("Child process failed: {0}")]
    ChildProcess(String),
    /// Unsupported operation.
    #[error("Unsupported: {0}")]
    Unsupported(String),
    /// Operation cannot proceed because the target is already doing exclusive work.
    #[error("Busy: {0}")]
    Busy(String),
    /// Authentication-flow failure (Microsoft / Xbox Live / Minecraft services).
    #[error("Authentication failed: {0}")]
    Auth(String),
    /// The Microsoft account signed in fine but does not own the game, which
    /// signing in again cannot change.
    #[error("This Microsoft account does not own Minecraft: Java Edition.")]
    GameNotOwned,
    /// Failure interacting with the OS credential store (keyring backend).
    /// Kept separate from `Auth` so a storage-layer problem doesn't get
    /// mislabelled as an authentication error.
    #[error("Credential storage failed: {0}")]
    Keyring(String),
    /// The storage of Cloud Sync refused a request or gave an unusable answer.
    #[error("Cloud Sync: {0}")]
    Cloud(String),
    /// Checking for, downloading or installing a launcher update.
    #[error("Update failed: {0}")]
    Update(String),
    /// A yaminabe room cannot be opened, joined or served.
    #[error("Yaminabe: {0}")]
    Room(String),
}

/// What went wrong with a file, saying what to do when Windows reports that a
/// sync app has not downloaded it or that another program holds it.
fn io_message(e: &io::Error) -> String {
    match e.raw_os_error().filter(|_| cfg!(windows)) {
        // The ERROR_CLOUD_FILE_* codes for a sync app that is closed, signed
        // out or offline, or gave up on the download.
        Some(code @ (362 | 386 | 388 | 389 | 393 | 395 | 398 | 404 | 426)) => format!(
            "The file is not downloaded to this computer, and the sync app could not get it. \
             Check that OneDrive, Dropbox or Google Drive is running and online, then try again (os error {code})"
        ),
        // Sharing and lock violation, a cloud file in use, and a file mapped to memory.
        Some(code @ (32 | 33 | 391 | 1224)) => format!(
            "Another program has the file open, such as a sync app, an antivirus or the game. \
             Wait a moment or close it, then try again (os error {code})"
        ),
        Some(code @ 5) => format!(
            "Windows refused access to the file. Another program, such as a sync app, may have it open, \
             or you may not have permission to change it (os error {code})"
        ),
        _ => format!("I/O error: {e}"),
    }
}

impl Error {
    /// Whether the error leaves open what the server makes of the request: it
    /// could not be reached, could not answer, or answered with something other
    /// than a refusal. Only a 401 or 403 status counts as a refusal, so an odd
    /// reply, such as a gateway's 400 or a proxy's 407, is not taken for one.
    pub fn is_inconclusive(&self) -> bool {
        match self {
            Error::NetworkError(_) | Error::RateLimitExceeded(_) | Error::InvalidResponse(_) => true,
            Error::HttpRequestRejected(status, _) => !matches!(status, 401 | 403),
            _ => false,
        }
    }
}

impl Serialize for Error {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

#[derive(thiserror::Error, Debug)]
pub enum InitializationError {
    #[error("Failed to resolve path: {0}")]
    PathResolution(String),
    #[error("Application directory constant already initialized: {0}")]
    AlreadyInitialized(String),
    #[error("Failed to create application directory: {0}")]
    CreateDir(#[from] io::Error),
}

impl From<PathBuf> for InitializationError {
    fn from(p: PathBuf) -> Self {
        InitializationError::AlreadyInitialized(p.display().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::Error;

    #[cfg(windows)]
    #[test]
    fn a_file_a_sync_app_holds_is_explained() {
        let message = |code| Error::IO(std::io::Error::from_raw_os_error(code)).to_string();
        assert!(message(362).contains("not downloaded"), "{}", message(362));
        assert!(message(32).contains("Another program has the file open"), "{}", message(32));
        assert!(message(5).contains("refused access"), "{}", message(5));
        assert!(message(2).starts_with("I/O error"), "{}", message(2));
    }

    #[test]
    fn a_refusal_is_conclusive() {
        assert!(!Error::Auth("refresh_token rejected (invalid_grant)".into()).is_inconclusive());
        assert!(!Error::HttpRequestRejected(401, String::new()).is_inconclusive());
        assert!(!Error::HttpRequestRejected(403, String::new()).is_inconclusive());
        assert!(!Error::GameNotOwned.is_inconclusive());
        assert!(!Error::Keyring("read failed".into()).is_inconclusive());
    }

    #[test]
    fn any_other_answer_is_inconclusive() {
        for status in [400, 404, 405, 407, 408, 429, 503] {
            assert!(Error::HttpRequestRejected(status, String::new()).is_inconclusive(), "{status}");
        }
        assert!(Error::RateLimitExceeded("api.minecraftservices.com".into()).is_inconclusive());
    }
}
