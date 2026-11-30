//! API keys the person saved from the desktop Settings (docs/specs/settings-ui.md 3, ADR-011
//! amendment 1). The value lives in the operating system's credential store or, only with the
//! person's consent where none is usable, in an owner-only file under the synt home. A synt.json
//! refers to it as `{secret:NAME}`; each stored value is bound to a provider id, base URL and
//! protocol. No error, warning or `Debug` output of this crate carries a value.
//!
//! The operating system store is only contacted when the index says a value lives there (or when
//! one is saved), so a synt home without saved keys never touches it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use keyring_core::CredentialStore;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use synthesis_platform::write_private_atomic;
use zeroize::{Zeroize, Zeroizing};

/// Shortest value that is saved: a shorter one cannot be masked in a session's output.
pub const MIN_SECRET: usize = 8;
/// Biggest stored payload (and so the biggest key file), as `{file:}` credentials.
pub const MAX_PAYLOAD: usize = 4096;
/// Service name of every entry in the OS store: what Keychain Access / Credential Manager show.
const SERVICE: &str = "Synthesis";
const INDEX: &str = "secrets.json";
const FILE_DIR: &str = "secrets";

/// A secret value. `Debug` and `Display` print `***`; the memory is zeroed on drop (copies made by
/// serde, the UI toolkit and the OS libraries are not).
#[derive(Clone, Default, PartialEq, Eq)]
pub struct SecretText(Zeroizing<String>);

impl SecretText {
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
    /// The value as it is stored: surrounding whitespace removed; empty, oversized and values with
    /// a control character (they would split an HTTP header) are refused.
    pub fn checked(&self) -> Result<Self, String> {
        let v = self.0.trim();
        if v.is_empty() {
            return Err("API key: it is empty".into());
        }
        if v.chars().any(char::is_control) {
            return Err("API key: it has a line break or another control character".into());
        }
        if v.len() > MAX_PAYLOAD {
            return Err("API key: it is longer than 4096 bytes".into());
        }
        Ok(Self::new(v))
    }
}

impl std::fmt::Debug for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

impl std::fmt::Display for SecretText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// Writes the REAL value: only for the stored payload and the owner-channel protocol frames.
impl Serialize for SecretText {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SecretText {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Self::new)
    }
}

/// What a saved key may be used for. All three must match what the provider will use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// `provider`, `mcp` or `browser`.
    pub kind: String,
    pub id: String,
    /// For an MCP server: a digest of its command or URL and plain settings. For a browser
    /// login: the origins it may be typed into and the kind of field.
    pub base_url: String,
    /// `anthropic`, `openai`, `mcp` or `browser`.
    pub protocol: String,
}

impl Binding {
    pub fn provider(id: &str, base_url: &str, protocol: &str) -> Self {
        Self {
            kind: "provider".into(),
            id: id.into(),
            base_url: base_url.into(),
            protocol: protocol.into(),
        }
    }

    /// A browser login: its name, the normalised origins it may be typed into (any order) and
    /// the field it may be typed into (empty: any).
    pub fn browser(name: &str, origins: &[String], field: &str) -> Self {
        let mut origins = origins.to_vec();
        origins.sort();
        origins.dedup();
        Self {
            kind: "browser".into(),
            id: name.into(),
            base_url: format!("{} {field}", origins.join(",")),
            protocol: "browser".into(),
        }
    }

    /// An MCP server by name and the digest of what it runs or calls.
    pub fn mcp(server: &str, definition: &str) -> Self {
        Self {
            kind: "mcp".into(),
            id: server.into(),
            base_url: definition.into(),
            protocol: "mcp".into(),
        }
    }
}

/// An environment value (`header: false`) or header of an MCP server:
/// `mcp/<server>/env/<VAR>`, `mcp/<server>/header/<Header-Name>`.
pub fn mcp_name(server: &str, header: bool, key: &str) -> String {
    let kind = if header { "header" } else { "env" };
    format!("mcp/{server}/{kind}/{key}")
}

/// The key of a provider: `provider/<id>/apiKey`.
pub fn api_key_name(id: &str) -> String {
    format!("provider/{id}/apiKey")
}

