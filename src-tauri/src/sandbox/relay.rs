use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::warn;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

const TIME_LIMIT: Duration = Duration::from_secs(15);

/// Longer than any request, which names one domain at most.
const LONGEST_REQUEST: usize = 300;

/// What one sandboxed game may connect to. The sandbox refuses it every direct
/// connection, so it has to ask here.
pub struct Allowed {
    domains: Vec<String>,
    /// The addresses of allowed domains, as told to the game, which then connects
    /// by address. shortcut: another site behind the same address can be reached
    /// too, compare the name in the TLS greeting when that matters.
    addresses: Mutex<HashSet<IpAddr>>,
}

impl Allowed {
    pub fn new(domains: Vec<String>) -> Arc<Self> {
        Arc::new(Self { domains, addresses: Mutex::default() })
    }

    fn has_domain(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.domains.iter().any(|domain| {
            host.strip_suffix(domain.as_str()).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    }

    /// An address in the user's own network only if they named it themselves, as an
    /// allowed domain could be made to lead there.
    fn has_address(&self, address: IpAddr) -> bool {
        self.domains.contains(&address.to_string())
            || (is_public(address) && self.addresses.lock().unwrap().contains(&address))
    }

    async fn resolve(&self, host: &str) -> Option<IpAddr> {
        if !self.has_domain(host) {
            return None;
        }
        let found = tokio::time::timeout(TIME_LIMIT, tokio::net::lookup_host((host, 0))).await.ok()?.ok()?;
        let mut found: Vec<IpAddr> = found.map(|address| address.ip()).filter(|address| is_public(*address)).collect();
        found.sort_by_key(IpAddr::is_ipv6);
        let address = *found.first()?;
        self.addresses.lock().unwrap().insert(address);
        Some(address)
    }

    /// Answer the one request that comes over `game`, and pass on the connection it asks for.
    pub async fn serve(&self, mut game: impl AsyncRead + AsyncWrite + Unpin) -> std::io::Result<()> {
        let request = tokio::time::timeout(TIME_LIMIT, read_line(&mut game)).await??;
        match request.split_once(' ') {
            Some(("resolve", host)) => {
                let address = self.resolve(host).await;
                if address.is_none() {
                    warn!("refused a sandboxed game, or found no address for it: {host}");
                }
                game.write_all(format!("{}\n", address.map(|a| a.to_string()).unwrap_or_default()).as_bytes()).await?;
                game.flush().await
            }
            Some(("connect", to)) => {
                let to = to.parse::<SocketAddr>().ok().filter(|to| self.has_address(to.ip()));
                let Some(to) = to else {
                    warn!("refused a sandboxed game: {request}");
                    return game.write_all(b"no\n").await;
                };
                // At once, as Java's thread waits for it. A server that cannot be
                // reached then shows as a connection that ends.
                game.write_all(b"ok\n").await?;
                let server = tokio::time::timeout(TIME_LIMIT, TcpStream::connect(to)).await??;
                server.set_nodelay(true)?;
                pass_on(game, server).await
            }
            _ => Ok(()),
        }
    }
}

/// Until the server is done. The game being done only tells the server so.
async fn pass_on(game: impl AsyncRead + AsyncWrite + Unpin, server: TcpStream) -> std::io::Result<()> {
    let (mut from_game, mut to_game) = tokio::io::split(game);
    let (mut from_server, mut to_server) = server.into_split();
    let upload = async {
        tokio::io::copy(&mut from_game, &mut to_server).await.ok();
        to_server.shutdown().await.ok();
        std::future::pending::<()>().await
    };
    tokio::select! {
        () = upload => Ok(()),
        done = tokio::io::copy(&mut from_server, &mut to_game) => done.map(|_| ()),
    }
}

async fn read_line(from: &mut (impl AsyncRead + Unpin)) -> std::io::Result<String> {
    let mut line = Vec::new();
    loop {
        match from.read_u8().await? {
            b'\n' => return String::from_utf8(line).map_err(std::io::Error::other),
            _ if line.len() >= LONGEST_REQUEST => return Err(std::io::ErrorKind::InvalidData.into()),
            byte => line.push(byte),
        }
    }
}

fn is_public(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(a) => {
            let is_shared = a.octets()[0] == 100 && a.octets()[1] & 0xC0 == 64;
            !(a.is_private() || a.is_loopback() || a.is_link_local() || a.is_multicast() || a.is_broadcast()
                || a.octets()[0] == 0 || is_shared)
        }
        IpAddr::V6(a) => {
            !(a.is_loopback() || a.is_unspecified() || a.is_multicast() || a.is_unique_local() || a.is_unicast_link_local())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed(domains: &[&str]) -> Arc<Allowed> {
        Allowed::new(domains.iter().map(|domain| domain.to_string()).collect())
    }

    async fn answer(allowed: &Allowed, request: &str) -> String {
        let (mut game, launcher) = tokio::io::duplex(1024);
        game.write_all(request.as_bytes()).await.unwrap();
        allowed.serve(launcher).await.ok();
        let mut answer = String::new();
        game.read_to_string(&mut answer).await.unwrap();
        answer
    }

    #[test]
    fn a_domain_allows_what_is_below_it_and_nothing_that_only_ends_like_it() {
        let allowed = allowed(&["mojang.com"]);
        for host in ["mojang.com", "API.Mojang.com", "a.b.mojang.com."] {
            assert!(allowed.has_domain(host), "{host}");
        }
        for host in ["evilmojang.com", "mojang.com.evil.org", "com", ""] {
            assert!(!allowed.has_domain(host), "{host}");
        }
    }

    #[test]
    fn an_address_needs_an_allowed_domain_and_the_own_network_the_users_word() {
        let allowed = allowed(&["example.org", "192.168.1.5"]);
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        assert!(!allowed.has_address(ip("93.184.216.34")));
        for address in ["93.184.216.34", "10.0.0.1", "127.0.0.1", "169.254.1.1", "::1", "fd00::1", "::ffff:10.0.0.1"] {
            allowed.addresses.lock().unwrap().insert(ip(address));
        }
        assert!(allowed.has_address(ip("93.184.216.34")) && allowed.has_address(ip("192.168.1.5")));
        for address in ["10.0.0.1", "127.0.0.1", "169.254.1.1", "::1", "fd00::1", "::ffff:10.0.0.1", "192.168.1.6"] {
            assert!(!allowed.has_address(ip(address)), "{address}");
        }
    }

    #[tokio::test]
    async fn requests_for_anything_else_are_refused() {
        let allowed = allowed(&["mojang.com"]);
        assert_eq!(answer(&allowed, "resolve example.org\n").await, "\n");
        assert_eq!(answer(&allowed, "connect 93.184.216.34:443\n").await, "no\n");
        assert_eq!(answer(&allowed, "connect nonsense\n").await, "no\n");
        assert_eq!(answer(&allowed, &"x".repeat(400)).await, "");
    }

    #[tokio::test]
    async fn an_allowed_connection_is_passed_on_in_both_directions() {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let to = server.local_addr().unwrap();
        let echo = tokio::spawn(async move {
            let (mut game, _) = server.accept().await.unwrap();
            let mut said = [0; 5];
            game.read_exact(&mut said).await.unwrap();
            game.write_all(&said).await.unwrap();
        });
        assert_eq!(answer(&allowed(&["127.0.0.1"]), &format!("connect {to}\nhello")).await, "ok\nhello");
        echo.await.unwrap();
    }
}
