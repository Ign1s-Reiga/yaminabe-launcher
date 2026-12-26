use std::io::SeekFrom;
use std::path::Path;
use std::time::{Duration, Instant};

use reqwest::header::{CONTENT_RANGE, LOCATION, RANGE};
use reqwest::{Client, RequestBuilder, Response, StatusCode};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;
use yaminabe_launcher_shared::datamodels::DriveAccount;
use yaminabe_launcher_shared::error::Error;
use super::google::{self, GoogleClient};
use crate::http_utils::rejected_status;

const API_URL: &str = "https://www.googleapis.com";
const FOLDER_TYPE: &str = "application/vnd.google-apps.folder";
const FILE_FIELDS: &str = "id,name,size,sha1Checksum";

/// How long a request may take that carries no file.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a request is repeated while Google can't be reached or is busy.
const MAX_RETRIES: u32 = 4;

/// The size of one part of an upload, halved whenever one gets no answer, as on
/// a slow line. Google takes only multiples of the smallest.
const MAX_PART: u64 = 32 * MIN_PART;
const MIN_PART: u64 = 256 * 1024;

/// The user's Google Drive, of which only the launcher's own files are visible.
pub struct Drive {
    http: Client,
    client: GoogleClient,
    refresh_token: String,
    /// The access token and when to replace it.
    access: Mutex<Option<(String, Instant)>>,
    api_url: String,
    /// The wait before the first repeat of a request, doubled for each further one.
    pause: Duration,
}

/// Google sends 64-bit numbers as strings. A folder has neither size nor SHA-1.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFile {
    pub id: String,
    pub name: String,
    pub size: Option<String>,
    #[serde(rename = "sha1Checksum")]
    pub sha1: Option<String>,
}

