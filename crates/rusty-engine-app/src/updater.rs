//! Native Windows in-app updater (Phases 1–5, security-hardened):
//! - Zero-bloat HTTPS via WinHTTP (Schannel TLS 1.2/1.3, automatic Windows proxy, 0 B idle RAM)
//! - Correct child-before-parent WinHTTP handle drop order (`req` -> `conn` -> `session`)
//! - Manual redirect handling with strict GitHub HTTPS host allowlist on every hop
//! - Mandatory `SHA256SUMS.txt` verification + mandatory Ed25519 signature verification when
//!   `RUSTY_ENGINE_RELEASE_PUBKEY` is compiled in (fail-closed)
//! - Zero-TOCTOU Per-Machine upgrade: non-elevated callers elevate the protected Program Files
//!   `RustyEngine.exe --apply-per-machine-update` directly (never elevating user-writable downloads),
//!   and elevated staging uses a protected admin-only DACL (`D:P(A;OICI;GA;;;BA)(A;OICI;GA;;;SY)`).
//! - Seamless Inno Setup 6 upgrade (`/VERYSILENT /RELAUNCHAFTERUPDATE` or `/RELAUNCHELEVATED`)
//! - Safe Portable ZIP auto-replace (strict allowlist extraction with Zip-Slip, Windows reserved-name,
//!   symlink, and size guards; same-volume `.new` -> `.old` atomic swap with rollback; safe cleanup).

use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use rusty_engine_core::updater::{
    ALL_RELEASES_URL, InstallMode, LATEST_RELEASE_URL, MAX_DOWNLOAD_BYTES, MAX_METADATA_BYTES,
    ReleaseInfo, UPDATES_ENABLED, embedded_release_pubkey_hex, encode_hex_lower, parse_sha256sums,
    select_release_update, verify_ed25519_signature,
};
use sha2::{Digest, Sha256};

use crate::windows_sys;

pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_ZIP_ENTRIES: usize = 256;
const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 150 * 1024 * 1024; // 150 MiB

/// Files permitted to be extracted and replaced during Portable ZIP auto-update
/// (never extracts or touches unrelated files).
const PORTABLE_ALLOWED_REL_PATHS: &[&str] = &[
    "RustyEngine.exe",
    "rusty-engine-probe.exe",
    "LICENSE.txt",
    "THIRD_PARTY_NOTICES.md",
    "PawnIO_setup.exe",
    "PawnIO-NOTICE.txt",
    "pawnio/AMDFamily17.bin",
    "pawnio/IntelMSR.bin",
    "pawnio/COPYING.txt",
];

#[derive(Debug, Clone)]
pub enum CheckOutcome {
    NotModified,
    UpToDate { etag: Option<String> },
    Available { release: Box<ReleaseInfo> },
}

#[derive(Debug, Clone)]
pub struct VerifiedUpdatePayload {
    pub version: String,
    pub install_mode: InstallMode,
    pub staging_dir: PathBuf,
    /// For Installed mode: path to verified `RustyEngine-<ver>-win-x64-setup.exe`.
    /// For Portable mode: path to verified extracted `<staging>/extracted/RustyEngine.exe`.
    pub launch_target: PathBuf,
    pub extracted_dir: Option<PathBuf>,
}

fn normalize_dir_for_cmp(p: &Path) -> String {
    let raw = p.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped
        .trim_end_matches(['\\', '/'])
        .replace('/', "\\")
        .to_ascii_lowercase()
}

fn sanitize_inno_dir_arg(dir: &Path) -> Result<String, String> {
    let raw = dir.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\")
        .unwrap_or(&raw)
        .trim_end_matches(['\\', '/']);
    if stripped.is_empty() || stripped.contains(['"', '\r', '\n', '\0']) {
        return Err("Application directory path contains unsafe characters".to_string());
    }
    Ok(stripped.to_string())
}

/// Detects whether the running `RustyEngine.exe` was installed via Inno Setup (Per-Machine / Per-User)
/// or extracted from a Portable ZIP archive.
pub fn detect_install_mode() -> InstallMode {
    let Ok(exe) = std::env::current_exe() else {
        return InstallMode::Portable;
    };
    let Some(exe_dir) = exe.parent() else {
        return InstallMode::Portable;
    };
    let exe_dir_norm = normalize_dir_for_cmp(exe_dir);

    if let Some(loc) = windows_sys::read_inno_install_location(true)
        && normalize_dir_for_cmp(&loc) == exe_dir_norm
    {
        return InstallMode::InstalledPerMachine;
    }
    if let Some(loc) = windows_sys::read_inno_install_location(false)
        && normalize_dir_for_cmp(&loc) == exe_dir_norm
    {
        return InstallMode::InstalledPerUser;
    }

    if exe_dir.join("unins000.exe").is_file() {
        if windows_sys::is_exe_in_protected_install_dir(&exe) {
            return InstallMode::InstalledPerMachine;
        }
        return InstallMode::InstalledPerUser;
    }

    InstallMode::Portable
}

fn local_updates_root() -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return PathBuf::from(local).join("RustyEngine").join("updates");
    }
    std::env::temp_dir().join("RustyEngine-updates")
}

/// Creates a fresh unique staging directory.
/// When running elevated as Administrator, creates the staging directory under `%SystemRoot%\Temp`
/// with an explicit protected admin-only DACL (`D:P(A;OICI;GA;;;BA)(A;OICI;GA;;;SY)`) so non-admin
/// processes cannot write into or race the staging directory.
fn create_staging_dir() -> Result<PathBuf, String> {
    let id = uuid::Uuid::new_v4().simple().to_string();
    if windows_sys::is_running_as_administrator() {
        let dir = windows_sys::admin_temp_dir()?.join(format!("RustyEngine-update-{id}"));
        windows_sys::create_admin_only_dir(&dir)?;
        Ok(dir)
    } else {
        let dir = local_updates_root().join(id);
        fs::create_dir_all(&dir).map_err(|e| format!("Failed to create staging directory: {e}"))?;
        Ok(dir)
    }
}

