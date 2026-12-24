use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{Client, Response, StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use yaminabe_launcher_shared::datamodels::DriveAccount;
use yaminabe_launcher_shared::error::Error;
use crate::http_utils::rejected_status;

/// Covers only the files this app made itself, not the rest of the user's Drive.
const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";

// The credentials file names endpoints too. They are not used, so an altered
// file cannot send the user's sign-in elsewhere.
const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const ABOUT_URL: &str = "https://www.googleapis.com/drive/v3/about";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one connection to the sign-in listener may take. Browsers open some
/// that they never use, which would otherwise keep the real answer waiting.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(2);

/// The most of a browser's request that is read, far above what Google sends.
const MAX_REQUEST: usize = 16 * 1024;

/// The OAuth client the user made in their own Google Cloud project.
#[derive(Serialize, Deserialize)]
pub(crate) struct GoogleClient {
    client_id: String,
    client_secret: String,
}

/// The file Google offers when an OAuth client is made. Its one key says which
/// type the client has; "installed" is a desktop app.
#[derive(Deserialize)]
struct CredentialsFile {
    installed: Option<GoogleClient>,
}

impl GoogleClient {
    /// Read the credentials file downloaded from the Google Cloud console.
    pub(crate) fn from_file(bytes: &[u8]) -> Result<Self, Error> {
        // Not passing the parser's message on, as it can quote the file.
        let file: CredentialsFile = serde_json::from_slice(bytes).map_err(|_| {
            Error::Invalid("this is not the credentials file (JSON) from the Google Cloud console.".into())
        })?;
        let client = file.installed.ok_or_else(|| {
            Error::Invalid("this file is not for a desktop app. Create an OAuth client of the type \"Desktop app\" and import its file.".into())
        })?;
        if !client.client_id.ends_with(".apps.googleusercontent.com") || client.client_secret.is_empty() {
            return Err(Error::Invalid("the credentials file has no usable client ID and secret.".into()));
        }
        Ok(client)
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    /// Absent when an existing sign-in is renewed.
    refresh_token: Option<String>,
    #[serde(default)]
    scope: String,
}

#[derive(Deserialize)]
struct TokenErrorResponse {
    error: String,
    #[serde(default)]
    error_description: String,
}

/// 256 random bits, as the 43 characters PKCE asks for at least.
fn random_token() -> Result<String, Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| Error::Auth(format!("no random numbers from the system: {e}")))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier))
}

fn sign_in_url(client_id: &str, redirect_uri: &str, state: &str, verifier: &str) -> Result<Url, Error> {
    Url::parse_with_params(AUTH_URL, [
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", SCOPE),
        ("state", state),
        ("code_challenge", &challenge(verifier)),
        ("code_challenge_method", "S256"),
    ])
    .map_err(|e| Error::Auth(format!("sign-in address: {e}")))
}

/// Sign the user in through their browser and return the refresh token. Google
/// sends its answer to a listener on this computer that lives as long as this
/// call, so dropping it cancels the sign-in.
pub(crate) async fn sign_in(
    http: &Client,
    client: &GoogleClient,
    open_browser: impl FnOnce(&str) -> Result<(), Error>,
) -> Result<String, Error> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect_uri = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let state = random_token()?;
    let verifier = random_token()?;
    open_browser(sign_in_url(&client.client_id, &redirect_uri, &state, &verifier)?.as_str())?;

    let code = wait_for_code(&listener, &state).await?;
    let token = request_token(http, &[
        ("grant_type", "authorization_code"),
        ("client_id", &client.client_id),
        ("client_secret", &client.client_secret),
        ("code", &code),
        ("code_verifier", &verifier),
        ("redirect_uri", &redirect_uri),
    ])
    .await?;
    if !token.scope.split(' ').any(|s| s == SCOPE) {
        return Err(Error::Auth("Google Drive access was not allowed. Sign in again and allow it.".into()));
    }
    token.refresh_token.ok_or_else(|| Error::Auth("Google sent no lasting sign-in. Try again.".into()))
}

