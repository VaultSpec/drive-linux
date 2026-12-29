//! A signed-in drive: the session (renewed as it expires), the keys, and the Drive core's client. Everything after
//! sign-in (keys down the folder tree, names, uploads, downloads, links, the sync folder) is the Drive core, the same
//! Rust as Drive for Android, iPhone and Mac. The server only ever sees ciphertext.

use std::sync::{Arc, Mutex};

use drive_ffi::{DriveClient, DriveError, Entry, Tokens};
use rand::RngCore;
use zeroize::Zeroizing;

use crate::cloud::{Cloud, CloudError, SignedIn};
use crate::store::{self, StoredAccount};

pub const DRIVE_API: &str = "https://drive.vaultspec.me/drive-api";
pub const MAIL_API: &str = "https://mail.vaultspec.me/mail-api";
pub const WEB: &str = "https://drive.vaultspec.me";

/// The session's tokens. The window and the sync thread share it; renewing happens once at a time, and a caller that
/// waited while another renewed takes the fresh token instead of spending the refresh token again (each works once).
pub struct Session {
    cloud: Cloud,
    access: Mutex<String>,
    renewing: Mutex<()>,
}

impl Session {
    fn new(cloud: Cloud, access: String) -> Arc<Self> {
        Arc::new(Session { cloud, access: Mutex::new(access), renewing: Mutex::new(()) })
    }

    fn access(&self) -> String {
        self.access.lock().map(|a| a.clone()).unwrap_or_default()
    }

    fn renew_now(&self) -> Result<String, CloudError> {
        let used = self.access();
        let _one = self.renewing.lock().map_err(|_| CloudError::Broken("lock".into()))?;
        let now = self.access();
        if now != used && !now.is_empty() {
            return Ok(now);
        }
        let refresh = store::refresh_token().ok_or(CloudError::Server { status: 401, code: "signed_out".into(), message: "Sign in again.".into() })?;
        let fresh = self.cloud.refresh(&refresh)?;
        let _ = store::set_refresh_token(&fresh.refresh_token);
        if let Ok(mut a) = self.access.lock() {
            *a = fresh.access_token.clone();
        }
        Ok(fresh.access_token)
    }
}

impl Tokens for Session {
    fn access_token(&self) -> String {
        self.access()
    }

    fn renew(&self) -> Result<String, DriveError> {
        self.renew_now().map_err(|e| match e {
            CloudError::Offline => DriveError::Offline { reason: "Can't reach VaultSpec.".into() },
            _ => DriveError::SignedOut,
        })
    }
}

impl drive_core::api::Session for Session {
    fn access_token(&self) -> String {
        self.access()
    }

    fn renew(&self) -> Result<String, drive_core::Error> {
        self.renew_now().map_err(|e| match e {
            CloudError::Offline => drive_core::Error::Network("Can't reach VaultSpec.".into()),
            _ => drive_core::Error::Http { status: 401, code: "signed_out".into(), message: "Sign in again.".into() },
        })
    }
}

/// The open drive.
pub struct Drive {
    pub client: Arc<DriveClient>,
    pub account: StoredAccount,
    pub root: Entry,
    pub session: Arc<Session>,
    keys: Zeroizing<Vec<u8>>,
}

#[derive(Debug)]
pub enum OpenError {
    SignedOut,
    Problem(String),
}

impl std::fmt::Display for OpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpenError::SignedOut => f.write_str("You were signed out. Sign in again."),
            OpenError::Problem(p) => f.write_str(p),
        }
    }
}

impl From<CloudError> for OpenError {
    fn from(e: CloudError) -> Self {
        match e {
            CloudError::Server { status: 401, .. } => OpenError::SignedOut,
            other => OpenError::Problem(other.to_string()),
        }
    }
}

impl From<DriveError> for OpenError {
    fn from(e: DriveError) -> Self {
        match e {
            DriveError::SignedOut => OpenError::SignedOut,
            other => OpenError::Problem(describe(&other)),
        }
    }
}