/// Returns the canonicalized path ONLY if `candidate` is a real (non-symlink) directory strictly
/// inside one of our own update staging roots. Prevents `--cleanup-update-dir` abuse.
fn validated_cleanup_dir(candidate: &Path) -> Option<PathBuf> {
    let meta = fs::symlink_metadata(candidate).ok()?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return None;
    }
    let canon = fs::canonicalize(candidate).ok()?;
    let canon_norm = normalize_dir_for_cmp(&canon);

    let local_root = local_updates_root();
    if let Ok(local_canon) = fs::canonicalize(&local_root) {
        let prefix = format!("{}\\", normalize_dir_for_cmp(&local_canon));
        if canon_norm.starts_with(&prefix) && canon_norm.len() > prefix.len() {
            return Some(canon);
        }
    }

    if let Ok(admin_tmp) = windows_sys::admin_temp_dir()
        && let Ok(admin_canon) = fs::canonicalize(&admin_tmp)
    {
        let prefix = format!(
            "{}\\rustyengine-update-",
            normalize_dir_for_cmp(&admin_canon)
        );
        if canon_norm.starts_with(&prefix) && canon_norm.len() > prefix.len() {
            return Some(canon);
        }
    }

    None
}

fn sweep_stale_dirs_in(root: &Path, name_prefix: Option<&str>, cutoff: Duration) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        // Never follow symlinks or NTFS junctions during cleanup.
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        if let Some(prefix) = name_prefix {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if !name.starts_with(prefix) {
                continue;
            }
        }
        let path = entry.path();
        if let Ok(meta) = fs::symlink_metadata(&path)
            && let Ok(modified) = meta.modified()
            && SystemTime::now()
                .duration_since(modified)
                .is_ok_and(|age| age >= cutoff)
        {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

/// Cleans up an explicit post-update staging directory (strictly validated + brief retry for
/// exiting portable helper), any leftover `RustyEngine.exe.old`, and stale >24h staging directories
/// (including `%SystemRoot%\Temp\RustyEngine-update-*` when running elevated).
pub fn cleanup_stale_update_dirs(explicit_cleanup_dir: Option<&Path>) {
    if let Some(dir) = explicit_cleanup_dir
        && let Some(valid_canon) = validated_cleanup_dir(dir)
    {
        for _ in 0..10 {
            if fs::remove_dir_all(&valid_canon).is_ok() || !valid_canon.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for leftover in ["RustyEngine.exe.old", "RustyEngine.exe.new"] {
            let candidate = dir.join(leftover);
            if fs::symlink_metadata(&candidate).is_ok_and(|m| m.file_type().is_file()) {
                let _ = fs::remove_file(candidate);
            }
        }
    }

    let cutoff = Duration::from_secs(24 * 60 * 60);
    sweep_stale_dirs_in(&local_updates_root(), None, cutoff);
    if windows_sys::is_running_as_administrator()
        && let Ok(admin_tmp) = windows_sys::admin_temp_dir()
    {
        sweep_stale_dirs_in(&admin_tmp, Some("rustyengine-update-"), cutoff);
    }
}

/// Checks GitHub Releases for a newer version matching `install_mode`.
pub fn check_for_updates(
    install_mode: InstallMode,
    include_prereleases: bool,
    etag: Option<&str>,
    skipped_version: Option<&str>,
    ignore_skipped: bool,
    cancel: &AtomicBool,
) -> Result<CheckOutcome, String> {
    let url = if include_prereleases {
        ALL_RELEASES_URL
    } else {
        LATEST_RELEASE_URL
    };

    match winhttp::fetch_bytes(
        url,
        etag,
        "application/vnd.github+json",
        MAX_METADATA_BYTES,
        cancel,
    )? {
        winhttp::BytesResponse::NotModified => Ok(CheckOutcome::NotModified),
        winhttp::BytesResponse::Ok { bytes, etag } => {
            let json = String::from_utf8(bytes)
                .map_err(|_| "GitHub release response was not valid UTF-8".to_string())?;
            match select_release_update(
                &json,
                APP_VERSION,
                install_mode,
                include_prereleases,
                skipped_version,
                ignore_skipped,
            )? {
                Some(release) => Ok(CheckOutcome::Available {
                    release: Box::new(release),
                }),
                None => Ok(CheckOutcome::UpToDate { etag }),
            }
        }
    }
}

/// Downloads `SHA256SUMS.txt`, verifies its Ed25519 signature (mandatory when a release public key
/// is compiled in), streams the release asset to a fresh staging directory while verifying SHA-256,
/// and extracts allowlisted files safely in Portable mode.
pub fn download_and_verify_update<F>(
    release: &ReleaseInfo,
    install_mode: InstallMode,
    cancel: &AtomicBool,
    mut on_progress: F,
    mut on_verifying: impl FnMut(),
) -> Result<VerifiedUpdatePayload, String>
where
    F: FnMut(u64, u64),
{
    let staging_dir = create_staging_dir()?;
    let result = (|| -> Result<VerifiedUpdatePayload, String> {
        if cancel.load(Ordering::Relaxed) {
            return Err("Update cancelled".to_string());
        }

        // 1. Download SHA256SUMS.txt (mandatory, fail-closed)
        let sums_bytes = match winhttp::fetch_bytes(
            &release.checksums_url,
            None,
            "text/plain",
            MAX_METADATA_BYTES,
            cancel,
        )? {
            winhttp::BytesResponse::Ok { bytes, .. } => bytes,
            winhttp::BytesResponse::NotModified => {
                return Err("Unexpected 304 when fetching SHA256SUMS.txt".to_string());
            }
        };

        // 2. Phase 5: Ed25519 signature verification of SHA256SUMS.txt (fail-closed when pubkey embedded)
        if let Some(pubkey_hex) = embedded_release_pubkey_hex() {
            let Some(sig_url) = release.signature_url.as_deref() else {
                return Err(
                    "Release is missing mandatory SHA256SUMS.txt.sig Ed25519 signature".to_string(),
                );
            };
            let sig_bytes = match winhttp::fetch_bytes(
                sig_url,
                None,
                "text/plain",
                MAX_METADATA_BYTES,
                cancel,
            )? {
                winhttp::BytesResponse::Ok { bytes, .. } => bytes,
                winhttp::BytesResponse::NotModified => {
                    return Err("Unexpected 304 when fetching SHA256SUMS.txt.sig".to_string());
                }
            };
            let sig_text = String::from_utf8(sig_bytes)
                .map_err(|_| "SHA256SUMS.txt.sig is not valid UTF-8".to_string())?;
            verify_ed25519_signature(&sums_bytes, &sig_text, pubkey_hex)?;
        }

        let sums_text = String::from_utf8(sums_bytes)
            .map_err(|_| "SHA256SUMS.txt is not valid UTF-8".to_string())?;
        let expected_sha256 =
            parse_sha256sums(&sums_text, &release.asset_name).ok_or_else(|| {
                format!(
                    "SHA256SUMS.txt does not contain a valid checksum for '{}'",
                    release.asset_name
                )
            })?;

        // 3. Stream release asset to staging file while computing SHA-256
        let asset_path = staging_dir.join(&release.asset_name);
        let actual_sha256 = winhttp::download_file_with_sha256(
            &release.asset_url,
            &asset_path,
            release.asset_size.min(MAX_DOWNLOAD_BYTES),
            MAX_DOWNLOAD_BYTES,
            cancel,
            &mut on_progress,
        )?;

        if cancel.load(Ordering::Relaxed) {
            return Err("Update cancelled".to_string());
        }

        // 4. Verify SHA-256 (fail-closed)
        on_verifying();
        if actual_sha256 != expected_sha256 {
            return Err("SHA-256 checksum mismatch for downloaded update package".to_string());
        }

        // 5. Prepare launch target
        if install_mode.is_installed() {
            Ok(VerifiedUpdatePayload {
                version: release.version.clone(),
                install_mode,
                staging_dir: staging_dir.clone(),
                launch_target: asset_path,
                extracted_dir: None,
            })
        } else {
            let extracted_dir = staging_dir.join("extracted");
            extract_portable_zip_safely(&asset_path, &extracted_dir, cancel)?;
            if cancel.load(Ordering::Relaxed) {
                return Err("Update cancelled".to_string());
            }
            let staged_exe = extracted_dir.join("RustyEngine.exe");
            if !staged_exe.is_file() {
                return Err("Portable update archive is missing RustyEngine.exe".to_string());
            }
            Ok(VerifiedUpdatePayload {
                version: release.version.clone(),
                install_mode,
                staging_dir: staging_dir.clone(),
                launch_target: staged_exe,
                extracted_dir: Some(extracted_dir),
            })
        }
    })();

    if result.is_err() {
        let _ = fs::remove_dir_all(&staging_dir);
    }
    result
}

fn is_windows_reserved_component(part: &str) -> bool {
    if part.is_empty() || part.ends_with(['.', ' ']) || part.contains(':') {
        return true;
    }
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn canonical_portable_rel_path(rel_path: &Path) -> Result<Option<&'static str>, String> {
    let mut parts = Vec::new();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(os) => {
                let s = os
                    .to_str()
                    .ok_or_else(|| "Non-UTF-8 filename in update archive".to_string())?;
                if is_windows_reserved_component(s) {
                    return Err(format!("Rejected unsafe Windows filename '{s}' in archive"));
                }
                parts.push(s);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("Rejected path traversal component in update archive".to_string());
            }
        }
    }
    if parts.is_empty() {
        return Ok(None);
    }
    let normalized = parts.join("/");
    Ok(PORTABLE_ALLOWED_REL_PATHS
        .iter()
        .copied()
        .find(|&allowed| allowed.eq_ignore_ascii_case(&normalized)))
}

