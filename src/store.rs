//! What Drive keeps on this computer. Secrets (the session's refresh token and the drive and Mail keys) go in the
//! desktop's keyring through the Secret Service (GNOME Keyring, KWallet), opened when you sign in to the desktop, so
//! the sync folder can run without asking. Settings go in ~/.config/vaultspec-drive, the sync's last-synced view in
//! ~/.local/share/vaultspec-drive.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const SERVICE: &str = "me.vaultspec.Drive";

fn entry(key: &str) -> Option<keyring::Entry> {
    keyring::Entry::new(SERVICE, key).ok()
}

fn read(key: &str) -> Option<String> {
    entry(key)?.get_password().ok()
}

fn write(key: &str, value: &str) -> Result<(), String> {
    entry(key)
        .ok_or("The keyring isn't available.")?
        .set_password(value)
        .map_err(|_| "Drive couldn't save to your keyring. Check that GNOME Keyring or KWallet is running and unlocked.".to_string())
}

fn delete(key: &str) {
    if let Some(e) = entry(key) {
        let _ = e.delete_credential();
    }
}

/// Who is signed in.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredAccount {
    pub id: String,
    pub username: Option<String>,
    /// Active addresses, the main one first.
    pub addresses: Vec<String>,
}

impl StoredAccount {
    pub fn name(&self) -> String {
        self.username.clone().or_else(|| self.addresses.first().cloned()).unwrap_or_default()
    }
}

pub fn account() -> Option<StoredAccount> {
    read("account").and_then(|s| serde_json::from_str(&s).ok())
}

pub fn set_account(a: &StoredAccount) -> Result<(), String> {
    write("account", &serde_json::to_string(a).map_err(|e| e.to_string())?)
}

pub fn refresh_token() -> Option<String> {
    read("refresh")
}

pub fn set_refresh_token(token: &str) -> Result<(), String> {
    write("refresh", token)
}

/// The drive key then the Mail key, 64 bytes.
pub fn keys() -> Option<Zeroizing<Vec<u8>>> {
    use base64::Engine;
    let text = Zeroizing::new(read("keys")?);
    let bytes = Zeroizing::new(base64::engine::general_purpose::STANDARD.decode(text.as_bytes()).ok()?);
    (bytes.len() == 64).then_some(bytes)
}

pub fn set_keys(keys: &[u8]) -> Result<(), String> {
    use base64::Engine;
    write("keys", &Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(keys)))
}

pub fn signed_in() -> bool {
    account().is_some() && refresh_token().is_some() && keys().is_some()
}

/// Signing out: everything Drive stored, the sync's view included (the folder's files stay).
pub fn erase_all() {
    for k in ["refresh", "account", "keys"] {
        delete(k);
    }
    let _ = std::fs::remove_file(sync_state());
    let _ = std::fs::remove_dir_all(open_folder());
}

// ── Folders

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home().join(fallback))
}

pub fn config_dir() -> PathBuf {
    xdg("XDG_CONFIG_HOME", ".config").join("vaultspec-drive")
}

pub fn data_dir() -> PathBuf {
    xdg("XDG_DATA_HOME", ".local/share").join("vaultspec-drive")
}

/// Decrypted copies of files opened from the window, cleared when Drive starts and when it signs out.
pub fn open_folder() -> PathBuf {
    xdg("XDG_CACHE_HOME", ".cache").join("vaultspec-drive").join("open")
}

pub fn sync_state() -> PathBuf {
    data_dir().join("sync.db")
}

pub fn default_sync_folder() -> PathBuf {
    home().join("VaultSpec Drive")
}

// ── Settings

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Keep a folder on this computer the same as My files.
    pub sync: bool,
    pub folder: PathBuf,
    /// Start in the background when you sign in to the desktop (only while sync is on).
    pub at_login: bool,
    /// The tray icon (where the panel shows them).
    pub tray: bool,
    /// The sync folder was offered after signing in.
    pub offered: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { sync: false, folder: default_sync_folder(), at_login: true, tray: true, offered: false }
    }
}

pub fn prefs() -> Prefs {
    std::fs::read_to_string(config_dir().join("prefs.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_prefs(p: &Prefs) {
    let dir = config_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(text) = serde_json::to_string_pretty(p) {
        let _ = std::fs::write(dir.join("prefs.json"), text);
    }
    autostart(p.sync && p.at_login);
}

/// The desktop's autostart entry: Drive starts in the background (tray and sync, no window) at login.
fn autostart(on: bool) {
    let file = xdg("XDG_CONFIG_HOME", ".config").join("autostart").join("me.vaultspec.Drive.desktop");
    if on {
        let _ = std::fs::create_dir_all(file.parent().unwrap_or(&file));
        let _ = std::fs::write(
            &file,
            "[Desktop Entry]\nType=Application\nName=VaultSpec Drive\nComment=Keeps your VaultSpec Drive folder in sync\nExec=vaultspec-drive --background\nIcon=me.vaultspec.Drive\nX-GNOME-Autostart-enabled=true\nNoDisplay=true\n",
        );
    } else {
        let _ = std::fs::remove_file(file);
    }
}
