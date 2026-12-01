//! Which other programs have a file open, so a save can stop before it touches the document.
//!
//! On Windows a file that another program holds open cannot be replaced. The reader finds this
//! out before it lets go of the document in memory, through the Restart Manager, which lists
//! the processes using a file.

use std::path::Path;

/// The names of the other programs that have `path` open, without this one. Empty when none do,
/// when the file does not exist, or when Windows cannot tell.
#[cfg(windows)]
pub fn other_programs_using(path: &Path) -> Vec<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
    use windows_sys::Win32::System::RestartManager::{
        RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO,
    };

    if !path.exists() {
        return Vec::new();
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: the buffers outlive the calls, and the session is always ended.
    unsafe {
        if RmStartSession(&mut session, 0, key.as_mut_ptr()) != ERROR_SUCCESS {
            return Vec::new();
        }
        let files = [wide.as_ptr()];
        let mut names = Vec::new();
        if RmRegisterResources(session, 1, files.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) == ERROR_SUCCESS {
            let mut needed = 0u32;
            let mut count = 0u32;
            let mut reasons = 0u32;
            let mut result = RmGetList(session, &mut needed, &mut count, std::ptr::null_mut(), &mut reasons);
            let mut list: Vec<RM_PROCESS_INFO> = Vec::new();
            if result == ERROR_MORE_DATA && needed > 0 {
                list = vec![std::mem::zeroed(); needed as usize];
                count = needed;
                result = RmGetList(session, &mut needed, &mut count, list.as_mut_ptr(), &mut reasons);
            }
            if result == ERROR_SUCCESS {
                let me = std::process::id();
                for info in list.iter().take(count as usize) {
                    if info.Process.dwProcessId == me {
                        continue;
                    }
                    let name = &info.strAppName;
                    let len = name.iter().position(|c| *c == 0).unwrap_or(name.len());
                    let name = String::from_utf16_lossy(&name[..len]);
                    names.push(if name.trim().is_empty() { "another program".to_owned() } else { name });
                }
            }
        }
        RmEndSession(session);
        names.sort();
        names.dedup();
        names
    }
}

#[cfg(not(windows))]
pub fn other_programs_using(_path: &Path) -> Vec<String> {
    Vec::new()
}
