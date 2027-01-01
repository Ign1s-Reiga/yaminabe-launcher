use std::io::SeekFrom;
use std::path::Path;
use std::time::Duration;

use percent_encoding::percent_decode_str;
use quick_xml::escape::resolve_predefined_entity;
use quick_xml::events::Event;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, RANGE};
use reqwest::{Body, Client, Method, RequestBuilder, Response, StatusCode, Url};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt};
use yaminabe_launcher_shared::error::Error;
use super::http::{self, Failure, MAX_RETRIES, REQUEST_TIMEOUT};
use super::storage::{CloudFile, OWN_FOLDER, Target, check_id, is_left_over, name_in, places, stamped_after};
use crate::http_utils::rejected_status;

/// How much of a file is handed over at once, and how long the server may take for it.
const PART: usize = 256 * 1024;
const PART_TIMEOUT: Duration = Duration::from_secs(60);

/// How long the server may take to store a file that it has received.
const STORE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

const ASK_FOR_TYPES: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/></D:prop></D:propfind>"#;

/// The launcher's folder on a WebDAV server, such as Nextcloud or a NAS.
pub struct WebDav {
    http: Client,
    /// Without the limit for each answer, as that of an upload comes only at its end.
    uploads: Client,
    picked: Url,
    own: Url,
    user: String,
    password: String,
    /// The wait before the first repeat of a request, doubled for each further one.
    pause: Duration,
}

