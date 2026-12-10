use crate::error::{problem, ApiError};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

pub const PLACEHOLDER_EMAIL_DOMAIN: &str = "@noemail.ogiresto.local";

pub fn is_placeholder_email(email: &str) -> bool {
    email
        .trim()
        .to_lowercase()
        .ends_with(PLACEHOLDER_EMAIL_DOMAIN)
}

#[derive(Debug, Clone)]
pub struct CustomerAuthConfig {
    pub supabase_url: String,
    pub supabase_key: String,
    pub require_customer_checkout: bool,
    pub local_test_secret: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedCustomerAuth {
    pub auth_user_id: String,
    pub email: String,
    pub email_verified: bool,
    pub has_real_email: bool,
    pub provider: String,
    pub providers: Vec<String>,
    pub has_google: bool,
    pub has_password: bool,
    pub linked_google_email: Option<String>,
    pub suggested_name: String,
    pub suggested_username: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocalCustomerTokenPayload {
    pub scope: String,
    pub sub: String,
    pub email: String,
    pub email_verified: bool,
    pub provider: String,
    pub suggested_name: String,
    pub exp: i64,
}

impl CustomerAuthConfig {
    pub fn from_env() -> Self {
        let raw_url = std::env::var("SUPABASE_URL").unwrap_or_default();
        let trimmed = raw_url.trim().trim_end_matches('/');
        let lower = trimmed.to_lowercase();
        let supabase_url = if lower.ends_with("/rest/v1") {
            trimmed[..trimmed.len() - 8].trim_end_matches('/').to_string()
        } else {
            trimmed.to_string()
        };
        let supabase_key = std::env::var("SUPABASE_KEY").unwrap_or_default().trim().to_string();
        let require_customer_checkout = std::env::var("CUSTOMER_AUTH_REQUIRED")
            .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let allow_local = std::env::var("ALLOW_LOCAL_CUSTOMER_TEST_AUTH")
            .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let local_test_secret = if allow_local {
            std::env::var("LOCAL_CUSTOMER_TEST_SECRET")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        } else {
            None
        };

        Self {
            supabase_url,
            supabase_key,
            require_customer_checkout,
            local_test_secret,
        }
    }

    pub fn for_tests(secret: &str, require_customer_checkout: bool) -> Self {
        Self {
            supabase_url: String::new(),
            supabase_key: String::new(),
            require_customer_checkout,
            local_test_secret: Some(secret.to_string()),
        }
    }

    pub fn is_supabase_configured(&self) -> bool {
        !self.supabase_url.is_empty()
            && !self.supabase_key.is_empty()
            && !self.supabase_url.contains("your-project")
            && !self.supabase_url.contains("your_supabase")
    }

    pub fn generate_local_test_token(&self, payload: &LocalCustomerTokenPayload) -> Option<String> {
        let secret = self.local_test_secret.as_deref()?;
        let json = serde_json::to_string(payload).ok()?;
        let encoded = URL_SAFE_NO_PAD.encode(json.as_bytes());
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).ok()?;
        mac.update(encoded.as_bytes());
        let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
        Some(format!("cust.{encoded}.{sig}"))
    }

    fn verify_local_test_token(&self, token: &str) -> Result<VerifiedCustomerAuth, ApiError> {
        let Some(secret) = self.local_test_secret.as_deref() else {
            return Err(problem(
                503,
                "Autentikasi pelanggan Supabase belum dikonfigurasi pada server.",
            ));
        };
        let mut parts = token.split('.');
        let prefix = parts.next().unwrap_or("");
        let encoded = parts.next().unwrap_or("");
        let sig_b64 = parts.next().unwrap_or("");
        if prefix != "cust" || encoded.is_empty() || sig_b64.is_empty() || parts.next().is_some() {
            return Err(problem(
                401,
                "Sesi pelanggan tidak valid atau telah kedaluwarsa. Silakan login kembali.",
            ));
        }
        let supplied = URL_SAFE_NO_PAD.decode(sig_b64).map_err(|_| {
            problem(
                401,
                "Sesi pelanggan tidak valid atau telah kedaluwarsa. Silakan login kembali.",
            )
        })?;
        let mut mac = HmacSha256::new_from_slice(secret.as_bytes())
            .expect("hmac accepts any key length");
        mac.update(encoded.as_bytes());
        let expected = mac.finalize().into_bytes();
        if supplied.len() != expected.len()
            || !bool::from(supplied.as_slice().ct_eq(expected.as_slice()))
        {
            return Err(problem(
                401,
                "Sesi pelanggan tidak valid atau telah kedaluwarsa. Silakan login kembali.",
            ));
        }
        let raw = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| {
            problem(
                401,
                "Sesi pelanggan tidak valid atau telah kedaluwarsa. Silakan login kembali.",
            )
        })?;
        let payload: LocalCustomerTokenPayload = serde_json::from_slice(&raw).map_err(|_| {
            problem(
                401,
                "Sesi pelanggan tidak valid atau telah kedaluwarsa. Silakan login kembali.",
            )
        })?;
        if payload.scope != "customer" || payload.exp <= Utc::now().timestamp_millis() {
            return Err(problem(
                401,
                "Sesi pelanggan telah kedaluwarsa. Silakan login kembali.",
            ));
        }
        if !payload.email_verified {
            return Err(problem(
                403,
                "Email Anda belum diverifikasi. Silakan verifikasi email sebelum menggunakan akun.",
            ));
        }
        let has_real_email = !is_placeholder_email(&payload.email);
        let has_google = payload.provider.eq_ignore_ascii_case("google");
        let has_password = payload.provider.eq_ignore_ascii_case("email");
        Ok(VerifiedCustomerAuth {
            auth_user_id: payload.sub,
            email: payload.email,
            email_verified: payload.email_verified,
            has_real_email,
            provider: payload.provider.clone(),
            providers: vec![payload.provider],
            has_google,
            has_password,
            linked_google_email: None,
            suggested_name: payload.suggested_name,
            suggested_username: String::new(),
        })
    }

