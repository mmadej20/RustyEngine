//! Pure, cross-platform domain logic for the RustyEngine in-app updater:
//! - SemVer 2.0.0 parsing & comparison (with pre-release ordering and downgrade protection)
//! - Strict HTTPS + GitHub host allowlist validation (prevents SSRF / redirect hijacking)
//! - GitHub Releases JSON parsing & asset selection (Inno Setup `.exe` vs Portable `.zip`)
//! - Mandatory `SHA256SUMS.txt` checksum parsing
//! - Strict Ed25519 signature verification (`SHA256SUMS.txt.sig`) via `ed25519-dalek`
//! - 24-hour auto-check scheduling & skipped-version handling

use std::cmp::Ordering;
use std::fmt;

use chrono::{DateTime, Duration, Utc};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};

use crate::models::UpdaterConfig;

/// Forks can set this to `false`, so that an upstream release does not replace their build.
pub const UPDATES_ENABLED: bool = true;

pub const GITHUB_REPO: &str = "mmadej20/RustyEngine";
pub const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/mmadej20/RustyEngine/releases/latest";
pub const ALL_RELEASES_URL: &str =
    "https://api.github.com/repos/mmadej20/RustyEngine/releases?per_page=10";
pub const RELEASES_PAGE_URL: &str = "https://github.com/mmadej20/RustyEngine/releases";

pub const MAX_METADATA_BYTES: usize = 1024 * 1024; // 1 MiB
pub const MAX_DOWNLOAD_BYTES: u64 = 100 * 1024 * 1024; // 100 MiB
pub const AUTO_CHECK_INTERVAL_HOURS: i64 = 24;

pub const CHECKSUMS_ASSET_NAME: &str = "SHA256SUMS.txt";
pub const CHECKSUMS_SIG_ASSET_NAME: &str = "SHA256SUMS.txt.sig";

const ALLOWED_HTTPS_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Returns the compile-time Ed25519 release verifying key (64 hex chars = 32 bytes),
/// embedded during release builds via `RUSTY_ENGINE_RELEASE_PUBKEY`.
/// When present, verifying `SHA256SUMS.txt.sig` is strictly mandatory (fail-closed).
pub fn embedded_release_pubkey_hex() -> Option<&'static str> {
    option_env!("RUSTY_ENGINE_RELEASE_PUBKEY")
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum InstallMode {
    InstalledPerMachine,
    InstalledPerUser,
    #[default]
    Portable,
}

impl InstallMode {
    pub fn expected_asset_suffix(self) -> &'static str {
        match self {
            Self::InstalledPerMachine | Self::InstalledPerUser => "-win-x64-setup.exe",
            Self::Portable => "-win-x64-portable.zip",
        }
    }

    pub fn is_installed(self) -> bool {
        matches!(self, Self::InstalledPerMachine | Self::InstalledPerUser)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub html_url: String,
    pub release_notes: String,
    pub published_at: Option<String>,
    pub prerelease: bool,
    pub asset_name: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub checksums_url: String,
    pub signature_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(Box<ReleaseInfo>),
    Downloading {
        version: String,
        downloaded_bytes: u64,
        total_bytes: u64,
    },
    Verifying {
        version: String,
    },
    LaunchingInstaller {
        version: String,
    },
    Error(String),
}

