use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use log::warn;
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use yaminabe_launcher_shared::datamodels::{STRICT_DOMAINS, split_port};

const TIME_LIMIT: Duration = Duration::from_secs(15);

/// Longer than any request, which names one domain at most.
const LONGEST_REQUEST: usize = 300;

/// Longer than the head of any HTTP request that the game makes.
const LONGEST_HEAD: usize = 64 * 1024;

/// Longer than the first packet of a player who joins, with what Forge adds to it.
const LONGEST_JOIN: usize = 4096;

/// How the versions before 1.7 ask a server for its state. Later ones try it as well.
const LEGACY_PING: u8 = 0xfe;

/// Where every allowed domain can be reached, but only for the web.
const WEB_PORTS: [u16; 2] = [80, 443];

/// Where a server is unless the user's entry says otherwise.
const MINECRAFT_PORT: u16 = 25565;

/// How closely the relay looks at what the game sends to an address. Many sites
/// can be behind one address, and only what is sent tells which one is meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Check {
    /// The user allowed the address itself.
    Nothing,
    /// A port of a domain of the user's, so the game's own protocol is fine as well.
    NamedSite,
    /// One of [`WEB_PORTS`].
    WebOnly,
}

/// What one sandboxed game may connect to. The sandbox refuses it every direct
/// connection, so it has to ask here.
pub struct Allowed {
    /// The domains and addresses, each with the port that the user gave it.
    domains: Vec<(String, Option<u16>)>,
    /// The addresses of allowed domains, as told to the game, which then connects
    /// by address, and the ports there that can be a game's server.
    addresses: Mutex<HashMap<IpAddr, HashSet<u16>>>,
}

impl Allowed {
    pub fn new(domains: Vec<String>) -> Arc<Self> {
        Arc::new(Self { domains: domains.iter().map(|domain| split_port(domain)).collect(), addresses: Mutex::default() })
    }

    fn has_domain(&self, host: &str) -> bool {
        is_below(host, self.domains.iter().map(|(domain, _)| domain.as_str()))
    }

    /// Whether `host` is allowed, also as the address that the game was told.
    fn has_server(&self, host: &str) -> bool {
        self.has_domain(host) || host.parse().is_ok_and(|address| self.addresses.lock().unwrap().contains_key(&address))
    }

    /// How to check what is sent to `address`, or `None` if it is refused. One in the
    /// user's own network is allowed only if they named it themselves, as an allowed
    /// domain could be made to lead there. Other ports can be someone else's server.
    fn check_of(&self, to: SocketAddr) -> Option<Check> {
        let (address, port) = (to.ip().to_string(), to.port());
        if self.domains.iter().any(|(domain, only)| *domain == address && only.is_none_or(|only| only == port)) {
            return Some(Check::Nothing);
        }
        let addresses = self.addresses.lock().unwrap();
        let ports = addresses.get(&to.ip()).filter(|_| is_public(to.ip()))?;
        if ports.contains(&port) {
            return Some(Check::NamedSite);
        }
        WEB_PORTS.contains(&port).then_some(Check::WebOnly)
    }

    /// Note that `address` belongs to the allowed domain `host`.
    fn allow_address(&self, address: IpAddr, host: &str) {
        let of_games = self.domains.iter().filter(|(domain, _)| {
            !is_below(host, STRICT_DOMAINS) && is_below(host, [domain.as_str()])
        });
        let ports = of_games.map(|(_, port)| port.unwrap_or(MINECRAFT_PORT));
        self.addresses.lock().unwrap().entry(address).or_default().extend(ports);
    }

    async fn resolve(&self, host: &str) -> Option<IpAddr> {
        if !self.has_domain(host) {
            return None;
        }
        let found = tokio::time::timeout(TIME_LIMIT, tokio::net::lookup_host((host, 0))).await.ok()?.ok()?;
        let mut found: Vec<IpAddr> = found.map(|address| address.ip()).filter(|address| is_public(*address)).collect();
        found.sort_by_key(IpAddr::is_ipv6);
        let address = *found.first()?;
        self.allow_address(address, host);
        Some(address)
    }

