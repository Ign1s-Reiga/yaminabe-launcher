use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use yaminabe_launcher_shared::error::Error;
use crate::http_utils::rejected_status;

/// Covers only this app's own hidden folder, not the rest of the user's Drive.
const SCOPE: &str = "https://www.googleapis.com/auth/drive.appdata";

const AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// How long one connection to the sign-in listener may take. Browsers open some
/// that they never use, which would otherwise keep the real answer waiting.
const CONNECTION_TIMEOUT: Duration = Duration::from_secs(2);

/// The most of a browser's request that is read, far above what Google sends.
const MAX_REQUEST: usize = 16 * 1024;

/// What the browser shows at the end of a sign-in.
const PAGE: &str = include_str!("sign_in_page.html");

/// The launcher's OAuth client, its secret masked by `build.rs`. Both are `None` or
/// empty in a build made without them.
const CLIENT_ID: Option<&str> = option_env!("YAMINABE_GOOGLE_CLIENT_ID");
const MASKED_SECRET: Option<&[(u8, u8)]> = include!(concat!(env!("OUT_DIR"), "/google_secret.rs"));

/// The launcher's own OAuth client, shared by all users and built in. Masking only
/// keeps the secret from a search for text in the app. Google does not count that
/// of a desktop app as confidential; PKCE protects the sign-in.
pub(crate) struct GoogleClient {
    id: &'static str,
    secret: String,
}

impl GoogleClient {
    /// `None` in a build made without the client.
    pub(crate) fn built_in() -> Option<Self> {
        Some(GoogleClient { id: CLIENT_ID?, secret: unmask(MASKED_SECRET?) })
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        GoogleClient { id: "id", secret: "secret".into() }
    }
}

fn unmask(masked: &[(u8, u8)]) -> String {
    // The black box keeps the compiler from working the text out in advance.
    masked.iter().map(|&(byte, key)| char::from(std::hint::black_box(byte) ^ key)).collect()
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    /// In seconds.
    expires_in: u64,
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
    client: GoogleClient,
    open_browser: impl FnOnce(&str) -> Result<(), Error>,
) -> Result<String, Error> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect_uri = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let state = random_token()?;
    let verifier = random_token()?;
    open_browser(sign_in_url(client.id, &redirect_uri, &state, &verifier)?.as_str())?;

    let (answer, mut browser) = wait_for_answer(&listener, &state).await?;
    let result = async {
        let code = answer?;
        let form = [
            ("grant_type", "authorization_code"),
            ("client_id", client.id),
            ("client_secret", &client.secret),
            ("code", &code),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect_uri),
        ];
        lasting_sign_in(request_token(http, &form).await?)
    }
    .await;
    // Only now is it known whether it worked, so the browser had to wait.
    reply(&mut browser, "200 OK", &result_page(result.is_ok())).await;
    result
}

fn allows_sync(scopes: &str) -> bool {
    scopes.split(' ').any(|s| s == SCOPE)
}

fn lasting_sign_in(token: TokenResponse) -> Result<String, Error> {
    if !allows_sync(&token.scope) {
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

fn result_page(connected: bool) -> String {
    let (state, title, text) = if connected {
        ("connected", "Google Drive is connected", "You can close this page. Go back to Yaminabe Launcher to choose what to sync.")
    } else {
        (
            "failed",
            "Google Drive is not connected",
            "Go back to Yaminabe Launcher to see why, then sign in again. When Google asks, allow access to Google Drive.",
        )
    };
    PAGE.replace("{{state}}", state).replace("{{title}}", title).replace("{{text}}", text)
}

/// Wait for Google's answer, and return it with the browser that still waits for
/// a page.
async fn wait_for_answer(listener: &TcpListener, state: &str) -> Result<(Result<String, Error>, TcpStream), Error> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let Ok(Ok(request)) = timeout(CONNECTION_TIMEOUT, read_request(&mut stream)).await else {
            continue;
        };
        match read_answer(&request, state) {
            Some(answer) => return Ok((answer, stream)),
            None => reply(&mut stream, "404 Not Found", "Not found.").await,
        }
    }
}

/// Send the browser a page. It is a courtesy; the sign-in goes on without it.
async fn reply(stream: &mut TcpStream, status: &str, page: &str) {
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
        page.len()
    );
    timeout(CONNECTION_TIMEOUT, stream.write_all(reply.as_bytes())).await.ok();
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
        "invalid_client" | "deleted_client" => {
            "Google does not accept this version of the launcher. Update it, then sign in again.".into()
        }
        // Google answers with the second when the launcher's client was replaced.
        "invalid_grant" | "unauthorized_client" => "the Google sign-in has ended. Sign in again.".into(),
        other => format!("Google answered with {other}: {}", e.error_description),
    })
}

/// A new access token for a saved sign-in, and how long it lasts.
pub(crate) async fn renew(http: &Client, client: &GoogleClient, refresh_token: &str) -> Result<(String, Duration), Error> {
    let token = request_token(http, &[
        ("grant_type", "refresh_token"),
        ("client_id", client.id),
        ("client_secret", &client.secret),
        ("refresh_token", refresh_token),
    ])
    .await?;
    // Up to 1.7.4 the sign-in was for a folder that the user could see.
    if !token.scope.is_empty() && !allows_sync(&token.scope) {
        return Err(Error::Auth(
            "Cloud Sync now keeps its files in a hidden part of Google Drive. In Settings → Cloud Sync, sign out and in again to allow it.".into(),
        ));
    }
    Ok((token.access_token, Duration::from_secs(token.expires_in)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_masked_text_is_read() {
        assert_eq!(unmask(&[(b'G' ^ 7, 7), (b'-' ^ 200, 200), (b'1', 0)]), "G-1");
        // A build that has the real values checks those too, without showing them.
        if let Some(client) = GoogleClient::built_in() {
            assert!(client.id.ends_with(".apps.googleusercontent.com"));
            assert!(client.secret.bytes().all(|b| b.is_ascii_graphic()));
        }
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
        let launcher = async {
            let (answer, mut stream) = wait_for_answer(&listener, "st").await.unwrap();
            reply(&mut stream, "200 OK", &result_page(true)).await;
            answer.unwrap()
        };
        let (code, ()) = tokio::join!(launcher, browser);
        assert_eq!(code, "yes");
    }

    #[test]
    fn a_sign_in_of_an_older_launcher_does_not_allow_the_sync() {
        assert!(!allows_sync("https://www.googleapis.com/auth/drive.file"));
        assert!(allows_sync("https://www.googleapis.com/auth/drive.file https://www.googleapis.com/auth/drive.appdata"));
    }

    #[test]
    fn the_result_page_is_filled_in() {
        for connected in [true, false] {
            let page = result_page(connected);
            assert!(!page.contains("{{"), "{page}");
            assert_eq!(page.contains("<h1>Google Drive is connected</h1>"), connected);
        }
    }
}