/// Google's answer in the first line of a browser's request. `None` for any
/// other request, such as one for an icon or from a page guessing the port.
fn read_answer(request: &str, state: &str) -> Option<Result<String, Error>> {
    let target = request.lines().next()?.strip_prefix("GET ")?.split(' ').next()?;
    let url = Url::parse("http://127.0.0.1").ok()?.join(target).ok()?;
    let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    if param("state")? != state {
        return None;
    }
    match (param("code"), param("error")) {
        (Some(code), _) => Some(Ok(code)),
        (None, Some(e)) if e == "access_denied" => {
            Some(Err(Error::Auth("access to Google Drive was not allowed.".into())))
        }
        (None, Some(e)) => Some(Err(Error::Auth(format!("Google answered with {e}.")))),
        (None, None) => None,
    }
}

async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String, Error> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let Ok(Ok(request)) = timeout(CONNECTION_TIMEOUT, read_request(&mut stream)).await else {
            continue;
        };
        let answer = read_answer(&request, state);
        let (status, text) = match &answer {
            Some(Ok(_)) => ("200 OK", "Google has answered. You can close this page and go back to Yaminabe Launcher."),
            Some(Err(_)) => ("200 OK", "The sign-in did not work. Go back to Yaminabe Launcher to try again."),
            None => ("404 Not Found", "Not found."),
        };
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
            text.len()
        );
        // The browser's page is a courtesy; the sign-in goes on without it.
        timeout(CONNECTION_TIMEOUT, stream.write_all(reply.as_bytes())).await.ok();
        if let Some(answer) = answer {
            return answer;
        }
    }
}

/// Read a request up to the end of its headers.
async fn read_request(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut request = Vec::new();
    let mut chunk = [0u8; 2048];
    while request.len() < MAX_REQUEST && !request.windows(4).any(|w| w == b"\r\n\r\n") {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        request.extend_from_slice(&chunk[..read]);
    }
    Ok(String::from_utf8_lossy(&request).into_owned())
}

async fn request_token(http: &Client, form: &[(&str, &str)]) -> Result<TokenResponse, Error> {
    let resp = http.post(TOKEN_URL).form(form).timeout(REQUEST_TIMEOUT).send().await?;
    if resp.status().is_success() {
        return resp.json().await.map_err(Error::InvalidResponse);
    }
    if could_not_answer(resp.status()) {
        return Err(rejected_status(resp.status(), TOKEN_URL));
    }
    Err(token_refusal(resp.json().await.map_err(Error::InvalidResponse)?))
}

fn could_not_answer(status: StatusCode) -> bool {
    status.is_server_error() || matches!(status.as_u16(), 407 | 408 | 429)
}

fn token_refusal(e: TokenErrorResponse) -> Error {
    Error::Auth(match e.error.as_str() {
        "invalid_client" | "unauthorized_client" | "deleted_client" => {
            "Google does not accept your credentials. The OAuth client may be deleted or its secret changed. \
             Remove the credentials and import a new file."
                .into()
        }
        "invalid_grant" => {
            "the Google sign-in has ended. Sign in again. If this happens every 7 days, \
             your Google project is in \"Testing\"; the setup guide says how to change that."
                .into()
        }
        other => format!("Google answered with {other}: {}", e.error_description),
    })
}

/// Renew the sign-in and ask Google Drive whose it is and how full it is, which
/// shows that the whole setup works.
pub(crate) async fn check(http: &Client, client: &GoogleClient, refresh_token: &str) -> Result<DriveAccount, Error> {
    let token = request_token(http, &[
        ("grant_type", "refresh_token"),
        ("client_id", &client.client_id),
        ("client_secret", &client.client_secret),
        ("refresh_token", refresh_token),
    ])
    .await?;
    let resp = http
        .get(ABOUT_URL)
        .query(&[("fields", "user(emailAddress),storageQuota(limit,usage)")])
        .bearer_auth(&token.access_token)
        .timeout(REQUEST_TIMEOUT)
        .send()
        .await?;
    if !resp.status().is_success() {
        return Err(drive_refusal(resp).await);
    }
    let about: About = resp.json().await.map_err(Error::InvalidResponse)?;
    about.into_account()
}

/// Google sends 64-bit numbers as strings. `limit` is absent without a limit.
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
struct DriveErrorResponse {
    error: DriveError,
}

#[derive(Deserialize)]
struct DriveError {
    #[serde(default)]
    errors: Vec<DriveErrorItem>,
}

#[derive(Deserialize)]
struct DriveErrorItem {
    #[serde(default)]
    reason: String,
}

