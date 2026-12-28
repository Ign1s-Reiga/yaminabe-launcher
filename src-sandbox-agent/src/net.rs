use std::ffi::{CStr, CString, c_void};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::ptr::{null, null_mut};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HMODULE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Networking::WinSock::{
    ADDRINFOA, AF_INET, AF_INET6, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6, SOCKET, WSAEACCES, WSAHOST_NOT_FOUND,
    WSASetLastError, connect, getaddrinfo,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
use windows_sys::Win32::System::Threading::CreateEventW;

use crate::hook::{replace_import, system_function, wide};

/// The launcher's pipe, if the game's connections are to go through it.
const PIPE_VAR: &str = "YAMINABE_SANDBOX_PIPE";

static PIPE: OnceLock<Vec<u16>> = OnceLock::new();

/// Send Java's connections through the launcher, which decides about each. The
/// sandbox refuses any that is made in another way.
pub fn install(libraries: &[HMODULE]) {
    let Some(pipe) = std::env::var_os(PIPE_VAR) else { return };
    PIPE.get_or_init(|| wide(pipe));
    let hooks = [(c"connect", relayed_connect as *const c_void), (c"getaddrinfo", relayed_getaddrinfo as *const c_void)];
    for (name, replacement) in hooks {
        let Some(original) = system_function("ws2_32.dll", name) else { continue };
        for library in libraries {
            replace_import(*library, original, replacement);
        }
    }
}

/// One connection to the launcher. Overlapped, as otherwise a read that waits
/// would hold up a write.
struct Pipe(HANDLE);

unsafe impl Send for Pipe {}
unsafe impl Sync for Pipe {}

impl Drop for Pipe {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

impl Pipe {
    /// Send `request` and return the launcher's answer, a line.
    fn ask(request: &str) -> io::Result<(Self, String)> {
        let name = PIPE.get().ok_or(io::ErrorKind::NotConnected)?;
        let mut pipe = loop {
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(), GENERIC_READ | GENERIC_WRITE, 0, null(), OPEN_EXISTING, FILE_FLAG_OVERLAPPED, null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                break Pipe(handle);
            }
            let is_busy = unsafe { GetLastError() == ERROR_PIPE_BUSY && WaitNamedPipeW(name.as_ptr(), 5000) != 0 };
            if !is_busy {
                return Err(io::Error::last_os_error());
            }
        };
        pipe.write_all(format!("{request}\n").as_bytes())?;
        let mut answer = Vec::new();
        let mut byte = [0];
        while pipe.read(&mut byte)? == 1 && byte[0] != b'\n' {
            answer.push(byte[0]);
        }
        Ok((pipe, String::from_utf8_lossy(&answer).into_owned()))
    }

    fn finish(&self, start: impl FnOnce(*mut OVERLAPPED) -> i32) -> io::Result<usize> {
        unsafe {
            let mut operation: OVERLAPPED = std::mem::zeroed();
            operation.hEvent = CreateEventW(null(), 1, 0, null());
            if operation.hEvent.is_null() {
                return Err(io::Error::last_os_error());
            }
            let mut moved = 0;
            let done = (start(&mut operation) != 0 || GetLastError() == ERROR_IO_PENDING)
                && GetOverlappedResult(self.0, &operation, &mut moved, 1) != 0;
            let result = if done { Ok(moved as usize) } else { Err(io::Error::last_os_error()) };
            CloseHandle(operation.hEvent);
            result
        }
    }
}

impl Read for &Pipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.finish(|operation| unsafe {
            ReadFile(self.0, buffer.as_mut_ptr(), buffer.len() as u32, null_mut(), operation)
        });
        // The launcher closed its end.
        read.or_else(|e| if e.kind() == io::ErrorKind::BrokenPipe { Ok(0) } else { Err(e) })
    }
}

