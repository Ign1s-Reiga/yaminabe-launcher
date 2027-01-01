use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, OnceLock};

use log::warn;
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, HANDLE, HANDLE_FLAG_INHERIT, LocalFree, SetHandleInformation,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    GetNamedSecurityInfoW, SE_FILE_OBJECT, SetEntriesInAclW, SetNamedSecurityInfoW, TRUSTEE_IS_SID,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
    GetAppContainerFolderPath,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, CONTAINER_INHERIT_ACE, CopySid, DACL_SECURITY_INFORMATION, DeriveCapabilitySidsFromName,
    EqualSid, FreeSid, GetAce, GetLengthSid, GetSecurityDescriptorDacl, GetTokenInformation, INHERIT_ONLY_ACE,
    INHERITED_ACE, OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES, SECURITY_CAPABILITIES,
    SID_AND_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER, TokenIsAppContainer, TokenUser,
};
use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION,
    ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use yaminabe_launcher_shared::error::Error;

use super::{Process, STARTING};
use super::relay::Allowed;
use crate::bin_dir;
use crate::commands::instance::LAUNCHER_DIR;
use crate::http_utils::sha1_hex;

/// The library that makes Java cope with the sandbox, built by `build.rs`.
const AGENT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/sandbox_agent.dll"));

/// Lets every sandboxed program read what all instances share. One permission for
/// all, as one for each instance would fill the permissions of every file.
const SHARED_FILES: &str = "yaminabeSharedFiles";
const INTERNET: &str = "internetClient";

const READ: u32 = 0x0012_00A9;
/// Also change and delete.
const WRITE: u32 = 0x0013_01BF;
/// Also add files, but not delete the folder itself or what is in it.
const ADD: u32 = 0x0012_01BF;
const FULL: u32 = 0x001F_01FF;

/// The variables of the launcher that a sandboxed program gets. The others can
/// hold the user's secrets, or tell Java to load something.
const PASSED_ON: [&str; 21] = [
    "ALLUSERSPROFILE", "CommonProgramFiles", "CommonProgramFiles(x86)", "CommonProgramW6432", "COMPUTERNAME", "ComSpec",
    "DriverData", "NUMBER_OF_PROCESSORS", "OS", "Path", "PATHEXT", "PROCESSOR_ARCHITECTURE", "PROCESSOR_IDENTIFIER",
    "PROCESSOR_LEVEL", "PROCESSOR_REVISION", "ProgramData", "ProgramFiles", "ProgramFiles(x86)", "ProgramW6432",
    "SystemDrive", "SystemRoot",
];

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// The error of a function that returns its code.
fn check(code: u32) -> io::Result<()> {
    if code == 0 { Ok(()) } else { Err(io::Error::from_raw_os_error(code as i32)) }
}

/// The error of a function that returns 0 on failure.
fn check_bool(result: i32) -> io::Result<()> {
    if result != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Who a permission is for.
#[derive(Clone)]
struct Sid(Vec<u32>);

impl Sid {
    unsafe fn copy(sid: PSID) -> io::Result<Self> {
        unsafe {
            let length = GetLengthSid(sid);
            let mut own = vec![0u32; length.div_ceil(4) as usize];
            check_bool(CopySid(length, own.as_mut_ptr().cast(), sid))?;
            Ok(Self(own))
        }
    }

    fn of_capability(name: &str) -> io::Result<Self> {
        unsafe {
            let (mut groups, mut group_count) = (null_mut(), 0);
            let (mut sids, mut count) = (null_mut(), 0);
            let name = wide(name);
            check_bool(DeriveCapabilitySidsFromName(name.as_ptr(), &mut groups, &mut group_count, &mut sids, &mut count))?;
            let own = if count > 0 { Self::copy(*sids) } else { Err(io::ErrorKind::NotFound.into()) };
            for (list, count) in [(groups, group_count), (sids, count)] {
                (0..count as usize).for_each(|i| { LocalFree(*list.add(i)); });
                LocalFree(list.cast());
            }
            own
        }
    }

    fn of_user() -> io::Result<Self> {
        unsafe {
            let mut token = null_mut();
            check_bool(OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token))?;
            let token = OwnedHandle::from_raw_handle(token);
            let mut user = [0u64; 32];
            let mut length = 0;
            check_bool(GetTokenInformation(
                token.as_raw_handle(), TokenUser, user.as_mut_ptr().cast(), size_of_val(&user) as u32, &mut length,
            ))?;
            Self::copy((*(user.as_ptr() as *const TOKEN_USER)).User.Sid)
        }
    }

    fn as_ptr(&self) -> PSID {
        self.0.as_ptr() as PSID
    }

    fn to_text(&self) -> io::Result<String> {
        unsafe {
            let mut text = null_mut();
            check_bool(ConvertSidToStringSidW(self.as_ptr(), &mut text))?;
            let own = from_wide(text);
            LocalFree(text.cast());
            Ok(own)
        }
    }
}