async fn drive_refusal(resp: Response) -> Error {
    let status = resp.status();
    match resp.json::<DriveErrorResponse>().await {
        Ok(body) if api_is_off(&body) => Error::Auth(
            "the Google Drive API is not turned on in your Google project. Turn it on, wait a few minutes, \
             then check again."
                .into(),
        ),
        _ => rejected_status(status, ABOUT_URL),
    }
}

fn api_is_off(body: &DriveErrorResponse) -> bool {
    body.error.errors.iter().any(|e| e.reason == "accessNotConfigured")
}

#[cfg(test)]
mod tests {
    use super::*;

    const DESKTOP: &str = r#"{"installed":{"client_id":"1-a.apps.googleusercontent.com","project_id":"p",
        "auth_uri":"https://evil.example","token_uri":"https://evil.example","client_secret":"s","redirect_uris":["http://localhost"]}}"#;

    #[test]
    fn a_desktop_credentials_file_is_read() {
        let client = GoogleClient::from_file(DESKTOP.as_bytes()).unwrap();
        assert_eq!(client.client_id, "1-a.apps.googleusercontent.com");
        assert_eq!(client.client_secret, "s");
    }

    #[test]
    fn other_files_are_refused_without_quoting_them() {
        let refusal = |text: &str| GoogleClient::from_file(text.as_bytes()).err().expect("refused").to_string();
        assert!(refusal(&DESKTOP.replace("installed", "web")).contains("Desktop app"));
        assert!(refusal(&DESKTOP.replace(".apps.googleusercontent.com", "")).contains("no usable"));
        let broken = refusal(r#"{"installed":{"client_id":7,"client_secret":"hush"}}"#);
        assert!(broken.contains("not the credentials file") && !broken.contains("hush"), "{broken}");
    }

    #[test]
    fn the_challenge_matches_the_example_of_rfc_7636() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
        assert_eq!(random_token().unwrap().len(), 43);
        assert_ne!(random_token().unwrap(), random_token().unwrap());
    }

    #[test]
    fn only_an_answer_with_our_state_counts() {
        let answer = |target: &str| read_answer(&format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n"), "st");
        assert_eq!(answer("/?state=st&code=4%2Fab").unwrap().unwrap(), "4/ab");
        assert!(answer("/?state=st&error=access_denied").unwrap().is_err());
        assert!(answer("/?state=other&code=4").is_none());
        assert!(answer("/?code=4").is_none());
        assert!(answer("/favicon.ico").is_none());
        assert!(read_answer("", "st").is_none());
    }

    #[tokio::test]
    async fn the_listener_waits_through_other_requests() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let browser = async {
            for target in ["/favicon.ico", "/?state=wrong&code=no", "/?state=st&code=yes"] {
                let mut stream = TcpStream::connect(addr).await.unwrap();
                stream.write_all(format!("GET {target} HTTP/1.1\r\n\r\n").as_bytes()).await.unwrap();
                let mut reply = String::new();
                stream.read_to_string(&mut reply).await.unwrap();
                assert_eq!(reply.starts_with("HTTP/1.1 200"), target.ends_with("yes"), "{reply}");
            }
        };
        let (code, ()) = tokio::join!(wait_for_code(&listener, "st"), browser);
        assert_eq!(code.unwrap(), "yes");
    }

    #[test]
    fn a_drive_answer_is_read() {
        let about = |text: &str| serde_json::from_str::<About>(text).unwrap().into_account().unwrap();
        let limited = about(r#"{"user":{"emailAddress":"a@b.c"},"storageQuota":{"limit":"16106127360","usage":"5"}}"#);
        assert_eq!((limited.email.as_str(), limited.used, limited.limit), ("a@b.c", 5, Some(16_106_127_360)));
        assert_eq!(about(r#"{"user":{},"storageQuota":{"usage":"5"}}"#).limit, None);
    }

    #[test]
    fn an_api_that_is_off_is_recognised() {
        let off = |reason: &str| {
            api_is_off(&serde_json::from_str(&format!(r#"{{"error":{{"code":403,"errors":[{{"reason":"{reason}"}}]}}}}"#)).unwrap())
        };
        assert!(off("accessNotConfigured"));
        assert!(!off("rateLimitExceeded"));
    }
}