/// Safely extracts ONLY allowlisted Portable release files into `dest_dir` with strict Zip-Slip,
/// Windows reserved-name, symlink, entry-count, cancellation, and uncompressed-size protections.
pub fn extract_portable_zip_safely(
    zip_path: &Path,
    dest_dir: &Path,
    cancel: &AtomicBool,
) -> Result<(), String> {
    let file = File::open(zip_path).map_err(|e| format!("Failed to open update archive: {e}"))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("Invalid update ZIP archive: {e}"))?;

    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!(
            "Update archive contains too many entries ({})",
            archive.len()
        ));
    }
    fs::create_dir_all(dest_dir).map_err(|e| format!("Failed to create extract dir: {e}"))?;

    let mut total_uncompressed = 0u64;
    let mut buf = [0u8; 64 * 1024];

    for i in 0..archive.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err("Update cancelled".to_string());
        }
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Failed reading ZIP entry #{i}: {e}"))?;

        if entry.is_symlink() {
            return Err("Symlinks are not permitted inside update archives".to_string());
        }

        let Some(rel_path) = entry.enclosed_name() else {
            return Err("Rejected unsafe path traversal entry in update archive".to_string());
        };
        if entry.is_dir() {
            // Still validate directory components against traversal/reserved names.
            let _ = canonical_portable_rel_path(&rel_path)?;
            continue;
        }

        // Only extract files explicitly listed in PORTABLE_ALLOWED_REL_PATHS.
        let Some(allowed_rel) = canonical_portable_rel_path(&rel_path)? else {
            continue;
        };

        let out_path = dest_dir.join(allowed_rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("Failed creating parent dir '{}': {e}", parent.display()))?;
        }

        let mut out_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out_path)
            .map_err(|e| format!("Failed creating '{}': {e}", out_path.display()))?;

        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Update cancelled".to_string());
            }
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("Failed decompressing '{}': {e}", rel_path.display()))?;
            if n == 0 {
                break;
            }
            total_uncompressed = total_uncompressed
                .checked_add(n as u64)
                .ok_or_else(|| "Uncompressed size overflow".to_string())?;
            if total_uncompressed > MAX_ZIP_UNCOMPRESSED_BYTES {
                return Err("Update archive exceeds maximum safe uncompressed size".to_string());
            }
            out_file
                .write_all(&buf[..n])
                .map_err(|e| format!("Failed writing '{}': {e}", out_path.display()))?;
        }
        out_file
            .sync_all()
            .map_err(|e| format!("Failed flushing '{}': {e}", out_path.display()))?;
    }

    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElevatedUpdateOutcome {
    LaunchedInstaller,
    UpToDate,
}

