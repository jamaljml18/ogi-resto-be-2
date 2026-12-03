use crate::error::{problem, ApiError};
use crate::identity::normalize_company;
use crate::kasbon::days_in_month;
use chrono::{DateTime, FixedOffset, NaiveDate, Utc};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaymentHistoryRecord {
    pub user_name: String,
    pub company: String,
    pub division: String,
    pub payment_date: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whatsapp_message_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct PaymentHistoryFilters {
    pub search: Option<String>,
    pub company: Option<String>,
    pub division: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
}

pub fn jakarta_offset() -> FixedOffset {
    FixedOffset::east_opt(7 * 3600).expect("valid UTC+7 offset")
}

pub fn jakarta_date(now: DateTime<Utc>) -> String {
    now.with_timezone(&jakarta_offset())
        .format("%Y-%m-%d")
        .to_string()
}

pub fn is_valid_calendar_date(value: &str) -> bool {
    if value.len() != 10 {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    if value < "0001-01-01" {
        return false;
    }
    match NaiveDate::parse_from_str(value, "%Y-%m-%d") {
        Ok(d) => d.format("%Y-%m-%d").to_string() == value,
        Err(_) => false,
    }
}

pub fn validate_payment_history(
    body: &Value,
    now: DateTime<Utc>,
) -> Result<PaymentHistoryRecord, ApiError> {
    let mut vals: [String; 3] = [String::new(), String::new(), String::new()];
    let fields = [
        ("user_name", "Nama"),
        ("company", "Perusahaan"),
        ("division", "Divisi"),
    ];
    for (idx, &(field, label)) in fields.iter().enumerate() {
        let raw = body
            .get(field)
            .and_then(Value::as_str)
            .ok_or_else(|| problem(400, format!("{label} wajib diisi, maksimal 255 karakter.")))?;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.chars().count() > 255 {
            return Err(problem(
                400,
                format!("{label} wajib diisi, maksimal 255 karakter."),
            ));
        }
        vals[idx] = if field == "company" {
            normalize_company(trimmed)
        } else {
            trimmed.to_string()
        };
    }

    Ok(PaymentHistoryRecord {
        user_name: vals[0].clone(),
        company: vals[1].clone(),
        division: vals[2].clone(),
        payment_date: jakarta_date(now),
        updated_by: None,
        whatsapp_message_id: None,
    })
}

pub fn validate_manual_payment_history(body: &Value) -> Result<PaymentHistoryRecord, ApiError> {
    let mut record = validate_payment_history(body, Utc::now())?;
    let date = body
        .get("payment_date")
        .and_then(Value::as_str)
        .filter(|d| is_valid_calendar_date(d))
        .ok_or_else(|| {
            problem(
                400,
                "Tanggal pembayaran wajib diisi dengan tanggal yang valid.",
            )
        })?;
    record.payment_date = date.to_string();
    Ok(record)
}

pub fn parse_bayar_caption(caption: Option<&str>) -> Result<Option<Value>, ApiError> {
    let Some(caption) = caption else {
        return Ok(None);
    };
    let lines: Vec<&str> = caption
        .trim()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let Some(first) = lines.first() else {
        return Ok(None);
    };
    if first.to_lowercase() != "/bayar" {
        return Ok(None);
    }
    if lines.len() != 4 {
        return Err(problem(
            400,
            "Format caption: /bayar, nama, perusahaan, divisi; masing-masing satu baris.",
        ));
    }
    let rec = validate_payment_history(
        &serde_json::json!({
            "user_name": lines[1],
            "company": lines[2],
            "division": lines[3]
        }),
        Utc::now(),
    )?;
    Ok(Some(serde_json::json!({
        "user_name": rec.user_name,
        "company": rec.company,
        "division": rec.division
    })))
}

fn page_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[1-9]\d{0,5}$").expect("valid page regex"))
}

pub fn history_page(value: Option<&str>) -> Result<usize, ApiError> {
    let s = value.unwrap_or("1");
    if !page_regex().is_match(s) {
        return Err(problem(400, "Halaman tidak valid."));
    }
    s.parse::<usize>()
        .map_err(|_| problem(400, "Halaman tidak valid."))
}

fn id_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[1-9]\d{0,18}$").expect("valid id regex"))
}

pub fn payment_history_id(value: &str) -> Result<String, ApiError> {
    if !id_regex().is_match(value) {
        return Err(problem(400, "ID riwayat pembayaran tidak valid."));
    }
    if value.parse::<i64>().is_err() {
        return Err(problem(400, "ID riwayat pembayaran tidak valid."));
    }
    Ok(value.to_string())
}

fn month_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(0?[1-9]|1[0-2])$").expect("valid month regex"))
}

fn year_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[1-9]\d{3}$").expect("valid year regex"))
}

pub fn payment_history_filters(
    query: &HashMap<String, String>,
) -> Result<PaymentHistoryFilters, ApiError> {
    let text = |field: &str| -> Result<String, ApiError> {
        let Some(val) = query.get(field) else {
            return Ok(String::new());
        };
        if val.is_empty() {
            return Ok(String::new());
        }
        if val.chars().count() > 255 {
            return Err(problem(400, format!("Filter {field} tidak valid.")));
        }
        Ok(val.trim().to_string())
    };

    let mut filters = PaymentHistoryFilters::default();
    for field in ["search", "company", "division"] {
        let v = text(field)?;
        if !v.is_empty() && v != "Semua" {
            match field {
                "search" => filters.search = Some(v),
                "company" => filters.company = Some(normalize_company(&v)),
                "division" => filters.division = Some(v),
                _ => {}
            }
        }
    }

    let date = text("date")?;
    let start_date = text("startDate")?;
    let end_date = text("endDate")?;
    let month = text("month")?;
    let year = text("year")?;

    for value in [&date, &start_date, &end_date] {
        if !value.is_empty() && !is_valid_calendar_date(value) {
            return Err(problem(400, "Tanggal filter tidak valid."));
        }
    }

    if !date.is_empty()
        && (!start_date.is_empty() || !end_date.is_empty() || !month.is_empty() || !year.is_empty())
    {
        return Err(problem(400, "Pilih satu jenis filter tanggal."));
    }
    if (!month.is_empty() || !year.is_empty()) && (!start_date.is_empty() || !end_date.is_empty())
    {
        return Err(problem(400, "Pilih satu jenis filter periode."));
    }

    if !month.is_empty() || !year.is_empty() {
        if !month_regex().is_match(&month) || !year_regex().is_match(&year) {
            return Err(problem(400, "Bulan dan tahun filter tidak valid."));
        }
        let m_num: u32 = month.parse().unwrap();
        let y_num: i32 = year.parse().unwrap();
        let last_day = days_in_month(y_num, m_num);
        filters.start_date = Some(format!("{y_num:04}-{m_num:02}-01"));
        filters.end_date = Some(format!("{y_num:04}-{m_num:02}-{last_day:02}"));
    } else {
        if !date.is_empty() {
            filters.start_date = Some(date.clone());
            filters.end_date = Some(date);
        } else {
            if !start_date.is_empty() {
                filters.start_date = Some(start_date);
            }
            if !end_date.is_empty() {
                filters.end_date = Some(end_date);
            }
        }
    }

    if let (Some(s), Some(e)) = (&filters.start_date, &filters.end_date) {
        if s > e {
            return Err(problem(
                400,
                "Tanggal awal tidak boleh melebihi tanggal akhir.",
            ));
        }
    }

    Ok(filters)
}