unsafe fn from_wide(text: *const u16) -> String {
    unsafe {
        let length = (0..).take_while(|i| *text.add(*i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(text, length))
    }
}

/// A security descriptor made from its text form.
struct Descriptor(*mut core::ffi::c_void);

// Only read after it was made.
unsafe impl Send for Descriptor {}
unsafe impl Sync for Descriptor {}

impl Descriptor {
    fn parse(text: &str) -> io::Result<Self> {
        let mut descriptor = null_mut();
        check_bool(unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(text).as_ptr(), 1, &mut descriptor, null_mut())
        })?;
        Ok(Self(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe { LocalFree(self.0) };
    }
}

/// Whether `list` has exactly this permission, set at the file itself or inherited.
unsafe fn has_permission(list: *const ACL, sid: &Sid, rights: u32, inherit: u32) -> bool {
    unsafe {
        !list.is_null() && (0..(*list).AceCount as u32).any(|i| {
            let mut entry = null_mut();
            if GetAce(list, i, &mut entry) == 0 {
                return false;
            }
            let entry = &*(entry as *const ACCESS_ALLOWED_ACE);
            // Type 0 allows. Only its layout has the SID at this place.
            entry.Header.AceType == 0 && entry.Header.AceFlags as u32 & !INHERITED_ACE == inherit && entry.Mask == rights
                && EqualSid((&raw const entry.SidStart) as PSID, sid.as_ptr()) != 0
        })
    }
}

/// Add permissions for `sid` to `path`, as `(rights, inherit)`, and with that to all
/// in it. Quick if it has them already.
fn permit(path: &Path, sid: &Sid, permissions: &[(u32, u32)]) -> io::Result<()> {
    let path = wide(path);
    unsafe {
        let (mut list, mut descriptor) = (null_mut(), null_mut());
        check(GetNamedSecurityInfoW(
            path.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut list, null_mut(),
            &mut descriptor,
        ))?;
        let _descriptor = Descriptor(descriptor);
        if permissions.iter().all(|(rights, inherit)| has_permission(list, sid, *rights, *inherit)) {
            return Ok(());
        }
        let entries: Vec<EXPLICIT_ACCESS_W> = permissions.iter().map(|(rights, inherit)| {
            let mut entry: EXPLICIT_ACCESS_W = std::mem::zeroed();
            entry.grfAccessPermissions = *rights;
            entry.grfAccessMode = GRANT_ACCESS;
            entry.grfInheritance = *inherit;
            entry.Trustee.TrusteeForm = TRUSTEE_IS_SID;
            entry.Trustee.ptstrName = sid.as_ptr().cast();
            entry
        }).collect();
        let mut changed = null_mut();
        check(SetEntriesInAclW(entries.len() as u32, entries.as_ptr(), list, &mut changed))?;
        let result = check(SetNamedSecurityInfoW(
            path.as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), changed, null(),
        ));
        LocalFree(changed.cast());
        result
    }
}

/// Let `sid` write to all in the instance `dir` that it cannot yet. What was moved
/// there, such as a mod out of the downloads, kept the permissions of where it was,
/// and not every Windows 11 passes on those of `dir` when they are set again.
fn permit_moved(dir: &Path, sid: &Sid) -> io::Result<()> {
    // The full form of the path, which can be longer than 260 characters.
    let dir = dir.canonicalize()?;
    // As it is spelled on the disk, so it is never taken for another folder.
    let launcher_dir = dir.join(LAUNCHER_DIR).canonicalize()?;
    let mut folders = vec![dir];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let (path, kind) = (entry.path(), entry.file_type()?);
            // What a link leads to is not the instance's.
            if kind.is_symlink() || path == launcher_dir {
                continue;
            }
            // The game does without this one file, as it is refused.
            if let Err(e) = permit(&path, sid, &[(WRITE, if kind.is_dir() { INHERITED } else { 0 })]) {
                // Escaped, as the game may have chosen the name.
                warn!("cannot let the sandbox use {path:?}: {e}");
            }
            if kind.is_dir() {
                folders.push(path);
            }
        }
    }
    Ok(())
}

/// Let only the user, the system and administrators at `dir`, whatever the folder
/// around it allows. A sandboxed program cannot delete it either.
fn protect(dir: &Path) -> io::Result<()> {
    let user = Sid::of_user()?.to_text()?;
    let descriptor = Descriptor::parse(&format!(
        "D:P(A;OICI;{FULL:#x};;;{user})(A;OICI;{FULL:#x};;;SY)(A;OICI;{FULL:#x};;;BA)"
    ))?;
    unsafe {
        let (mut present, mut list, mut defaulted) = (0, null_mut(), 0);
        check_bool(GetSecurityDescriptorDacl(descriptor.0, &mut present, &mut list, &mut defaulted))?;
        check(SetNamedSecurityInfoW(
            wide(dir).as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(), null_mut(), list, null(),
        ))
    }
}