    /// Answer the one request that comes over `game`, and pass on the connection it asks for.
    pub async fn serve(&self, mut game: impl AsyncRead + AsyncWrite + Unpin) -> std::io::Result<()> {
        let request = tokio::time::timeout(TIME_LIMIT, read_line(&mut game)).await??;
        match request.split_once(' ') {
            Some(("resolve", host)) => {
                let address = self.resolve(host).await;
                if address.is_none() {
                    warn!("refused a sandboxed game, or found no address for it: {host:?}");
                }
                game.write_all(format!("{}\n", address.map(|a| a.to_string()).unwrap_or_default()).as_bytes()).await?;
                game.flush().await
            }
            Some(("connect", to)) => {
                let to = to.parse::<SocketAddr>().ok().and_then(|to| Some((to, self.check_of(to)?)));
                let Some((to, check)) = to else {
                    warn!("refused a sandboxed game: {request:?}");
                    return game.write_all(b"no\n").await;
                };
                // At once, as Java's thread waits for it. A server that cannot be
                // reached then shows as a connection that ends.
                game.write_all(b"ok\n").await?;
                let server = tokio::time::timeout(TIME_LIMIT, TcpStream::connect(to)).await??;
                server.set_nodelay(true)?;
                self.pass_on(game, server, check).await
            }
            _ => Ok(()),
        }
    }

    /// Until the server is done, or the game asks for another site. The game being
    /// done only tells the server so.
    async fn pass_on(
        &self, game: impl AsyncRead + AsyncWrite + Unpin, server: TcpStream, check: Check,
    ) -> std::io::Result<()> {
        let (from_game, mut to_game) = tokio::io::split(game);
        let (mut from_server, mut to_server) = server.into_split();
        let upload = async {
            if let Err(e) = self.upload(BufReader::new(from_game), &mut to_server, check).await
                && e.kind() == ErrorKind::PermissionDenied
            {
                return e;
            }
            to_server.shutdown().await.ok();
            std::future::pending().await
        };
        tokio::select! {
            refused = upload => {
                warn!("refused a sandboxed game: {refused}");
                Err(refused)
            }
            done = tokio::io::copy(&mut from_server, &mut to_game) => done.map(|_| ()),
        }
    }

    /// Pass on what the game sends, if it is meant for an allowed site. That is told
    /// by its first bytes, which name the site in TLS, HTTP and Minecraft's own protocol.
    /// shortcut: inside TLS another site can be asked for, which CDNs commonly turn
    /// down. Seeing that would take a certificate of the launcher's own.
    async fn upload(
        &self, mut from: impl AsyncBufRead + Unpin, to: &mut (impl AsyncWrite + Unpin), check: Check,
    ) -> std::io::Result<()> {
        if check != Check::Nothing {
            let first = from.read_u8().await?;
            if first == LEGACY_PING && check == Check::NamedSite {
                return ping_legacy(from, to).await;
            }
            let mut start = vec![first, from.read_u8().await?];
            // No text starts like this, but Minecraft's length and number of a packet do.
            if first >= 0x80 || start[1] == 0 {
                if check == Check::WebOnly {
                    return Err(refused("not a web connection"));
                }
                let (before, length) = match first {
                    0x80.. => (2, (first & 0x7f) as usize | (start[1] as usize) << 7),
                    _ => (1, first as usize),
                };
                if !(1..=LONGEST_JOIN).contains(&length) {
                    return Err(refused("no connection to a Minecraft server"));
                }
                start.resize(before + length, 0);
                from.read_exact(&mut start[2..]).await?;
                match joined_server(&start[before..]) {
                    Some(host) if self.has_server(host) => {}
                    Some(host) => return Err(refused(&format!("a connection to the Minecraft server {host:?}"))),
                    None => return Err(refused("no connection to a Minecraft server")),
                }
            } else if start == [0x16, 3] {
                start.resize(5, 0);
                from.read_exact(&mut start[2..]).await?;
                let length = u16::from_be_bytes([start[3], start[4]]) as usize;
                start.resize(5 + length, 0);
                from.read_exact(&mut start[5..]).await?;
                match server_name(&start[5..]) {
                    Some(host) if self.has_domain(host) => {}
                    Some(host) => return Err(refused(&format!("a TLS connection to {host:?}"))),
                    None => return Err(refused("a TLS connection to an unnamed site")),
                }
            } else {
                return self.upload_request(start, from, to).await;
            }
            to.write_all(&start).await?;
        }
        tokio::io::copy(&mut from, to).await.map(|_| ())
    }

    /// Pass on one HTTP request, and no other after it, which could be for another site.
    async fn upload_request(
        &self, mut head: Vec<u8>, mut from: impl AsyncBufRead + Unpin, to: &mut (impl AsyncWrite + Unpin),
    ) -> std::io::Result<()> {
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() >= LONGEST_HEAD {
                return Err(refused("no HTTP request"));
            }
            head.push(from.read_u8().await?);
        }
        let request = std::str::from_utf8(&head).ok().and_then(Request::parse).ok_or_else(|| refused("no plain HTTP request"))?;
        if !self.has_domain(&request.host) {
            return Err(refused(&format!("an HTTP request to {:?}", request.host)));
        }
        to.write_all(request.head.as_bytes()).await?;
        tokio::io::copy(&mut (&mut from).take(request.length), to).await?;
        tokio::io::copy(&mut from, &mut tokio::io::sink()).await.map(|_| ())
    }
}