    pub async fn verify_token(
        &self,
        http: &reqwest::Client,
        token: &str,
    ) -> Result<VerifiedCustomerAuth, ApiError> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return Err(problem(
                401,
                "Silakan login terlebih dahulu untuk mengakses akun pelanggan.",
            ));
        }

        if self.local_test_secret.is_some() && trimmed.starts_with("cust.") {
            return self.verify_local_test_token(trimmed);
        }

        if !self.is_supabase_configured() {
            return self.verify_local_test_token(trimmed);
        }

        let url = format!("{}/auth/v1/user", self.supabase_url);
        let res = http
            .get(&url)
            .header("apikey", &self.supabase_key)
            .header("Authorization", format!("Bearer {trimmed}"))
            .send()
            .await
            .map_err(|_| {
                problem(
                    503,
                    "Gagal memverifikasi sesi login ke layanan autentikasi. Coba lagi sebentar.",
                )
            })?;

        if res.status().as_u16() == 401 || res.status().as_u16() == 403 {
            return Err(problem(
                401,
                "Sesi pelanggan tidak valid atau telah kedaluwarsa. Silakan login kembali.",
            ));
        }
        if !res.status().is_success() {
            return Err(problem(
                502,
                "Layanan autentikasi sedang mengalami gangguan. Coba beberapa saat lagi.",
            ));
        }

        let user: Value = res
            .json()
            .await
            .map_err(|_| problem(502, "Respons autentikasi tidak valid."))?;

        let auth_user_id = user
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| problem(401, "Sesi pelanggan tidak valid."))?
            .to_string();

        let email = user
            .get("email")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| problem(401, "Akun tidak memiliki alamat email terverifikasi."))?
            .to_string();

        let email_verified = user
            .get("email_confirmed_at")
            .and_then(|v| v.as_str())
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false)
            || user
                .get("confirmed_at")
                .and_then(|v| v.as_str())
                .map(|v| !v.trim().is_empty())
                .unwrap_or(false);

        if !email_verified {
            return Err(problem(
                403,
                "Email Anda belum diverifikasi. Periksa kotak masuk atau kirim ulang email verifikasi.",
            ));
        }

        let provider = user
            .get("app_metadata")
            .and_then(|m| m.get("provider"))
            .and_then(|v| v.as_str())
            .unwrap_or("email")
            .to_string();

        let mut providers: Vec<String> = Vec::new();
        if let Some(arr) = user
            .get("app_metadata")
            .and_then(|m| m.get("providers"))
            .and_then(Value::as_array)
        {
            for item in arr {
                if let Some(p) = item.as_str().map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
                    if !providers.contains(&p) {
                        providers.push(p);
                    }
                }
            }
        }
        let mut linked_google_email: Option<String> = None;
        if let Some(identities) = user.get("identities").and_then(Value::as_array) {
            for ident in identities {
                if let Some(p) = ident
                    .get("provider")
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_lowercase())
                    .filter(|s| !s.is_empty())
                {
                    if !providers.contains(&p) {
                        providers.push(p.clone());
                    }
                    if p == "google" && linked_google_email.is_none() {
                        linked_google_email = ident
                            .get("identity_data")
                            .and_then(|d| d.get("email"))
                            .and_then(Value::as_str)
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty() && !is_placeholder_email(s));
                    }
                }
            }
        }
        if providers.is_empty() {
            providers.push(provider.to_lowercase());
        }
        let has_google = providers.iter().any(|p| p == "google");
        let has_password = providers.iter().any(|p| p == "email");
        let has_real_email = !is_placeholder_email(&email);

        let suggested_name = user
            .get("user_metadata")
            .and_then(|m| m.get("full_name").or_else(|| m.get("name")))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        let suggested_username = user
            .get("user_metadata")
            .and_then(|m| m.get("username"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("")
            .to_string();

        Ok(VerifiedCustomerAuth {
            auth_user_id,
            email,
            email_verified,
            has_real_email,
            provider,
            providers,
            has_google,
            has_password,
            linked_google_email,
            suggested_name,
            suggested_username,
        })
    }

    pub async fn signup_email_password(
        &self,
        http: &reqwest::Client,
        email: &str,
        password: &str,
        full_name: &str,
        username: Option<&str>,
        email_redirect_to: Option<&str>,
    ) -> Result<Value, ApiError> {
        if !self.is_supabase_configured() {
            return Err(problem(
                503,
                "Supabase Auth belum dikonfigurasi pada backend (SUPABASE_URL & SUPABASE_KEY).",
            ));
        }
        let mut metadata = serde_json::json!({ "full_name": full_name });
        if let Some(u) = username {
            if !u.is_empty() {
                metadata["username"] = serde_json::json!(u);
            }
        }
        let body = serde_json::json!({
            "email": email,
            "password": password,
            "data": metadata
        });

        let url = format!("{}/auth/v1/signup", self.supabase_url);
        let mut req = http
            .post(&url)
            .header("apikey", &self.supabase_key)
            .header("Content-Type", "application/json")
            .json(&body);
        if let Some(redir) = email_redirect_to.filter(|s| !s.trim().is_empty()) {
            req = req.query(&[("redirect_to", redir.trim())]);
        }
        let res = req
            .send()
            .await
            .map_err(|_| problem(503, "Gagal menghubungi layanan autentikasi Supabase."))?;

        let status = res.status();
        let data: Value = res.json().await.unwrap_or_else(|_| serde_json::json!({}));
        if !status.is_success() {
            return Err(map_supabase_auth_error(
                status.as_u16(),
                &data,
                "Pendaftaran akun gagal.",
            ));
        }
        if data
            .get("identities")
            .and_then(Value::as_array)
            .map(|a| a.is_empty())
            .unwrap_or(false)
        {
            return Err(problem(
                409,
                "Email ini sudah terdaftar. Silakan login atau gunakan Lupa Password.",
            ));
        }
        Ok(data)
    }

    /// Membuat akun pelanggan tanpa email asli melalui Supabase Admin API (service_role).
    /// Menggunakan alamat internal placeholder `@noemail.ogiresto.local` dengan `email_confirm: true`
    /// sehingga tidak mengirim email SMTP sama sekali dan bebas dari batas rate-limit email.
    pub async fn admin_create_username_user(
        &self,
        http: &reqwest::Client,
        internal_email: &str,
        password: &str,
        full_name: &str,
        username: &str,
    ) -> Result<Value, ApiError> {
        if !self.is_supabase_configured() {
            return Err(problem(
                503,
                "Supabase Auth belum dikonfigurasi pada backend (SUPABASE_URL & SUPABASE_KEY).",
            ));
        }
        let body = serde_json::json!({
            "email": internal_email,
            "password": password,
            "email_confirm": true,
            "user_metadata": {
                "full_name": full_name,
                "username": username,
                "no_email_signup": true
            }
        });

        let url = format!("{}/auth/v1/admin/users", self.supabase_url);
        let res = http
            .post(&url)
            .header("apikey", &self.supabase_key)
            .header("Authorization", format!("Bearer {}", self.supabase_key))
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|_| problem(503, "Gagal menghubungi layanan autentikasi Supabase."))?;

        let status = res.status();
        let data: Value = res.json().await.unwrap_or_else(|_| serde_json::json!({}));
        if !status.is_success() {
            return Err(map_supabase_auth_error(
                status.as_u16(),
                &data,
                "Pendaftaran akun gagal.",
            ));
        }
        Ok(data)
    }

    /// Memutakhirkan email placeholder internal menjadi email Google terverifikasi
    /// setelah pengguna menautkan akun Google lewat mekanisme resmi Supabase Identity Linking.
    pub async fn admin_upgrade_placeholder_email(
        &self,
        http: &reqwest::Client,
        auth_user_id: &str,
        verified_email: &str,
    ) -> Result<(), ApiError> {
        if !self.is_supabase_configured() || is_placeholder_email(verified_email) {
            return Ok(());
        }
        let url = format!("{}/auth/v1/admin/users/{}", self.supabase_url, auth_user_id);
        let res = http
            .put(&url)
            .header("apikey", &self.supabase_key)
            .header("Authorization", format!("Bearer {}", self.supabase_key))
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({
                "email": verified_email,
                "email_confirm": true
            }))
            .send()
            .await
            .map_err(|_| problem(503, "Gagal memperbarui email terverifikasi."))?;

        if !res.status().is_success() {
            return Err(problem(409, "Email tersebut sudah terpakai oleh akun lain."));
        }
        Ok(())
    }

    pub async fn login_email_password(
        &self,
        http: &reqwest::Client,
        email: &str,
        password: &str,
    ) -> Result<Value, ApiError> {
        if !self.is_supabase_configured() {
            return Err(problem(
                503,
                "Supabase Auth belum dikonfigurasi pada backend (SUPABASE_URL & SUPABASE_KEY).",
            ));
        }
        let url = format!("{}/auth/v1/token?grant_type=password", self.supabase_url);
        let res = http
            .post(&url)
            .header("apikey", &self.supabase_key)
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({ "email": email, "password": password }))
            .send()
            .await
            .map_err(|_| problem(503, "Gagal menghubungi layanan autentikasi Supabase."))?;

        let status = res.status();
        let data: Value = res.json().await.unwrap_or_else(|_| serde_json::json!({}));
        if !status.is_success() || data.get("access_token").and_then(Value::as_str).is_none() {
            return Err(map_supabase_auth_error(
                status.as_u16(),
                &data,
                "Email/nama pengguna atau password salah.",
            ));
        }
        Ok(data)
    }
}