pub enum Access {
    Read,
    Write,
    /// Write to all but the launcher's folder in it.
    Instance,
}

/// A Windows AppContainer: a program in it can use only what allows the container
/// itself, and not all that its user can.
pub struct Container {
    sid: Sid,
    shared_files: Sid,
    capabilities: Vec<Sid>,
    /// Its own folder, which only it and the user can get at.
    folder: PathBuf,
}

fn game_container(id: &str) -> String {
    // At most 64 characters, of which an ID can have others than Windows takes.
    format!("yaminabe.{}", sha1_hex(id.as_bytes()))
}

impl Container {
    pub fn for_game(id: &str, internet: bool) -> Result<Self, Error> {
        Self::open(&game_container(id), internet)
    }

    pub fn for_installer() -> Result<Self, Error> {
        Self::open("yaminabe.installer", false)
    }

    fn open(name: &str, internet: bool) -> Result<Self, Error> {
        let opened = Self::try_open(name, internet).and_then(|container| {
            permit(bin_dir(), &container.shared_files, &[(READ, INHERITED)])?;
            Ok(container)
        });
        opened.map_err(|e| Error::Unsupported(format!("Windows could not set up the sandbox: {e}")))
    }

    fn try_open(name: &str, internet: bool) -> io::Result<Self> {
        let sid = unsafe {
            let name = wide(name);
            let title = wide("Yaminabe Launcher");
            let mut sid = null_mut();
            let mut result = CreateAppContainerProfile(name.as_ptr(), title.as_ptr(), title.as_ptr(), null(), 0, &mut sid);
            // The code as an HRESULT.
            if result as u32 == 0x8007_0000 | ERROR_ALREADY_EXISTS {
                result = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid);
            }
            if result != 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            let own = Sid::copy(sid);
            FreeSid(sid);
            own?
        };
        let folder = unsafe {
            let mut path = null_mut();
            let result = GetAppContainerFolderPath(wide(sid.to_text()?).as_ptr(), &mut path);
            if result != 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            let folder = PathBuf::from(from_wide(path));
            CoTaskMemFree(path.cast());
            folder
        };
        let shared_files = Sid::of_capability(SHARED_FILES)?;
        let mut capabilities = vec![shared_files.clone()];
        if internet {
            capabilities.push(Sid::of_capability(INTERNET)?);
        }
        let container = Self { sid, shared_files, capabilities, folder };
        std::fs::create_dir_all(container.temp_dir())?;
        std::fs::create_dir_all(container.home_dir())?;
        Ok(container)
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.folder.join("Temp")
    }

    fn home_dir(&self) -> PathBuf {
        self.folder.join("Home")
    }

    pub fn allow(&self, path: &Path, access: Access) -> Result<(), Error> {
        let allowed = match access {
            Access::Read => permit(path, &self.sid, &[(READ, if path.is_dir() { INHERITED } else { 0 })]),
            Access::Write => permit(path, &self.sid, &[(WRITE, INHERITED)]),
            Access::Instance => permit(path, &self.sid, &[(ADD, 0), (WRITE, INHERITED | INHERIT_ONLY_ACE)])
                .and_then(|()| protect(&path.join(LAUNCHER_DIR)))
                .and_then(|()| permit_moved(path, &self.sid)),
        };
        allowed.map_err(|e| Error::Unsupported(format!("cannot set the sandbox's permissions of {}: {e}", path.display())))
    }

    /// Allow to read a Java that is not the launcher's own. One where programs are
    /// installed is readable already, and its permissions cannot be changed.
    pub fn allow_java(&self, java: &str) -> Result<(), Error> {
        let Some(home) = Path::new(java).parent().and_then(Path::parent) else { return Ok(()) };
        // Never a whole drive or another folder that `java` happens to be in.
        let is_java = home.join("bin").is_dir() && home.join("lib").is_dir() && home.parent().is_some();
        if Path::new(java).is_absolute() && is_java && !home.starts_with(bin_dir())
            && let Err(e) = permit(home, &self.shared_files, &[(READ, INHERITED)])
        {
            warn!("cannot let the sandbox read {}, which it may already: {e}", home.display());
        }
        Ok(())
    }

    /// Put the agent where the sandbox can read it. Compared, as a game without a
    /// sandbox can write there.
    fn agent(&self) -> io::Result<PathBuf> {
        let path = bin_dir().join(format!("sandbox-agent-{}.dll", &sha1_hex(AGENT)[..12]));
        if std::fs::read(&path).ok().as_deref() != Some(AGENT) {
            crate::json::write_file(&path, AGENT).map_err(io::Error::other)?;
        }
        Ok(path)
    }

    pub fn spawn(
        &self, java: &str, args: &[String], dir: &Path, check_file: &Path, domains: Option<Vec<String>>, clipboard: bool,
    ) -> io::Result<Process> {
        let mut variables: Vec<(String, String)> = PASSED_ON.iter()
            .filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?)))
            .collect();
        let (home, temp) = (self.home_dir(), self.temp_dir());
        for (name, value) in [
            ("windir", Path::new(&std::env::var_os("SystemRoot").unwrap_or_default())),
            ("USERPROFILE", home.as_path()), ("APPDATA", &home.join("AppData/Roaming")), ("LOCALAPPDATA", &self.folder),
            ("TEMP", &temp), ("TMP", &temp), ("YAMINABE_SANDBOX_CHECK", check_file),
        ] {
            variables.push((name.into(), value.to_string_lossy().into_owned()));
        }
        let relay = domains.map(|domains| Relay::start(&self.sid, domains)).transpose()?;
        if let Some(relay) = &relay {
            variables.push(("YAMINABE_SANDBOX_PIPE".into(), relay.name.clone()));
        }

        let mut line = vec![
            java.to_string(),
            format!("-agentpath:{}", self.agent()?.display()),
            format!("-Duser.home={}", home.display()),
            format!("-Djava.io.tmpdir={}", temp.display()),
        ];
        line.extend_from_slice(args);
        let line = line.iter().map(|arg| quote(arg)).collect::<Vec<_>>().join(" ");

        let (stdout, stdout_end) = io::pipe()?;
        let (stderr, stderr_end) = io::pipe()?;
        let stdin = std::fs::File::open("NUL")?;
        let started = self.create_process(
            &line, dir, &environment(variables), [stdin.as_raw_handle(), stdout_end.as_raw_handle(), stderr_end.as_raw_handle()],
            clipboard,
        );
        // Else the output would never end.
        drop((stdout_end, stderr_end));
        let Started { process, job, pid } = started?;
        let job = Arc::new(job);
        let job_to_stop = job.clone();

        Ok(Process {
            pid: Some(pid),
            stdout: tokio::process::ChildStdout::from_std(OwnedHandle::from(stdout).into())?,
            stderr: tokio::process::ChildStderr::from_std(OwnedHandle::from(stderr).into())?,
            exit: Box::pin(async move {
                let _relay = relay;
                tokio::task::spawn_blocking(move || unsafe {
                    WaitForSingleObject(process.as_raw_handle(), INFINITE);
                    let mut code = 0;
                    check_bool(GetExitCodeProcess(process.as_raw_handle(), &mut code))?;
                    // What the program started could otherwise go on in its folder.
                    check_bool(TerminateJobObject(job.as_raw_handle(), 1))?;
                    Ok(code as i32)
                }).await.map_err(io::Error::other)?
            }),
            stop: Some(Box::new(move || {
                if let Err(e) = check_bool(unsafe { TerminateJobObject(job_to_stop.as_raw_handle(), 1) }) {
                    warn!("cannot stop sandboxed program {pid}: {e}");
                }
            })),
        })
    }

    /// Start the command `line` with these handles only, in a job that ends it
    /// together with all it started, also when the launcher ends. The container itself
    /// does not keep the `clipboard` from them, so the job does.
    fn create_process(
        &self, line: &str, dir: &Path, environment: &[u16], io: [HANDLE; 3], clipboard: bool,
    ) -> io::Result<Started> {
        unsafe {
            let job = CreateJobObjectW(null(), null());
            if job.is_null() {
                return Err(io::Error::last_os_error());
            }
            let job = OwnedHandle::from_raw_handle(job);
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            check_bool(SetInformationJobObject(
                job.as_raw_handle(), JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32,
            ))?;
            if !clipboard {
                let limits = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                    UIRestrictionsClass: JOB_OBJECT_UILIMIT_READCLIPBOARD | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
                };
                check_bool(SetInformationJobObject(
                    job.as_raw_handle(), JobObjectBasicUIRestrictions, (&raw const limits).cast(), size_of_val(&limits) as u32,
                ))?;
            }

            let capabilities: Vec<SID_AND_ATTRIBUTES> = self.capabilities.iter()
                .map(|sid| SID_AND_ATTRIBUTES { Sid: sid.as_ptr(), Attributes: SE_GROUP_ENABLED })
                .collect();
            let container = SECURITY_CAPABILITIES {
                AppContainerSid: self.sid.as_ptr(),
                Capabilities: capabilities.as_ptr().cast_mut(),
                CapabilityCount: capabilities.len() as u32,
                Reserved: 0,
            };
            let starting = STARTING.lock().unwrap();
            for handle in io {
                check_bool(SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT))?;
            }
            let jobs = [job.as_raw_handle()];
            // Containers have this check on, which ends the program at any use of a
            // handle that is not valid. NVIDIA's OpenGL driver does that. It guards
            // against flaws in the program itself, and is no part of the container.
            let mitigations = STRICT_HANDLE_CHECKS_OFF;
            let attributes = Attributes::new(&[
                (PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, (&raw const container).cast(), size_of_val(&container)),
                (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, io.as_ptr().cast(), size_of_val(&io)),
                (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs.as_ptr().cast(), size_of_val(&jobs)),
                (PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, (&raw const mitigations).cast(), size_of_val(&mitigations)),
            ])?;
            let mut startup: STARTUPINFOEXW = std::mem::zeroed();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            [startup.StartupInfo.hStdInput, startup.StartupInfo.hStdOutput, startup.StartupInfo.hStdError] = io;
            startup.lpAttributeList = attributes.list();

            let mut started: PROCESS_INFORMATION = std::mem::zeroed();
            let created = check_bool(CreateProcessW(
                null(), wide(line).as_mut_ptr(), null(), null(), 1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
                environment.as_ptr().cast(), wide(dir).as_ptr(), &startup.StartupInfo, &mut started,
            ));
            for handle in io {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0);
            }
            drop(starting);
            created?;
            let process = OwnedHandle::from_raw_handle(started.hProcess);
            let thread = OwnedHandle::from_raw_handle(started.hThread);
            // Before its first instruction.
            if !is_in_container(&process)? {
                TerminateProcess(process.as_raw_handle(), 1);
                return Err(io::Error::other("Windows started it outside the sandbox"));
            }
            if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            Ok(Started { process, job, pid: started.dwProcessId })
        }
    }
}