/// Pass on only the ping itself. What can follow it names a server, and no server needs it.
async fn ping_legacy(mut from: impl AsyncBufRead + Unpin, to: &mut (impl AsyncWrite + Unpin)) -> std::io::Result<()> {
    // The oldest versions send nothing more, and later ones both at once.
    let second = tokio::time::timeout(Duration::from_millis(200), from.read_u8()).await;
    let ping = if matches!(second, Ok(Ok(1))) { &[LEGACY_PING, 1][..] } else { &[LEGACY_PING] };
    to.write_all(ping).await?;
    tokio::io::copy(&mut from, &mut tokio::io::sink()).await.map(|_| ())
}

fn refused(what: &str) -> std::io::Error {
    std::io::Error::new(ErrorKind::PermissionDenied, what)
}

/// Whether `host` is one of `domains` or below one.
fn is_below<'a>(host: &str, domains: impl IntoIterator<Item = &'a str>) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    domains.into_iter().any(|domain| {
        host.strip_suffix(domain).is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
    })
}

/// An HTTP request of the game.
struct Request {
    host: String,
    /// The length of what follows the head.
    length: u64,
    /// Its head, changed to ask the server to close the connection after its answer.
    head: String,
}

impl Request {
    /// `None` for anything that a server could read in another way than this does.
    fn parse(head: &str) -> Option<Self> {
        let mut lines = head.strip_suffix("\r\n\r\n")?.split("\r\n");
        let first = lines.next()?;
        let mut words = first.split(' ');
        let (method, path, version) = (words.next()?, words.next()?, words.next()?);
        let is_request = !method.is_empty() && method.bytes().all(|b| b.is_ascii_uppercase()) && path.starts_with('/')
            && ["HTTP/1.0", "HTTP/1.1"].contains(&version) && words.next().is_none();
        if !is_request || head.replace("\r\n", "").contains(|c: char| c.is_control() && c != '\t') {
            return None;
        }
        let (mut host, mut length, mut kept) = (None, None, format!("{first}\r\n"));
        for line in lines {
            let (name, value) = line.split_once(':')?;
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return None;
            }
            let value = value.trim();
            let is_second = match name.to_ascii_lowercase().as_str() {
                "host" => host.replace(value.split(':').next()?.to_string()).is_some(),
                "content-length" if value.bytes().all(|b| b.is_ascii_digit()) => length.replace(value.parse().ok()?).is_some(),
                "content-length" | "transfer-encoding" => return None,
                "connection" | "keep-alive" | "proxy-connection" | "upgrade" | "http2-settings" => continue,
                _ => false,
            };
            if is_second {
                return None;
            }
            kept.push_str(&format!("{line}\r\n"));
        }
        Some(Self { host: host?, length: length.unwrap_or(0), head: format!("{kept}Connection: close\r\n\r\n") })
    }
}

/// Takes a binary message apart.
struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, length: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(length)?;
        self.0 = rest;
        Some(taken)
    }

    /// What follows its own length, a number of `size` bytes.
    fn sized(&mut self, size: usize) -> Option<Fields<'a>> {
        let length = self.take(size)?.iter().fold(0, |length, byte| length << 8 | *byte as usize);
        self.take(length).map(Fields)
    }

    /// A number as Minecraft sends it, with seven bits in each byte.
    fn varint(&mut self) -> Option<usize> {
        let mut number = 0;
        for i in 0..5 {
            let byte = self.take(1)?[0];
            number |= ((byte & 0x7f) as usize) << (7 * i);
            if byte < 0x80 {
                return Some(number);
            }
        }
        None
    }
}

/// The server that the first packet of Minecraft 1.7 and later names, or `None` if it
/// is not such a packet.
fn joined_server(packet: &[u8]) -> Option<&str> {
    let mut packet = Fields(packet);
    if packet.varint()? != 0 {
        return None;
    }
    // The version of the protocol.
    packet.varint()?;
    let length = packet.varint()?;
    let host = std::str::from_utf8(packet.take(length)?).ok()?;
    // The port, then whether to ask for the state, join or be transferred.
    packet.take(2)?;
    if !(1..=3).contains(&packet.varint()?) || !packet.0.is_empty() {
        return None;
    }
    // Forge adds its own mark after a zero.
    host.split('\0').next()
}

