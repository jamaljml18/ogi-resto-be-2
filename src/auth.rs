use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub admin_user: String,
    pub admin_pass: String,
    pub token_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenPayload {
    pub username: String,
    pub role: String,
    pub exp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdminUser {
    pub username: String,
    pub role: String,
}

impl AuthConfig {
    pub fn from_env() -> Self {
        Self {
            admin_user: std::env::var("ADMIN_USERNAME").unwrap_or_default(),
            admin_pass: std::env::var("ADMIN_PASSWORD").unwrap_or_default(),
            token_secret: std::env::var("JWT_SECRET").unwrap_or_default(),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.admin_user.is_empty() && !self.admin_pass.is_empty() && !self.token_secret.is_empty()
    }

    pub fn verify_credentials(&self, username: &str, password: &str) -> bool {
        if !self.is_configured() {
            return false;
        }
        let u_ok = constant_time_str_eq(username, &self.admin_user);
        let p_ok = constant_time_str_eq(password, &self.admin_pass);
        u_ok && p_ok
    }

    pub fn generate_token(&self, username: &str) -> String {
        self.generate_token_with_exp(username, Utc::now().timestamp_millis() + 24 * 60 * 60 * 1000)
    }

    pub fn generate_token_with_exp(&self, username: &str, exp_ms: i64) -> String {
        let payload_obj = TokenPayload {
            username: username.to_string(),
            role: "admin".to_string(),
            exp: exp_ms,
        };
        let payload_json = serde_json::to_string(&payload_obj).expect("serialize token payload");
        let payload = URL_SAFE_NO_PAD.encode(payload_json.as_bytes());
        let mut mac =
            HmacSha256::new_from_slice(self.token_secret.as_bytes()).expect("hmac accepts any key");
        mac.update(payload.as_bytes());
        let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        format!("{payload}.{sig}")
    }

    pub fn verify_token(&self, token: &str) -> Option<TokenPayload> {
        if !self.is_configured() {
            return None;
        }
        let mut parts = token.split('.');
        let payload_b64 = parts.next()?;
        let sig_b64 = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let supplied = URL_SAFE_NO_PAD.decode(sig_b64).ok()?;
        let mut mac =
            HmacSha256::new_from_slice(self.token_secret.as_bytes()).expect("hmac accepts any key");
        mac.update(payload_b64.as_bytes());
        let expected = mac.finalize().into_bytes();
        if supplied.len() != expected.len()
            || !bool::from(supplied.as_slice().ct_eq(expected.as_slice()))
        {
            return None;
        }
        let raw_payload = URL_SAFE_NO_PAD.decode(payload_b64).ok()?;
        let payload: TokenPayload = serde_json::from_slice(&raw_payload).ok()?;
        if payload.role != "admin"
            || payload.username != self.admin_user
            || payload.exp <= Utc::now().timestamp_millis()
        {
            return None;
        }
        Some(payload)
    }
}

pub fn extract_bearer_token(auth_header: Option<&str>) -> Option<&str> {
    let header = auth_header?;
    header.strip_prefix("Bearer ")
}

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    ab.len() == bb.len() && bool::from(ab.ct_eq(bb))
}
