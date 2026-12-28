use std::ffi::{CStr, OsString, c_void};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_NT_HEADERS64,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleW, GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
use windows_sys::Win32::System::SystemServices::{IMAGE_DOS_HEADER, IMAGE_IMPORT_DESCRIPTOR};

pub fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

/// Java's own libraries that open files and connections, loaded here before Java
/// does, which then uses the same ones.
pub fn java_libraries() -> io::Result<Vec<HMODULE>> {
    let bin = java_bin()?;
    ["java.dll", "net.dll", "nio.dll"].iter().map(|name| {
        let path = wide(bin.join(name));
        let library = unsafe { LoadLibraryExW(path.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if library.is_null() { Err(io::Error::last_os_error()) } else { Ok(library) }
    }).collect()
}

/// The folder of Java's libraries: `jvm.dll` is in a folder of it.
fn java_bin() -> io::Result<PathBuf> {
    let mut path = vec![0u16; 32768];
    let length = unsafe {
        let jvm = GetModuleHandleW(wide("jvm.dll").as_ptr());
        if jvm.is_null() {
            return Err(io::Error::last_os_error());
        }
        GetModuleFileNameW(jvm, path.as_mut_ptr(), path.len() as u32) as usize
    };
    let jvm = PathBuf::from(OsString::from_wide(&path[..length]));
    jvm.parent().and_then(Path::parent).map(Path::to_path_buf)
        .ok_or_else(|| io::Error::other("jvm.dll is in no Java folder"))
}

/// The address of `function` in the system library `library`.
pub fn system_function(library: &str, function: &CStr) -> Option<*const c_void> {
    unsafe {
        let library = GetModuleHandleW(wide(library).as_ptr());
        if library.is_null() {
            return None;
        }
        GetProcAddress(library, function.as_ptr().cast()).map(|address| address as *const c_void)
    }
}

/// Make `library` call `replacement` wherever it imports the function at `original`.
/// Compared by address, as a library can import by name or by number.
pub fn replace_import(library: HMODULE, original: *const c_void, replacement: *const c_void) {
    unsafe {
        let base = library as *const u8;
        let dos = &*(base as *const IMAGE_DOS_HEADER);
        let headers = &*(base.offset(dos.e_lfanew as isize) as *const IMAGE_NT_HEADERS64);
        let imports = headers.OptionalHeader.DataDirectory[IMAGE_DIRECTORY_ENTRY_IMPORT as usize];
        if imports.VirtualAddress == 0 {
            return;
        }
        let mut library = base.add(imports.VirtualAddress as usize) as *const IMAGE_IMPORT_DESCRIPTOR;
        while (*library).FirstThunk != 0 {
            let mut slot = base.add((*library).FirstThunk as usize) as *mut *const c_void;
            while !(*slot).is_null() {
                if *slot == original {
                    let mut protection = 0;
                    if VirtualProtect(slot.cast(), size_of::<usize>(), PAGE_READWRITE, &mut protection) != 0 {
                        *slot = replacement;
                        VirtualProtect(slot.cast(), size_of::<usize>(), protection, &mut protection);
                    }
                }
                slot = slot.add(1);
            }
            library = library.add(1);
        }
    }
}