/// The site that a TLS greeting asks for. `None` if it does not say, or if it may
/// carry a hidden second name (ECH, type 0xfe0d).
fn server_name(greeting: &[u8]) -> Option<&str> {
    let mut message = Fields(greeting);
    if message.take(1)? != [1] {
        return None;
    }
    let mut hello = message.sized(3)?;
    // The version and random bytes, then the session, the ciphers and compressions.
    hello.take(34)?;
    hello.sized(1)?;
    hello.sized(2)?;
    hello.sized(1)?;
    let mut extensions = hello.sized(2)?;
    let mut name = None;
    while !extensions.0.is_empty() {
        let kind = extensions.take(2)?;
        let mut value = extensions.sized(2)?;
        if kind == [0xfe, 0x0d] || (kind == [0, 0] && name.is_some()) {
            return None;
        }
        if kind == [0, 0] {
            let mut names = value.sized(2)?;
            if names.take(1)? != [0] {
                return None;
            }
            name = std::str::from_utf8(names.sized(2)?.0).ok();
            if !names.0.is_empty() {
                return None;
            }
        }
    }
    name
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
        let check_of = |text: &str| allowed.check_of((ip(text), 25565).into());
        assert_eq!(check_of("93.184.216.34"), None);
        for address in ["93.184.216.34", "10.0.0.1", "127.0.0.1", "169.254.1.1", "::1", "fd00::1", "::ffff:10.0.0.1"] {
            allowed.allow_address(ip(address), "example.org");
        }
        assert_eq!(check_of("93.184.216.34"), Some(Check::NamedSite));
        assert_eq!(check_of("192.168.1.5"), Some(Check::Nothing));
        for address in ["10.0.0.1", "127.0.0.1", "169.254.1.1", "::1", "fd00::1", "::ffff:10.0.0.1", "192.168.1.6"] {
            assert_eq!(check_of(address), None, "{address}");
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

    /// A TLS greeting with these extensions, as `(type, value)`.
    fn greeting(extensions: &[(u16, Vec<u8>)]) -> Vec<u8> {
        let sized = |bytes: Vec<u8>| [&(bytes.len() as u16).to_be_bytes()[..], &bytes].concat();
        let extensions = extensions.iter().flat_map(|(kind, value)| [kind.to_be_bytes().to_vec(), sized(value.clone())].concat());
        let hello = [vec![3; 34], vec![0], vec![0, 2, 1, 1], vec![1, 0], sized(extensions.collect())].concat();
        [vec![0x16, 3, 1], sized([vec![1, 0], sized(hello)].concat())].concat()
    }

    fn named(host: &str) -> (u16, Vec<u8>) {
        let length = host.len() as u16;
        (0, [&(length + 3).to_be_bytes()[..], &[0], &length.to_be_bytes(), host.as_bytes()].concat())
    }

    /// What reaches the server of what a game sends, or `None` if it is refused.
    async fn uploaded(check: Check, sent: &[u8]) -> Option<Vec<u8>> {
        let mut received = Vec::new();
        match allowed(&["mojang.com", "example.org"]).upload(sent, &mut received, check).await {
            Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                assert!(received.is_empty());
                None
            }
            _ => Some(received),
        }
    }

    #[tokio::test]
    async fn another_site_behind_an_allowed_address_is_refused() {
        let allowed = [greeting(&[(10, vec![1]), named("api.mojang.com")]), b"more".to_vec()].concat();
        assert_eq!(uploaded(Check::WebOnly, &allowed).await, Some(allowed));
        for refused in [
            greeting(&[named("evil.net")]), greeting(&[]), greeting(&[named("mojang.com"), named("evil.net")]),
            greeting(&[named("mojang.com"), (0xfe0d, vec![1])]), vec![0x16, 3, 1, 0, 2, 1, 0],
        ] {
            assert_eq!(uploaded(Check::NamedSite, &refused).await, None, "{refused:?}");
        }

        let sent = b"POST /a HTTP/1.1\r\nHost: mojang.com:80\r\nConnection: keep-alive\r\nContent-Length: 2\r\n\r\nhiGET / HTTP/1.1\r\nHost: evil.net\r\n\r\n";
        let passed = b"POST /a HTTP/1.1\r\nHost: mojang.com:80\r\nContent-Length: 2\r\nConnection: close\r\n\r\nhi";
        assert_eq!(uploaded(Check::WebOnly, sent).await.as_deref(), Some(&passed[..]));
        for refused in [
            "GET / HTTP/1.1\r\nHost: evil.net\r\n\r\n", "GET / HTTP/1.1\r\n\r\n", "GET http://evil.net/ HTTP/1.1\r\nHost: mojang.com\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: mojang.com\r\nHost: evil.net\r\n\r\n", "\r\nGET / HTTP/1.1\r\nHost: evil.net\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: mojang.com\r\n Host: evil.net\r\n\r\n", "GET / HTTP/1.1\r\nHost: mojang.com\nHost: evil.net\r\n\r\n",
            "POST / HTTP/1.1\r\nHost: mojang.com\r\nTransfer-Encoding: chunked\r\n\r\n", "PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n",
        ] {
            assert_eq!(uploaded(Check::WebOnly, refused.as_bytes()).await, None, "{refused:?}");
        }
    }

    /// The refusal goes into the log, where the name could look like a line of its own.
    #[tokio::test]
    async fn a_refused_name_stays_on_its_line() {
        let host = "evil.net\n[INFO] fine";
        let packet = [b"\0\x05", &[host.len() as u8][..], host.as_bytes(), b"\x63\xdd\x02"].concat();
        for sent in [[vec![packet.len() as u8], packet].concat(), greeting(&[named(host)])] {
            let refused = allowed(&["example.org"]).upload(&sent[..], &mut Vec::new(), Check::NamedSite).await.unwrap_err();
            assert!(refused.to_string().contains(r"evil.net\n[INFO]"), "{refused}");
        }
    }

    #[tokio::test]
    async fn the_games_own_protocol_needs_a_domain_of_the_users() {
        let join = |version: &[u8], host: &str, next: u8| {
            let packet = [b"\0", version, &[host.len() as u8], host.as_bytes(), b"\x63\xdd", &[next]].concat();
            let length = match packet.len() {
                short @ ..0x80 => vec![short as u8],
                long => vec![long as u8 | 0x80, (long >> 7) as u8],
            };
            [length, packet, b"more".to_vec()].concat()
        };
        let long = format!("play.example.org\0FML3\0{}", "x".repeat(100));
        for version in [&b"\x05"[..], b"\xff\x05", b"\xff\xff\xff\xff\x0f"] {
            for host in ["play.example.org", "mc.example.org.", "play.example.org\0FML\0", &long] {
                let joining = join(version, host, 2);
                assert_eq!(uploaded(Check::NamedSite, &joining).await.as_ref(), Some(&joining), "{host}");
                assert_eq!(uploaded(Check::WebOnly, &joining).await, None);
            }
        }
        let mut disguised = greeting(&[named("evil.net")]);
        disguised[1] = 0;
        let alert = [b"\x15\x00\x03\x00\x02\x01\x5a".to_vec(), greeting(&[named("evil.net")])].concat();
        for refused in [
            join(b"\x05", "evil.net", 2), join(b"\x05", "evil.net\0play.example.org", 2), join(b"\x05", "93.184.216.34", 2),
            join(b"\x05", "play.example.org", 0x5a), disguised, alert, vec![0; 9], vec![0xff; 9], vec![0x80; 9],
        ] {
            assert_eq!(uploaded(Check::NamedSite, &refused).await, None, "{refused:?}");
        }
        for (ping, passed) in [(&b"\xfe"[..], &b"\xfe"[..]), (b"\xfe\x01", b"\xfe\x01"), (b"\xfe\x01\xfa\0\x0b", b"\xfe\x01")] {
            assert_eq!(uploaded(Check::NamedSite, ping).await.as_deref(), Some(passed));
        }
    }

    #[test]
    fn only_the_ports_of_the_web_and_of_the_users_servers_are_allowed() {
        let allowed = allowed(&["mojang.com", "example.org", "example.net:25570", "10.0.0.1", "10.0.0.2:25570"]);
        let shared: IpAddr = "93.184.216.34".parse().unwrap();
        let checks = |address: IpAddr| [80, 443, 25565, 25570, 25571].map(|port| allowed.check_of((address, port).into()));
        let (web, game) = (Some(Check::WebOnly), Some(Check::NamedSite));
        allowed.allow_address(shared, "api.mojang.com");
        assert_eq!(checks(shared), [web, web, None, None, None]);
        allowed.allow_address(shared, "play.example.net");
        assert_eq!(checks(shared), [web, web, None, game, None]);
        allowed.allow_address(shared, "play.example.org");
        assert_eq!(checks(shared), [web, web, game, game, None]);
        assert_eq!(checks("10.0.0.1".parse().unwrap()), [Some(Check::Nothing); 5]);
        assert_eq!(checks("10.0.0.2".parse().unwrap()), [None, None, None, Some(Check::Nothing), None]);
        assert!(allowed.has_server("93.184.216.34") && !allowed.has_server("93.184.216.35"));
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