/// A header value of a provider: `provider/<id>/header/<Header-Name>`.
pub fn header_name(id: &str, header: &str) -> String {
    format!("provider/{id}/header/{header}")
}

/// The saved value of a browser login: `browser/<name>`.
pub fn browser_name(name: &str) -> String {
    format!("browser/{name}")
}

/// The reference a synt.json holds.
pub fn reference(name: &str) -> String {
    format!("{{secret:{name}}}")
}

/// `provider/...`, `mcp/...` or `browser/...`, at most 128 of `A-Za-z0-9 . _ - /`.
pub fn valid_name(name: &str) -> bool {
    name.len() <= 128
        && ["provider/", "mcp/", "browser/"]
            .iter()
            .any(|p| name.starts_with(p))
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/".contains(&b))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
    Os,
    File,
}

impl Backend {
    /// What a person reads.
    pub fn label(self) -> &'static str {
        match self {
            Backend::Os if cfg!(target_os = "macos") => "macOS Keychain",
            Backend::Os if cfg!(windows) => "Windows Credential Manager",
            Backend::Os => "Secret Service",
            Backend::File => "unencrypted file",
        }
    }
}

/// A row of the index: what can be shown without reading the value.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub backend: Backend,
    /// The last four characters of a value of 16 or more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last4: Option<String>,
    pub saved_at: String,
    /// A copy for display and for the save check; the stored payload's binding decides at use.
    pub bind: Binding,
}

#[derive(Default, Serialize, Deserialize)]
struct Index {
    #[serde(rename = "$schema")]
    schema: String,
    entries: BTreeMap<String, Entry>,
}

#[derive(Serialize, Deserialize)]
struct Payload {
    v: u8,
    secret: SecretText,
    bind: Binding,
    saved_at: String,
}

/// Why a saved key gave no value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// Saved for another provider, address or protocol.
    Binding,
    /// Missing, locked, refused or damaged; the reason carries no value.
    Unreadable(String),
}

impl std::fmt::Display for ReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReadError::Binding => {
                f.write_str("the saved key belongs to another address; enter it again in Settings")
            }
            ReadError::Unreadable(why) => write!(
                f,
                "the saved key cannot be read ({why}); open Settings > Providers"
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetError {
    /// The OS store cannot take the key; saving it in a file needs the person's consent.
    NoSecureStore(String),
    Failed(String),
}

impl std::fmt::Display for SetError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SetError::NoSecureStore(why) => {
                write!(f, "no secure storage is available on this computer ({why})")
            }
            SetError::Failed(why) => f.write_str(why),
        }
    }
}

#[derive(Clone)]
enum Os {
    Platform,
    Given(Result<Arc<CredentialStore>, String>),
}

/// The saved keys of one synt home. Every call blocks (and the OS may show a prompt).
#[derive(Clone)]
pub struct Secrets {
    home: PathBuf,
    os: Os,
}

impl std::fmt::Debug for Secrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secrets({:?})", self.home)
    }
}

impl Secrets {
    /// With this computer's credential store.
    pub fn open(home: &Path) -> Self {
        Self {
            home: home.into(),
            os: Os::Platform,
        }
    }

    /// With a given store, or the reason there is none (tests use `keyring_core::mock`).
    pub fn with_store(home: &Path, os: Result<Arc<CredentialStore>, String>) -> Self {
        Self {
            home: home.into(),
            os: Os::Given(os),
        }
    }

