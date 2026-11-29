use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use regex::bytes::Regex;
use serde::Deserialize;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use zeroize::Zeroizing;

const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_SCAN_BYTES: u64 = 64 * 1024 * 1024;
const MAX_FILES: usize = 128;
const MAX_CANDIDATES: usize = 64;
const MAX_STATE_BYTES: u64 = 1024 * 1024;
const MAX_USER_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum DiscordProfile {
    #[default]
    Stable,
    Ptb,
    Canary,
}

impl DiscordProfile {
    pub const ALL: [Self; 3] = [Self::Stable, Self::Ptb, Self::Canary];

    pub fn label(self) -> &'static str {
        match self {
            Self::Stable => "Discord Stable",
            Self::Ptb => "Discord PTB",
            Self::Canary => "Discord Canary",
        }
    }

    fn directory(self) -> &'static str {
        match self {
            Self::Stable => "discord",
            Self::Ptb => "discordptb",
            Self::Canary => "discordcanary",
        }
    }
}

pub struct DetectedAccount {
    pub id: String,
    pub username: String,
    pub token: Zeroizing<String>,
}

pub fn discover(profile: DiscordProfile, cancelled: &AtomicBool) -> Result<Vec<DetectedAccount>> {
    ensure!(
        cfg!(windows),
        "Discord token import is currently supported on Windows only. Enter a token manually."
    );
    let appdata = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .context("Discord profile location is unavailable. Enter a token manually.")?;
    let candidates = scan_profile(&appdata.join(profile.directory()), cancelled)?;
    validate_candidates(candidates, cancelled, validate_account)
}

pub fn discover_all(cancel: &AtomicBool) -> Result<Vec<DetectedAccount>> {
    ensure!(
        cfg!(windows),
        "Automatic Discord login discovery is available on Windows only."
    );
    let appdata = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .context("Discord profile location is unavailable. Enter a token manually.")?;
    let tokens = scan_profiles(&appdata, cancel)?;
    validate_candidates(tokens, cancel, validate_account)
}

fn scan_profiles(appdata: &Path, cancel: &AtomicBool) -> Result<Vec<Zeroizing<String>>> {
    let mut tokens = Vec::new();
    let mut last_error = None;
    for profile in DiscordProfile::ALL {
        cancelled(cancel)?;
        let root = appdata.join(profile.directory());
        if !root.exists() {
            continue;
        }
        match scan_profile(&root, cancel) {
            Ok(found) => {
                for token in found {
                    push_token(&mut tokens, token.as_bytes());
                }
            }
            Err(error) => last_error = Some(error),
        }
    }
    cancelled(cancel)?;
    if tokens.is_empty() {
        return Err(last_error.unwrap_or_else(|| {
            anyhow::anyhow!(
                "No Discord login found. Sign in to Discord, then retry, or enter a token manually."
            )
        }));
    }
    Ok(tokens)
}

fn cancelled(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "Token import cancelled.");
    Ok(())
}

fn plaintext_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(
        r"(?:mfa\.[A-Za-z0-9_-]{70,200}|[A-Za-z0-9_-]{20,30}\.[A-Za-z0-9_-]{6}\.[A-Za-z0-9_-]{25,120})"
    ).expect("valid token pattern"))
}

fn encrypted_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(r"dQw4w9WgXcQ:([A-Za-z0-9+/=]{1,4096})").expect("valid encrypted token pattern")
    })
}

fn valid_token(bytes: &[u8]) -> bool {
    plaintext_pattern()
        .find(bytes)
        .is_some_and(|found| found.start() == 0 && found.end() == bytes.len())
}

fn push_token(tokens: &mut Vec<Zeroizing<String>>, bytes: &[u8]) {
    if tokens.len() < MAX_CANDIDATES
        && valid_token(bytes)
        && let Ok(token) = std::str::from_utf8(bytes)
        && !tokens.iter().any(|existing| existing.as_str() == token)
    {
        tokens.push(Zeroizing::new(token.to_owned()));
    }
}