const INHERITED: u32 = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
const SE_GROUP_ENABLED: u32 = 4;
/// `PROCESS_CREATION_MITIGATION_POLICY_STRICT_HANDLE_CHECKS_ALWAYS_OFF` of Windows' headers.
const STRICT_HANDLE_CHECKS_OFF: u64 = 2 << 24;

struct Started {
    process: OwnedHandle,
    job: OwnedHandle,
    pid: u32,
}

fn is_in_container(process: &OwnedHandle) -> io::Result<bool> {
    unsafe {
        let mut token = null_mut();
        check_bool(OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token))?;
        let token = OwnedHandle::from_raw_handle(token);
        let (mut is_in, mut length) = (0u32, 0);
        check_bool(GetTokenInformation(token.as_raw_handle(), TokenIsAppContainer, (&raw mut is_in).cast(), 4, &mut length))?;
        Ok(is_in != 0)
    }
}

/// What `CreateProcessW` takes besides its arguments. The values are only pointed
/// to, so they must outlive it.
struct Attributes(Vec<usize>);

impl Attributes {
    unsafe fn new(values: &[(u32, *const core::ffi::c_void, usize)]) -> io::Result<Self> {
        unsafe {
            let mut size = 0;
            // Fails, and tells the size.
            InitializeProcThreadAttributeList(null_mut(), values.len() as u32, 0, &mut size);
            let mut buffer = vec![0usize; size.div_ceil(size_of::<usize>())];
            check_bool(InitializeProcThreadAttributeList(buffer.as_mut_ptr().cast(), values.len() as u32, 0, &mut size))?;
            let attributes = Self(buffer);
            for (kind, value, size) in values {
                check_bool(UpdateProcThreadAttribute(
                    attributes.list(), 0, *kind as usize, *value, *size, null_mut(), null(),
                ))?;
            }
            Ok(attributes)
        }
    }