    /// The same store choice for another synt home.
    pub fn at(&self, home: &Path) -> Self {
        Self {
            home: home.into(),
            os: self.os.clone(),
        }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    fn store(&self) -> Result<Arc<CredentialStore>, String> {
        match &self.os {
            Os::Platform => platform_store(),
            Os::Given(s) => s.clone(),
        }
    }

    /// Whether the OS store can be opened, and why not. Reads and writes nothing.
    pub fn probe(&self) -> Result<(), String> {
        self.store().map(drop)
    }

    /// The OS entry of `name`: account `<8 hex of the synt home>/<name>`, so two homes never share one.
    fn os_entry(&self, name: &str) -> Result<keyring_core::Entry, String> {
        let home = std::fs::canonicalize(&self.home).unwrap_or_else(|_| self.home.clone());
        let account = format!("{}/{name}", &hex(home.as_os_str().as_encoded_bytes())[..8]);
        // Windows defaults to a roaming (Enterprise) credential: a key stays on this computer
        let local = std::collections::HashMap::from([("persistence", "Local")]);
        let modifiers = (cfg!(windows) && matches!(self.os, Os::Platform)).then_some(&local);
        self.store()?
            .build(SERVICE, &account, modifiers)
            .map_err(|e| why(&e))
    }

    /// The fallback file of `name`.
    pub fn file_of(&self, name: &str) -> PathBuf {
        self.home
            .join(FILE_DIR)
            .join(format!("{}.json", &hex(name.as_bytes())[..16]))
    }

    fn index(&self) -> Result<Index, String> {
        match std::fs::read(self.home.join(INDEX)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Index::default()),
            Err(e) => Err(format!("{INDEX} cannot be read: {}", e.kind())),
            Ok(b) => serde_json::from_slice(&b).map_err(|_| format!("{INDEX} is damaged")),
        }
    }

    fn write_index(&self, mut i: Index) -> Result<(), String> {
        i.schema = "secrets/v1".into();
        let text = serde_json::to_string_pretty(&i).map_err(|_| format!("{INDEX}: not written"))?;
        write_private_atomic(&self.home.join(INDEX), (text + "\n").as_bytes())
            .map_err(|e| format!("{INDEX} cannot be written: {}", e.kind()))
    }

