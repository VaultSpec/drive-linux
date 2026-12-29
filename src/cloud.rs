//! Signing in to the VaultSpec account at VaultSpec Cloud (account protocol version 2: OPAQUE from the
//! `vaultspec-account` crate, so the password never leaves this computer), the phone approval and code steps, and the
//! account's "drive" and "mail" product keys. The same calls as the iPhone and Android apps' account library.

use std::collections::BTreeMap;
use std::time::Duration;

use account::Envelope;
use rand::rngs::OsRng;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use zeroize::Zeroizing;

pub const CLOUD: &str = "https://api.vaultspec.in";

#[derive(Debug)]
pub enum CloudError {
    /// Cloud said no: its status, code and message for people.
    Server { status: u16, code: String, message: String },
    Offline,
    /// Something here that shouldn't happen (an answer that doesn't parse, a key that doesn't open).
    Broken(String),
}

impl std::fmt::Display for CloudError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CloudError::Server { message, .. } => f.write_str(message),
            CloudError::Offline => f.write_str("Can't reach VaultSpec. Check your connection."),
            CloudError::Broken(why) => write!(f, "Something went wrong: {why}"),
        }
    }
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Address {
    pub address: String,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub main: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub id: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub addresses: Vec<Address>,
    #[serde(default)]
    pub password_slot: Option<Envelope>,
    #[serde(default)]
    pub product_keys: BTreeMap<String, Envelope>,
}

impl Account {
    /// Active addresses, the main one first, as the other apps keep them.
    pub fn active_addresses(&self) -> Vec<String> {
        let mut a: Vec<&Address> = self.addresses.iter().filter(|a| a.active).collect();
        a.sort_by_key(|a| !a.main);
        a.into_iter().map(|a| a.address.to_lowercase()).collect()
    }
}

/// Signed in, with the account key opened on this computer.
pub struct SignedIn {
    pub session: Session,
    pub account: Account,
    pub account_key: Zeroizing<[u8; 32]>,
}

impl SignedIn {
    pub fn product_key(&self, product: &str) -> Result<Option<Zeroizing<[u8; 32]>>, CloudError> {
        let Some(env) = self.account.product_keys.get(product) else { return Ok(None) };
        account::open_key(&self.account_key, env, &account::aad_product_key(product, &self.account.id))
            .map(|k| Some(Zeroizing::new(k)))
            .map_err(|_| CloudError::Broken("the account's key for Drive didn't open".into()))
    }
}

/// Waiting for the second step. Holds OPAQUE's export key until then.
pub struct Pending {
    pub login_id: String,
    export_key: Zeroizing<Vec<u8>>,
}

/// VaultSpec Authenticator on the person's phone shows three numbers; they tap this one.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approval {
    pub request_id: String,
    pub number: u32,
    pub poll_token: String,
    #[serde(default = "two_minutes")]
    pub expires_in: u32,
}

fn two_minutes() -> u32 {
    120
}

pub enum SignIn {
    Done(SignedIn),
    SecondStep(Pending),
    WrongPassword,
}

#[derive(Clone)]
pub struct Cloud {
    base: String,
    agent: ureq::Agent,
}

impl Default for Cloud {
    fn default() -> Self {
        Cloud::new(CLOUD)
    }
}

