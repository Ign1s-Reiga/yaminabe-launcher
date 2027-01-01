use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use percent_encoding::percent_decode_str;
use reqwest::Url;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use super::drive::{APP_FOLDER, Drive};
use super::storage::Storage;
use super::webdav::WebDav;
use crate::http_utils::sha1_hex;

const FOLDER_TYPE: &str = "application/vnd.google-apps.folder";

/// A Google Drive in memory, reached over HTTP like the real one.
pub struct FakeDrive {
    pub drive: Storage,
    store: Arc<Mutex<Store>>,
}

#[derive(Default)]
struct Store {
    files: Vec<File>,
    next_id: u32,
    uploads: u32,
    /// How many more uploads are let through, if limited.
    allowed: Option<u32>,
    /// The same for uploads and deletions together.
    allowed_changes: Option<u32>,
    lose_folder_answer: bool,
    /// What each upload session makes or replaces.
    sessions: Vec<Session>,
    before_upload: Option<(String, String, Vec<u8>)>,
    after_upload: Option<(String, Vec<u8>)>,
}

struct File {
    id: String,
    name: String,
    parent: String,
    folder: bool,
    content: Vec<u8>,
}

enum Session {
    New { name: String, parent: String },
    Replace(String),
}

#[derive(Deserialize)]
struct Metadata {
    #[serde(default)]
    name: String,
    #[serde(default)]
    parents: Vec<String>,
}

impl Store {
    fn add(&mut self, parent: &str, name: &str, folder: bool, content: &[u8]) -> String {
        self.next_id += 1;
        let id = format!("id{}", self.next_id);
        self.files.push(File { id: id.clone(), name: name.into(), parent: parent.into(), folder, content: content.into() });
        id
    }

    fn overwrite(&mut self, name: &str, content: &[u8]) {
        self.files.iter_mut().find(|f| f.name == name).expect("the file").content = content.into();
    }