/// Exit code returned by `--apply-per-machine-update` when no newer release is available.
pub const ELEVATED_UPDATE_UP_TO_DATE_EXIT_CODE: i32 = 2;

/// C1 security fix: when a Per-Machine (Program Files) install is currently running non-elevated,
/// NEVER download an installer into user-writable `%LOCALAPPDATA%` and elevate it.
/// Instead, elevate our own protected `RustyEngine.exe --apply-per-machine-update` directly so
/// fetching, Ed25519/SHA-256 verification, and staging all occur above the privilege boundary.
pub fn launch_elevated_per_machine_self_update(
    include_prereleases: bool,
    running: &AtomicBool,
) -> Result<Option<u32>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if !windows_sys::is_exe_in_protected_install_dir(&exe) {
        return Err(
            "Per-machine elevated update requires RustyEngine to reside in Program Files."
                .to_string(),
        );
    }
    let params = if include_prereleases {
        "--apply-per-machine-update --include-prereleases"
    } else {
        "--apply-per-machine-update"
    };
    windows_sys::launch_elevated_and_wait_interruptible(&exe.to_string_lossy(), params, running)
}

/// Runs inside the elevated `C:\Program Files\RustyEngine\RustyEngine.exe --apply-per-machine-update`
/// helper spawned via UAC from a non-elevated Per-Machine daemon.
pub fn run_elevated_per_machine_update(
    include_prereleases: bool,
) -> Result<ElevatedUpdateOutcome, String> {
    if !UPDATES_ENABLED {
        return Err("Updates are disabled in this build".to_string());
    }
    if !windows_sys::is_running_as_administrator() {
        return Err("--apply-per-machine-update requires Administrator privileges".to_string());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    if !windows_sys::is_exe_in_protected_install_dir(&exe) {
        return Err("Refusing elevated update outside Program Files".to_string());
    }

    // Sweep stale >24h elevated staging dirs here too so Per-Machine users who normally run
    // RustyEngine non-elevated never accumulate old installer copies in %SystemRoot%\Temp.
    if let Ok(admin_tmp) = windows_sys::admin_temp_dir() {
        sweep_stale_dirs_in(
            &admin_tmp,
            Some("rustyengine-update-"),
            Duration::from_secs(24 * 60 * 60),
        );
    }

    let cancel = AtomicBool::new(false);
    let outcome = check_for_updates(
        InstallMode::InstalledPerMachine,
        include_prereleases,
        None,
        None,
        true,
        &cancel,
    )?;
    let release = match outcome {
        CheckOutcome::Available { release } => release,
        _ => return Ok(ElevatedUpdateOutcome::UpToDate),
    };

    let payload = download_and_verify_update(
        &release,
        InstallMode::InstalledPerMachine,
        &cancel,
        |_, _| {},
        || {},
    )?;

    // Pass /RELAUNCHAFTERUPDATE (runasoriginaluser); note that when Setup is launched from an
    // already-elevated helper it inherits the current token for the relaunched session, while
    // direct/per-user launches preserve the pre-UAC user token.
    if let Err(err) = launch_verified_update(&payload, false) {
        let _ = fs::remove_dir_all(&payload.staging_dir);
        return Err(err);
    }
    // Signal the non-elevated daemon to shut down cleanly only AFTER verified Setup has launched.
    windows_sys::signal_existing_instance_exit();
    Ok(ElevatedUpdateOutcome::LaunchedInstaller)
}

/// Launches the verified installer (Inno Setup 6) or Portable self-updater BEFORE the daemon exits.
/// `relaunch_elevated`: true only if the running daemon was already elevated as Administrator.
/// Note: Non-elevated Per-Machine installs MUST go through `launch_elevated_per_machine_self_update`
/// instead of calling this directly (prevents pre-UAC `%LOCALAPPDATA%` TOCTOU LPE).
pub fn launch_verified_update(
    payload: &VerifiedUpdatePayload,
    relaunch_elevated: bool,
) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let app_dir = exe
        .parent()
        .ok_or_else(|| "Could not determine application directory".to_string())?;
    let my_pid = std::process::id();

    match payload.install_mode {
        InstallMode::InstalledPerMachine | InstallMode::InstalledPerUser => {
            if payload.install_mode == InstallMode::InstalledPerMachine
                && !windows_sys::is_running_as_administrator()
            {
                return Err(
                    "Refusing to elevate a user-staged installer; use --apply-per-machine-update."
                        .to_string(),
                );
            }
            let scope_flag = if payload.install_mode == InstallMode::InstalledPerMachine {
                "/ALLUSERS"
            } else {
                "/CURRENTUSER"
            };
            let relaunch_flag = if relaunch_elevated {
                "/RELAUNCHELEVATED"
            } else {
                "/RELAUNCHAFTERUPDATE"
            };
            let dir_str = sanitize_inno_dir_arg(app_dir)?;
            Command::new(&payload.launch_target)
                .args([
                    "/VERYSILENT",
                    "/SUPPRESSMSGBOXES",
                    "/NORESTART",
                    "/SP-",
                    "/CLOSEAPPLICATIONS",
                    scope_flag,
                    &format!("/DIR={dir_str}"),
                    relaunch_flag,
                ])
                .spawn()
                .map_err(|e| format!("Failed to launch installer: {e}"))?;
            Ok(())
        }
        InstallMode::Portable => {
            let source_dir = payload
                .extracted_dir
                .as_ref()
                .ok_or_else(|| "Missing extracted portable directory".to_string())?;
            Command::new(&payload.launch_target)
                .args([
                    "--apply-portable-update",
                    "--wait-pid",
                    &my_pid.to_string(),
                    "--target-dir",
                    &app_dir.to_string_lossy(),
                    "--source-dir",
                    &source_dir.to_string_lossy(),
                    "--staging-dir",
                    &payload.staging_dir.to_string_lossy(),
                ])
                .spawn()
                .map_err(|e| format!("Failed to launch portable updater: {e}"))?;
            Ok(())
        }
    }
}

