use std::sync::OnceLock;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use hmac::{Hmac, Mac};
use pbkdf2::pbkdf2_hmac;
use rand::Rng;
use rand::distributions::Alphanumeric;
use regex_lite::Regex;
use scrypt::{Params as ScryptParams, scrypt};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

const SESSION_TTL_SECS: i64 = 1800;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SessionData {
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub user_name: Option<String>,
    #[serde(default)]
    pub store_id: Option<String>,
    #[serde(default)]
    pub csrf_token: String,
    #[serde(default)]
    pub oauth_state: Option<String>,
    #[serde(default)]
    pub permanent: bool,
    #[serde(default)]
    pub exp: i64,
}

impl SessionData {
    pub fn ensure_csrf(&mut self) -> bool {
        if self.csrf_token.is_empty() {
            self.csrf_token = random_token(32);
            self.exp = Utc::now().timestamp() + SESSION_TTL_SECS;
            return true;
        }
        false
    }

    pub fn init_authenticated(&mut self, user_id: &str, user_name: &str, store_id: Option<String>) {
        self.user_id = Some(user_id.to_string());
        self.user_name = Some(user_name.to_string());
        self.store_id = store_id;
        self.csrf_token = random_token(32);
        self.oauth_state = None;
        self.permanent = true;
        self.exp = Utc::now().timestamp() + SESSION_TTL_SECS;
    }

    pub fn clear(&mut self) {
        self.user_id = None;
        self.user_name = None;
        self.store_id = None;
        self.csrf_token.clear();
        self.oauth_state = None;
        self.permanent = false;
        self.exp = 0;
    }
}

pub fn random_token(len: usize) -> String {
    rand::thread_rng()
        .sample_iter(&Alphanumeric)
        .take(len)
        .map(char::from)
        .collect()
}

pub fn is_valid_email(email: &str) -> bool {
    if email.is_empty() || email.len() > 254 {
        return false;
    }
    static EMAIL_RE: OnceLock<Regex> = OnceLock::new();
    let re = EMAIL_RE.get_or_init(|| {
        Regex::new(r"^[a-zA-Z0-9._%+\-]+@[a-zA-Z0-9.\-]+\.[a-zA-Z]{2,63}$")
            .expect("valid email regex")
    });
    re.is_match(email)
}

pub fn hash_password(password: &str) -> String {
    let salt = random_token(16);
    let params = ScryptParams::new(15, 8, 1, 64).expect("valid scrypt params");
    let mut out = [0u8; 64];
    scrypt(password.as_bytes(), salt.as_bytes(), &params, &mut out).expect("scrypt output len 64");
    format!("scrypt:32768:8:1${salt}${}", hex::encode(out))
}

pub fn verify_password(stored: &str, password: &str) -> bool {
    let parts: Vec<&str> = stored.split('$').collect();
    if parts.len() != 3 {
        return false;
    }
    let (method, salt, expected_hex) = (parts[0], parts[1], parts[2]);
    let Ok(expected) = hex::decode(expected_hex) else {
        return false;
    };
    if expected.is_empty() {
        return false;
    }

    let mparts: Vec<&str> = method.split(':').collect();
    match mparts.first().copied() {
        Some("scrypt") if mparts.len() == 4 => {
            let Ok(n) = mparts[1].parse::<u32>() else {
                return false;
            };
            let Ok(r) = mparts[2].parse::<u32>() else {
                return false;
            };
            let Ok(p) = mparts[3].parse::<u32>() else {
                return false;
            };
            if !n.is_power_of_two() || n < 2 {
                return false;
            }
            let log_n = n.trailing_zeros() as u8;
            let Ok(params) = ScryptParams::new(log_n, r, p, expected.len()) else {
                return false;
            };
            let mut out = vec![0u8; expected.len()];
            if scrypt(password.as_bytes(), salt.as_bytes(), &params, &mut out).is_err() {
                return false;
            }
            bool::from(out.ct_eq(&expected))
        }
        Some("pbkdf2") if mparts.get(1).copied() == Some("sha256") => {
            let iters = match mparts.get(2) {
                Some(s) => match s.parse::<u32>() {
                    Ok(v) if v > 0 => v,
                    _ => return false,
                },
                None => 600_000,
            };
            let mut out = vec![0u8; expected.len()];
            pbkdf2_hmac::<Sha256>(password.as_bytes(), salt.as_bytes(), iters, &mut out);
            bool::from(out.ct_eq(&expected))
        }
        _ => false,
    }
}

pub fn sign_session(data: &SessionData, secret: &[u8]) -> String {
    let mut payload = data.clone();
    if payload.exp == 0 {
        payload.exp = Utc::now().timestamp() + SESSION_TTL_SECS;
    }
    let json_bytes = serde_json::to_vec(&payload).unwrap_or_default();
    let b64 = URL_SAFE_NO_PAD.encode(&json_bytes);
    let mut mac = HmacSha256::new_from_slice(secret).expect("HMAC key accepts any size");
    mac.update(b64.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{b64}.{sig}")
}

pub fn verify_session(cookie_val: &str, secret: &[u8]) -> Option<SessionData> {
    let (b64, sig_b64) = cookie_val.split_once('.')?;
    let sig = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
    let mut mac = HmacSha256::new_from_slice(secret).ok()?;
    mac.update(b64.as_bytes());
    mac.verify_slice(&sig).ok()?;
    let bytes = URL_SAFE_NO_PAD.decode(b64).ok()?;
    let data: SessionData = serde_json::from_slice(&bytes).ok()?;
    if data.exp > 0 && data.exp < Utc::now().timestamp() {
        return None;
    }
    Some(data)
}

pub fn extract_cookie<'a>(cookie_header: Option<&'a str>, name: &str) -> Option<&'a str> {
    let header = cookie_header?;
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == name
        {
            return Some(v.trim());
        }
    }
    None
}

pub fn build_set_cookie(data: &SessionData, secret: &[u8], force_https: bool) -> String {
    let secure = if force_https { "; Secure" } else { "" };
    if data.user_id.is_none() && data.csrf_token.is_empty() && data.oauth_state.is_none() {
        return format!(
            "session=; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=0; HttpOnly; Path=/; SameSite=Lax{secure}"
        );
    }
    let val = sign_session(data, secret);
    if data.permanent {
        format!("session={val}; Max-Age={SESSION_TTL_SECS}; HttpOnly; Path=/; SameSite=Lax{secure}")
    } else {
        format!("session={val}; HttpOnly; Path=/; SameSite=Lax{secure}")
    }
}

pub fn verify_csrf(session: &SessionData, submitted: Option<&str>) -> bool {
    let Some(token) = submitted else {
        return false;
    };
    if session.csrf_token.is_empty() || token.is_empty() {
        return false;
    }
    bool::from(session.csrf_token.as_bytes().ct_eq(token.as_bytes()))
}