    fn describe(&self, id: &str) -> String {
        let f = self.files.iter().find(|f| f.id == id).expect("the file");
        let content = if f.folder {
            String::new()
        } else {
            format!(r#","size":"{}","sha1Checksum":"{}""#, f.content.len(), sha1_hex(&f.content))
        };
        format!(r#"{{"id":"{id}","name":"{}"{content}}}"#, f.name)
    }

    fn delete(&mut self, id: &str) {
        let children: Vec<String> = self.files.iter().filter(|f| f.parent == id).map(|f| f.id.clone()).collect();
        self.files.retain(|f| f.id != id);
        for child in children {
            self.delete(&child);
        }
    }

    /// Answer a request as (status, extra headers, body).
    fn answer(&mut self, base: &str, method: &str, url: &Url, body: &[u8]) -> (&'static str, String, Vec<u8>) {
        let query = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned()).unwrap_or_default();
        let path = url.path();
        let id = path.rsplit('/').next().unwrap_or_default().to_string();
        if matches!(method, "PUT" | "DELETE") {
            match &mut self.allowed_changes {
                Some(0) => return ("403 Forbidden", String::new(), Vec::new()),
                Some(allowed) => *allowed -= 1,
                None => {}
            }
        }
        match (method, path) {
            ("GET", "/drive/v3/files") => {
                // Only the searches the launcher makes. Without this, Google finds nothing of it.
                assert_eq!(query("spaces"), APP_FOLDER);
                let q = query("q");
                let parent = q.strip_prefix('\'').and_then(|q| q.split_once("' in parents")).expect("a parent").0.to_string();
                let name = q.split_once("name = '").and_then(|(_, q)| q.split_once('\'')).map(|(name, _)| name.to_string());
                let folders = q.contains("mimeType");
                let found: Vec<String> = self
                    .files
                    .iter()
                    .filter(|f| f.parent == parent && name.as_ref().is_none_or(|n| *n == f.name) && (!folders || f.folder))
                    .map(|f| self.describe(&f.id))
                    .collect();
                ("200 OK", String::new(), format!(r#"{{"files":[{}]}}"#, found.join(",")).into())
            }
            ("POST", "/drive/v3/files") => {
                assert!(String::from_utf8_lossy(body).contains(FOLDER_TYPE));
                let meta: Metadata = serde_json::from_slice(body).unwrap();
                let id = self.add(&meta.parents[0], &meta.name, true, b"");
                if std::mem::take(&mut self.lose_folder_answer) {
                    return ("503 Service Unavailable", String::new(), Vec::new());
                }
                ("200 OK", String::new(), self.describe(&id).into())
            }
            ("POST" | "PATCH", _) if path.starts_with("/upload/") => {
                let meta: Metadata = serde_json::from_slice(body).unwrap();
                self.sessions.push(match method {
                    "POST" => Session::New { name: meta.name, parent: meta.parents[0].clone() },
                    _ => Session::Replace(id),
                });
                ("200 OK", format!("Location: {base}/session/{}\r\n", self.sessions.len() - 1), Vec::new())
            }
            ("PUT", _) => {
                match &mut self.allowed {
                    Some(0) => return ("403 Forbidden", String::new(), Vec::new()),
                    Some(allowed) => *allowed -= 1,
                    None => {}
                }
                if let Some((parent, name, content)) = self.before_upload.take() {
                    self.add(&parent, &name, false, &content);
                }
                self.uploads += 1;
                let id = match &self.sessions[id.parse::<usize>().unwrap()] {
                    Session::New { name, parent } => {
                        let (name, parent) = (name.clone(), parent.clone());
                        self.add(&parent, &name, false, body)
                    }
                    Session::Replace(id) => {
                        let id = id.clone();
                        self.files.iter_mut().find(|f| f.id == id).unwrap().content = body.into();
                        id
                    }
                };
                let answer = self.describe(&id);
                if let Some((name, content)) = self.after_upload.take() {
                    self.overwrite(&name, &content);
                }
                ("200 OK", String::new(), answer.into())
            }
            ("GET", _) => match self.files.iter().find(|f| f.id == id) {
                Some(file) => ("200 OK", String::new(), file.content.clone()),
                None => ("404 Not Found", String::new(), Vec::new()),
            },
            ("DELETE", _) => {
                self.delete(&id);
                ("204 No Content", String::new(), Vec::new())
            }
            _ => panic!("unexpected request: {method} {path}"),
        }
    }
}

impl FakeDrive {
    pub async fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let store = Arc::new(Mutex::new(Store::default()));
        let drive = Storage::Drive(Drive::for_test(&base));
        let served = store.clone();
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let (head, body) = read_request(&mut stream).await;
                let mut line = head.split(' ');
                let (method, target) = (line.next().unwrap(), line.next().unwrap());
                let url = Url::parse(&base).unwrap().join(target).unwrap();
                let (status, headers, body) = served.lock().unwrap().answer(&base, method, &url, &body);
                let head = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).await.unwrap();
                stream.write_all(&body).await.unwrap();
            }
        });
        FakeDrive { drive, store }
    }

    /// Add a file as another computer would, and return its ID.
    pub fn add(&self, parent: &str, name: &str, content: &[u8]) -> String {
        self.store.lock().unwrap().add(parent, name, false, content)
    }

    pub fn overwrite(&self, name: &str, content: &[u8]) {
        self.store.lock().unwrap().overwrite(name, content);
    }

    pub fn add_before_next_upload(&self, parent: &str, name: &str, content: &[u8]) {
        self.store.lock().unwrap().before_upload = Some((parent.into(), name.into(), content.into()));
    }

    pub fn overwrite_after_next_upload(&self, name: &str, content: &[u8]) {
        self.store.lock().unwrap().after_upload = Some((name.into(), content.into()));
    }

    pub fn names(&self) -> Vec<String> {
        self.store.lock().unwrap().files.iter().map(|f| f.name.clone()).collect()
    }

    pub fn refuse_uploads_after(&self, allowed: u32) {
        self.store.lock().unwrap().allowed = Some(allowed);
    }

    pub fn refuse_changes_after(&self, allowed: u32) {
        self.store.lock().unwrap().allowed_changes = Some(allowed);
    }

    /// Make the next new folder, but answer with an error.
    pub fn lose_answer_to_next_folder(&self) {
        self.store.lock().unwrap().lose_folder_answer = true;
    }

    pub fn size(&self, name: &str) -> usize {
        self.store.lock().unwrap().files.iter().find(|f| f.name == name).expect("the file").content.len()
    }

    pub fn uploads(&self) -> u32 {
        self.store.lock().unwrap().uploads
    }
}