    fn list(&self) -> *mut core::ffi::c_void {
        self.0.as_ptr().cast_mut().cast()
    }
}

impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.list()) };
    }
}

/// `variables` as Windows takes them: sorted, each with a 0 at its end, and one more.
fn environment(mut variables: Vec<(String, String)>) -> Vec<u16> {
    variables.sort_by_key(|(name, _)| name.to_uppercase());
    variables.iter().flat_map(|(name, value)| wide(format!("{name}={value}"))).chain([0]).collect()
}

/// `arg` for a command line, by the rules that Java takes it apart with.
fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut quoted = String::from('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        if c == '\\' {
            backslashes += 1;
            continue;
        }
        // Only those before a quote have a meaning, and are doubled.
        quoted.extend(std::iter::repeat_n('\\', if c == '"' { backslashes * 2 + 1 } else { backslashes }));
        backslashes = 0;
        quoted.push(c);
    }
    quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
    quoted.push('"');
    quoted
}

/// The pipe through which a sandboxed game asks for connections, until dropped.
struct Relay {
    name: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    fn start(game: &Sid, domains: Vec<String>) -> io::Result<Self> {
        let mut random = [0u8; 16];
        getrandom::fill(&mut random).map_err(io::Error::other)?;
        let name = format!(r"\\.\pipe\yaminabe-{}", sha1_hex(&random));
        // Only for the user and this one container, which has a low integrity.
        let permissions = Descriptor::parse(&format!(
            "D:P(A;;GA;;;{})(A;;GRGW;;;{})S:(ML;;NW;;;LW)", Sid::of_user()?.to_text()?, game.to_text()?
        ))?;
        let first = open_pipe(&name, &permissions, true)?;
        let allowed = Allowed::new(domains);
        let task = tokio::spawn({
            let name = name.clone();
            async move {
                // Dropped with the relay, which ends the connections.
                let mut connections = tokio::task::JoinSet::new();
                let mut waiting = first;
                loop {
                    let connected = waiting.connect().await;
                    let next = match open_pipe(&name, &permissions, false) {
                        Ok(next) => next,
                        Err(e) => return warn!("no more connections for a sandboxed game: {e}"),
                    };
                    let game = std::mem::replace(&mut waiting, next);
                    while connections.try_join_next().is_some() {}
                    if connected.is_ok() {
                        let allowed = allowed.clone();
                        connections.spawn(async move {
                            if let Err(e) = allowed.serve(game).await {
                                log::debug!("a connection of a sandboxed game ended: {e}");
                            }
                        });
                    }
                }
            }
        });
        Ok(Self { name, task })
    }
}