/// Words for people: what went wrong, without codes.
pub fn describe(e: &DriveError) -> String {
    match e {
        DriveError::Server { text, .. } => text.clone(),
        DriveError::Offline { .. } => "Can't reach VaultSpec. Check your connection.".into(),
        DriveError::SignedOut => "You were signed out. Sign in again.".into(),
        DriveError::Cancelled => "Stopped.".into(),
        DriveError::Failed { reason } => reason.clone(),
    }
}

fn stored(a: &crate::cloud::Account) -> StoredAccount {
    StoredAccount { id: a.id.clone(), username: a.username.clone(), addresses: a.active_addresses() }
}

impl Drive {
    fn open(account: StoredAccount, keys: Zeroizing<Vec<u8>>, session: Arc<Session>) -> Result<Drive, OpenError> {
        let client = DriveClient::new(
            DRIVE_API.into(),
            MAIL_API.into(),
            WEB.into(),
            account.id.clone(),
            account.addresses.clone(),
            keys[..32].to_vec(),
            keys[32..].to_vec(),
            session.clone(),
        )?;
        let root = client.start()?;
        let c = client.clone();
        // Keys left waiting after someone was removed from a share get finished in the background
        std::thread::spawn(move || {
            let _ = c.finish_removals();
        });
        Ok(Drive { client, account, root, session, keys })
    }

    /// After signing in: opens the account's drive and Mail keys (made here the first time), then the drive.
    pub fn start(cloud: &Cloud, mut signed_in: SignedIn) -> Result<Drive, OpenError> {
        let mut key = |product: &str| -> Result<Zeroizing<Vec<u8>>, OpenError> {
            if let Some(k) = signed_in.product_key(product)? {
                return Ok(Zeroizing::new(k.to_vec()));
            }
            let mut fresh = Zeroizing::new(vec![0u8; 32]);
            rand::rngs::OsRng.fill_bytes(&mut fresh);
            cloud.set_product_key(&signed_in, product, &fresh)?;
            signed_in.account = cloud.account(&signed_in.session.access_token)?;
            Ok(fresh)
        };
        let drive_key = key("drive")?;
        let mail_key = key("mail")?;
        let mut keys = Zeroizing::new(Vec::with_capacity(64));
        keys.extend_from_slice(&drive_key);
        keys.extend_from_slice(&mail_key);
        let account = stored(&signed_in.account);
        store::set_refresh_token(&signed_in.session.refresh_token).map_err(OpenError::Problem)?;
        store::set_account(&account).map_err(OpenError::Problem)?;
        store::set_keys(&keys).map_err(OpenError::Problem)?;
        Drive::open(account, keys, Session::new(cloud.clone(), signed_in.session.access_token.clone()))
    }

    /// Opening again: the stored keys and a fresh session from the stored refresh token.
    pub fn resume(cloud: &Cloud) -> Result<Drive, OpenError> {
        let (Some(known), Some(keys)) = (store::account(), store::keys()) else { return Err(OpenError::SignedOut) };
        let session = Session::new(cloud.clone(), String::new());
        let access = session.renew_now()?;
        let account = cloud.account(&access).map(|a| stored(&a)).unwrap_or(known);
        let _ = store::set_account(&account);
        Drive::open(account, keys, session)
    }

    /// A second drive on the same session for the sync thread (the core's own type, which the sync engine drives).
    pub fn for_sync(&self) -> Result<Arc<drive_core::drive::Drive>, String> {
        let key = |b: &[u8]| drive_core::vsp::key_from(b).map_err(|e| e.to_string());
        let api = drive_core::api::Api::new(DRIVE_API, MAIL_API, self.session.clone());
        let account = drive_core::drive::Account {
            id: self.account.id.clone(),
            email: self.account.addresses.first().cloned().unwrap_or_default(),
            addresses: self.account.addresses.clone(),
        };
        let d = drive_core::drive::Drive::new(api, account, key(&self.keys[..32])?, key(&self.keys[32..])?);
        d.start().map_err(|e| e.to_string())?;
        Ok(Arc::new(d))
    }

    /// Signs this computer out: the session ends at Cloud and everything Drive stored here is erased.
    pub fn sign_out(cloud: &Cloud) {
        if let Some(refresh) = store::refresh_token() {
            cloud.sign_out(&refresh);
        }
        store::erase_all();
    }
}
