use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::Arc;
use std::time::Duration;

use log::warn;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use yaminabe_launcher_shared::datamodels::{
    DownloadSource, MAX_MODS_EACH, MAX_PLAYER_NAME, MAX_PLAYERS, MIN_PLAYERS, Player, Recipe, RoomStage, RoomView,
};
use yaminabe_launcher_shared::error::Error;

use crate::archive::is_plain_name;
use crate::commands::instance::{is_bare_file_name, new_instance_id};

/// Raised when launchers of different versions could not understand each other.
const PROTOCOL: u32 = 1;

/// Always the same if it is free, so that a router has to be set up only once.
const PORT: u16 = 25_599;

/// Without letters and digits that look alike.
const SECRET_LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const SECRET_LENGTH: usize = 10;

/// How long connecting, joining and each write may take.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(10);
/// How often each side says that it is still there, and how long a silence may be.
const HEARTBEAT: Duration = Duration::from_secs(10);
const SILENCE: Duration = Duration::from_secs(35);

/// The longest line that a host or a guest may send, in bytes.
const HOST_LINE: u64 = 1 << 20;
const GUEST_LINE: u64 = 4096;
/// How many connections may be open, also of those that have not joined.
const MAX_CONNECTIONS: usize = 2 * MAX_PLAYERS;

#[derive(Serialize, Deserialize)]
enum GuestLine {
    Join { protocol: u32, secret: String, name: String, mods: u32, curseforge: bool },
    Mods(u32),
}

#[derive(Serialize, Deserialize)]
enum HostLine {
    Table { you: u32, table: Table },
    Refused(String),
}

/// All that the players share. Each change of it goes to all of them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Table {
    pub recipe: Recipe,
    pub players: Vec<Player>,
    pub stage: RoomStage,
    /// What each launcher installs, once served.
    pub pot: Vec<DownloadSource>,
}

impl Table {
    /// Let a player change the number of their mods while the players gather.
    fn set_mods(&mut self, id: u32, mods: u32) -> bool {
        let mods = mods.clamp(1, self.recipe.max_each);
        let gathering = self.stage == RoomStage::Gathering;
        match self.players.iter_mut().find(|p| p.id == id && p.mods != mods) {
            Some(player) if gathering => player.mods = mods,
            _ => return false,
        }
        true
    }
}

/// The room this launcher is in. Dropping it leaves the room, and closes it if this
/// launcher is the host.
pub struct Room {
    table: Arc<watch::Sender<Table>>,
    you: u32,
    instance_id: String,
    /// The host's code for the others. A guest has none.
    invite: Option<String>,
    /// What a guest wants, for its connection to tell the host.
    mods: watch::Sender<u32>,
    connection: JoinHandle<()>,
}

impl Drop for Room {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

/// Who sits down at a table.
pub struct Guest {
    pub name: String,
    pub mods: u32,
    pub curseforge: bool,
}

impl Guest {
    fn sit(self, id: u32, recipe: &Recipe) -> Result<Player, Error> {
        let name: String = self.name.trim().chars().filter(|c| !c.is_control()).take(MAX_PLAYER_NAME).collect();
        if name.is_empty() {
            return Err(Error::Room("enter your name first.".into()));
        }
        Ok(Player { id, name, mods: self.mods.clamp(1, recipe.max_each), curseforge: self.curseforge })
    }
}

/// The recipe with its limits kept, or why it cannot be used. It also comes from other
/// computers, and names the versions to download.
fn checked(mut recipe: Recipe) -> Result<Recipe, Error> {
    let is_version = |text: &str| {
        !text.is_empty() && !text.contains("..") && text.chars().all(|c| c.is_ascii_alphanumeric() || ".-_+".contains(c))
    };
    if !is_version(&recipe.game_version) || !is_version(&recipe.mod_loader_version) {
        return Err(Error::Room("choose a Minecraft version and a mod loader first.".into()));
    }
    if recipe.mod_loader.mod_loader_id().is_none() {
        return Err(Error::Room("mods need a mod loader.".into()));
    }
    recipe.name = recipe.name.trim().to_string();
    // Also for Windows, or making the folder fails for every player after the drawing.
    if !is_bare_file_name(&recipe.name) || !is_plain_name(&recipe.name) {
        return Err(Error::Room(format!("'{}' cannot be used as an instance name.", recipe.name)));
    }
    recipe.max_each = recipe.max_each.clamp(1, MAX_MODS_EACH);
    recipe.banned = recipe.banned.iter().map(|word| word.trim().to_string()).filter(|word| !word.is_empty()).collect();
    Ok(recipe)
}

impl Room {
    /// Open a room on this computer, with `host` as its first player.
    pub async fn open(host: Guest, recipe: Recipe) -> Result<Self, Error> {
        let listener = match TcpListener::bind((Ipv4Addr::UNSPECIFIED, PORT)).await {
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).await,
            bound => bound,
        }?;
        Self::open_on(listener, host, recipe)
    }

