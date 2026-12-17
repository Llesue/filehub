use std::fs::{Metadata, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub fn default_config_path() -> PathBuf {
    program_data().join("config.json")
}

#[cfg(not(windows))]
pub fn default_config_path() -> PathBuf {
    PathBuf::from("/etc/filehub/config.json")
}

#[cfg(windows)]
pub fn default_data_dir() -> PathBuf {
    program_data()
}

#[cfg(not(windows))]
pub fn default_data_dir() -> PathBuf {
    PathBuf::from("./data")
}

#[cfg(windows)]
fn program_data() -> PathBuf {
    std::env::var_os("ProgramData")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
        .join("FileHub")
}

/// Delete daily service logs older than `retention_days`.
///
/// `0` disables cleanup. Only files created by `tracing_appender::rolling`
/// (`filehub.log.<date>`) are considered.
#[cfg(windows)]
pub fn prune_service_logs(retention_days: u64) -> usize {
    use std::time::{Duration, SystemTime};

    if retention_days == 0 {
        return 0;
    }
    let Some(cutoff) =
        SystemTime::now().checked_sub(Duration::from_secs(retention_days.saturating_mul(86_400)))
    else {
        return 0;
    };
    let dir = default_data_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut removed = 0_usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("filehub.log.") {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if modified < cutoff && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Terminate a child process and its descendants when possible.
#[cfg(unix)]
pub fn kill_process(pid: u32) {
    if let Some(pid) = rustix::process::Pid::from_raw(pid as i32) {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::KILL);
    }
}

#[cfg(windows)]
pub fn kill_process(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Create `path` (and parents) and restrict the directory to the owner.
pub fn create_private_dir_all(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Write `data` to `path`, forcing owner-only permissions.
pub fn write_private_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    set_private_mode(&mut options);
    let mut file = options.open(path)?;
    file.write_all(data)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub fn set_private_mode(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = options;
}

/// Restrict a file to SYSTEM and Administrators on Windows.
///
/// The first-run token must not be readable by other local users. `icacls` is
/// a fixed system tool and the SIDs are well-known, so no shell is involved.
/// Failures are ignored; the token is still printed to the service log and
/// normal foreground runs inherit the user's own directory ACL.
pub fn restrict_file_to_admins(path: &Path) {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("icacls")
            .arg(path)
            .args([
                "/inheritance:r",
                "/grant:r",
                "*S-1-5-18:F",
                "*S-1-5-32-544:F",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = path;
    }
}

pub fn metadata_identity(path: &Path, metadata: &Metadata) -> (i64, i64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = path;
        (metadata.dev() as i64, metadata.ino() as i64)
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        windows_file_identity(path)
            .map(|(volume, index)| (volume as i64, index as i64))
            .unwrap_or((0, 0))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, metadata);
        (0, 0)
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn windows_file_identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut info = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 {
        return None;
    }
    Some((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

/// Stable identity shared by every hard link to the same file.
///
/// Returns `None` for files with a single link, and on platforms where the
/// identity cannot be obtained. Callers then count the path normally.
#[cfg(unix)]
pub fn link_identity(_path: &Path, metadata: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    if metadata.nlink() <= 1 {
        return None;
    }
    Some((metadata.dev(), metadata.ino()))
}

/// Stable identity shared by every hard link to the same file.
///
/// `MetadataExt::file_index` is still nightly-only, so the file is opened and
/// queried through `GetFileInformationByHandle`. Any failure (permissions,
/// unsupported filesystem) returns `None` and the path is counted normally.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn link_identity(path: &Path, _metadata: &Metadata) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let file = std::fs::File::open(path).ok()?;
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is plain integer fields, all-zero is valid.
    let mut info = unsafe { std::mem::zeroed::<BY_HANDLE_FILE_INFORMATION>() };
    // SAFETY: the handle belongs to `file` and stays valid for the call; `info`
    // is a valid writable pointer.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
    if ok == 0 || info.nNumberOfLinks <= 1 {
        return None;
    }
    Some((
        u64::from(info.dwVolumeSerialNumber),
        (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    ))
}

#[cfg(not(any(unix, windows)))]
pub fn link_identity(_path: &Path, _metadata: &Metadata) -> Option<(u64, u64)> {
    None
}

pub fn metadata_mtime(metadata: &Metadata) -> i64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        metadata.mtime()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.last_write_time() as i64
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = metadata;
        0
    }
}

#[cfg(windows)]
fn normalized_windows_path(path: &Path) -> String {
    let value = path.to_string_lossy().replace('\\', "/").to_lowercase();
    value
        .strip_prefix("//?/unc/")
        .map(|value| format!("//{value}"))
        .or_else(|| value.strip_prefix("//?/").map(str::to_owned))
        .unwrap_or(value)
}

pub fn paths_equal(left: &Path, right: &Path) -> bool {
    #[cfg(windows)]
    {
        normalized_windows_path(left) == normalized_windows_path(right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

pub fn path_within(path: &Path, base: &Path) -> bool {
    #[cfg(windows)]
    {
        let path = normalized_windows_path(path);
        let base = normalized_windows_path(base);
        let base = base.trim_end_matches('/');
        path == base || path.starts_with(&format!("{base}/"))
    }
    #[cfg(not(windows))]
    {
        path.starts_with(base)
    }
}

pub fn create_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        if target.is_dir() {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::os::windows::fs::symlink_file(target, link)
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "symbolic links are unsupported",
        ))
    }
}

pub fn is_cross_device_error(error: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        error.raw_os_error() == Some(18)
    }
    #[cfg(windows)]
    {
        error.raw_os_error() == Some(17)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}
