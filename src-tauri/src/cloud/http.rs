use std::io::SeekFrom;
use std::path::Path;
use std::time::Duration;

use reqwest::{Response, StatusCode};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use yaminabe_launcher_shared::error::Error;

/// How long a request may take that carries no file.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a request is repeated while the server can't be reached or is busy.
pub const MAX_RETRIES: u32 = 4;

/// Why a request failed, and whether repeating it may help.
pub struct Failure {
    pub error: Error,
    pub retry: bool,
}

impl From<reqwest::Error> for Failure {
    fn from(e: reqwest::Error) -> Self {
        // Without the address: an upload's lets anyone who has it continue it.
        Failure { error: Error::NetworkError(e.without_url()), retry: true }
    }
}

/// Wait before a request is repeated: `pause`, doubled for each further failure.
pub async fn wait(pause: Duration, failures: u32) {
    tokio::time::sleep(pause * 2u32.pow(failures.saturating_sub(1))).await;
}

/// Download a file of `size` bytes to the new file `to`, going on where it stopped after
/// a break. `get` requests it from a byte on.
pub async fn download<F: Future<Output = Result<Response, Error>>>(
    to: &Path,
    size: u64,
    pause: Duration,
    progress: impl Fn(u64),
    get: impl Fn(u64) -> F,
) -> Result<(), Error> {
    let mut file = tokio::fs::File::create_new(to).await?;
    let downloaded = download_into(&mut file, size, pause, progress, get).await;
    drop(file);
    if downloaded.is_err() {
        tokio::fs::remove_file(to).await.ok();
    }
    downloaded
}

async fn download_into<F: Future<Output = Result<Response, Error>>>(
    file: &mut tokio::fs::File,
    size: u64,
    pause: Duration,
    progress: impl Fn(u64),
    get: impl Fn(u64) -> F,
) -> Result<(), Error> {
    let mut done = 0u64;
    let mut failures = 0;
    while done < size {
        let mut resp = get(done).await?;
        if resp.status() != StatusCode::PARTIAL_CONTENT && done > 0 {
            // The whole file again, so start over.
            file.set_len(0).await?;
            file.seek(SeekFrom::Start(0)).await?;
            done = 0;
        }
        let start = done;
        let broken = loop {
            match resp.chunk().await {
                Ok(Some(bytes)) => {
                    done += bytes.len() as u64;
                    if done > size {
                        return Err(Error::Cloud("the file is larger than it should be.".into()));
                    }
                    file.write_all(&bytes).await?;
                    progress(done);
                }
                Ok(None) => break None,
                Err(e) => break Some(Failure::from(e).error),
            }
        };
        if done < size {
            failures = if done > start { 1 } else { failures + 1 };
            if failures > MAX_RETRIES {
                return Err(broken.unwrap_or_else(|| Error::Cloud("the file is smaller than it should be.".into())));
            }
            wait(pause, failures).await;
        }
    }
    // `sync_all` alone drops the error of the last write.
    file.flush().await?;
    file.sync_all().await?;
    Ok(())
}
