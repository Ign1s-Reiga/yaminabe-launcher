use std::ffi::c_void;

use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, GetLastError, HANDLE, HMODULE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FindFirstFileW, GetDiskFreeSpaceExW, GetVolumeInformationW, GetVolumePathNameW,
    WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::SystemServices::{
    FILE_CASE_PRESERVED_NAMES, FILE_PERSISTENT_ACLS, FILE_UNICODE_ON_DISK,
};

use crate::hook::{replace_import, system_function, wide};

/// Java asks about the drive and the folders above a file, such as for
/// `File.createTempFile` and `Path.toRealPath`. The sandbox refuses these, so
/// they are answered here without telling anything about them.
pub fn install(libraries: &[HMODULE]) {
    let hooks = [
        (c"FindFirstFileW", find_first_file as *const c_void),
        (c"GetVolumeInformationW", volume_information as *const c_void),
        (c"GetVolumePathNameW", volume_path_name as *const c_void),
        (c"GetDiskFreeSpaceExW", disk_free_space as *const c_void),
    ];
    for (name, replacement) in hooks {
        // What Java imports from `kernel32` can be the function of `kernelbase`.
        for system in ["kernel32.dll", "kernelbase.dll"] {
            let Some(original) = system_function(system, name) else { continue };
            for library in libraries {
                replace_import(*library, original, replacement);
            }
        }
    }
}

unsafe fn text<'a>(from: *const u16) -> &'a [u16] {
    let length = (0..).take_while(|i| unsafe { *from.add(*i) } != 0).count();
    unsafe { std::slice::from_raw_parts(from, length) }
}

/// A folder that may not be looked at is taken to have the name it was asked for by.
unsafe extern "system" fn find_first_file(path: *const u16, data: *mut WIN32_FIND_DATAW) -> HANDLE {
    unsafe {
        let found = FindFirstFileW(path, data);
        if found != INVALID_HANDLE_VALUE || GetLastError() != ERROR_ACCESS_DENIED {
            return found;
        }
        let path = text(path);
        let name = path.rsplit(|c| *c == b'\\' as u16).next().unwrap_or_default();
        let is_pattern = name.iter().any(|c| *c == b'*' as u16 || *c == b'?' as u16);
        // A search of the game's own folder, for a handle that can be closed.
        let mut own: WIN32_FIND_DATAW = std::mem::zeroed();
        if is_pattern || name.is_empty() || name.len() >= own.cFileName.len() {
            return found;
        }
        let handle = FindFirstFileW([b'*' as u16, 0].as_ptr(), &mut own);
        if handle != INVALID_HANDLE_VALUE {
            *data = std::mem::zeroed();
            (*data).dwFileAttributes = FILE_ATTRIBUTE_DIRECTORY;
            (&mut (*data).cFileName)[..name.len()].copy_from_slice(name);
        }
        handle
    }
}

unsafe extern "system" fn volume_information(
    root: *const u16, name: *mut u16, name_size: u32, serial: *mut u32, longest_name: *mut u32, flags: *mut u32,
    file_system: *mut u16, file_system_size: u32,
) -> i32 {
    unsafe {
        let known = GetVolumeInformationW(
            root, name, name_size, serial, longest_name, flags, file_system, file_system_size,
        );
        if known != 0 {
            return known;
        }
        if !name.is_null() && name_size > 0 { *name = 0; }
        if !serial.is_null() { *serial = 0; }
        if !longest_name.is_null() { *longest_name = 255; }
        if !flags.is_null() { *flags = FILE_CASE_PRESERVED_NAMES | FILE_PERSISTENT_ACLS | FILE_UNICODE_ON_DISK; }
        let ntfs = "NTFS\0".encode_utf16();
        if !file_system.is_null() && file_system_size >= 5 {
            ntfs.enumerate().for_each(|(i, c)| *file_system.add(i) = c);
        }
        1
    }
}

unsafe extern "system" fn volume_path_name(path: *const u16, root: *mut u16, size: u32) -> i32 {
    unsafe {
        let known = GetVolumePathNameW(path, root, size);
        let path = text(path);
        if known != 0 || path.get(1) != Some(&(b':' as u16)) || size < 4 {
            return known;
        }
        [path[0], b':' as u16, b'\\' as u16, 0].iter().enumerate().for_each(|(i, c)| *root.add(i) = *c);
        1
    }
}

unsafe extern "system" fn disk_free_space(
    folder: *const u16, available: *mut u64, total: *mut u64, free: *mut u64,
) -> i32 {
    unsafe {
        let known = GetDiskFreeSpaceExW(folder, available, total, free);
        if known != 0 {
            return known;
        }
        // Asked by the root of a drive, which the game's own folder is on.
        let own = std::env::current_dir().map(wide).unwrap_or_default();
        if own.is_empty() { 0 } else { GetDiskFreeSpaceExW(own.as_ptr(), available, total, free) }
    }
}