/// Phase 4: Executes inside the newly extracted `RustyEngine.exe --apply-portable-update ...` process.
/// Waits for the old daemon PID to exit, swaps allowlisted release files with same-volume atomic
/// rollback protection, and relaunches the updated binary (or old binary on failure!).
pub fn apply_portable_update_and_relaunch(
    wait_pid: u32,
    target_dir: &Path,
    source_dir: &Path,
    staging_dir: Option<&Path>,
) -> Result<(), String> {
    if wait_pid > 0 {
        windows_sys::wait_for_pid_exit(wait_pid, 15_000);
    }

    let swap_res = apply_portable_files_swap(source_dir, target_dir);
    let target_exe = target_dir.join("RustyEngine.exe");
    let mut cmd = Command::new(&target_exe);
    cmd.arg("--minimized");
    if let Some(staging) = staging_dir {
        cmd.args(["--cleanup-update-dir", &staging.to_string_lossy()]);
    }
    let _ = cmd.spawn();
    swap_res
}

fn ensure_not_symlink(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(format!("Refusing to traverse symlink '{}'", path.display()))
        }
        Ok(_) | Err(_) => Ok(()),
    }
}

/// Replaces only allowlisted RustyEngine release files in `target_dir` from `source_dir`,
/// staging `RustyEngine.exe.new` on the target volume first so rename + rollback is atomic
/// even across drives (`C:` staging -> `D:` portable), while rejecting symlinks/junctions.
pub fn apply_portable_files_swap(source_dir: &Path, target_dir: &Path) -> Result<(), String> {
    ensure_not_symlink(source_dir)?;
    ensure_not_symlink(target_dir)?;
    if !source_dir.is_dir() || !target_dir.is_dir() {
        return Err("Source or target directory does not exist".to_string());
    }
    if target_dir.parent().is_none() || source_dir.parent().is_none() {
        return Err("Refusing to operate on filesystem root directory".to_string());
    }
    let src_canon = fs::canonicalize(source_dir).map_err(|e| e.to_string())?;
    let dst_canon = fs::canonicalize(target_dir).map_err(|e| e.to_string())?;
    if src_canon == dst_canon {
        return Err("Source and target directories must differ".to_string());
    }
    let new_exe = src_canon.join("RustyEngine.exe");
    let target_exe = dst_canon.join("RustyEngine.exe");
    ensure_not_symlink(&new_exe)?;
    ensure_not_symlink(&target_exe)?;
    if !new_exe.is_file() || !target_exe.is_file() {
        return Err("Both source and target directories must contain RustyEngine.exe".to_string());
    }

    // 1. Copy new binary to target volume first (`RustyEngine.exe.new`) and sync before renaming old exe!
    let staged_new_exe = dst_canon.join("RustyEngine.exe.new");
    let backup_exe = dst_canon.join("RustyEngine.exe.old");
    ensure_not_symlink(&staged_new_exe)?;
    ensure_not_symlink(&backup_exe)?;
    let _ = fs::remove_file(&staged_new_exe);
    let _ = fs::remove_file(&backup_exe);

    {
        let mut src_f = File::open(&new_exe).map_err(|e| format!("Failed reading new exe: {e}"))?;
        let mut dst_f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&staged_new_exe)
            .map_err(|e| format!("Failed staging RustyEngine.exe.new: {e}"))?;
        std::io::copy(&mut src_f, &mut dst_f)
            .map_err(|e| format!("Failed copying RustyEngine.exe.new: {e}"))?;
        dst_f
            .sync_all()
            .map_err(|e| format!("Failed flushing RustyEngine.exe.new: {e}"))?;
    }

    // 2. Rename old exe -> .old (retrying briefly for transient AV/OS locks), then same-volume rename .new -> target
    let mut renamed = false;
    for _ in 0..20 {
        if fs::rename(&target_exe, &backup_exe).is_ok() {
            renamed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    if !renamed {
        let _ = fs::remove_file(&staged_new_exe);
        return Err("Timed out waiting for RustyEngine.exe to unlock".to_string());
    }

    if let Err(err) = fs::rename(&staged_new_exe, &target_exe) {
        let _ = fs::rename(&backup_exe, &target_exe);
        let _ = fs::remove_file(&staged_new_exe);
        return Err(format!("Failed activating updated RustyEngine.exe: {err}"));
    }
    let _ = fs::remove_file(&backup_exe);

    // 3. Update remaining allowlisted companion files (never traversing symlinks or touching unrelated files)
    for &rel in PORTABLE_ALLOWED_REL_PATHS {
        if rel == "RustyEngine.exe" {
            continue;
        }
        let src_file = src_canon.join(rel);
        if !src_file.is_file() || ensure_not_symlink(&src_file).is_err() {
            continue;
        }
        let dst_file = dst_canon.join(rel);
        if let Some(parent) = dst_file.parent() {
            if ensure_not_symlink(parent).is_err() {
                continue;
            }
            let _ = fs::create_dir_all(parent);
            if ensure_not_symlink(parent).is_err() {
                continue;
            }
        }
        if ensure_not_symlink(&dst_file).is_err() {
            continue;
        }
        let _ = fs::copy(&src_file, &dst_file);
    }

    Ok(())
}

#[cfg(windows)]
mod winhttp {
    use super::*;
    use rusty_engine_core::updater::{ParsedHttpsUrl, validate_github_https_url};
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::Networking::WinHttp::{
        INTERNET_DEFAULT_HTTPS_PORT, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_REDIRECT_POLICY,
        WINHTTP_OPTION_REDIRECT_POLICY_NEVER, WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_ETAG,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_FLAG_NUMBER64, WINHTTP_QUERY_LOCATION,
        WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    };
    use windows::core::PCWSTR;

    const MAX_REDIRECTS: usize = 5;

    pub enum BytesResponse {
        NotModified,
        Ok {
            bytes: Vec<u8>,
            etag: Option<String>,
        },
    }

    struct WinHttpHandle(*mut core::ffi::c_void);
    impl Drop for WinHttpHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }

    fn to_wide(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn query_header_string(hreq: *mut core::ffi::c_void, level: u32) -> Option<String> {
        let mut byte_len = 0u32;
        let mut idx = 0u32;
        unsafe {
            let _ = WinHttpQueryHeaders(hreq, level, PCWSTR::null(), None, &mut byte_len, &mut idx);
            if !(2..=16 * 1024).contains(&byte_len) {
                return None;
            }
            let mut buf = vec![0u16; (byte_len as usize).div_ceil(2)];
            let mut actual_len = (buf.len() * 2) as u32;
            idx = 0;
            WinHttpQueryHeaders(
                hreq,
                level,
                PCWSTR::null(),
                Some(buf.as_mut_ptr().cast()),
                &mut actual_len,
                &mut idx,
            )
            .ok()?;
            let wide_len = (actual_len as usize / 2).min(buf.len());
            let end = buf[..wide_len]
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(wide_len);
            let s = String::from_utf16_lossy(&buf[..end]).trim().to_string();
            if s.is_empty() { None } else { Some(s) }
        }
    }

    fn query_status_code(hreq: *mut core::ffi::c_void) -> Result<u32, String> {
        let mut status = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        let mut idx = 0u32;
        unsafe {
            WinHttpQueryHeaders(
                hreq,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some((&mut status as *mut u32).cast()),
                &mut len,
                &mut idx,
            )
            .map_err(|e| format!("Failed reading HTTP status code: {e}"))?;
        }
        Ok(status)
    }

    fn query_content_length(hreq: *mut core::ffi::c_void) -> Option<u64> {
        let mut cl = 0u64;
        let mut len = std::mem::size_of::<u64>() as u32;
        let mut idx = 0u32;
        unsafe {
            WinHttpQueryHeaders(
                hreq,
                WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER64,
                PCWSTR::null(),
                Some((&mut cl as *mut u64).cast()),
                &mut len,
                &mut idx,
            )
            .ok()?;
        }
        Some(cl)
    }

    struct OpenedResponse {
        // Rust drops struct fields in declaration order (top-to-bottom).
        // WinHTTP strictly requires closing child handles before parent handles: req -> conn -> session!
        req: WinHttpHandle,
        _conn: WinHttpHandle,
        _session: WinHttpHandle,
        etag: Option<String>,
        content_len: Option<u64>,
    }

    fn open_following_github_redirects(
        initial_url: &str,
        etag: Option<&str>,
        accept: &str,
        cancel: &AtomicBool,
    ) -> Result<Option<OpenedResponse>, String> {
        let agent = to_wide(&format!("RustyEngine/{APP_VERSION}"));
        let session_raw = unsafe {
            let h = WinHttpOpen(
                PCWSTR(agent.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            );
            if h.is_null() {
                WinHttpOpen(
                    PCWSTR(agent.as_ptr()),
                    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                )
            } else {
                h
            }
        };
        if session_raw.is_null() {
            return Err("Failed to initialize WinHTTP session".to_string());
        }
        let session = WinHttpHandle(session_raw);
        unsafe {
            let _ = WinHttpSetTimeouts(session.0, 10_000, 10_000, 15_000, 30_000);
        }

        let mut current_url = initial_url.to_string();
        for hop in 0..=MAX_REDIRECTS {
            if cancel.load(Ordering::Relaxed) {
                return Err("Update cancelled".to_string());
            }
            let ParsedHttpsUrl {
                host,
                path_and_query,
            } = validate_github_https_url(&current_url)?;

            let w_host = to_wide(&host);
            let conn_raw = unsafe {
                WinHttpConnect(
                    session.0,
                    PCWSTR(w_host.as_ptr()),
                    INTERNET_DEFAULT_HTTPS_PORT,
                    0,
                )
            };
            if conn_raw.is_null() {
                return Err(format!("Failed to connect to {host}"));
            }
            let conn = WinHttpHandle(conn_raw);

            let w_verb = to_wide("GET");
            let w_path = to_wide(&path_and_query);
            let req_raw = unsafe {
                WinHttpOpenRequest(
                    conn.0,
                    PCWSTR(w_verb.as_ptr()),
                    PCWSTR(w_path.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                )
            };
            if req_raw.is_null() {
                return Err("Failed to open HTTPS request".to_string());
            }
            let req = WinHttpHandle(req_raw);

            // Disable automatic redirects so every 3xx Location is checked against the GitHub host allowlist!
            let policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER.to_ne_bytes();
            unsafe {
                WinHttpSetOption(
                    Some(req.0.cast()),
                    WINHTTP_OPTION_REDIRECT_POLICY,
                    Some(&policy),
                )
                .map_err(|e| format!("Failed configuring redirect policy: {e}"))?;
            }

            let mut hdrs = format!("Accept: {accept}\r\n");
            if host == "api.github.com" {
                hdrs.push_str("X-GitHub-Api-Version: 2022-11-28\r\n");
                if hop == 0
                    && let Some(et) = etag
                    && !et.bytes().any(|b| b < 0x20 || b == 0x7F)
                {
                    hdrs.push_str(&format!("If-None-Match: {et}\r\n"));
                }
            }
            let w_hdrs: Vec<u16> = OsStr::new(&hdrs).encode_wide().collect();

            unsafe {
                WinHttpSendRequest(req.0, Some(&w_hdrs), None, 0, 0, 0)
                    .map_err(|_| "Unable to reach GitHub (offline or TLS error)".to_string())?;
                WinHttpReceiveResponse(req.0, std::ptr::null_mut())
                    .map_err(|_| "No response received from GitHub".to_string())?;
            }

            let status = query_status_code(req.0)?;
            if status == 304 {
                return Ok(None);
            }
            if matches!(status, 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_REDIRECTS {
                    return Err("Too many HTTPS redirects".to_string());
                }
                let loc = query_header_string(req.0, WINHTTP_QUERY_LOCATION)
                    .ok_or_else(|| format!("Redirect HTTP {status} missing Location header"))?;
                current_url = if loc.starts_with("//") {
                    format!("https:{loc}")
                } else if loc.starts_with('/') {
                    format!("https://{host}{loc}")
                } else {
                    loc
                };
                continue;
            }
            if status == 403 || status == 429 {
                return Err("GitHub API rate limit reached — please try again later".to_string());
            }
            if status != 200 {
                return Err(format!("GitHub returned HTTP {status}"));
            }

            let resp_etag = query_header_string(req.0, WINHTTP_QUERY_ETAG);
            let content_len = query_content_length(req.0);
            return Ok(Some(OpenedResponse {
                req,
                _conn: conn,
                _session: session,
                etag: resp_etag,
                content_len,
            }));
        }

        Err("Too many HTTPS redirects".to_string())
    }

    pub fn fetch_bytes(
        url: &str,
        etag: Option<&str>,
        accept: &str,
        max_bytes: usize,
        cancel: &AtomicBool,
    ) -> Result<BytesResponse, String> {
        let Some(resp) = open_following_github_redirects(url, etag, accept, cancel)? else {
            return Ok(BytesResponse::NotModified);
        };

        if let Some(cl) = resp.content_len
            && cl > max_bytes as u64
        {
            return Err("Response exceeds maximum allowed metadata size".to_string());
        }

        let mut out =
            Vec::with_capacity(resp.content_len.unwrap_or(4096).min(max_bytes as u64) as usize);
        let mut chunk = [0u8; 16 * 1024];
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Update cancelled".to_string());
            }
            let mut read = 0u32;
            unsafe {
                WinHttpReadData(
                    resp.req.0,
                    chunk.as_mut_ptr().cast(),
                    chunk.len() as u32,
                    &mut read,
                )
                .map_err(|e| format!("Network read error: {e}"))?;
            }
            if read == 0 {
                break;
            }
            let next_len = out.len().saturating_add(read as usize);
            if next_len > max_bytes {
                return Err("Response exceeded maximum metadata size".to_string());
            }
            out.extend_from_slice(&chunk[..read as usize]);
        }

        Ok(BytesResponse::Ok {
            bytes: out,
            etag: resp.etag,
        })
    }

    pub fn download_file_with_sha256<F>(
        url: &str,
        dest_path: &Path,
        hint_total_bytes: u64,
        max_bytes: u64,
        cancel: &AtomicBool,
        on_progress: &mut F,
    ) -> Result<String, String>
    where
        F: FnMut(u64, u64),
    {
        let Some(resp) =
            open_following_github_redirects(url, None, "application/octet-stream", cancel)?
        else {
            return Err("Unexpected 304 when downloading update file".to_string());
        };

        let total = resp.content_len.unwrap_or(hint_total_bytes);
        if total > max_bytes {
            return Err("Update package exceeds maximum allowed size".to_string());
        }

        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dest_path)
            .map_err(|e| format!("Failed creating download file: {e}"))?;

        let mut hasher = Sha256::new();
        let mut downloaded = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        on_progress(0, total);

        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Update download cancelled".to_string());
            }
            let mut read = 0u32;
            unsafe {
                WinHttpReadData(
                    resp.req.0,
                    buf.as_mut_ptr().cast(),
                    buf.len() as u32,
                    &mut read,
                )
                .map_err(|e| format!("Download interrupted: {e}"))?;
            }
            if read == 0 {
                break;
            }
            let slice = &buf[..read as usize];
            downloaded = downloaded
                .checked_add(read as u64)
                .ok_or_else(|| "Download size overflow".to_string())?;
            if downloaded > max_bytes {
                return Err("Downloaded update exceeded maximum allowed size".to_string());
            }
            hasher.update(slice);
            file.write_all(slice)
                .map_err(|e| format!("Disk write error during download: {e}"))?;
            on_progress(downloaded, total.max(downloaded));
        }
        file.sync_all()
            .map_err(|e| format!("Failed flushing downloaded file: {e}"))?;

        Ok(encode_hex_lower(&hasher.finalize()))
    }
}