impl Cloud {
    pub fn new(base: &str) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .user_agent(concat!("vaultspec-drive-linux/", env!("CARGO_PKG_VERSION")))
            .build();
        Cloud { base: base.trim_end_matches('/').into(), agent }
    }

    fn call<T: DeserializeOwned>(&self, method: &str, path: &str, body: Option<Value>, token: Option<&str>) -> Result<T, CloudError> {
        let mut req = self.agent.request(method, &format!("{}{path}", self.base));
        if let Some(t) = token {
            req = req.set("Authorization", &format!("Bearer {t}"));
        }
        let res = match body {
            Some(b) => req.send_json(b),
            None => req.call(),
        };
        match res {
            Ok(r) => {
                let text = r.into_string().map_err(|_| CloudError::Offline)?;
                serde_json::from_str(if text.trim().is_empty() { "null" } else { &text }).map_err(|e| CloudError::Broken(e.to_string()))
            }
            Err(ureq::Error::Status(status, r)) => {
                let v: Value = r.into_json().unwrap_or(Value::Null);
                let e = if v["error"].is_object() { &v["error"] } else { &v };
                Err(CloudError::Server {
                    status,
                    code: e["code"].as_str().unwrap_or("").into(),
                    message: e["message"].as_str().unwrap_or("VaultSpec couldn't do that. Try again.").into(),
                })
            }
            Err(ureq::Error::Transport(_)) => Err(CloudError::Offline),
        }
    }

    fn unlock(account: &Account, export_key: &[u8]) -> Result<Zeroizing<[u8; 32]>, CloudError> {
        let slot = account.password_slot.as_ref().ok_or(CloudError::Broken("the account has no password slot".into()))?;
        account::open_key(&account::enc_key(export_key), slot, &account::aad_password_slot(&account.id))
            .map(Zeroizing::new)
            .map_err(|_| CloudError::Broken("the account key didn't open".into()))
    }

    pub fn sign_in(&self, name: &str, password: &str) -> Result<SignIn, CloudError> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Start {
            login_id: String,
            login_response: String,
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Finish {
            status: Option<String>,
            login_id: Option<String>,
            #[serde(flatten)]
            session: Option<Session>,
            account: Option<Account>,
        }
        let start = account::opaque::client_login_start(&mut OsRng, password).map_err(|_| CloudError::Broken("password".into()))?;
        let s: Start = self.call(
            "POST",
            "/v2/login/start",
            Some(json!({ "name": name, "startLoginRequest": start.request, "app": "drive", "device": "linux" })),
            None,
        )?;
        let Ok(fin) = account::opaque::client_login_finish(&mut OsRng, &start.state, password, &s.login_response) else {
            return Ok(SignIn::WrongPassword);
        };
        let export_key = Zeroizing::new(fin.export_key);
        let res: Finish = match self.call("POST", "/v2/login/finish", Some(json!({ "loginId": s.login_id, "finishLoginRequest": fin.finalization })), None) {
            Ok(r) => r,
            Err(CloudError::Server { code, .. }) if code == "login_failed" => return Ok(SignIn::WrongPassword),
            Err(e) => return Err(e),
        };
        if res.status.as_deref() == Some("two_factor_required") {
            let login_id = res.login_id.ok_or(CloudError::Broken("no loginId".into()))?;
            return Ok(SignIn::SecondStep(Pending { login_id, export_key }));
        }
        let session = res.session.ok_or(CloudError::Broken("no session".into()))?;
        let account = res.account.ok_or(CloudError::Broken("no account".into()))?;
        let account_key = Self::unlock(&account, &export_key)?;
        Ok(SignIn::Done(SignedIn { session, account, account_key }))
    }

    /// An authenticator code, a recovery code, or (after the phone approved) the approval's poll token.
    pub fn complete(&self, pending: &Pending, code: &str) -> Result<SignedIn, CloudError> {
        #[derive(Deserialize)]
        struct Out {
            #[serde(flatten)]
            session: Session,
            account: Account,
        }
        let code: String = code.chars().filter(|c| !c.is_whitespace()).collect();
        let out: Out = self.call("POST", "/v2/login/two-factor", Some(json!({ "loginId": pending.login_id, "code": code })), None)?;
        let account_key = Self::unlock(&out.account, &pending.export_key)?;
        Ok(SignedIn { session: out.session, account: out.account, account_key })
    }

    /// Asks the phone. None when no phone has VaultSpec Authenticator set up: ask for a code.
    pub fn ask_phone(&self, pending: &Pending) -> Result<Option<Approval>, CloudError> {
        let v: Value = match self.call("POST", "/v2/login/approval", Some(json!({ "loginId": pending.login_id })), None) {
            Ok(v) => v,
            Err(CloudError::Server { status: 404, .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        if v["status"] != "approval_pending" {
            return Ok(None);
        }
        serde_json::from_value(v).map(Some).map_err(|e| CloudError::Broken(e.to_string()))
    }

    pub fn phone_approved(&self, pending: &Pending, approval: &Approval) -> Result<bool, CloudError> {
        let v: Value = self.call(
            "POST",
            "/v2/login/approval/check",
            Some(json!({ "loginId": pending.login_id, "requestId": approval.request_id, "pollToken": approval.poll_token })),
            None,
        )?;
        Ok(v["status"] == "approved")
    }

    pub fn account(&self, access_token: &str) -> Result<Account, CloudError> {
        self.call("GET", "/v2/account", None, Some(access_token))
    }

    pub fn set_product_key(&self, signed_in: &SignedIn, product: &str, key: &[u8]) -> Result<(), CloudError> {
        let envelope = account::seal(&mut OsRng, &signed_in.account_key, key, &account::aad_product_key(product, &signed_in.account.id));
        self.call::<Value>("PUT", &format!("/v2/product-keys/{product}"), Some(json!({ "envelope": envelope })), Some(&signed_in.session.access_token))
            .map(|_| ())
    }

    /// A new session pair. Each refresh token works once.
    pub fn refresh(&self, refresh_token: &str) -> Result<Session, CloudError> {
        self.call("POST", "/v1/auth/refresh", Some(json!({ "refreshToken": refresh_token })), None)
    }

    pub fn sign_out(&self, refresh_token: &str) {
        let _ = self.call::<Value>("POST", "/v1/auth/logout", Some(json!({ "refreshToken": refresh_token })), None);
    }
}