fn regular_path(root: &Path, path: &Path) -> Result<fs::Metadata> {
    let relative = path
        .strip_prefix(root)
        .context("Invalid Discord storage location")?;
    let mut current = root.to_owned();
    let check = |path: &Path| -> Result<fs::Metadata> {
        let metadata = fs::symlink_metadata(path)
            .map_err(|_| anyhow::anyhow!("Discord storage is unavailable or in use."))?;
        ensure!(
            !metadata.file_type().is_symlink(),
            "Linked Discord profiles are not supported."
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                metadata.file_attributes() & 0x400 == 0,
                "Redirected Discord profiles are not supported."
            );
        }
        Ok(metadata)
    };
    let mut metadata = check(&current)?;
    for component in relative.components() {
        ensure!(
            matches!(component, std::path::Component::Normal(_)),
            "Invalid Discord storage location"
        );
        current.push(component);
        metadata = check(&current)?;
    }
    Ok(metadata)
}

fn read_bounded(root: &Path, path: &Path, limit: u64) -> Result<Zeroizing<Vec<u8>>> {
    let metadata = regular_path(root, path)?;
    ensure!(
        metadata.is_file() && metadata.len() <= limit,
        "Discord storage file is too large or invalid."
    );
    let file = fs::File::open(path).map_err(|_| anyhow::anyhow!("Could not read Discord storage. Close Discord and try again, or enter a token manually."))?;
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| anyhow::anyhow!("Could not read Discord storage."))?;
    ensure!(
        bytes.len() as u64 <= limit,
        "Discord storage file exceeds the import limit."
    );
    Ok(bytes)
}

fn scan_profile(root: &Path, cancel: &AtomicBool) -> Result<Vec<Zeroizing<String>>> {
    cancelled(cancel)?;
    ensure!(
        regular_path(root, root).is_ok_and(|m| m.is_dir()),
        "Discord profile was not found or is redirected. Choose another profile or enter a token manually."
    );
    let mut tokens = Vec::new();
    let mut budget = MAX_SCAN_BYTES;
    let mut files_read = 0;
    let mut encrypted_seen = false;
    let mut storage_seen = false;
    let mut skipped = false;
    for storage in [root.to_owned(), root.join("sessionData")] {
        cancelled(cancel)?;
        let directory = storage.join("Local Storage").join("leveldb");
        if !regular_path(root, &directory).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        storage_seen = true;
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(_) => {
                skipped = true;
                continue;
            }
        };
        let mut files = entries
            .take(4096)
            .filter_map(|entry| entry.ok())
            .filter_map(|entry| {
                let path = entry.path();
                if !matches!(
                    path.extension().and_then(|ext| ext.to_str()),
                    Some("ldb" | "log")
                ) {
                    return None;
                }
                let metadata = regular_path(root, &path).ok()?;
                metadata.is_file().then(|| (metadata.modified().ok(), path))
            })
            .collect::<Vec<_>>();
        files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut key: Option<Result<Zeroizing<Vec<u8>>>> = None;
        for (_, path) in files {
            cancelled(cancel)?;
            if files_read >= MAX_FILES || budget == 0 || tokens.len() >= MAX_CANDIDATES {
                break;
            }
            files_read += 1;
            let bytes = match read_bounded(root, &path, MAX_FILE_BYTES.min(budget)) {
                Ok(bytes) => bytes,
                Err(_) => {
                    skipped = true;
                    continue;
                }
            };
            budget -= bytes.len() as u64;
            for found in plaintext_pattern().find_iter(&bytes) {
                push_token(&mut tokens, found.as_bytes());
                if tokens.len() >= MAX_CANDIDATES {
                    break;
                }
            }
            for capture in encrypted_pattern().captures_iter(&bytes) {
                cancelled(cancel)?;
                encrypted_seen = true;
                if tokens.len() >= MAX_CANDIDATES {
                    break;
                }
                let Ok(payload) = STANDARD.decode(&capture[1]) else {
                    continue;
                };
                let payload = Zeroizing::new(payload);
                if payload.len() < 31 || !matches!(&payload[..3], b"v10" | b"v11") {
                    continue;
                }
                let key = key.get_or_insert_with(|| load_key(root, &storage));
                if let Ok(key) = key
                    && let Ok(token) = decrypt_token(&payload, key)
                {
                    for found in plaintext_pattern().find_iter(&token) {
                        push_token(&mut tokens, found.as_bytes());
                    }
                }
            }
        }
    }
    if tokens.is_empty() {
        if encrypted_seen {
            bail!(
                "No readable Discord token found. This profile may use unsupported encryption, or its key is unavailable. Enter a token manually."
            );
        }
        if skipped {
            bail!(
                "Some Discord storage files could not be read within the import limits. Close Discord and try again, or enter a token manually."
            );
        }
        ensure!(
            storage_seen,
            "Discord local storage was not found. Sign in to the selected Discord client first."
        );
        bail!(
            "No Discord token found. Sign in to the selected Discord client, or enter a token manually."
        );
    }
    Ok(tokens)
}