    fn open_on(listener: TcpListener, host: Guest, recipe: Recipe) -> Result<Self, Error> {
        let recipe = checked(recipe)?;
        let host = host.sit(0, &recipe)?;
        let mods = watch::Sender::new(host.mods);
        let table = Table { recipe, players: vec![host], stage: RoomStage::Gathering, pot: Vec::new() };
        let table = Arc::new(watch::Sender::new(table));
        let secret = new_secret()?;
        let invite = Some(format!("{}:{}#{secret}", own_address(), listener.local_addr()?.port()));
        let connection = tokio::spawn(welcome(listener, table.clone(), secret));
        Ok(Room { table, you: 0, instance_id: new_instance_id(), invite, mods, connection })
    }

    /// Join the room that `invite` leads to.
    pub async fn join(invite: &str, guest: Guest) -> Result<Self, Error> {
        let unusable = || Error::Room("this is not an invite code. It looks like 192.168.1.5:25599#ABCDE23456.".into());
        let (address, secret) = invite.trim().split_once('#').ok_or_else(unusable)?;
        if !address.contains(':') {
            return Err(unusable());
        }
        let stream = match tokio::time::timeout(ANSWER_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => return Err(Error::Room(format!("the host at {address} cannot be reached ({e})."))),
            Err(_) => return Err(Error::Room(format!(
                "the host at {address} did not answer. Check the address, and that the host's firewall lets the launcher through."
            ))),
        };
        let (reader, mut writer) = stream.into_split();
        let mut reader = BufReader::new(reader);
        let Guest { name, mods, curseforge } = guest;
        let join = GuestLine::Join { protocol: PROTOCOL, secret: secret.trim().to_uppercase(), name, mods, curseforge };
        write_line(&mut writer, &join).await?;
        let (you, first) = match read_line(&mut reader, HOST_LINE, ANSWER_TIMEOUT).await? {
            HostLine::Table { you, table } => (you, table),
            HostLine::Refused(why) => return Err(Error::Room(why)),
        };
        checked(first.recipe.clone())?;
        let table = Arc::new(watch::Sender::new(first));
        let wanted = watch::Sender::new(mods);
        let connection = tokio::spawn(follow(reader, writer, table.clone(), wanted.subscribe()));
        Ok(Room { table, you, instance_id: new_instance_id(), invite: None, mods: wanted, connection })
    }

    /// See each change of the table until the room is left.
    pub fn watch(&self) -> watch::Receiver<Table> {
        self.table.subscribe()
    }

    pub fn is_host(&self) -> bool {
        self.invite.is_some()
    }

    pub fn view(&self, table: &Table) -> RoomView {
        RoomView {
            recipe: table.recipe.clone(),
            players: table.players.clone(),
            stage: table.stage.clone(),
            you: self.you,
            invite: self.invite.clone(),
            instance_id: self.instance_id.clone(),
        }
    }

    pub fn table(&self) -> Table {
        self.table.borrow().clone()
    }

    /// Change how many mods this player throws in.
    pub fn set_mods(&self, mods: u32) {
        if self.is_host() {
            self.table.send_if_modified(|table| table.set_mods(self.you, mods));
        } else {
            self.mods.send_replace(mods);
        }
    }

