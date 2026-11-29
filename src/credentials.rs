use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"DQC-DPAPI\x01";
const MAX_FILE_BYTES: u64 = 64 * 1024;
pub const MAX_TOKEN_BYTES: usize = 8192;

pub struct CredentialStore {
    path: PathBuf,
}

impl CredentialStore {
    pub fn for_current_user() -> Result<Self> {
        if !cfg!(windows) {
            bail!("Remember me requires Windows DPAPI");
        }
        let directory = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .context("Windows profile storage is unavailable")?;
        Ok(Self::at_path(
            directory
                .join("DiscordQuestCompleter")
                .join("credentials")
                .join("token.dpapi"),
        ))
    }

    pub fn at_path(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn save(&self, token: &str) -> Result<()> {
        let token = token.trim();
        validate(token)?;
        let protected = crypt(token.as_bytes(), true)?;
        let parent = self
            .path
            .parent()
            .context("Credential path has no parent")?;
        fs::create_dir_all(parent).context("Could not create encrypted login storage")?;
        let mut file = tempfile::NamedTempFile::new_in(parent)
            .context("Could not prepare encrypted login storage")?;
        file.write_all(MAGIC)?;
        file.write_all(&protected)?;
        file.as_file().sync_all()?;
        file.persist(&self.path)
            .map_err(|error| error.error)
            .context("Could not save encrypted login")?;
        Ok(())
    }

    pub fn load(&self) -> Result<Option<Zeroizing<String>>> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("Could not open encrypted login"),
        };
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES || !bytes.starts_with(MAGIC) {
            bail!("Saved login has an invalid format");
        }
        let plaintext = crypt(&bytes[MAGIC.len()..], false)
            .context("Saved login cannot be decrypted for this Windows account")?;
        let token = std::str::from_utf8(&plaintext).context("Saved login is invalid")?;
        validate(token)?;
        Ok(Some(Zeroizing::new(token.to_owned())))
    }

    pub fn remove(&self) -> Result<()> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error)
                .context("Could not delete remembered login; it may reconnect on next startup"),
        }
    }
}

fn validate(token: &str) -> Result<()> {
    if token.len() > MAX_TOKEN_BYTES {
        bail!("Authorization token is too long");
    }
    crate::quests::authorization(token)?;
    Ok(())
}

#[cfg(windows)]
fn crypt(bytes: &[u8], encrypt: bool) -> Result<Zeroizing<Vec<u8>>> {
    crypt_with_entropy(
        bytes,
        encrypt,
        Some(b"DiscordQuestCompleter/remember-login/v1"),
    )
}

#[cfg(windows)]
pub(crate) fn unprotect_discord_key(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    crypt_with_entropy(bytes, false, None)
}

#[cfg(all(test, windows))]
pub(crate) fn protect_test_discord_key(bytes: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    crypt_with_entropy(bytes, true, None)
}

#[cfg(windows)]
fn crypt_with_entropy(
    bytes: &[u8],
    encrypt: bool,
    extra: Option<&[u8]>,
) -> Result<Zeroizing<Vec<u8>>> {
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };
    use zeroize::Zeroize;
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len().try_into()?,
        pbData: bytes.as_ptr().cast_mut(),
    };
    let entropy = extra.map(|bytes| CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    });
    let entropy_ptr = entropy
        .as_ref()
        .map_or(std::ptr::null(), |blob| blob as *const _);
    struct Buffer(CRYPT_INTEGER_BLOB);
    impl Drop for Buffer {
        fn drop(&mut self) {
            if !self.0.pbData.is_null() {
                unsafe {
                    std::slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
                    LocalFree(self.0.pbData.cast());
                }
            }
        }
    }
    let mut raw = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let success = unsafe {
        if encrypt {
            CryptProtectData(
                &input,
                std::ptr::null(),
                entropy_ptr,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut raw,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                entropy_ptr,
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut raw,
            )
        }
    };
    if success == 0 {
        return Err(std::io::Error::last_os_error()).context("Windows DPAPI operation failed");
    }
    let output = Buffer(raw);
    if output.0.pbData.is_null() || output.0.cbData == 0 || output.0.cbData as u64 > MAX_FILE_BYTES
    {
        bail!("Windows DPAPI returned invalid credential data");
    }
    Ok(Zeroizing::new(
        unsafe { std::slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) }.to_vec(),
    ))
}

#[cfg(not(windows))]
fn crypt(_: &[u8], _: bool) -> Result<Zeroizing<Vec<u8>>> {
    bail!("Remember me requires Windows DPAPI")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    const TOKEN: &str = "test-only-token.ABCdef0123456789.never-a-real-discord-credential";

    #[test]
    fn encrypted_login_survives_store_restart_and_replaces_previous_login() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth").join("token.dpapi");
        CredentialStore::at_path(path.clone()).save(TOKEN).unwrap();
        let data = fs::read(&path).unwrap();
        assert!(data.starts_with(MAGIC));
        assert!(
            !data
                .windows(TOKEN.len())
                .any(|window| window == TOKEN.as_bytes())
        );
        let reopened = CredentialStore::at_path(path.clone());
        assert_eq!(reopened.load().unwrap().unwrap().as_str(), TOKEN);
        reopened.save("replacement-test-token").unwrap();
        assert_eq!(
            reopened.load().unwrap().unwrap().as_str(),
            "replacement-test-token"
        );
        reopened.remove().unwrap();
        reopened.remove().unwrap();
        assert!(reopened.load().unwrap().is_none());
    }

    #[test]
    fn tampered_or_plaintext_credentials_fail_closed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token.dpapi");
        let store = CredentialStore::at_path(path.clone());
        store.save(TOKEN).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        *bytes.last_mut().unwrap() ^= 0x80;
        fs::write(&path, &bytes).unwrap();
        assert!(store.load().is_err());
        fs::write(&path, TOKEN).unwrap();
        assert!(store.load().is_err());
        fs::write(&path, vec![0; MAX_FILE_BYTES as usize + 1]).unwrap();
        assert!(store.load().is_err());
    }

    #[test]
    fn invalid_tokens_do_not_overwrite_a_good_login_and_storage_errors_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("token.dpapi");
        let store = CredentialStore::at_path(path);
        store.save(TOKEN).unwrap();
        for token in ["", "bad\r\nheader"] {
            assert!(store.save(token).is_err());
        }
        assert_eq!(store.load().unwrap().unwrap().as_str(), TOKEN);
        let blocked = CredentialStore::at_path(dir.path().to_owned());
        assert!(blocked.save(TOKEN).is_err());
        assert!(blocked.remove().is_err());
    }
}