    /// One writer at a time (the app and an engine can share a home).
    fn lock(&self) -> Result<std::fs::File, String> {
        let no = |e: std::io::Error| format!("the saved keys cannot be locked: {}", e.kind());
        std::fs::create_dir_all(&self.home).map_err(no)?;
        let f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.home.join(".secrets.lock"))
            .map_err(no)?;
        f.lock().map_err(no)?;
        Ok(f)
    }

    /// The index rows, by name. Reads no value.
    pub fn entries(&self) -> Result<BTreeMap<String, Entry>, String> {
        Ok(self.index()?.entries)
    }

    pub fn entry(&self, name: &str) -> Option<Entry> {
        self.index().ok()?.entries.remove(name)
    }

    /// Saves (or replaces) `name`. `allow_file`: the person agreed to an unencrypted file if the OS
    /// store cannot take the key; it is never used while the OS store works.
    pub fn set(
        &self,
        name: &str,
        value: &SecretText,
        bind: &Binding,
        allow_file: bool,
    ) -> Result<Backend, SetError> {
        let failed = SetError::Failed;
        if !valid_name(name) {
            return Err(failed("not a saved key name".into()));
        }
        let value = value.checked().map_err(failed)?;
        if value.expose().len() < MIN_SECRET {
            return Err(failed(format!(
                "the value is shorter than {MIN_SECRET} characters, so it could not be masked in a session; it was not saved"
            )));
        }
        let chars: Vec<char> = value.expose().chars().collect();
        let last4 =
            (chars.len() >= 16).then(|| chars[chars.len() - 4..].iter().collect::<String>());
        let saved_at = now();
        let payload = Payload {
            v: 1,
            secret: value,
            bind: bind.clone(),
            saved_at: saved_at.clone(),
        };
        let bytes = Zeroizing::new(
            serde_json::to_vec(&payload).map_err(|_| failed("the key was not saved".into()))?,
        );
        if bytes.len() > MAX_PAYLOAD {
            return Err(failed("API key: it is too long to save".into()));
        }
        let _lock = self.lock().map_err(failed)?;
        // a damaged index is not overwritten: it names entries that would be lost
        let mut index = self.index().map_err(failed)?;
        let old = index.entries.get(name).map(|e| e.backend);
        let os = self
            .os_entry(name)
            .and_then(|e| e.set_secret(&bytes).map_err(|e| why(&e)));
        let backend = match os {
            Ok(()) => Backend::Os,
            Err(reason) if !allow_file => return Err(SetError::NoSecureStore(reason)),
            Err(_) => {
                self.write_file(name, &bytes).map_err(failed)?;
                Backend::File
            }
        };
        index.entries.insert(
            name.into(),
            Entry {
                backend,
                last4,
                saved_at,
                bind: bind.clone(),
            },
        );
        self.write_index(index).map_err(failed)?;
        // the copy in the other place is stale now (best effort: the index no longer points at it)
        match (old, backend) {
            (Some(Backend::File), Backend::Os) => {
                let _ = std::fs::remove_file(self.file_of(name));
            }
            (Some(Backend::Os), Backend::File) => {
                if let Ok(e) = self.os_entry(name) {
                    let _ = e.delete_credential();
                }
            }
            _ => {}
        }
        Ok(backend)
    }

    fn write_file(&self, name: &str, bytes: &[u8]) -> Result<(), String> {
        let no = |e: std::io::Error| format!("the key file cannot be written: {}", e.kind());
        let dir = self.home.join(FILE_DIR);
        if std::fs::symlink_metadata(&dir).is_ok_and(|m| !m.is_dir()) {
            return Err("the secrets folder is not a folder".into());
        }
        std::fs::create_dir_all(&dir).map_err(no)?;
        // Windows: the ACL inherited from the profile folder
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).map_err(no)?;
        }
        write_private_atomic(&self.file_of(name), bytes).map_err(no)
    }

    fn payload(&self, name: &str) -> Result<(Payload, Backend), String> {
        let backend = self.index()?.entries.get(name).map(|e| e.backend);
        let backend = backend.ok_or("no key is saved under this name")?;
        let bytes = Zeroizing::new(match backend {
            Backend::Os => self.os_entry(name)?.get_secret().map_err(|e| why(&e))?,
            Backend::File => read_capped(&self.file_of(name))?,
        });
        // the parser's message could quote the content: say nothing of it
        match serde_json::from_slice::<Payload>(&bytes) {
            Ok(p) if p.v == 1 => Ok((p, backend)),
            _ => Err("the saved entry is damaged".into()),
        }
    }

    /// The value, only if it was saved for exactly `expected`.
    pub fn read(&self, name: &str, expected: &Binding) -> Result<(SecretText, Backend), ReadError> {
        let (p, backend) = self.payload(name).map_err(ReadError::Unreadable)?;
        if p.bind != *expected {
            return Err(ReadError::Binding);
        }
        Ok((p.secret, backend))
    }

    /// The stored value whatever its binding: for the person to look at (the desktop's own Settings,
    /// in process) and for the redactor. Never for a request: that is [`Secrets::read`].
    pub fn reveal(&self, name: &str) -> Result<SecretText, String> {
        if !valid_name(name) {
            return Err("not a saved key name".into());
        }
        self.payload(name).map(|(p, _)| p.secret)
    }

    /// Changes whenever a key is saved or deleted (the index is rewritten): lets a running session
    /// notice a new key without reading anything.
    pub fn changed_stamp(&self) -> Option<(std::time::SystemTime, u64)> {
        let m = std::fs::metadata(self.home.join(INDEX)).ok()?;
        Some((m.modified().ok()?, m.len()))
    }

    /// Removes the value and its index row; `Ok(false)`: there was none.
    pub fn delete(&self, name: &str) -> Result<bool, String> {
        let _lock = self.lock()?;
        let mut index = self.index()?;
        let Some(e) = index.entries.remove(name) else {
            return Ok(false);
        };
        match e.backend {
            Backend::Os => match self.os_entry(name)?.delete_credential() {
                Ok(()) | Err(keyring_core::Error::NoEntry) => {}
                Err(e) => return Err(why(&e)),
            },
            Backend::File => match std::fs::remove_file(self.file_of(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(format!("the key file cannot be removed: {}", e.kind())),
            },
        }
        self.write_index(index)?;
        Ok(true)
    }
}

