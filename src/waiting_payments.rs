use crate::error::{problem, ApiError, PgError};
use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

fn ws_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").expect("valid ws regex"))
}

fn hex64_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-f0-9]{64}$").expect("valid hex64 regex"))
}

fn order_ref_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^ORD-[A-Za-z0-9-]{1,46}$").expect("valid order ref regex"))
}

pub fn waiting_identity_parts(user_name: &str, company: &str, division: &str) -> String {
    let norm = |s: &str| ws_regex().replace_all(s.trim(), " ").to_lowercase();
    serde_json::to_string(&[norm(user_name), norm(company), norm(division)]).unwrap_or_default()
}

pub fn waiting_identity(value: &Value) -> String {
    let u = value.get("user_name").and_then(Value::as_str).unwrap_or("");
    let c = value.get("company").and_then(Value::as_str).unwrap_or("");
    let d = value.get("division").and_then(Value::as_str).unwrap_or("");
    waiting_identity_parts(u, c, d)
}

pub fn token_hash(token: Option<&str>) -> Result<String, ApiError> {
    let token = token
        .filter(|t| hex64_regex().is_match(t))
        .ok_or_else(|| problem(400, "Token status pesanan tidak valid."))?;
    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    Ok(hex::encode(hasher.finalize()))
}

pub fn order_reference(value: Option<&str>) -> Result<String, ApiError> {
    let val = value
        .filter(|v| order_ref_regex().is_match(v))
        .ok_or_else(|| problem(400, "Nomor pesanan tidak valid."))?;
    Ok(val.to_string())
}

pub fn waiting_failure(error: Option<&PgError>) -> ApiError {
    if let Some(err) = error {
        match err.code.as_deref() {
            Some("42703") => {
                return problem(
                    503,
                    "Struktur tabel pesanan belum lengkap. Jalankan migrasi 006_orders_payment_columns.sql di Supabase, lalu coba lagi.",
                );
            }
            Some("42P01" | "42883" | "PGRST202" | "PGRST205") => {
                return problem(
                    503,
                    "Tabel atau fungsi pembayaran belum tersedia. Jalankan migrasi 005 dan 006 di Supabase.",
                );
            }
            Some("42501") => {
                return problem(
                    503,
                    "Akses database pembayaran ditolak. Periksa service_role atau secret key pada backend.",
                );
            }
            Some("23505") => {
                return problem(
                    409,
                    "Masih ada pesanan menunggu untuk nama, perusahaan, dan divisi ini. Selesaikan pesanan tersebut terlebih dahulu.",
                );
            }
            _ => {}
        }
        if err.message.contains("WAITING_ALREADY_PROCESSED") {
            return problem(409, "Pesanan sudah diproses. Muat ulang daftar.");
        }
        if err.message.contains("WAITING_NOT_FOUND") {
            return problem(404, "Pesanan menunggu tidak ditemukan.");
        }
    }
    problem(
        503,
        "Perubahan pembayaran belum dapat dikonfirmasi. Periksa koneksi, lalu muat ulang daftar sebelum mencoba lagi.",
    )
}

pub fn settle_local(
    store: &mut Value,
    number: &str,
    action: &str,
    actor: &str,
) -> Result<Value, ApiError> {
    let target = if action == "pay" { "paid" } else { "deleted" };

    let status_idx = store
        .get("order_payment_status")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .position(|r| r.get("order_number").and_then(Value::as_str) == Some(number))
        })
        .ok_or_else(|| problem(404, "Pesanan menunggu tidak ditemukan."))?;

    let current_status = store["order_payment_status"][status_idx]
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    if current_status != "waiting" {
        if current_status == target {
            return Ok(json!({ "status": target, "order_number": number }));
        }
        return Err(problem(409, "Pesanan sudah diproses. Muat ulang daftar."));
    }

    let waiting = store
        .get("waiting_payments")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .find(|r| r.get("order_number").and_then(Value::as_str) == Some(number))
                .cloned()
        })
        .ok_or_else(|| problem(404, "Pesanan menunggu tidak ditemukan."))?;

    let mut inserted_order_id: Option<i64> = None;
    if action == "pay" {
        let orders = store
            .get_mut("orders")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| problem(500, "Struktur store lokal tidak valid."))?;

        if orders
            .iter()
            .any(|r| r.get("order_number").and_then(Value::as_str) == Some(number))
        {
            return Err(problem(409, "Nomor pesanan sudah tercatat."));
        }

        let next_id = orders
            .iter()
            .filter_map(|r| r.get("id").and_then(Value::as_i64))
            .max()
            .unwrap_or(0)
            + 1;

        let mut new_order = waiting.clone();
        if let Some(map) = new_order.as_object_mut() {
            map.insert("id".to_string(), Value::from(next_id));
            map.entry("revision".to_string()).or_insert_with(|| Value::from(1));
        }
        orders.insert(0, new_order);
        inserted_order_id = Some(next_id);
    }

    if let Some(waiting_arr) = store
        .get_mut("waiting_payments")
        .and_then(Value::as_array_mut)
    {
        waiting_arr.retain(|r| r.get("order_number").and_then(Value::as_str) != Some(number));
    }

    if let Some(status_obj) = store["order_payment_status"][status_idx].as_object_mut() {
        status_obj.insert("status".to_string(), Value::String(target.to_string()));
        status_obj.insert("processed_by".to_string(), Value::String(actor.to_string()));
        status_obj.insert(
            "updated_at".to_string(),
            Value::String(Utc::now().to_rfc3339()),
        );
        if let Some(oid) = inserted_order_id {
            status_obj.insert("order_id".to_string(), Value::from(oid));
        }
    }

    if action == "pay" { crate::ml_store::emit_local_purchase_events(store, number); }
    Ok(json!({ "status": target, "order_number": number }))
}

pub fn settle_matching_local(
    store: &mut Value,
    record: &Value,
    payment_id: i64,
    received_at: DateTime<Utc>,
    actor: &str,
) -> Result<Vec<String>, ApiError> {
    let target_id = waiting_identity(record);
    let received_ms = received_at.timestamp_millis();

    let matched_order_number = store
        .get("waiting_payments")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter().find(|row| {
                if waiting_identity(row) != target_id {
                    return false;
                }
                let created_ms = row
                    .get("created_at")
                    .and_then(Value::as_str)
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|dt| dt.timestamp_millis())
                    .unwrap_or(i64::MAX);
                created_ms <= received_ms
            })
        })
        .and_then(|row| row.get("order_number").and_then(Value::as_str))
        .map(|s| s.to_string());

    let Some(order_number) = matched_order_number else {
        return Ok(Vec::new());
    };

    settle_local(store, &order_number, "pay", actor)?;

    if let Some(statuses) = store
        .get_mut("order_payment_status")
        .and_then(Value::as_array_mut)
    {
        if let Some(status_obj) = statuses
            .iter_mut()
            .find(|r| r.get("order_number").and_then(Value::as_str) == Some(order_number.as_str()))
            .and_then(Value::as_object_mut)
        {
            status_obj.insert("history_payment_id".to_string(), Value::from(payment_id));
        }
    }

    Ok(vec![order_number])
}