    /// Change the recipe, which only the host can.
    pub fn set_recipe(&self, recipe: Recipe) -> Result<(), Error> {
        let recipe = checked(recipe)?;
        self.only_host()?;
        self.table.send_if_modified(|table| {
            if table.stage != RoomStage::Gathering {
                return false;
            }
            for player in &mut table.players {
                player.mods = player.mods.min(recipe.max_each);
            }
            table.recipe = recipe;
            true
        });
        Ok(())
    }

    /// Stop letting players in, and return the table to draw the mods for.
    pub fn start(&self) -> Result<Table, Error> {
        self.only_host()?;
        let mut started = Err(Error::Room("the mods are being drawn already.".into()));
        self.table.send_if_modified(|table| {
            if table.stage != RoomStage::Gathering {
                return false;
            }
            if table.players.len() < MIN_PLAYERS {
                started = Err(Error::Room(format!("a yaminabe needs at least {MIN_PLAYERS} players.")));
                return false;
            }
            table.stage = RoomStage::Drawing { done: 0, of: table.players.iter().map(|p| p.mods).sum() };
            started = Ok(table.clone());
            true
        });
        started
    }

    pub fn report(&self, done: u32) {
        self.table.send_modify(|table| {
            if let RoomStage::Drawing { done: before, .. } = &mut table.stage {
                *before = done;
            }
        });
    }

    /// End the drawing: serve what it brought, or let the players change something.
    pub fn end(&self, pot: Option<Vec<DownloadSource>>) {
        self.table.send_modify(|table| {
            table.stage = if pot.is_some() { RoomStage::Served } else { RoomStage::Gathering };
            table.pot = pot.unwrap_or_default();
        });
    }

    fn only_host(&self) -> Result<(), Error> {
        if self.is_host() { Ok(()) } else { Err(Error::Room("only the host can do this.".into())) }
    }
}

/// Let guests in until the room is left.
async fn welcome(listener: TcpListener, table: Arc<watch::Sender<Table>>, secret: String) {
    // Dropped together with this task, which ends them all.
    let mut guests = JoinSet::new();
    for id in 1.. {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(e) => {
                warn!("a guest could not connect: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
                continue;
            }
        };
        while guests.try_join_next().is_some() {}
        if guests.len() < MAX_CONNECTIONS {
            let (table, secret) = (table.clone(), secret.clone());
            guests.spawn(async move {
                if let Err(e) = serve_guest(stream, id, &table, &secret).await {
                    warn!("guest {id} is gone: {e}");
                }
            });
        }
    }
}

/// Takes the player from the table when the connection ends.
struct Seat<'a> {
    id: u32,
    table: &'a watch::Sender<Table>,
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.table.send_if_modified(|table| {
            // Guests also hang up once they have been served.
            let left = table.stage != RoomStage::Served;
            if left {
                table.players.retain(|player| player.id != self.id);
            }
            left
        });
    }
}

async fn serve_guest(stream: TcpStream, id: u32, table: &watch::Sender<Table>, secret: &str) -> Result<(), Error> {
    let (reader, mut writer) = stream.into_split();
    let mut reader = BufReader::new(reader);
    let joined = match read_line(&mut reader, GUEST_LINE, ANSWER_TIMEOUT).await? {
        GuestLine::Join { protocol, .. } if protocol != PROTOCOL => {
            Err(Error::Room("the host has another version of the launcher. Update both.".into()))
        }
        GuestLine::Join { secret: given, name, mods, curseforge, .. } if given == secret => {
            sit_down(table, id, Guest { name, mods, curseforge })
        }
        _ => Err(Error::Room("the invite code is wrong or from an earlier room.".into())),
    };
    if let Err(e) = joined {
        let why = match e {
            Error::Room(why) => why,
            e => e.to_string(),
        };
        return write_line(&mut writer, &HostLine::Refused(why)).await;
    }
    let _seat = Seat { id, table };
    let mut changes = table.subscribe();
    let tell = async {
        loop {
            let now = changes.borrow_and_update().clone();
            write_line(&mut writer, &HostLine::Table { you: id, table: now }).await?;
            tokio::select! {
                changed = changes.changed() => if changed.is_err() { return Ok(()) },
                () = tokio::time::sleep(HEARTBEAT) => {}
            }
        }
    };
    let listen = async {
        loop {
            if let GuestLine::Mods(mods) = read_line(&mut reader, GUEST_LINE, SILENCE).await? {
                table.send_if_modified(|table| table.set_mods(id, mods));
            }
        }
    };
    tokio::select! {
        ended = tell => ended,
        ended = listen => ended,
    }
}