fn load_key(root: &Path, storage: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let own_state = storage.join("Local State");
    let state = match fs::symlink_metadata(&own_state) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => root.join("Local State"),
        _ => own_state,
    };
    let bytes = read_bounded(root, &state, MAX_STATE_BYTES)?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow::anyhow!("Invalid Discord Local State."))?;
    let encoded = value
        .pointer("/os_crypt/encrypted_key")
        .and_then(|v| v.as_str())
        .context("Discord encryption key is unavailable.")?;
    let protected = Zeroizing::new(
        STANDARD
            .decode(encoded)
            .map_err(|_| anyhow::anyhow!("Invalid Discord encryption key."))?,
    );
    ensure!(
        protected.starts_with(b"DPAPI"),
        "Unsupported Discord key protection."
    );
    let key = unprotect_key(&protected[5..])?;
    ensure!(key.len() == 32, "Invalid Discord encryption key length.");
    Ok(key)
}

fn decrypt_token(payload: &[u8], key: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    use aes_gcm::{
        Aes256Gcm, Nonce,
        aead::{AeadInPlace, KeyInit},
    };
    ensure!(
        payload.len() >= 31 && matches!(&payload[..3], b"v10" | b"v11"),
        "Unsupported Discord token encryption."
    );
    let cipher = Aes256Gcm::new_from_slice(key)
        .map_err(|_| anyhow::anyhow!("Invalid Discord encryption key."))?;
    let mut plaintext = Zeroizing::new(payload[15..payload.len() - 16].to_vec());
    cipher
        .decrypt_in_place_detached(
            Nonce::from_slice(&payload[3..15]),
            b"",
            &mut plaintext,
            aes_gcm::Tag::from_slice(&payload[payload.len() - 16..]),
        )
        .map_err(|_| anyhow::anyhow!("Discord token could not be decrypted."))?;
    ensure!(
        plaintext_pattern().is_match(&plaintext),
        "Decrypted Discord credential has an unsupported format."
    );
    Ok(plaintext)
}

#[cfg(windows)]
fn unprotect_key(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    crate::credentials::unprotect_discord_key(bytes)
}

#[cfg(not(windows))]
fn unprotect_key(_: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    bail!("Discord key decryption is unavailable on this platform.")
}

fn validate_candidates(
    tokens: Vec<Zeroizing<String>>,
    cancel: &AtomicBool,
    mut validate: impl FnMut(&str) -> Result<Option<(String, String)>>,
) -> Result<Vec<DetectedAccount>> {
    let mut accounts: Vec<DetectedAccount> = Vec::new();
    for token in tokens.into_iter().take(MAX_CANDIDATES) {
        cancelled(cancel)?;
        let prefix = token.split('.').next().unwrap_or_default();
        if prefix != "mfa"
            && accounts
                .iter()
                .any(|account| account.token.split('.').next() == Some(prefix))
        {
            continue;
        }
        if let Some((id, username)) = validate(&token)?
            && !accounts.iter().any(|account| account.id == id)
        {
            accounts.push(DetectedAccount {
                id,
                username,
                token,
            });
        }
    }
    cancelled(cancel)?;
    ensure!(
        !accounts.is_empty(),
        "No active Discord login was found. Tokens may be expired. Sign in to Discord again or enter a token manually."
    );
    Ok(accounts)
}

