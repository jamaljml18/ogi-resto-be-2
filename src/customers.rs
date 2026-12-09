use crate::error::{problem, ApiError};
use crate::identity::normalize_company;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_DIVISIONS: &[&str] = &[
    "BPM",
    "PRODUCTION",
    "IT",
    "GA",
    "TE",
    "EHS",
    "QAC",
    "QAA",
    "QAI",
    "HR",
    "ME",
    "WAREHOUSE",
    "COTG",
    "MINOS",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidatedProfileInput {
    pub full_name: String,
    pub username: Option<String>,
    pub company: String,
    pub division: String,
    pub default_location: String,
    pub change_type: Option<String>,
}

pub fn validate_username(raw: &str) -> Result<String, ApiError> {
    let trimmed = raw.trim().to_lowercase();
    let len = trimmed.chars().count();
    if !(3..=40).contains(&len) {
        return Err(problem(
            400,
            "Nama pengguna harus terdiri dari 3 hingga 40 karakter.",
        ));
    }
    if trimmed.contains('@') {
        return Err(problem(
            400,
            "Nama pengguna tidak boleh mengandung tanda '@'.",
        ));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(problem(
            400,
            "Nama pengguna hanya boleh berisi huruf, angka, titik (.), garis bawah (_), atau strip (-).",
        ));
    }
    Ok(trimmed)
}

pub fn validate_profile_input(payload: &Value) -> Result<ValidatedProfileInput, ApiError> {
    let full_name = payload
        .get("full_name")
        .or_else(|| payload.get("fullName"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if full_name.is_empty() || full_name.chars().count() > 255 {
        return Err(problem(
            400,
            "Nama lengkap wajib diisi (maksimal 255 karakter).",
        ));
    }

    let raw_company = payload
        .get("company")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let company = if raw_company.is_empty() {
        "PT BMT".to_string()
    } else {
        let normalized = normalize_company(raw_company);
        if normalized.chars().count() > 255 {
            return Err(problem(400, "Nama perusahaan maksimal 255 karakter."));
        }
        normalized
    };

    let division = payload
        .get("division")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if division.is_empty() || division.chars().count() > 255 {
        return Err(problem(400, "Divisi wajib dipilih atau diisi."));
    }

    let default_location = payload
        .get("default_location")
        .or_else(|| payload.get("defaultLocation"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if default_location.chars().count() > 255 {
        return Err(problem(400, "Lokasi pengantaran maksimal 255 karakter."));
    }

    let change_type = payload
        .get("change_type")
        .or_else(|| payload.get("changeType"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(|v| v.to_lowercase());

    if let Some(ref ct) = change_type {
        if !matches!(ct.as_str(), "initial" | "correction" | "transfer") {
            return Err(problem(
                400,
                "Jenis perubahan profil harus initial, correction, atau transfer.",
            ));
        }
    }

    let username = match payload
        .get("username")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(raw) => Some(validate_username(raw)?),
        None => None,
    };

    Ok(ValidatedProfileInput {
        full_name: full_name.to_string(),
        username,
        company,
        division: division.to_string(),
        default_location: default_location.to_string(),
        change_type,
    })
}

pub fn infer_profile_change_type(
    was_completed: bool,
    old_company: &str,
    old_division: &str,
    input: &ValidatedProfileInput,
) -> String {
    if !was_completed {
        return "initial".to_string();
    }
    if let Some(ref explicit) = input.change_type {
        return explicit.clone();
    }
    let company_changed = !old_company.eq_ignore_ascii_case(&input.company);
    let division_changed = !old_division.eq_ignore_ascii_case(&input.division);
    if company_changed || division_changed {
        "transfer".to_string()
    } else {
        "correction".to_string()
    }
}


/// Payments reaching this function have already been restricted to the owning customer.
pub fn annotate_kasbon_status(orders: &mut [Value], payments: &[Value]) {
    for order in orders {
        if order["payment_method"].as_str() != Some("Kasbon") { continue; }
        let key = crate::kasbon::order_employee_key(order);
        let period: String = order["order_date"].as_str().unwrap_or("").chars().take(7).collect();
        let paid = payments.iter().find(|p| p["employee_key"].as_str() == Some(key.as_str())
            && p["period_month"].as_str().map(|v| v.starts_with(&format!("{period}-"))).unwrap_or(false)
            && p["is_paid"] == true);
        order["kasbon_is_paid"] = serde_json::json!(paid.is_some());
        order["kasbon_paid_at"] = paid.map(|p| p["paid_at"].clone()).unwrap_or(Value::Null);
    }
}