impl UpdateStatus {
    pub fn available_release(&self) -> Option<&ReleaseInfo> {
        match self {
            Self::Available(info) => Some(info),
            _ => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading { .. }
                | Self::Verifying { .. }
                | Self::LaunchingInstaller { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpsUrl {
    pub host: String,
    pub path_and_query: String,
}

/// Validates that `url` uses strict `https://` on default port 443 and targets one of the
/// explicitly allowlisted GitHub / GitHub release CDN hosts.
pub fn validate_github_https_url(url: &str) -> Result<ParsedHttpsUrl, String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b <= 0x20 || b == 0x7F || b == b'\\')
    {
        return Err("URL contains invalid characters".to_string());
    }
    let rest = trimmed
        .strip_prefix("https://")
        .ok_or_else(|| "Only HTTPS URLs are permitted for updates".to_string())?;
    // Strip optional #fragment
    let rest = rest.split('#').next().unwrap_or(rest);
    let (authority, path_and_query) = match rest.find(['/', '?']) {
        Some(idx) => {
            let auth = &rest[..idx];
            let tail = &rest[idx..];
            let pq = if tail.starts_with('/') {
                tail.to_string()
            } else {
                format!("/{tail}")
            };
            (auth, pq)
        }
        None => (rest, "/".to_string()),
    };

    if authority.is_empty() || authority.contains('@') {
        return Err("URL authority is invalid".to_string());
    }
    let host = match authority.split_once(':') {
        Some((h, port)) => {
            if port != "443" {
                return Err(format!("Non-443 HTTPS port '{port}' is not allowed"));
            }
            h
        }
        None => authority,
    };
    let host_lower = host.to_ascii_lowercase();
    if !ALLOWED_HTTPS_HOSTS.contains(&host_lower.as_str()) {
        return Err(format!(
            "Host '{host_lower}' is not in the GitHub allowlist"
        ));
    }

    Ok(ParsedHttpsUrl {
        host: host_lower,
        path_and_query,
    })
}

/// SemVer 2.0.0 version with optional pre-release identifiers (`v2.1.0-rc.1 < 2.1.0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let s = s
            .strip_prefix('v')
            .or_else(|| s.strip_prefix('V'))
            .unwrap_or(s);
        // Strip +build metadata (ignored in precedence per SemVer 2.0.0)
        let s = s.split('+').next()?;
        let (core, prerelease) = match s.split_once('-') {
            Some((c, pre)) => {
                if pre.is_empty() {
                    return None;
                }
                (c, Some(pre.to_string()))
            }
            None => (s, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next()?.parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }

    pub fn is_prerelease(&self) -> bool {
        self.prerelease.is_some()
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.prerelease {
            Some(pre) => write!(f, "{}.{}.{}-{pre}", self.major, self.minor, self.patch),
            None => write!(f, "{}.{}.{}", self.major, self.minor, self.patch),
        }
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        self.major
            .cmp(&other.major)
            .then_with(|| self.minor.cmp(&other.minor))
            .then_with(|| self.patch.cmp(&other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater, // stable > prerelease
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let mut ia = a.split('.');
    let mut ib = b.split('.');
    loop {
        match (ia.next(), ib.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(pa), Some(pb)) => {
                let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less, // numeric < alphanumeric per SemVer 2.0.0
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => pa.cmp(pb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct GithubAssetDto {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug, Deserialize)]
struct GithubReleaseDto {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GithubAssetDto>,
}

fn is_safe_asset_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && !name.contains(':')
        && name.bytes().all(|b| b > 0x20 && b < 0x7F)
}

/// Parses GitHub Releases JSON (either `/releases/latest` object or `/releases` array),
/// applies downgrade protection and install-mode asset matching, and validates all download URLs.
pub fn select_release_update(
    json: &str,
    current_version: &str,
    install_mode: InstallMode,
    include_prereleases: bool,
    skipped_version: Option<&str>,
    ignore_skipped: bool,
) -> Result<Option<ReleaseInfo>, String> {
    let current = SemVer::parse(current_version)
        .ok_or_else(|| format!("Invalid current version '{current_version}'"))?;

    let releases: Vec<GithubReleaseDto> = if json.trim_start().starts_with('[') {
        serde_json::from_str(json).map_err(|e| format!("Invalid GitHub releases JSON: {e}"))?
    } else {
        let single: GithubReleaseDto =
            serde_json::from_str(json).map_err(|e| format!("Invalid GitHub release JSON: {e}"))?;
        vec![single]
    };

    let suffix = install_mode.expected_asset_suffix();
    let mut best: Option<(SemVer, ReleaseInfo)> = None;

    for rel in releases {
        if rel.draft {
            continue;
        }
        let Some(ver) = SemVer::parse(&rel.tag_name) else {
            continue;
        };
        let is_pre = rel.prerelease || ver.is_prerelease();
        if is_pre && !include_prereleases {
            continue;
        }
        // Strict downgrade protection: must be strictly newer than current version.
        if ver <= current {
            continue;
        }

        let expected_asset_name = format!("RustyEngine-{ver}{suffix}");
        let Some(asset) = rel.assets.iter().find(|a| {
            a.name == expected_asset_name
                && is_safe_asset_filename(&a.name)
                && a.size > 0
                && a.size <= MAX_DOWNLOAD_BYTES
        }) else {
            continue;
        };

        let Some(checksums) = rel.assets.iter().find(|a| {
            a.name == CHECKSUMS_ASSET_NAME && a.size > 0 && a.size <= MAX_METADATA_BYTES as u64
        }) else {
            continue;
        };

        if validate_github_https_url(&asset.browser_download_url).is_err()
            || validate_github_https_url(&checksums.browser_download_url).is_err()
        {
            continue;
        }

        let sig_url = rel
            .assets
            .iter()
            .find(|a| {
                a.name == CHECKSUMS_SIG_ASSET_NAME
                    && a.size > 0
                    && a.size <= MAX_METADATA_BYTES as u64
            })
            .and_then(|a| {
                validate_github_https_url(&a.browser_download_url)
                    .ok()
                    .map(|_| a.browser_download_url.clone())
            });

        let html_url = if validate_github_https_url(&rel.html_url).is_ok() {
            rel.html_url
        } else {
            RELEASES_PAGE_URL.to_string()
        };

        let info = ReleaseInfo {
            version: ver.to_string(),
            tag_name: rel.tag_name,
            html_url,
            release_notes: rel.body.unwrap_or_default().trim().to_string(),
            published_at: rel.published_at,
            prerelease: is_pre,
            asset_name: asset.name.clone(),
            asset_url: asset.browser_download_url.clone(),
            asset_size: asset.size,
            checksums_url: checksums.browser_download_url.clone(),
            signature_url: sig_url,
        };

        if best.as_ref().is_none_or(|(b_ver, _)| ver > *b_ver) {
            best = Some((ver, info));
        }
    }

    let Some((ver, info)) = best else {
        return Ok(None);
    };

    if !ignore_skipped
        && let Some(skipped_raw) = skipped_version
        && let Some(skipped) = SemVer::parse(skipped_raw)
        && skipped == ver
    {
        return Ok(None);
    }

    Ok(Some(info))
}

/// Parses a `SHA256SUMS.txt` file and returns the expected lowercase 64-hex SHA-256 hash
/// for the exact `expected_filename`.
pub fn parse_sha256sums(content: &str, expected_filename: &str) -> Option<String> {
    if !is_safe_asset_filename(expected_filename) {
        return None;
    }
    let clean = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    for raw_line in clean.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(2, char::is_whitespace);
        let Some(hash) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(file_raw) = parts.next().map(str::trim) else {
            continue;
        };
        let file_part = file_raw.strip_prefix('*').unwrap_or(file_raw).trim();
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && file_part == expected_filename
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

/// Decodes a fixed-size hexadecimal string into a byte array.
pub fn decode_hex_bytes<const N: usize>(hex: &str) -> Result<[u8; N], String> {
    let s = hex.trim();
    if s.len() != N * 2 {
        return Err(format!(
            "Expected {} hex characters, got {}",
            N * 2,
            s.len()
        ));
    }
    let mut out = [0u8; N];
    let bytes = s.as_bytes();
    for i in 0..N {
        let hi = hex_nibble(bytes[i * 2])
            .ok_or_else(|| format!("Invalid hex character at offset {}", i * 2))?;
        let lo = hex_nibble(bytes[i * 2 + 1])
            .ok_or_else(|| format!("Invalid hex character at offset {}", i * 2 + 1))?;
        out[i] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Encodes bytes as lowercase hexadecimal.
pub fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Verifies a raw 64-byte hex-encoded Ed25519 signature (`SHA256SUMS.txt.sig`) over `message`
/// (`SHA256SUMS.txt` bytes) using strict Ed25519 verification (`verify_strict`).
pub fn verify_ed25519_signature(
    message: &[u8],
    sig_hex: &str,
    pubkey_hex: &str,
) -> Result<(), String> {
    let pk_bytes = decode_hex_bytes::<32>(pubkey_hex)
        .map_err(|e| format!("Invalid Ed25519 public key: {e}"))?;
    let sig_bytes = decode_hex_bytes::<64>(sig_hex)
        .map_err(|e| format!("Invalid Ed25519 signature file: {e}"))?;

    let verifying_key = VerifyingKey::from_bytes(&pk_bytes)
        .map_err(|e| format!("Malformed Ed25519 public key: {e}"))?;
    let signature = Signature::from_bytes(&sig_bytes);

    verifying_key
        .verify_strict(message, &signature)
        .map_err(|_| "Ed25519 signature verification failed for SHA256SUMS.txt".to_string())
}

/// Returns true if an automatic background update check is due based on `UpdaterConfig`.
pub fn should_auto_check(cfg: &UpdaterConfig, now: DateTime<Utc>) -> bool {
    if !cfg.auto_check_enabled {
        return false;
    }
    let Some(raw) = cfg.last_checked_utc.as_deref() else {
        return true;
    };
    let Ok(last) = DateTime::parse_from_rfc3339(raw) else {
        return true;
    };
    now.signed_duration_since(last.with_timezone(&Utc))
        >= Duration::hours(AUTO_CHECK_INTERVAL_HOURS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn semver_ordering_and_prerelease_precedence() {
        let v200 = SemVer::parse("v2.0.0").unwrap();
        let v201 = SemVer::parse("2.0.1").unwrap();
        let v210_alpha = SemVer::parse("v2.1.0-alpha.1").unwrap();
        let v210_beta = SemVer::parse("v2.1.0-beta.2").unwrap();
        let v210_beta10 = SemVer::parse("v2.1.0-beta.10").unwrap();
        let v210 = SemVer::parse("v2.1.0+build.42").unwrap();

        assert!(v200 < v201);
        assert!(v201 < v210_alpha);
        assert!(v210_alpha < v210_beta);
        assert!(v210_beta < v210_beta10);
        assert!(v210_beta10 < v210);
        assert_eq!(v210.to_string(), "2.1.0");
        assert!(SemVer::parse("not-a-version").is_none());
        assert!(SemVer::parse("2.1").is_none());
        assert!(SemVer::parse("2.1.0-").is_none());
    }

    #[test]
    fn url_validator_allows_only_github_https_hosts() {
        let ok = validate_github_https_url(
            "https://objects.githubusercontent.com/github-production-release-asset/foo.exe?sig=1",
        )
        .unwrap();
        assert_eq!(ok.host, "objects.githubusercontent.com");
        assert!(
            ok.path_and_query
                .starts_with("/github-production-release-asset/")
        );

        assert!(validate_github_https_url("http://github.com/mmadej20/RustyEngine").is_err());
        assert!(validate_github_https_url("https://evil.example.com/setup.exe").is_err());
        assert!(validate_github_https_url("https://github.com.evil.com/setup.exe").is_err());
        assert!(validate_github_https_url("https://user@github.com/a").is_err());
        assert!(validate_github_https_url("https://github.com:8443/a").is_err());
        assert!(validate_github_https_url("https://github.com/a\r\nX-Inject: 1").is_err());
    }

    #[test]
    fn select_release_picks_matching_asset_and_blocks_downgrades() {
        let json = r#"[
            {
                "tag_name": "v2.2.0-beta.1",
                "html_url": "https://github.com/mmadej20/RustyEngine/releases/tag/v2.2.0-beta.1",
                "body": "Beta notes",
                "draft": false,
                "prerelease": true,
                "assets": [
                    {"name": "RustyEngine-2.2.0-beta.1-win-x64-setup.exe", "browser_download_url": "https://github.com/mmadej20/RustyEngine/releases/download/v2.2.0-beta.1/RustyEngine-2.2.0-beta.1-win-x64-setup.exe", "size": 5000000},
                    {"name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/mmadej20/RustyEngine/releases/download/v2.2.0-beta.1/SHA256SUMS.txt", "size": 256}
                ]
            },
            {
                "tag_name": "v2.1.0",
                "html_url": "https://github.com/mmadej20/RustyEngine/releases/tag/v2.1.0",
                "body": "Stable notes",
                "draft": false,
                "prerelease": false,
                "assets": [
                    {"name": "RustyEngine-2.1.0-win-x64-setup.exe", "browser_download_url": "https://github.com/mmadej20/RustyEngine/releases/download/v2.1.0/RustyEngine-2.1.0-win-x64-setup.exe", "size": 6123456},
                    {"name": "RustyEngine-2.1.0-win-x64-portable.zip", "browser_download_url": "https://github.com/mmadej20/RustyEngine/releases/download/v2.1.0/RustyEngine-2.1.0-win-x64-portable.zip", "size": 7123456},
                    {"name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/mmadej20/RustyEngine/releases/download/v2.1.0/SHA256SUMS.txt", "size": 256},
                    {"name": "SHA256SUMS.txt.sig", "browser_download_url": "https://github.com/mmadej20/RustyEngine/releases/download/v2.1.0/SHA256SUMS.txt.sig", "size": 129}
                ]
            }
        ]"#;

        // Stable mode picks 2.1.0 setup.exe for installed mode
        let rel = select_release_update(
            json,
            "2.0.1",
            InstallMode::InstalledPerMachine,
            false,
            None,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rel.version, "2.1.0");
        assert_eq!(rel.asset_name, "RustyEngine-2.1.0-win-x64-setup.exe");
        assert!(rel.signature_url.is_some());

        // Portable mode picks portable.zip
        let rel_port =
            select_release_update(json, "2.0.1", InstallMode::Portable, false, None, false)
                .unwrap()
                .unwrap();
        assert_eq!(
            rel_port.asset_name,
            "RustyEngine-2.1.0-win-x64-portable.zip"
        );

        // Pre-release enabled picks 2.2.0-beta.1
        let rel_pre = select_release_update(
            json,
            "2.0.1",
            InstallMode::InstalledPerUser,
            true,
            None,
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!(rel_pre.version, "2.2.0-beta.1");

        // Downgrade / equal version returns None
        assert!(
            select_release_update(
                json,
                "2.1.0",
                InstallMode::InstalledPerMachine,
                false,
                None,
                false
            )
            .unwrap()
            .is_none()
        );
        assert!(
            select_release_update(
                json,
                "2.5.0",
                InstallMode::InstalledPerMachine,
                true,
                None,
                false
            )
            .unwrap()
            .is_none()
        );

        // Skipped version is suppressed unless ignore_skipped = true
        assert!(
            select_release_update(
                json,
                "2.0.1",
                InstallMode::InstalledPerMachine,
                false,
                Some("2.1.0"),
                false
            )
            .unwrap()
            .is_none()
        );
        assert!(
            select_release_update(
                json,
                "2.0.1",
                InstallMode::InstalledPerMachine,
                false,
                Some("2.1.0"),
                true
            )
            .unwrap()
            .is_some()
        );
    }

    #[test]
    fn sha256sums_parser_matches_exact_filename() {
        let sums = "\u{FEFF}0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  RustyEngine-2.1.0-win-x64-setup.exe\r\n\
                    ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789 *RustyEngine-2.1.0-win-x64-portable.zip\n";
        assert_eq!(
            parse_sha256sums(sums, "RustyEngine-2.1.0-win-x64-setup.exe").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            parse_sha256sums(sums, "RustyEngine-2.1.0-win-x64-portable.zip").as_deref(),
            Some("abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789")
        );
        assert!(parse_sha256sums(sums, "other.exe").is_none());
        assert!(parse_sha256sums(sums, "../evil.exe").is_none());
    }

    #[test]
    fn ed25519_signature_verifies_valid_and_rejects_tampered() {
        let secret_bytes = [0x42u8; 32];
        let signing_key = SigningKey::from_bytes(&secret_bytes);
        let pubkey_hex = encode_hex_lower(signing_key.verifying_key().as_bytes());
        let msg = b"0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  RustyEngine-2.1.0-win-x64-setup.exe\n";
        let sig = signing_key.sign(msg);
        let sig_hex = encode_hex_lower(&sig.to_bytes());

        assert!(verify_ed25519_signature(msg, &sig_hex, &pubkey_hex).is_ok());

        // Tampered SHA256SUMS.txt MUST fail even if format looks valid
        let tampered = b"ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff  RustyEngine-2.1.0-win-x64-setup.exe\n";
        assert!(verify_ed25519_signature(tampered, &sig_hex, &pubkey_hex).is_err());

        // Wrong public key MUST fail
        let other_key = SigningKey::from_bytes(&[0x99u8; 32]);
        let other_pub = encode_hex_lower(other_key.verifying_key().as_bytes());
        assert!(verify_ed25519_signature(msg, &sig_hex, &other_pub).is_err());

        // Malformed hex MUST fail
        assert!(verify_ed25519_signature(msg, "not-hex", &pubkey_hex).is_err());
    }

    #[test]
    fn auto_check_schedule_respects_24h_interval_and_flag() {
        let now = Utc::now();
        let mut cfg = UpdaterConfig::default();
        assert!(should_auto_check(&cfg, now));

        cfg.last_checked_utc = Some((now - Duration::hours(12)).to_rfc3339());
        assert!(!should_auto_check(&cfg, now));

        cfg.last_checked_utc = Some((now - Duration::hours(25)).to_rfc3339());
        assert!(should_auto_check(&cfg, now));

        cfg.auto_check_enabled = false;
        assert!(!should_auto_check(&cfg, now));
    }

    #[test]
    fn select_release_rejects_rollback_asset_mismatched_with_tag() {
        // Attacker tags v9.9.9 but attaches legitimately signed older v2.0.1 asset to attempt downgrade.
        let rollback_json = r#"{
            "tag_name": "v9.9.9",
            "html_url": "https://github.com/mmadej20/RustyEngine/releases/tag/v9.9.9",
            "draft": false,
            "prerelease": false,
            "assets": [
                {"name": "RustyEngine-2.0.1-win-x64-setup.exe", "browser_download_url": "https://github.com/mmadej20/RustyEngine/releases/download/v9.9.9/RustyEngine-2.0.1-win-x64-setup.exe", "size": 5000000},
                {"name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/mmadej20/RustyEngine/releases/download/v9.9.9/SHA256SUMS.txt", "size": 256}
            ]
        }"#;
        let selected = select_release_update(
            rollback_json,
            "2.1.0",
            InstallMode::InstalledPerMachine,
            false,
            None,
            true,
        )
        .unwrap();
        assert!(
            selected.is_none(),
            "Must reject release whose asset filename does not match tag SemVer"
        );
    }

    #[test]
    fn sha256sums_skips_malformed_lines_instead_of_aborting() {
        let sums = "malformed-line-without-space\n0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef  RustyEngine-2.1.0-win-x64-setup.exe\n";
        assert_eq!(
            parse_sha256sums(sums, "RustyEngine-2.1.0-win-x64-setup.exe").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
    }

    #[test]
    fn embedded_release_pubkey_if_present_is_valid_ed25519_key() {
        if let Some(pk_hex) = embedded_release_pubkey_hex() {
            let bytes = decode_hex_bytes::<32>(pk_hex)
                .expect("RUSTY_ENGINE_RELEASE_PUBKEY must be 64 valid hex chars");
            VerifyingKey::from_bytes(&bytes)
                .expect("RUSTY_ENGINE_RELEASE_PUBKEY must decode to a valid Ed25519 public key");
        }
    }
}