fn read_capped(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    if std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_file()) {
        return Err("the key file is not a regular file".into());
    }
    let mut bytes = vec![];
    let no = |e: std::io::Error| format!("the key file cannot be read: {}", e.kind());
    let file = std::fs::File::open(path).map_err(no)?;
    // judged on the opened file; Windows relies on the profile folder's ACL
    #[cfg(unix)]
    if std::os::unix::fs::PermissionsExt::mode(&file.metadata().map_err(no)?.permissions()) & 0o077
        != 0
    {
        return Err(
            "the key file can be read by others: chmod 600 it, or save the key again".into(),
        );
    }
    file.take(MAX_PAYLOAD as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(no)?;
    if bytes.len() > MAX_PAYLOAD {
        bytes.zeroize();
        return Err("the key file is too large".into());
    }
    Ok(bytes)
}

/// A store error in words. `BadEncoding` and `BadDataFormat` carry the stored bytes: never format them.
fn why(e: &keyring_core::Error) -> String {
    use keyring_core::Error as E;
    match e {
        E::NoEntry => "the credential store has no such entry".into(),
        E::NoStorageAccess(p) => format!("the credential store is locked or refused access: {p}"),
        E::PlatformFailure(p) => format!("the credential store failed: {p}"),
        E::TooLong(..) => "too long for the credential store".into(),
        _ => "credential store error".into(),
    }
}