fn sit_down(table: &watch::Sender<Table>, id: u32, guest: Guest) -> Result<(), Error> {
    let mut sat = Ok(());
    table.send_if_modified(|table| {
        sat = if table.stage != RoomStage::Gathering {
            Err(Error::Room("the mods are being drawn already.".into()))
        } else if table.players.len() >= MAX_PLAYERS {
            Err(Error::Room("the room is full.".into()))
        } else {
            guest.sit(id, &table.recipe).map(|player| table.players.push(player))
        };
        sat.is_ok()
    });
    sat
}

/// Keep a guest's table like the host's until the connection ends.
async fn follow(
    mut reader: impl AsyncBufRead + Unpin,
    mut writer: impl AsyncWrite + Unpin,
    table: Arc<watch::Sender<Table>>,
    mut mods: watch::Receiver<u32>,
) {
    let tell = async {
        loop {
            let wanted = *mods.borrow_and_update();
            write_line(&mut writer, &GuestLine::Mods(wanted)).await?;
            tokio::select! {
                changed = mods.changed() => if changed.is_err() { return Ok(()) },
                () = tokio::time::sleep(HEARTBEAT) => {}
            }
        }
    };
    let listen = async {
        loop {
            match read_line(&mut reader, HOST_LINE, SILENCE).await? {
                HostLine::Table { table: mut new, .. } => {
                    new.recipe = checked(new.recipe)?;
                    let served = new.stage == RoomStage::Served;
                    table.send_replace(new);
                    if served {
                        return Ok(());
                    }
                }
                HostLine::Refused(why) => return Err(Error::Room(why)),
            }
        }
    };
    let ended: Result<(), Error> = tokio::select! {
        ended = tell => ended,
        ended = listen => ended,
    };
    if let Err(e) = ended {
        warn!("the connection to the host ended: {e}");
        table.send_modify(|table| table.stage = RoomStage::Closed("The host has closed the room, or the connection was lost.".into()));
    }
}

async fn write_line<T: Serialize>(to: &mut (impl AsyncWrite + Unpin), line: &T) -> Result<(), Error> {
    let mut bytes = serde_json::to_vec(line)?;
    bytes.push(b'\n');
    let written = tokio::time::timeout(ANSWER_TIMEOUT, to.write_all(&bytes)).await;
    Ok(written.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))?)
}

