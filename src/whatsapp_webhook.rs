use crate::db::{CreatePaymentOptions, Db};
use crate::payment_history::parse_bayar_caption;
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use regex::Regex;
use serde_json::{json, Value};
use sha2::Sha256;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, Default)]
pub struct WhatsappConfig {
    pub verify_token: String,
    pub app_secret: String,
    pub phone_number_id: String,
}

impl WhatsappConfig {
    pub fn from_env() -> Self {
        Self {
            verify_token: std::env::var("WHATSAPP_VERIFY_TOKEN").unwrap_or_default(),
            app_secret: std::env::var("WHATSAPP_APP_SECRET").unwrap_or_default(),
            phone_number_id: std::env::var("WHATSAPP_PHONE_NUMBER_ID").unwrap_or_default(),
        }
    }
}

fn sig_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^sha256=[a-f0-9]{64}$").expect("valid sig regex"))
}

fn ts_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{1,12}$").expect("valid ts regex"))
}

pub fn valid_signature(raw_body: &[u8], signature: Option<&str>, secret: &str) -> bool {
    if secret.is_empty() {
        return false;
    }
    let Some(sig) = signature else {
        return false;
    };
    if !sig_regex().is_match(sig) {
        return false;
    }
    let Ok(supplied) = hex::decode(&sig[7..]) else {
        return false;
    };
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).expect("hmac accepts any key");
    mac.update(raw_body);
    let expected = mac.finalize().into_bytes();
    supplied.len() == expected.len() && bool::from(expected.as_slice().ct_eq(supplied.as_slice()))
}

pub fn verify_webhook(
    config: &WhatsappConfig,
    query: &HashMap<String, String>,
) -> Response {
    if config.verify_token.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "Webhook WhatsApp belum dikonfigurasi." })),
        )
            .into_response();
    }
    let mode = query.get("hub.mode").map(String::as_str);
    let token = query.get("hub.verify_token").map(String::as_str);
    let challenge = query.get("hub.challenge");
    if mode != Some("subscribe") || token != Some(config.verify_token.as_str()) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Verifikasi webhook ditolak." })),
        )
            .into_response();
    }
    let Some(challenge) = challenge else {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Verifikasi webhook ditolak." })),
        )
            .into_response();
    };
    (StatusCode::OK, challenge.clone()).into_response()
}

pub async fn receive_webhook(
    db: &Db,
    config: &WhatsappConfig,
    headers: &HeaderMap,
    raw_body: &Bytes,
) -> Response {
    let received_at = Utc::now();
    if config.app_secret.is_empty() || config.phone_number_id.is_empty() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "Webhook WhatsApp belum dikonfigurasi." })),
        )
            .into_response();
    }

    let sig_header = headers
        .get("x-hub-signature-256")
        .and_then(|v| v.to_str().ok());
    if !valid_signature(raw_body.as_ref(), sig_header, &config.app_secret) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Signature webhook tidak valid." })),
        )
            .into_response();
    }

    let payload: Value = match serde_json::from_slice(raw_body.as_ref()) {
        Ok(v) => v,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Payload webhook tidak valid." })),
            )
                .into_response();
        }
    };

    let mut saved: u64 = 0;
    let mut duplicates: u64 = 0;
    let mut ignored: u64 = 0;
    let mut invalid: u64 = 0;

    if payload.get("object").and_then(Value::as_str) != Some("whatsapp_business_account") {
        return (
            StatusCode::OK,
            Json(json!({
                "saved": saved,
                "duplicates": duplicates,
                "ignored": ignored,
                "invalid": invalid
            })),
        )
            .into_response();
    }

    let entries = payload
        .get("entry")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    for entry in entries {
        let changes = entry
            .get("changes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for change in changes {
            if change.get("field").and_then(Value::as_str) != Some("messages") {
                continue;
            }
            let Some(value) = change.get("value") else {
                continue;
            };
            let phone_id = value
                .get("metadata")
                .and_then(|m| m.get("phone_number_id"))
                .and_then(Value::as_str);
            if phone_id != Some(config.phone_number_id.as_str()) {
                continue;
            }
            let messages = value
                .get("messages")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for message in messages {
                let msg_type = message.get("type").and_then(Value::as_str);
                let img_id = message
                    .get("image")
                    .and_then(|i| i.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty());
                if msg_type != Some("image") || img_id.is_none() {
                    ignored += 1;
                    continue;
                }
                let caption = message
                    .get("image")
                    .and_then(|i| i.get("caption"))
                    .and_then(Value::as_str);
                let record = match parse_bayar_caption(caption) {
                    Ok(Some(rec)) => rec,
                    Ok(None) => {
                        ignored += 1;
                        continue;
                    }
                    Err(e) if e.status == StatusCode::BAD_REQUEST => {
                        invalid += 1;
                        continue;
                    }
                    Err(_) => {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({ "error": "Riwayat pembayaran belum tersimpan. Coba kirim ulang webhook." })),
                        )
                            .into_response();
                    }
                };

                let msg_id = message
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty() && s.len() <= 255);
                let Some(msg_id) = msg_id else {
                    invalid += 1;
                    continue;
                };

                // Signed Meta message timestamp stays stable across redeliveries
                let stable_received_at = message
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .filter(|ts| ts_regex().is_match(ts))
                    .and_then(|ts| ts.parse::<i64>().ok())
                    .filter(|&secs| {
                        let ms = secs.saturating_mul(1000);
                        ms > 0 && ms <= Utc::now().timestamp_millis() + 60_000
                    })
                    .and_then(|secs| DateTime::from_timestamp(secs, 0))
                    .unwrap_or(received_at);

                match db
                    .create_payment_history(
                        &record,
                        CreatePaymentOptions {
                            message_id: Some(msg_id.to_string()),
                            manual: false,
                            admin: None,
                            received_at: Some(stable_received_at),
                        },
                    )
                    .await
                {
                    Ok(Some(_)) => saved += 1,
                    Ok(None) => duplicates += 1,
                    Err(_) => {
                        return (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(json!({ "error": "Riwayat pembayaran belum tersimpan. Coba kirim ulang webhook." })),
                        )
                            .into_response();
                    }
                }
            }
        }
    }

    (
        StatusCode::OK,
        Json(json!({
            "saved": saved,
            "duplicates": duplicates,
            "ignored": ignored,
            "invalid": invalid
        })),
    )
        .into_response()
}

pub async fn verify_handler(
    State(state): State<Arc<crate::server::AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    verify_webhook(&state.whatsapp, &query)
}

pub async fn receive_handler(
    State(state): State<Arc<crate::server::AppState>>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> Response {
    receive_webhook(&state.db, &state.whatsapp, &headers, &raw_body).await
}