#[cfg(not(windows))]
mod winhttp {
    use super::*;

    pub enum BytesResponse {
        #[allow(dead_code)]
        NotModified,
        #[allow(dead_code)]
        Ok {
            bytes: Vec<u8>,
            etag: Option<String>,
        },
    }

    pub fn fetch_bytes(
        _url: &str,
        _etag: Option<&str>,
        _accept: &str,
        _max_bytes: usize,
        _cancel: &AtomicBool,
    ) -> Result<BytesResponse, String> {
        Err("In-app updates via WinHTTP are supported on Windows only".to_string())
    }

    pub fn download_file_with_sha256<F>(
        _url: &str,
        _dest_path: &Path,
        _hint_total_bytes: u64,
        _max_bytes: u64,
        _cancel: &AtomicBool,
        _on_progress: &mut F,
    ) -> Result<String, String>
    where
        F: FnMut(u64, u64),
    {
        Err("In-app updates via WinHTTP are supported on Windows only".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    #[test]
    fn elevated_update_is_refused_while_updates_are_disabled() {
        if !UPDATES_ENABLED {
            let err = run_elevated_per_machine_update(false).unwrap_err();
            assert!(err.contains("disabled"), "{err}");
        }
    }

    #[test]
    fn extract_portable_zip_rejects_zip_slip_and_reserved_names_and_extracts_allowlisted() {
        let base =
            std::env::temp_dir().join(format!("rusty-zip-test-{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&base).unwrap();
        let cancel = AtomicBool::new(false);

        // 1. Malicious Zip-Slip archive must be rejected
        let evil_zip = base.join("evil.zip");
        {
            let f = File::create(&evil_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"pwn").unwrap();
            zw.finish().unwrap();
        }
        assert!(extract_portable_zip_safely(&evil_zip, &base.join("evil_out"), &cancel).is_err());
        assert!(!base.join("escape.txt").exists());

        // 2. Windows reserved device name (CON / NUL) must be rejected
        let reserved_zip = base.join("reserved.zip");
        {
            let f = File::create(&reserved_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("CON.txt", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"bad").unwrap();
            zw.finish().unwrap();
        }
        assert!(
            extract_portable_zip_safely(&reserved_zip, &base.join("res_out"), &cancel).is_err()
        );

        // 3. Valid portable archive extracts ONLY allowlisted files
        let ok_zip = base.join("ok.zip");
        {
            let f = File::create(&ok_zip).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            zw.start_file("RustyEngine.exe", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"new-binary").unwrap();
            zw.start_file("pawnio/AMDFamily17.bin", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"module-bytes").unwrap();
            zw.start_file("extra_unlisted.dll", SimpleFileOptions::default())
                .unwrap();
            zw.write_all(b"ignored").unwrap();
            zw.finish().unwrap();
        }
        let ok_out = base.join("ok_out");
        extract_portable_zip_safely(&ok_zip, &ok_out, &cancel).unwrap();
        assert_eq!(
            fs::read(ok_out.join("RustyEngine.exe")).unwrap(),
            b"new-binary"
        );
        assert_eq!(
            fs::read(ok_out.join("pawnio/AMDFamily17.bin")).unwrap(),
            b"module-bytes"
        );
        assert!(!ok_out.join("extra_unlisted.dll").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn portable_files_swap_replaces_allowlisted_and_preserves_user_files() {
        let base =
            std::env::temp_dir().join(format!("rusty-swap-test-{}", uuid::Uuid::new_v4().simple()));
        let src = base.join("src");
        let dst = base.join("dst");
        fs::create_dir_all(src.join("pawnio")).unwrap();
        fs::create_dir_all(&dst).unwrap();

        fs::write(dst.join("RustyEngine.exe"), b"old-exe").unwrap();
        fs::write(dst.join("my_user_notes.txt"), b"keep-me").unwrap();

        fs::write(src.join("RustyEngine.exe"), b"new-exe").unwrap();
        fs::write(src.join("pawnio/AMDFamily17.bin"), b"new-mod").unwrap();
        fs::write(src.join("unlisted.txt"), b"should-not-copy").unwrap();

        apply_portable_files_swap(&src, &dst).unwrap();

        assert_eq!(fs::read(dst.join("RustyEngine.exe")).unwrap(), b"new-exe");
        assert_eq!(
            fs::read(dst.join("pawnio/AMDFamily17.bin")).unwrap(),
            b"new-mod"
        );
        assert_eq!(fs::read(dst.join("my_user_notes.txt")).unwrap(), b"keep-me");
        assert!(!dst.join("unlisted.txt").exists());
        assert!(!dst.join("RustyEngine.exe.old").exists());
        assert!(!dst.join("RustyEngine.exe.new").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn sanitize_inno_dir_arg_strips_verbatim_prefix_and_trailing_backslash() {
        assert_eq!(
            sanitize_inno_dir_arg(Path::new(r"\\?\C:\Program Files\RustyEngine\")).unwrap(),
            r"C:\Program Files\RustyEngine"
        );
        assert!(sanitize_inno_dir_arg(Path::new(r#"C:\Bad"Dir"#)).is_err());
    }
}