/// The next line, which has to arrive in time and in no more than `limit` bytes.
async fn read_line<T: DeserializeOwned>(
    from: &mut (impl AsyncBufRead + Unpin),
    limit: u64,
    patience: Duration,
) -> Result<T, Error> {
    let mut bytes = Vec::new();
    let mut limited = from.take(limit);
    let read = tokio::time::timeout(patience, limited.read_until(b'\n', &mut bytes)).await;
    read.unwrap_or_else(|_| Err(std::io::ErrorKind::TimedOut.into()))?;
    if bytes.last() != Some(&b'\n') {
        return Err(Error::Room("the other side has ended the connection.".into()));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn new_secret() -> Result<String, Error> {
    let mut bytes = [0; SECRET_LENGTH];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    Ok(bytes.iter().map(|byte| SECRET_LETTERS[usize::from(byte % 32)] as char).collect())
}

/// This computer's address in its own network. Nothing is sent to find it.
fn own_address() -> IpAddr {
    let found = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| {
        socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
        socket.local_addr()
    });
    found.map_or(Ipv4Addr::LOCALHOST.into(), |address| address.ip())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::yaminabe::draw::tests::recipe;

    fn guest(name: &str, mods: u32) -> Guest {
        Guest { name: name.into(), mods, curseforge: false }
    }

    /// A room that only this computer can reach, and its code.
    async fn open() -> (Room, String) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let room = Room::open_on(listener, guest("Host", 3), recipe()).unwrap();
        let secret = room.invite.as_ref().unwrap().split_once('#').unwrap().1.to_string();
        (room, format!("127.0.0.1:{port}#{secret}"))
    }

    async fn until(room: &Room, is_so: impl FnMut(&Table) -> bool) -> Table {
        let mut table = room.watch();
        let found = tokio::time::timeout(Duration::from_secs(5), table.wait_for(is_so)).await;
        found.expect("it does not happen").unwrap().clone()
    }

    async fn refusal(invite: &str, guest: Guest) -> String {
        Room::join(invite, guest).await.err().expect("let in").to_string()
    }

    #[tokio::test]
    async fn players_share_one_table_until_it_is_served() {
        let (host, invite) = open().await;
        assert!(host.start().unwrap_err().to_string().contains("at least 2"));
        let friend = Room::join(&invite.to_lowercase(), guest(" Friend ", 99)).await.unwrap();
        let table = until(&host, |t| t.players.len() == 2).await;
        assert_eq!((table.players[1].name.as_str(), table.players[1].mods), ("Friend", 10), "the host's limit counts");

        friend.set_mods(4);
        until(&host, |t| t.players[1].mods == 4).await;
        assert!(friend.set_recipe(recipe()).is_err());
        assert!(friend.start().is_err());
        host.set_recipe(Recipe { max_each: 2, min_downloads: 7, ..recipe() }).unwrap();
        let table = until(&friend, |t| t.recipe.min_downloads == 7).await;
        assert_eq!(table.players.iter().map(|p| p.mods).collect::<Vec<_>>(), [2, 2]);

        assert_eq!(host.start().unwrap().stage, RoomStage::Drawing { done: 0, of: 4 });
        assert!(host.start().is_err());
        assert!(refusal(&invite, guest("Late", 1)).await.contains("already"));
        let pot = vec![DownloadSource::Modrinth { project_id: "a".into(), version_id: "b".into() }];
        host.end(Some(pot.clone()));
        assert_eq!(until(&friend, |t| t.stage == RoomStage::Served).await.pot, pot);
        drop(host);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(friend.table().stage, RoomStage::Served, "it stays so without the host");
    }

    #[tokio::test]
    async fn leaving_frees_the_seat_and_ends_the_room_with_the_host() {
        let (host, invite) = open().await;
        let friend = Room::join(&invite, guest("Friend", 1)).await.unwrap();
        until(&host, |t| t.players.len() == 2).await;
        drop(friend);
        until(&host, |t| t.players.len() == 1).await;
        let friend = Room::join(&invite, guest("Friend", 1)).await.unwrap();
        drop(host);
        until(&friend, |t| matches!(t.stage, RoomStage::Closed(_))).await;
    }

    #[tokio::test]
    async fn strangers_are_kept_out() {
        let (host, invite) = open().await;
        let address = invite.split_once('#').unwrap().0;
        assert!(refusal(&format!("{address}#AAAAAAAAAA"), guest("Stranger", 1)).await.contains("invite code"));
        assert!(refusal(address, guest("Stranger", 1)).await.contains("not an invite code"));
        assert!(refusal(&invite, guest("\n", 1)).await.contains("name"));

        // One that never ends its line gets no more than the limit.
        let mut stream = TcpStream::connect(address).await.unwrap();
        stream.write_all(&vec![b'x'; GUEST_LINE as usize]).await.unwrap();
        let mut answer = Vec::new();
        let closed = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut answer)).await;
        assert!(closed.is_ok() && answer.is_empty());
        assert_eq!(host.table().players.len(), 1);
    }

    #[test]
    fn a_recipe_cannot_name_a_path() {
        assert!(checked(recipe()).is_ok());
        for bad in ["", "../1.20.1", "1.20.1/x", "1..2"] {
            assert!(checked(Recipe { game_version: bad.into(), ..recipe() }).is_err(), "{bad}");
            assert!(checked(Recipe { mod_loader_version: bad.into(), ..recipe() }).is_err(), "{bad}");
        }
        for bad in ["../x", "a..b", "Ready?", "a*b", "<x>", "a|b", "\"x\"", "NUL", "Pot."] {
            assert!(checked(Recipe { name: bad.into(), ..recipe() }).is_err(), "{bad}");
        }
    }
}