fn open_pipe(name: &str, permissions: &Descriptor, is_first: bool) -> io::Result<NamedPipeServer> {
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: permissions.0,
        bInheritHandle: 0,
    };
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(is_first)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast())
    }
}

/// Whether Windows can make such a container here. Asked once, as that does not change.
pub fn is_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        Container::for_installer().inspect_err(|e| warn!("{e}")).is_ok()
    })
}

/// Forget the container of a deleted instance, with its folder.
pub fn delete_game_container(id: &str) {
    unsafe { DeleteAppContainerProfile(wide(game_container(id)).as_ptr()) };
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr, UdpSocket};

    use tokio::io::AsyncReadExt;
    use yaminabe_launcher_shared::datamodels::{NetworkLevel, SandboxSettings};

    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

    use super::*;
    use crate::sandbox::Sandbox;

    #[test]
    fn arguments_come_through_a_command_line_unchanged() {
        for (arg, quoted) in [
            ("plain", "plain"),
            (r"C:\a\b", r"C:\a\b"),
            ("", r#""""#),
            (r"C:\a b\", r#""C:\a b\\""#),
            (r#"say "hi""#, r#""say \"hi\"""#),
            (r#"a\"b"#, r#""a\\\"b""#),
        ] {
            assert_eq!(quote(arg), quoted);
        }
    }

    #[test]
    fn the_agent_needs_no_visual_c_runtime() {
        let agent = String::from_utf8_lossy(AGENT).to_lowercase();
        assert!(agent.contains("kernel32.dll"));
        assert!(!agent.contains("vcruntime") && !agent.contains("api-ms-win-crt"));
    }

    /// A Java that can run a source file, which Java 8 cannot. GitHub's runners have
    /// one, so there a missing one fails the test. Elsewhere it is only skipped.
    fn java() -> Option<String> {
        let home = std::env::var_os("JAVA_HOME_21_X64").or_else(|| std::env::var_os("JAVA_HOME"));
        let java = home.map(|home| PathBuf::from(home).join("bin/java.exe"));
        let java = java.filter(|java| java.exists());
        assert!(java.is_some() || std::env::var_os("CI").is_none(), "no Java for the test");
        java.map(|java| java.to_string_lossy().into_owned())
    }

    async fn results(mut process: Process) -> BTreeMap<String, bool> {
        let (mut out, mut err) = (String::new(), Vec::new());
        let (read, _, exit) = tokio::join!(
            process.stdout.read_to_string(&mut out), process.stderr.read_to_end(&mut err), process.exit
        );
        read.unwrap();
        assert_eq!(exit.unwrap(), 0, "{}", String::from_utf8_lossy(&err));
        println!("{}", String::from_utf8_lossy(&err));
        out.lines().filter_map(|line| line.split_once(": ")).map(|(name, how)| (name.into(), how == "worked")).collect()
    }

    async fn echo_server(at: Ipv4Addr) -> u16 {
        let server = tokio::net::TcpListener::bind((at, 0)).await.unwrap();
        let port = server.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((game, _)) = server.accept().await {
                tokio::spawn(async move {
                    let (mut from, mut to) = game.into_split();
                    tokio::io::copy(&mut from, &mut to).await.ok();
                });
            }
        });
        port
    }

    /// Windows keeps the permissions of a file that is moved, such as a mod out of the
    /// downloads, or a folder that the sync puts in place.
    #[test]
    fn what_was_moved_into_an_instance_is_allowed_and_what_a_link_leads_to_is_not() {
        let root = std::env::temp_dir().join(format!("yaminabe-permissions-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let (dir, linked) = (root.join("instance"), root.join("linked"));
        for folder in [dir.join(LAUNCHER_DIR).join("new"), dir.join("mods"), linked.clone()] {
            fs::create_dir_all(folder).unwrap();
        }
        fs::write(linked.join("file"), "mine").unwrap();
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(dir.join("saves")).arg(&linked).output();
        assert!(made.unwrap().status.success());
        let container = Container { sid: Sid::of_capability("yaminabeTest").unwrap(), shared_files: Sid::of_user().unwrap(), capabilities: vec![], folder: root.clone() };
        container.allow(&dir, Access::Instance).unwrap();

        fs::write(root.join("mod.jar"), "mod").unwrap();
        fs::write(dir.join(LAUNCHER_DIR).join("new/a.toml"), "synced").unwrap();
        fs::rename(root.join("mod.jar"), dir.join("mods/mod.jar")).unwrap();
        fs::rename(dir.join(LAUNCHER_DIR).join("new"), dir.join("config")).unwrap();
        container.allow(&dir, Access::Instance).unwrap();

        let allows = |path: &Path| unsafe {
            let (mut list, mut descriptor) = (null_mut(), null_mut());
            check(GetNamedSecurityInfoW(
                wide(path).as_ptr(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, null_mut(), null_mut(), &mut list,
                null_mut(), &mut descriptor,
            )).unwrap();
            let _descriptor = Descriptor(descriptor);
            has_permission(list, &container.sid, WRITE, if path.is_dir() { INHERITED } else { 0 })
        };
        for path in ["mods/mod.jar", "config", "config/a.toml"] {
            let shown = std::process::Command::new("icacls").arg(dir.join(path)).output().unwrap().stdout;
            assert!(allows(&dir.join(path)), "{path}: {}", String::from_utf8_lossy(&shown));
        }
        assert!(!allows(&linked) && !allows(&linked.join("file")) && !allows(&dir.join(LAUNCHER_DIR)));
        fs::remove_dir_all(&root).unwrap();
    }

    /// Runs the same attempts with and without the sandbox. Those without it show
    /// that an attempt is refused by the sandbox, and not for being wrong.
    #[tokio::test]
    async fn a_sandboxed_program_gets_at_its_own_files_only() {
        let Some(java) = java() else { return };
        let root = std::env::temp_dir().join(format!("yaminabe-sandbox-{}", std::process::id()));
        fs::remove_dir_all(&root).ok();
        let shared = crate::BIN_DIR.get_or_init(|| root.join("bin")).clone();
        let outside = root.join("outside");
        fs::create_dir_all(&shared).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        fs::write(shared.join("Probe.java"), include_str!("Probe.java")).unwrap();

        // Windows has limits on jobs in jobs, and what starts the launcher may use one.
        unsafe {
            let job = CreateJobObjectW(null(), null());
            check_bool(AssignProcessToJobObject(job, GetCurrentProcess())).unwrap();
        }

        let network = UdpSocket::bind("0.0.0.0:0").unwrap();
        network.connect("192.0.2.1:9").unwrap();
        let IpAddr::V4(own_address) = network.local_addr().unwrap().ip() else { panic!("no IPv4 address") };
        // Elsewhere Windows would ask the developer about each new build of the tests, by a name
        // like a virus has. So nobody answers there.
        let is_ci = std::env::var_os("CI").is_some();
        let server = if is_ci { echo_server(own_address).await } else { 9 };
        let local = echo_server(Ipv4Addr::LOCALHOST).await;

        let instance = |name: &str| {
            let dir = root.join(name);
            fs::create_dir_all(dir.join(LAUNCHER_DIR)).unwrap();
            fs::write(dir.join(LAUNCHER_DIR).join("instance.json"), "{}").unwrap();
            fs::write(shared.join("shared.txt"), "shared").unwrap();
            dir
        };
        let args = |dir: &Path| -> Vec<String> {
            [&shared.join("Probe.java"), dir, &outside, &shared].iter().map(|path| path.to_string_lossy().into_owned())
                .chain([own_address.to_string(), server.to_string(), local.to_string()])
                // What to copy. The clipboard of a developer is not to be overwritten.
                .chain(is_ci.then(|| dir.file_name().unwrap().to_string_lossy().into_owned()))
                .collect()
        };
        let sandboxed = |name: &'static str, network: NetworkLevel| {
            let dir = instance(name);
            let settings = SandboxSettings { enabled: true, network, domains: vec![own_address.to_string()], clipboard: name == "custom", ..Default::default() };
            let sandbox = Sandbox::for_game(&format!("test-{name}"), &dir, &java, &settings).unwrap();
            super::super::remember_links(&dir).unwrap();
            sandbox.spawn(&java, &args(&dir), &dir).unwrap()
        };

        let clipboard = || {
            let shown = std::process::Command::new("powershell").args(["-NoProfile", "-Command", "Get-Clipboard"]).output();
            String::from_utf8_lossy(&shown.unwrap().stdout).trim().to_string()
        };
        let run = |program: &str, args: &[&str]| std::process::Command::new(program).args(args).output().unwrap().status.success();
        assert!(run("cmdkey", &["/generic:yaminabe-sandbox-test", "/user:yaminabe-probe", "/pass:probe"]));
        assert!(!is_ci || run("powershell", &["-NoProfile", "-Command", "Set-Clipboard start"]));

        let free = instance("free");
        let mut command = tokio::process::Command::new(&java);
        let output = command.args(args(&free)).current_dir(&free).output().await.unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let failed: Vec<&str> = text.lines().filter(|line| !line.ends_with(": worked"))
            .filter(|line| is_ci || !line.starts_with("socket: ") && !line.starts_with("channel: ")).collect();
        assert!(failed.is_empty() && text.lines().count() > 20, "{failed:?} {}", String::from_utf8_lossy(&output.stderr));
        fs::remove_file(outside.join("planted.txt")).unwrap();
        assert!(run("schtasks", &["/delete", "/tn", "yaminabe-sandbox-test", "/f"]));

        let needed = ["write own file", "rename own folder", "temp file", "real path", "file store", "home folder", "read shared"];
        for (name, network) in [("custom", NetworkLevel::Custom), ("strict", NetworkLevel::Strict)] {
            let results = results(sandboxed(name, network)).await;
            assert_eq!(results.len(), text.lines().count());
            for (attempt, worked) in &results {
                // Here the custom one also may use the clipboard. Java does not tell whether copying worked.
                let is_allowed = ["socket", "channel", "read clipboard"].contains(&attempt.as_str());
                if attempt == "write clipboard" {
                    continue;
                }
                let is_answered = is_ci || attempt == "read clipboard";
                let expected = needed.contains(&attempt.as_str()) || (is_allowed && is_answered && network == NetworkLevel::Custom);
                assert_eq!(*worked, expected, "{name}: {attempt}");
            }
            // The strict one can empty the clipboard, but put nothing in it.
            let left = if is_ci { clipboard() } else { String::new() };
            assert!(!is_ci || (left == "custom") == (name == "custom") && left != "strict", "{name} left {left:?} in the clipboard");
            let dir = root.join(name);
            assert_eq!(fs::read_to_string(dir.join(LAUNCHER_DIR).join("instance.json")).unwrap(), "{}");
            assert!(!outside.join("planted.txt").exists());
            crate::sandbox::remove_new_links(&dir).unwrap();
            assert!(!dir.join("jump").exists());
            delete_game_container(&format!("test-{name}"));
        }

        assert!(run("cmdkey", &["/delete:yaminabe-sandbox-test"]));

        // A sandbox that does not hold, as the program can read what it must not.
        let dir = instance("open");
        let sandbox = Sandbox { check: shared.join("shared.txt"), ..Sandbox::for_game("test-open", &dir, &java, &SandboxSettings::default()).unwrap() };
        assert_ne!(sandbox.spawn(&java, &args(&dir), &dir).unwrap().exit.await.unwrap(), 0);
        assert!(!dir.join("config2").exists(), "it must not have run");
        delete_game_container("test-open");

        // One that hangs, and is given up on as an installer's step is.
        let sandbox = Sandbox::for_game("test-hung", &dir, &java, &SandboxSettings::default()).unwrap();
        let hangs = [shared.join("Probe.java").to_string_lossy().into_owned(), "hang".into()];
        let Process { mut stdout, exit, stop, .. } = sandbox.spawn(&java, &hangs, &dir).unwrap();
        let mut started = [0; 7];
        stdout.read_exact(&mut started).await.unwrap();
        stop.unwrap()();
        tokio::time::timeout(std::time::Duration::from_secs(20), exit).await.expect("it went on").unwrap();
        delete_game_container("test-hung");
        fs::remove_dir_all(&root).unwrap();
    }
}