fn platform_store() -> Result<Arc<CredentialStore>, String> {
    #[cfg(target_os = "macos")]
    return apple_native_keyring_store::keychain::Store::new()
        .map(|s| s as Arc<CredentialStore>)
        .map_err(|e| why(&e));
    #[cfg(windows)]
    return windows_native_keyring_store::Store::new()
        .map(|s| s as Arc<CredentialStore>)
        .map_err(|e| why(&e));
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    return zbus_secret_service_keyring_store::Store::new()
        .map(|s| s as Arc<CredentialStore>)
        .map_err(|e| why(&e));
    #[allow(unreachable_code)]
    Err("this platform has no supported credential store".into())
}

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn now() -> String {
    let fmt = time::macros::format_description!("[year]-[month]-[day]T[hour]:[minute]:[second]Z");
    time::OffsetDateTime::now_utc()
        .format(&fmt)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "fake-key-0123456789abcdWXYZ";

    fn bind() -> Binding {
        Binding::provider("acme", "https://llm.example.com/v1", "openai")
    }

    fn mock(home: &Path) -> Secrets {
        Secrets::with_store(home, Ok(keyring_core::mock::Store::new().unwrap()))
    }

    fn none(home: &Path) -> Secrets {
        Secrets::with_store(home, Err("no session bus".into()))
    }

    fn index_text(home: &Path) -> String {
        std::fs::read_to_string(home.join(INDEX)).unwrap()
    }

    #[test]
    fn the_os_store_holds_the_value_and_the_index_holds_none() {
        let d = tempfile::tempdir().unwrap();
        let s = mock(d.path());
        let name = api_key_name("acme");
        assert_eq!(
            s.set(
                &name,
                &SecretText::new(format!("  {KEY}\n")),
                &bind(),
                false
            ),
            Ok(Backend::Os)
        );
        assert_eq!(s.read(&name, &bind()).unwrap().0.expose(), KEY);
        assert_eq!(s.reveal(&name).unwrap().expose(), KEY);
        let text = index_text(d.path());
        assert!(!text.contains(KEY) && text.contains("\"WXYZ\""), "{text}");
        assert!(!d.path().join(FILE_DIR).exists());
        assert_eq!(s.delete(&name), Ok(true));
        assert_eq!(s.delete(&name), Ok(false));
        assert!(matches!(
            s.read(&name, &bind()),
            Err(ReadError::Unreadable(_))
        ));
        assert!(s.entries().unwrap().is_empty());
    }

    #[test]
    fn every_part_of_the_binding_must_match() {
        let d = tempfile::tempdir().unwrap();
        let s = mock(d.path());
        let name = api_key_name("acme");
        s.set(&name, &SecretText::new(KEY), &bind(), false).unwrap();
        for other in [
            Binding::provider("evil", "https://llm.example.com/v1", "openai"),
            Binding::provider("acme", "https://evil.example/v1", "openai"),
            Binding::provider("acme", "https://llm.example.com/v1/", "openai"),
            Binding::provider("acme", "https://llm.example.com/v1", "anthropic"),
        ] {
            assert_eq!(s.read(&name, &other), Err(ReadError::Binding), "{other:?}");
        }
        // the payload decides, not the index copy someone edited
        let edited = index_text(d.path()).replace("llm.example.com", "evil.example");
        std::fs::write(d.path().join(INDEX), edited).unwrap();
        let evil = Binding::provider("acme", "https://evil.example/v1", "openai");
        assert_eq!(s.read(&name, &evil), Err(ReadError::Binding));
    }

    #[test]
    fn without_a_secure_store_the_file_needs_consent_and_is_private() {
        let d = tempfile::tempdir().unwrap();
        let s = none(d.path());
        let name = api_key_name("acme");
        let e = s
            .set(&name, &SecretText::new(KEY), &bind(), false)
            .unwrap_err();
        assert!(matches!(e, SetError::NoSecureStore(_)), "{e}");
        assert!(!d.path().join(INDEX).exists() && !d.path().join(FILE_DIR).exists());
        assert_eq!(
            s.set(&name, &SecretText::new(KEY), &bind(), true),
            Ok(Backend::File)
        );
        assert_eq!(s.read(&name, &bind()).unwrap().1, Backend::File);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&d.path().join(FILE_DIR)), 0o700);
            assert_eq!(mode(&s.file_of(&name)), 0o600);
            assert_eq!(mode(&d.path().join(INDEX)), 0o600);
        }
        // a file others can read is not used
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |m| std::fs::set_permissions(s.file_of(&name), PermissionsExt::from_mode(m));
            mode(0o644).unwrap();
            let e = s.read(&name, &bind()).unwrap_err().to_string();
            assert!(e.contains("read by others") && !e.contains(KEY), "{e}");
            mode(0o600).unwrap();
        }
        // once a store works, saving again moves the key there and removes the file
        let os = mock(d.path());
        assert_eq!(
            os.set(&name, &SecretText::new(KEY), &bind(), true),
            Ok(Backend::Os)
        );
        assert!(!os.file_of(&name).exists());
    }

    #[test]
    fn bad_values_names_and_files_are_refused_without_echoing_anything() {
        let d = tempfile::tempdir().unwrap();
        let s = none(d.path());
        let name = api_key_name("acme");
        for bad in ["", "   ", "a\nb", "a\u{1b}b", &"k".repeat(MAX_PAYLOAD + 1)] {
            let e = s
                .set(&name, &SecretText::new(bad), &bind(), true)
                .unwrap_err()
                .to_string();
            assert!(bad.trim().is_empty() || !e.contains(bad), "{e}");
        }
        for bad in ["acme", "provider/a b", "provider/../x y"] {
            assert!(!valid_name(bad), "{bad}");
        }
        s.set(&name, &SecretText::new(KEY), &bind(), true).unwrap();
        std::fs::write(s.file_of(&name), format!("{{\"secret\":\"{KEY}\"")).unwrap();
        let e = s.read(&name, &bind()).unwrap_err().to_string();
        assert!(e.contains("damaged") && !e.contains(KEY), "{e}");
        // a damaged index is kept, not rewritten
        std::fs::write(d.path().join(INDEX), "{").unwrap();
        assert!(s.set(&name, &SecretText::new(KEY), &bind(), true).is_err());
        assert_eq!(index_text(d.path()), "{");
    }

    #[test]
    fn a_value_never_shows_in_debug_output() {
        let v = SecretText::new(KEY);
        assert_eq!(format!("{v:?} {v}"), "*** ***");
        let short = tempfile::tempdir().unwrap();
        let s = mock(short.path());
        let name = api_key_name("acme");
        s.set(&name, &SecretText::new("short-key"), &bind(), false)
            .unwrap();
        assert_eq!(s.entry(&name).unwrap().last4, None);
    }
}