impl AsRef<Storage> for FakeDrive {
    fn as_ref(&self) -> &Storage {
        &self.drive
    }
}

impl AsRef<Storage> for Storage {
    fn as_ref(&self) -> &Storage {
        self
    }
}

/// A WebDAV server with what is in the folder `root`.
pub async fn serve_webdav(root: PathBuf) -> WebDav {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = format!("http://{}/dav/my%20files", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (head, body) = read_request(&mut stream).await;
            let (status, body) = answer_webdav(&root, &head, &body);
            let head_only = head.starts_with("HEAD ");
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            stream.write_all(head.as_bytes()).await.unwrap();
            if !head_only {
                stream.write_all(&body).await.unwrap();
            }
        }
    });
    WebDav::for_test(&address)
}

fn answer_webdav(root: &Path, head: &str, body: &[u8]) -> (&'static str, Vec<u8>) {
    // "user:password"
    if header(head, "authorization") != Some("Basic dXNlcjpwYXNzd29yZA==") {
        return ("401 Unauthorized", Vec::new());
    }
    let to_path = |address: &str| {
        let path = percent_decode_str(address).decode_utf8().unwrap().into_owned();
        root.join(path.split_once("/dav/my files").expect("an address of the server").1.trim_matches('/'))
    };
    let mut line = head.split(' ');
    let (method, target) = (line.next().unwrap(), line.next().unwrap());
    let path = to_path(target);
    let done = |result: std::io::Result<()>| match result {
        Ok(()) => ("201 Created", Vec::new()),
        Err(_) => ("409 Conflict", Vec::new()),
    };
    match method {
        "MKCOL" if path.exists() => ("405 Method Not Allowed", Vec::new()),
        "MKCOL" => done(std::fs::create_dir(path)),
        "PUT" => done(std::fs::write(path, body)),
        _ if !path.exists() => ("404 Not Found", Vec::new()),
        "GET" | "HEAD" => ("200 OK", std::fs::read(path).unwrap()),
        "MOVE" => done(std::fs::rename(path, to_path(header(head, "destination").unwrap()))),
        "DELETE" if path.is_dir() => done(std::fs::remove_dir_all(path)),
        "DELETE" => done(std::fs::remove_file(path)),
        "PROPFIND" => {
            let describe = |address: &str, is_folder: bool| {
                let kind = if is_folder { "<d:collection/>" } else { "" };
                format!("<d:response><d:href>{address}</d:href><d:propstat><d:prop><d:resourcetype>{kind}</d:resourcetype></d:prop></d:propstat></d:response>")
            };
            let mut list = describe(target, path.is_dir());
            if header(head, "depth") == Some("1") {
                for entry in std::fs::read_dir(path).unwrap().flatten() {
                    let mut url = Url::parse("http://server").unwrap();
                    url.path_segments_mut().unwrap().push(entry.file_name().to_str().unwrap());
                    let address = format!("{}{}", target.trim_end_matches('/'), url.path().replace('&', "&amp;"));
                    list += &describe(&address, entry.path().is_dir());
                }
            }
            ("207 Multi-Status", format!(r#"<?xml version="1.0"?><d:multistatus xmlns:d="DAV:">{list}</d:multistatus>"#).into())
        }
        _ => panic!("unexpected request: {method}"),
    }
}

/// Read a request as its head and body.
pub async fn read_request(stream: &mut TcpStream) -> (String, Vec<u8>) {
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
    (head, request.split_off(end + 4))
}

pub fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().filter_map(|l| l.split_once(": ")).find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)
}