fn validate_account(token: &str) -> Result<Option<(String, String)>> {
    let client = crate::quests::authenticated_client(Duration::from_secs(8))
        .map_err(|_| anyhow::anyhow!("Could not prepare Discord login validation."))?;
    let response = client
        .get("https://discord.com/api/v9/users/@me")
        .header(
            reqwest::header::AUTHORIZATION,
            crate::quests::authorization(token)?,
        )
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .map_err(|_| {
            anyhow::anyhow!(
                "Could not validate the Discord login. Check your connection and try again."
            )
        })?;
    match response.status().as_u16() {
        200 => {}
        401 => return Ok(None),
        429 => bail!("Discord rate limit reached. Wait before importing again."),
        _ => bail!("Discord login validation was denied or unavailable. Try manual login."),
    }
    let mut body = Zeroizing::new(Vec::new());
    response
        .take(MAX_USER_BYTES + 1)
        .read_to_end(&mut body)
        .map_err(|_| anyhow::anyhow!("Could not read Discord login validation."))?;
    ensure!(
        body.len() as u64 <= MAX_USER_BYTES,
        "Discord login response exceeds the limit."
    );
    #[derive(Deserialize)]
    struct User {
        id: String,
        username: String,
    }
    let user: User = serde_json::from_slice(&body)
        .map_err(|_| anyhow::anyhow!("Invalid Discord login response."))?;
    ensure!(
        (1..=24).contains(&user.id.len()) && user.id.bytes().all(|c| c.is_ascii_digit()),
        "Invalid Discord account identifier."
    );
    let username: String = user
        .username
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    ensure!(!username.is_empty(), "Invalid Discord account name.");
    Ok(Some((user.id, username)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes_gcm::{
        Aes256Gcm, Nonce,
        aead::{Aead, KeyInit},
    };

    const TOKEN: &str = "synthetic_test_account_01.abc123.never_a_real_discord_credential_123";
    const OTHER: &str = "synthetic_test_account_02.abc123.never_a_real_discord_credential_456";

    fn payload(token: &str, key: &[u8], version: &[u8]) -> Vec<u8> {
        let nonce = b"test-nonce12";
        let cipher = Aes256Gcm::new_from_slice(key).unwrap();
        let mut bytes = version.to_vec();
        bytes.extend_from_slice(nonce);
        bytes.extend(
            cipher
                .encrypt(Nonce::from_slice(nonce), token.as_bytes())
                .unwrap(),
        );
        bytes
    }

    fn write_record(root: &Path, text: impl AsRef<[u8]>) {
        let directory = root.join("Local Storage/leveldb");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("000001.log"), text).unwrap();
    }

    #[cfg(windows)]
    fn write_state(root: &Path, key: &[u8]) {
        fs::create_dir_all(root).unwrap();
        let protected = crate::credentials::protect_test_discord_key(key).unwrap();
        let mut value = b"DPAPI".to_vec();
        value.extend_from_slice(&protected);
        fs::write(
            root.join("Local State"),
            serde_json::json!({"os_crypt": {"encrypted_key": STANDARD.encode(value)}}).to_string(),
        )
        .unwrap();
    }

    #[test]
    fn aes_accepts_supported_versions_and_rejects_tampering_or_wrong_keys() {
        let key = [7; 32];
        for version in [b"v10", b"v11"] {
            let mut bytes = payload(TOKEN, &key, version);
            assert_eq!(
                decrypt_token(&bytes, &key).unwrap().as_slice(),
                TOKEN.as_bytes()
            );
            assert!(decrypt_token(&bytes, &[8; 32]).is_err());
            *bytes.last_mut().unwrap() ^= 1;
            assert!(decrypt_token(&bytes, &key).is_err());
        }
        assert!(decrypt_token(&payload(TOKEN, &key, b"v20"), &key).is_err());
        assert!(decrypt_token(b"v10", &key).is_err());
        assert!(decrypt_token(&payload("not-a-token", &key, b"v10"), &key).is_err());
    }

    #[test]
    fn plaintext_binary_records_are_deduplicated_and_scan_is_cancellable() {
        let root = tempfile::tempdir().unwrap();
        write_record(root.path(), format!("\0{TOKEN}\0{TOKEN}\0{OTHER}\0"));
        let tokens = scan_profile(root.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(tokens.len(), 2);
        assert_eq!(tokens[0].as_str(), TOKEN);
        assert!(scan_profile(root.path(), &AtomicBool::new(true)).is_err());
        fs::remove_file(root.path().join("Local Storage/leveldb/000001.log")).unwrap();
        fs::write(root.path().join("Local Storage/leveldb/ignored.txt"), TOKEN).unwrap();
        assert!(scan_profile(root.path(), &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn automatic_scan_combines_official_profiles_without_duplicates_or_missing_profile_failures() {
        let root = tempfile::tempdir().unwrap();
        write_record(&root.path().join("discord"), TOKEN);
        write_record(
            &root.path().join("discordcanary"),
            format!("{TOKEN}\0{OTHER}\0"),
        );
        let tokens = scan_profiles(root.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(tokens.len(), 2);
        assert!(scan_profiles(root.path(), &AtomicBool::new(true)).is_err());
        let empty = tempfile::tempdir().unwrap();
        assert!(scan_profiles(empty.path(), &AtomicBool::new(false)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn encrypted_account_map_preserves_three_accounts_and_old_tokens_do_not_fill_the_scan_limit() {
        let root = tempfile::tempdir().unwrap();
        let third = "synthetic_test_account_03.abc123.never_a_real_discord_credential_789";
        write_state(root.path(), &[3; 32]);
        let map = serde_json::json!({"tokens": {"1": TOKEN, "2": OTHER, "3": third}}).to_string();
        write_record(
            root.path(),
            format!(
                "dQw4w9WgXcQ:{}\0",
                STANDARD.encode(payload(&map, &[3; 32], b"v10"))
            ),
        );
        let tokens = scan_profile(root.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(tokens.len(), 3);
        assert!(tokens.iter().any(|token| token.as_str() == third));
        let records = (0..20)
            .map(|i| {
                format!("synthetic_test_account_01.abc123.never_a_real_discord_credential_{i:03}\0")
            })
            .collect::<String>();
        write_record(root.path(), format!("{records}{OTHER}\0{third}\0"));
        assert_eq!(
            scan_profile(root.path(), &AtomicBool::new(false))
                .unwrap()
                .len(),
            22
        );
    }

    #[cfg(windows)]
    #[test]
    fn both_storage_layouts_use_their_own_key_and_absent_session_state_falls_back() {
        let root = tempfile::tempdir().unwrap();
        let session = root.path().join("sessionData");
        write_state(root.path(), &[1; 32]);
        write_state(&session, &[2; 32]);
        write_record(
            root.path(),
            format!(
                "dQw4w9WgXcQ:{}\0",
                STANDARD.encode(payload(TOKEN, &[1; 32], b"v10"))
            ),
        );
        write_record(
            &session,
            format!(
                "dQw4w9WgXcQ:{}\0",
                STANDARD.encode(payload(OTHER, &[2; 32], b"v11"))
            ),
        );
        assert_eq!(
            scan_profile(root.path(), &AtomicBool::new(false))
                .unwrap()
                .len(),
            2
        );
        fs::write(session.join("Local State"), "invalid").unwrap();
        assert_eq!(
            scan_profile(root.path(), &AtomicBool::new(false))
                .unwrap()
                .len(),
            1
        );
        fs::remove_file(session.join("Local State")).unwrap();
        write_record(
            &session,
            format!(
                "dQw4w9WgXcQ:{}\0",
                STANDARD.encode(payload(OTHER, &[1; 32], b"v10"))
            ),
        );
        assert_eq!(
            scan_profile(root.path(), &AtomicBool::new(false))
                .unwrap()
                .len(),
            2
        );
    }

    #[test]
    fn unreadable_encryption_and_large_files_do_not_hide_plaintext_in_other_layout() {
        let root = tempfile::tempdir().unwrap();
        write_record(
            root.path(),
            format!(
                "dQw4w9WgXcQ:{}\0",
                STANDARD.encode(payload(TOKEN, &[9; 32], b"v20"))
            ),
        );
        let session = root.path().join("sessionData");
        write_record(&session, OTHER);
        let tokens = scan_profile(root.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(tokens.len(), 1);
        let file = fs::File::create(root.path().join("Local Storage/leveldb/large.ldb")).unwrap();
        file.set_len(MAX_FILE_BYTES + 1).unwrap();
        assert_eq!(
            scan_profile(root.path(), &AtomicBool::new(false))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn validation_discards_expired_tokens_deduplicates_accounts_and_stops_on_errors() {
        let tokens = || vec![Zeroizing::new(TOKEN.into()), Zeroizing::new(OTHER.into())];
        let cancel = AtomicBool::new(false);
        let accounts = validate_candidates(tokens(), &cancel, |_| {
            Ok(Some(("123".into(), "test".into())))
        })
        .unwrap();
        assert_eq!(accounts.len(), 1);
        assert!(validate_candidates(tokens(), &cancel, |_| Ok(None)).is_err());
        let mut calls = 0;
        assert!(
            validate_candidates(tokens(), &cancel, |_| {
                calls += 1;
                bail!("rate limited")
            })
            .is_err()
        );
        assert_eq!(calls, 1);
        assert!(
            validate_candidates(tokens(), &cancel, |_| {
                cancel.store(true, Ordering::Relaxed);
                Ok(None)
            })
            .is_err()
        );
    }
}