impl Write for &Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.finish(|operation| unsafe {
            WriteFile(self.0, bytes.as_ptr(), bytes.len() as u32, null_mut(), operation)
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for Pipe {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (&*self).read(buffer)
    }
}

impl Write for Pipe {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (&*self).write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

unsafe extern "system" fn relayed_getaddrinfo(
    host: *const u8, service: *const u8, hints: *const ADDRINFOA, result: *mut *mut ADDRINFOA,
) -> i32 {
    unsafe {
        if host.is_null() {
            return getaddrinfo(host, service, hints, result);
        }
        let name = CStr::from_ptr(host.cast()).to_string_lossy();
        if name.parse::<IpAddr>().is_ok() || name.eq_ignore_ascii_case("localhost") {
            return getaddrinfo(host, service, hints, result);
        }
        match Pipe::ask(&format!("resolve {name}")).map(|(_, answer)| CString::new(answer)) {
            Ok(Ok(address)) if !address.is_empty() => getaddrinfo(address.as_ptr().cast(), service, hints, result),
            _ => WSAHOST_NOT_FOUND,
        }
    }
}

unsafe fn destination(address: *const SOCKADDR) -> Option<SocketAddr> {
    unsafe {
        match (*address).sa_family {
            AF_INET => {
                let address = &*(address as *const SOCKADDR_IN);
                let ip = Ipv4Addr::from(u32::from_be(address.sin_addr.S_un.S_addr));
                Some((ip, u16::from_be(address.sin_port)).into())
            }
            AF_INET6 => {
                let address = &*(address as *const SOCKADDR_IN6);
                Some((IpAddr::from(address.sin6_addr.u.Byte).to_canonical(), u16::from_be(address.sin6_port)).into())
            }
            _ => None,
        }
    }
}

/// Connects the socket to a door of this process, behind which the launcher's
/// pipe is. So it stays a socket for Java, whichever way that uses it.
unsafe extern "system" fn relayed_connect(socket: SOCKET, address: *const SOCKADDR, size: i32) -> i32 {
    unsafe {
        let to = match destination(address) {
            Some(to) if !to.ip().is_loopback() && !to.ip().is_unspecified() => to,
            _ => return connect(socket, address, size),
        };
        let Ok(door) = open_door(to) else {
            WSASetLastError(WSAEACCES);
            return -1;
        };
        let door_port = door.to_be();
        if (*address).sa_family == AF_INET {
            let mut own = *(address as *const SOCKADDR_IN);
            own.sin_addr.S_un.S_addr = u32::from(Ipv4Addr::LOCALHOST).to_be();
            own.sin_port = door_port;
            connect(socket, (&raw const own).cast(), size)
        } else {
            let mut own = *(address as *const SOCKADDR_IN6);
            own.sin6_addr.u.Byte = Ipv4Addr::LOCALHOST.to_ipv6_mapped().octets();
            own.sin6_port = door_port;
            connect(socket, (&raw const own).cast(), size)
        }
    }
}

/// Ask the launcher for a connection `to` there, and return the port that leads to it.
fn open_door(to: SocketAddr) -> io::Result<u16> {
    let (pipe, answer) = Pipe::ask(&format!("connect {to}"))?;
    if answer != "ok" {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = door.local_addr()?.port();
    door.set_nonblocking(true)?;
    std::thread::Builder::new().name("sandbox-relay".into()).spawn(move || {
        if let Some(game) = first_visitor(&door) {
            drop(door);
            relay(game, pipe);
        }
    })?;
    Ok(port)
}

fn first_visitor(door: &TcpListener) -> Option<TcpStream> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match door.accept() {
            Ok((game, _)) => return game.set_nonblocking(false).ok().map(|()| game),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(1)),
            Err(_) => return None,
        }
    }
    None
}

fn relay(game: TcpStream, pipe: Pipe) {
    game.set_nodelay(true).ok();
    let pipe = Arc::new(pipe);
    let upload = game.try_clone().and_then(|game| {
        let pipe = pipe.clone();
        std::thread::Builder::new().name("sandbox-relay".into()).spawn(move || {
            io::copy(&mut &game, &mut &*pipe).ok();
            // An empty write reads as the end there, while answers still come back.
            (&*pipe).write(&[]).ok();
        })
    });
    if upload.is_ok() {
        io::copy(&mut &*pipe, &mut &game).ok();
    }
    game.shutdown(Shutdown::Both).ok();
}