/// Where an upload goes.
pub enum Target<'a> {
    New { folder: &'a str, name: &'a str },
    /// The file with this ID gets new content.
    Replace(&'a str),
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct NewFile<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mime_type: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parents: Option<[&'a str; 1]>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileList {
    files: Vec<DriveFile>,
    next_page_token: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct About {
    user: AboutUser,
    storage_quota: StorageQuota,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AboutUser {
    #[serde(default)]
    email_address: String,
}

/// `limit` is absent for an account without one.
#[derive(Deserialize)]
struct StorageQuota {
    usage: String,
    limit: Option<String>,
}

impl About {
    fn into_account(self) -> Result<DriveAccount, Error> {
        let number = |s: String| s.parse::<u64>().map_err(|_| Error::Invalid(format!("Google Drive's size '{s}'")));
        Ok(DriveAccount {
            email: self.user.email_address,
            used: number(self.storage_quota.usage)?,
            limit: self.storage_quota.limit.map(number).transpose()?,
        })
    }
}

#[derive(Deserialize)]
struct ErrorResponse {
    error: ErrorBody,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    message: String,
    #[serde(default)]
    errors: Vec<ErrorItem>,
}

#[derive(Deserialize)]
struct ErrorItem {
    #[serde(default)]
    reason: String,
}

/// Why a request failed, and whether repeating it may help.
struct Failure {
    error: Error,
    retry: bool,
}

impl From<reqwest::Error> for Failure {
    fn from(e: reqwest::Error) -> Self {
        // Without the address: an upload's lets anyone who has it continue it.
        Failure { error: Error::NetworkError(e.without_url()), retry: true }
    }
}

/// Read a reply that is not a success.
async fn failure(resp: Response) -> Failure {
    let status = resp.status();
    let body = resp.json::<ErrorResponse>().await.ok().map(|r| r.error);
    let reason = body.as_ref().and_then(|b| b.errors.first()).map_or("", |e| e.reason.as_str());
    let retry = status.is_server_error()
        || matches!(status.as_u16(), 408 | 429)
        || matches!(reason, "rateLimitExceeded" | "userRateLimitExceeded");
    let error = match (reason, &body) {
        ("accessNotConfigured", _) => Error::Cloud(
            "the Google Drive API is not turned on in your Google project. Turn it on, wait a few minutes, \
             then check again."
                .into(),
        ),
        ("storageQuotaExceeded", _) => Error::Cloud("your Google Drive is full. Free some space, then try again.".into()),
        (_, Some(body)) if !retry && !body.message.is_empty() => Error::Cloud(body.message.clone()),
        _ => rejected_status(status, "Google Drive"),
    };
    Failure { error, retry }
}

/// A value inside the quotes of a search.
fn quoted(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\'', "\\'")
}

/// What one part of an upload got back.
enum Part {
    Done(DriveFile),
    /// Google has this many bytes so far.
    Received(u64),
}

impl Drive {
    pub(crate) fn new(http: Client, client: GoogleClient, refresh_token: String) -> Self {
        Drive {
            http,
            client,
            refresh_token,
            access: Mutex::new(None),
            api_url: API_URL.to_string(),
            pause: Duration::from_secs(1),
        }
    }

    /// Whose Drive this is and how full, which shows that the whole setup works.
    pub async fn account(&self) -> Result<DriveAccount, Error> {
        let about: About = self
            .json(|| {
                self.http
                    .get(format!("{}/drive/v3/about", self.api_url))
                    .query(&[("fields", "user(emailAddress),storageQuota(limit,usage)")])
            })
            .await?;
        about.into_account()
    }

    /// The files and folders in a folder, oldest first.
    pub async fn list(&self, folder: &str) -> Result<Vec<DriveFile>, Error> {
        self.search(&format!("'{}' in parents and trashed = false", quoted(folder))).await
    }

    /// The ID of a folder in `parent`, made if there is none. Drive allows two of
    /// one name, as when two computers make it at once. All of them then take the
    /// oldest.
    pub async fn ensure_folder(&self, parent: &str, name: &str) -> Result<String, Error> {
        let query = format!(
            "'{}' in parents and name = '{}' and mimeType = '{FOLDER_TYPE}' and trashed = false",
            quoted(parent),
            quoted(name)
        );
        if let Some(folder) = self.search(&query).await?.into_iter().next() {
            return Ok(folder.id);
        }
        let body = NewFile { name: Some(name), mime_type: Some(FOLDER_TYPE), parents: Some([parent]) };
        let made: DriveFile = self
            .json(|| {
                self.http.post(format!("{}/drive/v3/files", self.api_url)).query(&[("fields", FILE_FIELDS)]).json(&body)
            })
            .await?;
        Ok(self.search(&query).await?.into_iter().next().unwrap_or(made).id)
    }

    /// Delete a file for good, without the trash. One already gone is fine.
    pub async fn delete(&self, id: &str) -> Result<(), Error> {
        let url = format!("{}/drive/v3/files/{id}", self.api_url);
        self.send(&[StatusCode::NOT_FOUND], || self.http.delete(&url).timeout(REQUEST_TIMEOUT)).await?;
        Ok(())
    }

    /// The content of a small file, such as the registry.
    pub async fn read(&self, id: &str) -> Result<Vec<u8>, Error> {
        let resp = self.send(&[], || self.content(id).timeout(REQUEST_TIMEOUT)).await?;
        Ok(resp.bytes().await.map_err(Error::InvalidResponse)?.to_vec())
    }

    /// Download a file of `size` bytes to the new file `to`, going on where it
    /// stopped after a break. `progress` gets the bytes so far. Whether the
    /// content is right is for the caller to check, as unpacking an archive does.
    pub async fn download(&self, id: &str, size: u64, to: &Path, progress: impl Fn(u64)) -> Result<(), Error> {
        let mut file = tokio::fs::File::create_new(to).await?;
        let downloaded = self.download_into(id, size, &mut file, progress).await;
        drop(file);
        if downloaded.is_err() {
            tokio::fs::remove_file(to).await.ok();
        }
        downloaded
    }

    async fn download_into(
        &self,
        id: &str,
        size: u64,
        file: &mut tokio::fs::File,
        progress: impl Fn(u64),
    ) -> Result<(), Error> {
        let mut done = 0u64;
        let mut failures = 0;
        while done < size {
            let mut resp = self.send(&[], || self.content(id).header(RANGE, format!("bytes={done}-"))).await?;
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
                self.wait(failures).await;
            }
        }
        file.sync_all().await?;
        Ok(())
    }

    fn content(&self, id: &str) -> RequestBuilder {
        self.http.get(format!("{}/drive/v3/files/{id}", self.api_url)).query(&[("alt", "media")])
    }

    /// Upload `size` bytes of `source` in parts, going on where it stopped after
    /// a break. `progress` gets the bytes so far. Google's SHA-1 of what it
    /// received must be `sha1`.
    pub async fn upload(
        &self,
        target: Target<'_>,
        source: &mut (impl AsyncRead + AsyncSeek + Unpin),
        size: u64,
        sha1: &str,
        progress: impl Fn(u64),
    ) -> Result<DriveFile, Error> {
        let session = self.start_upload(target, size).await?;
        let mut done = 0u64;
        let mut failures = 0;
        let mut part_size = MAX_PART;
        // After a break Google is asked first how much it has.
        let mut ask = false;
        loop {
            let answer = if ask || size == 0 {
                self.put_part(&session, format!("bytes */{size}"), Vec::new()).await
            } else {
                let len = part_size.min(size - done);
                let mut part = vec![0; len as usize];
                source.seek(SeekFrom::Start(done)).await?;
                source.read_exact(&mut part).await?;
                self.put_part(&session, format!("bytes {done}-{}/{size}", done + len - 1), part).await
            };
            match answer {
                Ok(Part::Done(file)) => {
                    progress(size);
                    return match &file.sha1 {
                        Some(hex) if hex.eq_ignore_ascii_case(sha1) => Ok(file),
                        other => Err(Error::ChecksumMismatch {
                            resource: file.name,
                            sha1: sha1.to_string(),
                            hex: other.clone().unwrap_or_default(),
                        }),
                    };
                }
                Ok(Part::Received(received)) => {
                    ask = false;
                    if received > done && received < size {
                        failures = 0;
                    } else {
                        failures += 1;
                        if received >= size || failures > MAX_RETRIES {
                            return Err(Error::Cloud("the upload does not get on. Try again later.".into()));
                        }
                    }
                    done = received;
                    progress(done);
                }
                Err(e) => {
                    failures += 1;
                    if !e.retry || failures > MAX_RETRIES {
                        return Err(e.error);
                    }
                    ask = true;
                    part_size = (part_size / 2).max(MIN_PART);
                    self.wait(failures).await;
                }
            }
        }
    }

    /// Announce an upload and return the address its parts go to.
    async fn start_upload(&self, target: Target<'_>, size: u64) -> Result<String, Error> {
        let files = format!("{}/upload/drive/v3/files", self.api_url);
        let (new, id, body) = match target {
            Target::New { folder, name } => {
                (true, "", NewFile { name: Some(name), parents: Some([folder]), ..Default::default() })
            }
            Target::Replace(id) => (false, id, NewFile::default()),
        };
        let resp = self
            .send(&[], || {
                let request = if new { self.http.post(&files) } else { self.http.patch(format!("{files}/{id}")) };
                request
                    .query(&[("uploadType", "resumable"), ("fields", FILE_FIELDS)])
                    .header("X-Upload-Content-Length", size)
                    .json(&body)
                    .timeout(REQUEST_TIMEOUT)
            })
            .await?;
        resp.headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
            .ok_or_else(|| Error::Cloud("Google did not say where to upload to.".into()))
    }

    async fn put_part(&self, session: &str, range: String, part: Vec<u8>) -> Result<Part, Failure> {
        let resp = self.http.put(session).header(CONTENT_RANGE, range).body(part).send().await?;
        if resp.status() == StatusCode::PERMANENT_REDIRECT {
            // "bytes=0-42" stands for 43 bytes; no header, for none yet.
            let last = resp.headers().get(RANGE).and_then(|v| v.to_str().ok()).and_then(|v| v.rsplit('-').next()?.parse().ok());
            return Ok(Part::Received(last.map_or(0, |last: u64| last + 1)));
        }
        if !resp.status().is_success() {
            return Err(failure(resp).await);
        }
        Ok(Part::Done(resp.json().await?))
    }

    async fn search(&self, query: &str) -> Result<Vec<DriveFile>, Error> {
        let fields = format!("nextPageToken,files({FILE_FIELDS})");
        let mut found = Vec::new();
        let mut page: Option<String> = None;
        loop {
            let list: FileList = self
                .json(|| {
                    let request = self.http.get(format!("{}/drive/v3/files", self.api_url)).query(&[
                        ("q", query),
                        ("orderBy", "createdTime"),
                        ("pageSize", "1000"),
                        ("fields", &fields),
                    ]);
                    match &page {
                        Some(page) => request.query(&[("pageToken", page)]),
                        None => request,
                    }
                })
                .await?;
            found.extend(list.files);
            page = list.next_page_token;
            if page.is_none() {
                return Ok(found);
            }
        }
    }

    async fn json<T: serde::de::DeserializeOwned>(&self, build: impl Fn() -> RequestBuilder) -> Result<T, Error> {
        let resp = self.send(&[], || build().timeout(REQUEST_TIMEOUT)).await?;
        resp.json().await.map_err(Error::InvalidResponse)
    }

    /// Send a request, repeating it while Google can't be reached or is busy.
    /// Statuses in `fine` are returned like a success.
    async fn send(&self, fine: &[StatusCode], build: impl Fn() -> RequestBuilder) -> Result<Response, Error> {
        let mut failures = 0;
        let mut renewed = false;
        loop {
            let failed = match self.try_send(&build).await {
                Ok(resp) if resp.status().is_success() || fine.contains(&resp.status()) => return Ok(resp),
                // The token can end early, as when the computer's clock is changed.
                Ok(resp) if resp.status() == StatusCode::UNAUTHORIZED && !renewed => {
                    renewed = true;
                    *self.access.lock().await = None;
                    continue;
                }
                Ok(resp) => failure(resp).await,
                Err(e) => e,
            };
            failures += 1;
            if !failed.retry || failures > MAX_RETRIES {
                return Err(failed.error);
            }
            self.wait(failures).await;
        }
    }

    async fn try_send(&self, build: impl Fn() -> RequestBuilder) -> Result<Response, Failure> {
        let token = self.access_token().await.map_err(|error| Failure { retry: error.is_inconclusive(), error })?;
        Ok(build().bearer_auth(token).send().await?)
    }

    async fn access_token(&self) -> Result<String, Error> {
        let mut access = self.access.lock().await;
        if let Some((token, until)) = access.as_ref()
            && Instant::now() < *until
        {
            return Ok(token.clone());
        }
        let (token, lifetime) = google::renew(&self.http, &self.client, &self.refresh_token).await?;
        // Replaced a little early, so that it does not end on the way.
        *access = Some((token.clone(), Instant::now() + lifetime.saturating_sub(Duration::from_secs(60))));
        Ok(token)
    }

    async fn wait(&self, failures: u32) {
        tokio::time::sleep(self.pause * 2u32.pow(failures.saturating_sub(1))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_utils::sha1_hex;
    use std::io::Cursor;
    use std::path::PathBuf;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    /// A Drive whose requests get `replies` one after the other. `{base}` in one
    /// stands for its address, and an empty one breaks the connection. The task
    /// returns the requests' heads.
    async fn fake(replies: Vec<String>) -> (Drive, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let client = GoogleClient::from_file(
            br#"{"installed":{"client_id":"1.apps.googleusercontent.com","client_secret":"s"}}"#,
        )
        .unwrap();
        let mut drive = Drive::new(Client::new(), client, "refresh".into());
        drive.api_url = base.clone();
        drive.pause = Duration::from_millis(1);
        drive.access = Mutex::new(Some(("token".into(), Instant::now() + Duration::from_secs(3600))));
        let server = tokio::spawn(async move {
            let mut heads = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let end = loop {
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        break end;
                    }
                    assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
                };
                let head = String::from_utf8(request[..end].to_vec()).unwrap();
                let length = header(&head, "content-length").map_or(0, |v| v.parse::<usize>().unwrap());
                while request.len() < end + 4 + length {
                    assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
                }
                stream.write_all(reply.replace("{base}", &base).as_bytes()).await.unwrap();
                heads.push(head);
            }
            heads
        });
        (drive, server)
    }

    fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
        head.lines().filter_map(|l| l.split_once(": ")).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
    }

    fn reply(status: &str, headers: &str, body: &str) -> String {
        format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
    }

    fn ok(body: &str) -> String {
        reply("200 OK", "", body)
    }

    fn file(id: &str, sha1: &str) -> String {
        format!(r#"{{"id":"{id}","name":"a","size":"1","sha1Checksum":"{sha1}"}}"#)
    }

    fn temp_file(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("yaminabe-drive-{name}-{}", std::process::id()));
        std::fs::remove_file(&path).ok();
        path
    }

    #[tokio::test]
    async fn an_upload_goes_on_after_a_break() {
        let data: Vec<u8> = (0..1_000_000u32).map(|i| i as u8).collect();
        let sha1 = sha1_hex(&data);
        let (drive, server) = fake(vec![
            reply("200 OK", "Location: {base}/session\r\n", ""),
            String::new(),
            reply("308 Resume Incomplete", "Range: bytes=0-262143\r\n", ""),
            reply("201 Created", "", &file("new", &sha1)),
        ])
        .await;
        let target = Target::New { folder: "parent", name: "saves-1.tar.gz" };
        let made = drive.upload(target, &mut Cursor::new(data), 1_000_000, &sha1, |_| {}).await.unwrap();
        assert_eq!(made.id, "new");
        let heads = server.await.unwrap();
        assert!(heads[0].starts_with("POST /upload/drive/v3/files?uploadType=resumable"), "{}", heads[0]);
        assert_eq!(header(&heads[0], "authorization"), Some("Bearer token"));
        assert_eq!(header(&heads[1], "content-range"), Some("bytes 0-999999/1000000"));
        assert_eq!(header(&heads[2], "content-range"), Some("bytes */1000000"));
        assert_eq!(header(&heads[3], "content-range"), Some("bytes 262144-999999/1000000"));
        // The address alone allows the upload, so the token is not sent there.
        assert_eq!(header(&heads[1], "authorization"), None);
    }

    #[tokio::test]
    async fn an_upload_that_arrived_differently_is_an_error() {
        let (drive, server) = fake(vec![
            reply("200 OK", "Location: {base}/session\r\n", ""),
            ok(&file("registry", "0000")),
        ])
        .await;
        let failed = drive.upload(Target::Replace("registry"), &mut Cursor::new(b"{}".to_vec()), 2, "1111", |_| {}).await;
        assert!(matches!(failed, Err(Error::ChecksumMismatch { .. })), "{failed:?}");
        assert!(server.await.unwrap()[0].starts_with("PATCH /upload/drive/v3/files/registry?"));
    }

    #[tokio::test]
    async fn an_upload_that_gets_nowhere_ends() {
        let mut replies = vec![reply("200 OK", "Location: {base}/session\r\n", "")];
        replies.extend((0..=MAX_RETRIES).map(|_| reply("308 Resume Incomplete", "", "")));
        let (drive, server) = fake(replies).await;
        let failed = drive.upload(Target::Replace("r"), &mut Cursor::new(b"{}".to_vec()), 2, "", |_| {}).await;
        assert!(matches!(failed, Err(Error::Cloud(_))), "{failed:?}");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_download_goes_on_after_a_break() {
        let cut = "HTTP/1.1 206 Partial Content\r\nContent-Length: 10\r\nConnection: close\r\n\r\n01234";
        let (drive, server) = fake(vec![cut.into(), reply("206 Partial Content", "", "56789")]).await;
        let to = temp_file("resume");
        drive.download("id", 10, &to, |_| {}).await.unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"0123456789");
        std::fs::remove_file(&to).unwrap();
        let heads = server.await.unwrap();
        assert!(heads[0].starts_with("GET /drive/v3/files/id?alt=media "), "{}", heads[0]);
        assert_eq!(header(&heads[1], "range"), Some("bytes=5-"));
    }

    #[tokio::test]
    async fn a_download_starts_over_when_it_gets_the_whole_file_again() {
        let cut = "HTTP/1.1 206 Partial Content\r\nContent-Length: 10\r\nConnection: close\r\n\r\n01234";
        let (drive, server) = fake(vec![cut.into(), ok("abcdefghij")]).await;
        let to = temp_file("again");
        drive.download("id", 10, &to, |_| {}).await.unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"abcdefghij");
        std::fs::remove_file(&to).unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_download_of_the_wrong_size_leaves_nothing() {
        let (drive, server) = fake(vec![reply("206 Partial Content", "", "0123456789")]).await;
        let to = temp_file("large");
        assert!(matches!(drive.download("id", 5, &to, |_| {}).await, Err(Error::Cloud(_))));
        assert!(!to.exists());
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_list_is_read_page_by_page() {
        let (drive, server) = fake(vec![
            ok(&format!(r#"{{"nextPageToken":"p2","files":[{}]}}"#, file("1", ""))),
            // Google is busy once in between.
            reply("403 Forbidden", "", r#"{"error":{"errors":[{"reason":"userRateLimitExceeded"}]}}"#),
            ok(r#"{"files":[{"id":"2","name":"folder"}]}"#),
        ])
        .await;
        let files = drive.list("it's").await.unwrap();
        assert_eq!(files.iter().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["1", "2"]);
        let heads = server.await.unwrap();
        assert!(heads[0].contains("it%5C%27s"), "{}", heads[0]);
        assert!(heads[2].contains("pageToken=p2"), "{}", heads[2]);
    }

    #[tokio::test]
    async fn two_folders_of_one_name_give_the_oldest() {
        let (drive, server) = fake(vec![
            ok(r#"{"files":[]}"#),
            ok(r#"{"id":"mine","name":"f"}"#),
            ok(r#"{"files":[{"id":"older","name":"f"},{"id":"mine","name":"f"}]}"#),
        ])
        .await;
        assert_eq!(drive.ensure_folder("root", "f").await.unwrap(), "older");
        assert!(server.await.unwrap()[1].starts_with("POST /drive/v3/files?"));
    }

    #[tokio::test]
    async fn refusals_are_explained_and_not_repeated() {
        let refused = |reason: &str| {
            reply("403 Forbidden", "", &format!(r#"{{"error":{{"message":"Google says","errors":[{{"reason":"{reason}"}}]}}}}"#))
        };
        for (reason, text) in [("accessNotConfigured", "not turned on"), ("storageQuotaExceeded", "is full"), ("other", "Google says")] {
            let (drive, server) = fake(vec![refused(reason)]).await;
            let error = drive.read("id").await.unwrap_err().to_string();
            assert!(error.contains(text), "{reason}: {error}");
            server.await.unwrap();
        }
    }

    #[tokio::test]
    async fn deleting_a_file_that_is_gone_is_fine() {
        let (drive, server) = fake(vec![reply("404 Not Found", "", "")]).await;
        drive.delete("id").await.unwrap();
        assert!(server.await.unwrap()[0].starts_with("DELETE /drive/v3/files/id "));
    }

    #[test]
    fn an_account_is_read() {
        let about = |text: &str| serde_json::from_str::<About>(text).unwrap().into_account().unwrap();
        let limited = about(r#"{"user":{"emailAddress":"a@b.c"},"storageQuota":{"limit":"16106127360","usage":"5"}}"#);
        assert_eq!((limited.email.as_str(), limited.used, limited.limit), ("a@b.c", 5, Some(16_106_127_360)));
        assert_eq!(about(r#"{"user":{},"storageQuota":{"usage":"5"}}"#).limit, None);
    }
}