/// Read the address of a folder on a WebDAV server.
pub fn parse_address(address: &str) -> Result<Url, Error> {
    let invalid = |why: &str| Error::Invalid(format!("the server's address {why}"));
    let url = Url::parse(address.trim()).map_err(|e| invalid(&format!("cannot be read: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") || url.host().is_none() {
        return Err(invalid("has to begin with https:// or http://"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("must not hold the user name or password"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(invalid("must not have a '?' or '#'"));
    }
    Ok(url)
}

/// The address of `path` below the folder `url`.
fn below(url: &Url, path: &str) -> Url {
    let mut url = url.clone();
    url.path_segments_mut().expect("an address with a host").pop_if_empty().extend(path.split('/'));
    url
}

fn refusal(status: StatusCode) -> Failure {
    let explained = match status.as_u16() {
        401 => "the WebDAV server did not accept the user name or password.",
        403 => "the WebDAV server does not allow this user to do that.",
        404 | 409 => "the file or folder is not on the WebDAV server.",
        405 | 501 => "this address is not a WebDAV folder.",
        413 => "the WebDAV server does not take files of this size. Raise its limit for uploads.",
        423 => "the file is locked on the WebDAV server.",
        507 => "the WebDAV server is full. Free some space, then try again.",
        _ => "",
    };
    let error = if explained.is_empty() {
        rejected_status(status, "the WebDAV server")
    } else {
        Error::Cloud(explained.into())
    };
    let retry = matches!(status.as_u16(), 408 | 423 | 429 | 500 | 502 | 503 | 504);
    Failure { error, retry }
}

impl WebDav {
    pub fn new(http: Client, address: &str, user: String, password: String) -> Result<Self, Error> {
        let picked = parse_address(address)?;
        // Giving the address of the launcher's own folder on another computer means the same.
        let is_own = picked
            .path_segments()
            .and_then(|parts| parts.filter(|part| !part.is_empty()).next_back())
            .is_some_and(|part| percent_decode_str(part).decode_utf8_lossy() == OWN_FOLDER);
        let own = below(&picked, if is_own { "" } else { OWN_FOLDER });
        let uploads = Client::builder().connect_timeout(Duration::from_secs(20)).build()?;
        Ok(WebDav { http, uploads, picked, own, user, password, pause: Duration::from_secs(1) })
    }

    /// Repeats without waiting.
    #[cfg(test)]
    pub fn for_test(address: &str) -> Self {
        let server = WebDav::new(Client::new(), address, "user".into(), "password".into()).unwrap();
        WebDav { pause: Duration::from_millis(1), ..server }
    }

    fn url(&self, id: &str) -> Result<Url, Error> {
        check_id(id)?;
        Ok(below(&self.own, id))
    }

    fn request(&self, method: &str, url: &Url) -> RequestBuilder {
        let method = Method::from_bytes(method.as_bytes()).expect("a method");
        self.http.request(method, url.clone()).basic_auth(&self.user, Some(&self.password))
    }

    /// Send a request, repeating it while the server can't be reached or is busy.
    /// Statuses in `fine` are returned like a success.
    async fn send(&self, fine: &[u16], build: impl Fn() -> RequestBuilder) -> Result<Response, Error> {
        let mut failures = 0;
        loop {
            let failed = match build().send().await {
                Ok(resp) if resp.status().is_success() || fine.contains(&resp.status().as_u16()) => return Ok(resp),
                Ok(resp) => refusal(resp.status()),
                Err(e) => Failure::from(e),
            };
            failures += 1;
            if !failed.retry || failures > MAX_RETRIES {
                return Err(failed.error);
            }
            http::wait(self.pause, failures).await;
        }
    }

    /// Ask for what is at `url`, and with `depth` "1" also for what is in it. `None` if
    /// nothing is there.
    async fn find(&self, url: &Url, depth: &str) -> Result<Option<Vec<Found>>, Error> {
        let resp = self
            .send(&[404], || {
                self.request("PROPFIND", url)
                    .header("Depth", depth)
                    .header(CONTENT_TYPE, "application/xml")
                    .body(ASK_FOR_TYPES)
                    .timeout(REQUEST_TIMEOUT)
            })
            .await?;
        match resp.status() {
            StatusCode::NOT_FOUND => Ok(None),
            StatusCode::MULTI_STATUS => read_found(&resp.text().await.map_err(Error::InvalidResponse)?).map(Some),
            // Such as a web page.
            _ => Err(refusal(StatusCode::METHOD_NOT_ALLOWED).error),
        }
    }

    async fn make_folder(&self, url: &Url) -> Result<(), Error> {
        // 405 says that it is there, as after an answer that was lost.
        self.send(&[405], || self.request("MKCOL", url).timeout(REQUEST_TIMEOUT)).await?;
        Ok(())
    }

    pub async fn prepare(&self) -> Result<(), Error> {
        let own = below(&self.own, "");
        if self.find(&own, "0").await?.is_some() {
            return Ok(());
        }
        if self.find(&below(&self.picked, ""), "0").await?.is_none() {
            return Err(Error::Cloud("there is no folder at this address on the WebDAV server.".into()));
        }
        self.make_folder(&own).await
    }

    pub async fn list(&self, folder: &str) -> Result<Vec<CloudFile>, Error> {
        let url = self.url(folder)?;
        let found = self.find(&url, "1").await?.ok_or_else(|| refusal(StatusCode::NOT_FOUND).error)?;
        let itself = folder.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
        let mut files: Vec<CloudFile> = found
            .into_iter()
            // The folder is in its own list. No other file has its name, as each has a stamp.
            .filter(|found| found.stored != itself)
            .filter_map(|Found { stored, is_folder }| {
                let name = name_in(&stored)?.to_string();
                Some(CloudFile { id: format!("{folder}{stored}{}", if is_folder { "/" } else { "" }), name, sha1: None })
            })
            .collect();
        files.sort_unstable_by(|a, b| a.id.cmp(&b.id));
        Ok(files)
    }

    pub async fn create_folder(&self, parent: &str, name: &str) -> Result<String, Error> {
        let id = format!("{parent}{}/", stamped_after(name, &self.list(parent).await?)?);
        self.make_folder(&self.url(&id)?).await?;
        Ok(id)
    }

    pub async fn delete(&self, id: &str) -> Result<(), Error> {
        self.delete_at(&self.url(id)?).await
    }

    pub async fn remove_left_overs(&self, folder: &str, name: Option<&str>) -> Result<(), Error> {
        let mut all = Ok(());
        for Found { stored, .. } in self.find(&self.url(folder)?, "1").await?.unwrap_or_default() {
            if is_left_over(&stored, name) {
                all = all.and(self.delete_at(&below(&self.own, &format!("{folder}{stored}"))).await);
            }
        }
        all
    }

    async fn delete_at(&self, url: &Url) -> Result<(), Error> {
        let resp = self.send(&[404], || self.request("DELETE", url).timeout(REQUEST_TIMEOUT)).await?;
        // The server could not delete all that is in a folder.
        if resp.status() == StatusCode::MULTI_STATUS {
            return Err(Error::Cloud("the WebDAV server could not delete everything. Try again.".into()));
        }
        Ok(())
    }

    pub async fn read(&self, id: &str) -> Result<Vec<u8>, Error> {
        let url = self.url(id)?;
        let resp = self.send(&[], || self.request("GET", &url).timeout(REQUEST_TIMEOUT)).await?;
        Ok(resp.bytes().await.map_err(Error::InvalidResponse)?.to_vec())
    }

    pub async fn download(&self, id: &str, size: u64, to: &Path, progress: impl Fn(u64)) -> Result<(), Error> {
        let url = &self.url(id)?;
        http::download(to, size, self.pause, progress, |done| async move {
            self.send(&[], || self.request("GET", url).header(RANGE, format!("bytes={done}-"))).await
        })
        .await
    }

    // shortcut: starts over after a break, as WebDAV has no uploads in parts; use
    // Nextcloud's own ones if large archives on slow lines matter.
    pub async fn upload(
        &self,
        target: Target<'_>,
        source: &mut (impl AsyncRead + AsyncSeek + Unpin),
        size: u64,
        _sha1: &str,
        progress: impl Fn(u64),
    ) -> Result<String, Error> {
        let (part, id) = places(target)?;
        let (part, to) = (below(&self.own, &part), self.url(&id)?);
        let mut failures = 0;
        while let Err(failed) = self.put(&part, source, size, &progress).await {
            failures += 1;
            if !failed.retry || failures > MAX_RETRIES {
                self.request("DELETE", &part).timeout(REQUEST_TIMEOUT).send().await.ok();
                return Err(failed.error);
            }
            http::wait(self.pause, failures).await;
        }
        // Some servers keep what they got of an upload that broke off.
        let stored = self.size_of(&part).await?;
        if stored.is_some_and(|stored| stored != size) {
            self.delete_at(&part).await?;
            return Err(Error::Cloud("the upload did not arrive whole. Try again.".into()));
        }
        let moved = self
            .send(&[404], || {
                self.request("MOVE", &part)
                    .header("Destination", to.as_str())
                    .header("Overwrite", "T")
                    .timeout(REQUEST_TIMEOUT)
            })
            .await?;
        // It may have been moved already, by a request whose answer was lost.
        let is_gone = moved.status() == StatusCode::NOT_FOUND;
        if is_gone && (matches!(target, Target::Replace(_)) || self.find(&to, "0").await?.is_none()) {
            return Err(Error::Cloud("the upload got lost on the WebDAV server. Try again.".into()));
        }
        Ok(id)
    }

    async fn size_of(&self, url: &Url) -> Result<Option<u64>, Error> {
        let resp = self.send(&[], || self.request("HEAD", url).timeout(REQUEST_TIMEOUT)).await?;
        Ok(resp.headers().get(CONTENT_LENGTH).and_then(|size| size.to_str().ok()?.parse().ok()))
    }

    async fn put(
        &self,
        url: &Url,
        source: &mut (impl AsyncRead + AsyncSeek + Unpin),
        size: u64,
        progress: impl Fn(u64),
    ) -> Result<(), Failure> {
        let slow = || Failure { error: Error::Cloud("the WebDAV server takes too long for the upload.".into()), retry: true };
        let broken = |e: std::io::Error| Failure { error: e.into(), retry: false };
        source.seek(SeekFrom::Start(0)).await.map_err(broken)?;
        let (parts, received) = tokio::sync::mpsc::channel::<std::io::Result<Vec<u8>>>(1);
        let body = futures_util::stream::unfold(received, |mut received| async move {
            let part = received.recv().await?;
            Some((part, received))
        });
        let request = self
            .uploads
            .put(url.clone())
            .basic_auth(&self.user, Some(&self.password))
            .header(CONTENT_LENGTH, size)
            .body(Body::wrap_stream(body))
            .send();
        tokio::pin!(request);
        let feed = async {
            let mut done = 0;
            while done < size {
                let mut part = vec![0; PART.min((size - done) as usize)];
                source.read_exact(&mut part).await.map_err(broken)?;
                done += part.len() as u64;
                match tokio::time::timeout(PART_TIMEOUT, parts.send(Ok(part))).await {
                    Err(_) => return Err(slow()),
                    // The server has answered already.
                    Ok(Err(_)) => break,
                    Ok(Ok(())) => progress(done),
                }
            }
            drop(parts);
            Ok(())
        };
        let answer = tokio::select! {
            answer = &mut request => answer,
            fed = feed => {
                fed?;
                tokio::time::timeout(STORE_TIMEOUT, request).await.map_err(|_| slow())?
            }
        };
        let status = answer?.status();
        if status.is_success() { Ok(()) } else { Err(refusal(status)) }
    }
}

/// A file or folder that the server lists.
struct Found {
    /// The last part of its path.
    stored: String,
    is_folder: bool,
}

/// Read the answer to a PROPFIND.
fn read_found(xml: &str) -> Result<Vec<Found>, Error> {
    let invalid = |e: &dyn std::fmt::Display| Error::Cloud(format!("the WebDAV server's list cannot be read: {e}"));
    let mut reader = quick_xml::Reader::from_str(xml);
    let (mut found, mut href, mut is_folder, mut in_href) = (Vec::new(), String::new(), false, false);
    loop {
        match reader.read_event().map_err(|e| invalid(&e))? {
            Event::Start(tag) | Event::Empty(tag) => match tag.local_name().as_ref() {
                b"response" => (href, is_folder) = (String::new(), false),
                b"href" => in_href = true,
                b"collection" => is_folder = true,
                _ => {}
            },
            Event::Text(text) if in_href => href += &text.decode().map_err(|e| invalid(&e))?,
            Event::GeneralRef(entity) if in_href => match entity.resolve_char_ref().map_err(|e| invalid(&e))? {
                Some(c) => href.push(c),
                None => href += resolve_predefined_entity(&entity.decode().map_err(|e| invalid(&e))?).unwrap_or_default(),
            },
            Event::End(tag) => match tag.local_name().as_ref() {
                b"href" => in_href = false,
                b"response" => {
                    let last = href.trim().trim_end_matches('/').rsplit('/').next().unwrap_or_default();
                    found.push(Found { stored: percent_decode_str(last).decode_utf8_lossy().into_owned(), is_folder });
                }
                _ => {}
            },
            Event::Eof => return Ok(found),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::fake::{header, read_request};
    use std::io::Cursor;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    /// A server that gives `statuses` one after the other, and then the requests' heads.
    async fn fake(statuses: &[&str]) -> (WebDav, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let server = WebDav::for_test(&format!("http://{}/dav", listener.local_addr().unwrap()));
        let replies: Vec<String> =
            statuses.iter().map(|status| format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")).collect();
        let heads = tokio::spawn(async move {
            let mut heads = Vec::new();
            for reply in replies {
                let (mut stream, _) = listener.accept().await.unwrap();
                heads.push(read_request(&mut stream).await.0);
                stream.write_all(reply.as_bytes()).await.unwrap();
            }
            heads
        });
        (server, heads)
    }

    #[test]
    fn only_plain_web_addresses_are_taken() {
        for bad in ["nas", "ftp://nas/a", "https://me:secret@nas/a", "https://nas/a?b", "file:///c:/a"] {
            assert!(parse_address(bad).is_err(), "{bad}");
        }
        for (address, own) in [
            ("https://nas/dav", "https://nas/dav/Yaminabe%20Launcher"),
            (" http://nas:5005/dav/ ", "http://nas:5005/dav/Yaminabe%20Launcher"),
            ("https://nas", "https://nas/Yaminabe%20Launcher"),
        ] {
            assert_eq!(WebDav::for_test(address).own.as_str(), own);
            assert_eq!(WebDav::for_test(own).own.as_str().trim_end_matches('/'), own, "picked itself");
        }
    }

    #[test]
    fn a_list_is_read_in_every_dialect() {
        let xml = r#"<multistatus xmlns="DAV:"><response><href>https://nas/a%20b/c&amp;d&#33;/</href><propstat><prop>
            <resourcetype><collection/></resourcetype></prop></propstat></response>
            <x:response xmlns:x="DAV:"><x:href> /a%20b/%E9%8D%8B.json </x:href><x:propstat><x:prop><x:resourcetype/></x:prop>
            </x:propstat></x:response></multistatus>"#;
        let found: Vec<_> = read_found(xml).unwrap().into_iter().map(|f| (f.stored, f.is_folder)).collect();
        assert_eq!(found, [("c&d!".to_string(), true), ("鍋.json".to_string(), false)]);
        assert!(read_found("<a><b></a>").is_err());
    }

    #[tokio::test]
    async fn an_upload_starts_over_after_a_break() {
        // Another try, its size, and a move whose answer says that it was done before.
        let (server, heads) = fake(&["503 Busy", "201 Created", "200 OK", "201 Created"]).await;
        let target = Target::New { folder: "", name: "saves-1.tar.gz" };
        let id = server.upload(target, &mut Cursor::new(Vec::new()), 0, "", |_| {}).await.unwrap();
        let heads = heads.await.unwrap();
        assert!(heads[0].starts_with("PUT /dav/Yaminabe%20Launcher/part-"), "{}", heads[0]);
        assert_eq!(heads[0].lines().next(), heads[1].lines().next(), "to the same place");
        assert!(heads[3].starts_with("MOVE "), "{}", heads[3]);
        assert!(header(&heads[3], "destination").unwrap().ends_with(&id));
    }

    #[tokio::test]
    async fn a_wrong_password_is_explained_and_not_repeated() {
        let (server, heads) = fake(&["401 Unauthorized"]).await;
        let error = server.prepare().await.unwrap_err().to_string();
        assert!(error.contains("user name or password"), "{error}");
        assert_eq!(heads.await.unwrap().len(), 1);
    }
}