fn map_supabase_auth_error(status: u16, data: &Value, fallback: &str) -> ApiError {
    let raw = data
        .get("msg")
        .or_else(|| data.get("error_description"))
        .or_else(|| data.get("message"))
        .or_else(|| data.get("error"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();

    if raw.contains("provider is not enabled") {
        return problem(
            400,
            "Provider login belum diaktifkan di Supabase Dashboard (Authentication → Providers).",
        );
    }
    if raw.contains("email not confirmed") {
        return problem(
            403,
            "Email Anda belum diverifikasi. Silakan buka kotak masuk email Anda atau kirim ulang tautan verifikasi.",
        );
    }
    if raw.contains("invalid login credentials") {
        return problem(401, "Email/nama pengguna atau password salah.");
    }
    if raw.contains("already registered") || raw.contains("user already exists") {
        return problem(
            409,
            "Email ini sudah terdaftar. Silakan login atau gunakan Lupa Password.",
        );
    }
    if raw.contains("password should be at least") {
        return problem(400, "Password minimal terdiri dari 6 karakter.");
    }
    if raw.contains("rate limit") {
        return problem(
            429,
            "Batas pengiriman email sementara penuh. Kosongkan kolom email untuk daftar langsung dengan Nama Pengguna, atau gunakan Lanjutkan dengan Google.",
        );
    }
    let msg = data
        .get("msg")
        .or_else(|| data.get("error_description"))
        .or_else(|| data.get("message"))
        .and_then(Value::as_str)
        .unwrap_or(fallback);
    problem(if status >= 400 { status } else { 400 }, msg)
}
