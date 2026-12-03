use crate::error::{problem, ApiError};
use crate::identity::identity_part;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone)]
pub struct PeriodBounds {
    pub month: u32,
    pub year: i32,
    pub period: String,
    pub next_month: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KasbonDayData {
    pub has_kasbon: bool,
    pub has_cash: bool,
    pub kasbon_amount: i64,
    pub cash_amount: i64,
    pub order_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KasbonRow {
    pub employee_key: String,
    pub user_name: String,
    pub company: String,
    pub division: String,
    pub location: String,
    pub days: BTreeMap<u32, KasbonDayData>,
    pub total_kasbon: i64,
    pub total_cash: i64,
    pub total_orders_count: u64,
    pub is_paid: bool,
    pub paid_at: Option<String>,
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (next_y, next_m) = if month == 12 {
        (year + 1, 1)
    } else {
        (year, month + 1)
    };
    let first_next = NaiveDate::from_ymd_opt(next_y, next_m, 1)
        .expect("valid next month date");
    let last = first_next.pred_opt().expect("valid prev day");
    last.format("%d").to_string().parse::<u32>().unwrap_or(30)
}

pub fn period_bounds(month_str: Option<&str>, year_str: Option<&str>) -> Result<PeriodBounds, ApiError> {
    let m: i64 = month_str
        .and_then(|s| s.trim().parse::<i64>().ok())
        .ok_or_else(|| problem(400, "Bulan dan tahun periode tidak valid."))?;
    let y: i64 = year_str
        .and_then(|s| s.trim().parse::<i64>().ok())
        .ok_or_else(|| problem(400, "Bulan dan tahun periode tidak valid."))?;

    if !(1..=12).contains(&m) || !(2000..=2100).contains(&y) {
        return Err(problem(400, "Bulan dan tahun periode tidak valid."));
    }

    let month = m as u32;
    let year = y as i32;
    let period = format!("{year:04}-{month:02}-01");
    let next_month = if month == 12 {
        format!("{:04}-01-01", year + 1)
    } else {
        format!("{year:04}-{:02}-01", month + 1)
    };

    Ok(PeriodBounds {
        month,
        year,
        period,
        next_month,
    })
}

pub fn period_bounds_from_values(month: Option<&Value>, year: Option<&Value>) -> Result<PeriodBounds, ApiError> {
    let m = value_to_strict_int(month);
    let y = value_to_strict_int(year);
    match (m, y) {
        (Some(m), Some(y)) if (1..=12).contains(&m) && (2000..=2100).contains(&y) => {
            let month = m as u32;
            let year = y as i32;
            let period = format!("{year:04}-{month:02}-01");
            let next_month = if month == 12 {
                format!("{:04}-01-01", year + 1)
            } else {
                format!("{year:04}-{:02}-01", month + 1)
            };
            Ok(PeriodBounds {
                month,
                year,
                period,
                next_month,
            })
        }
        _ => Err(problem(400, "Bulan dan tahun periode tidak valid.")),
    }
}

fn value_to_strict_int(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 {
            return Some(f as i64);
        }
        return None;
    }
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        return trimmed.parse::<i64>().ok();
    }
    None
}

pub fn employee_key(user_name: &str, company: &str, division: &str) -> String {
    let identity = [
        identity_part(user_name),
        identity_part(company),
        identity_part(division),
    ];
    let serialized = serde_json::to_string(&identity).expect("serialize identity");
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn order_employee_key(order: &Value) -> String {
    let user_name = order
        .get("user_name")
        .or_else(|| order.get("userName"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let company = order.get("company").and_then(Value::as_str).unwrap_or("");
    let division = order.get("division").and_then(Value::as_str).unwrap_or("");
    employee_key(user_name, company, division)
}

pub fn payment_method(order: &Value) -> String {
    if let Some(pm) = order.get("payment_method").and_then(Value::as_str) {
        if !pm.is_empty() {
            return pm.to_string();
        }
    }
    if let Some(items) = order.get("items").and_then(Value::as_array) {
        for item in items {
            if item.get("_meta").and_then(Value::as_bool).unwrap_or(false) {
                if let Some(pm) = item.get("payment_method").and_then(Value::as_str) {
                    if !pm.is_empty() {
                        return pm.to_string();
                    }
                }
            }
        }
    }
    "Cash".to_string()
}

pub fn summarize_kasbon(orders: &[Value], payments: &[Value]) -> Vec<KasbonRow> {
    let mut payment_map: HashMap<String, &Value> = HashMap::new();
    for p in payments {
        if let Some(k) = p.get("employee_key").and_then(Value::as_str) {
            payment_map.insert(k.to_string(), p);
        }
    }

    let mut groups: HashMap<String, KasbonRow> = HashMap::new();

    for order in orders {
        let key = order_employee_key(order);
        let row = groups.entry(key.clone()).or_insert_with(|| {
            let payment = payment_map.get(&key);
            let is_paid = payment
                .and_then(|p| p.get("is_paid"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let paid_at = payment
                .and_then(|p| p.get("paid_at"))
                .and_then(Value::as_str)
                .map(|s| s.to_string());
            KasbonRow {
                employee_key: key.clone(),
                user_name: order
                    .get("user_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                company: order
                    .get("company")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                division: order
                    .get("division")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                location: order
                    .get("location")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                days: BTreeMap::new(),
                total_kasbon: 0,
                total_cash: 0,
                total_orders_count: 0,
                is_paid,
                paid_at,
            }
        });

        let amount = order
            .get("total_price")
            .and_then(|v| {
                v.as_i64()
                    .or_else(|| v.as_f64().map(|f| f as i64))
                    .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
            })
            .unwrap_or(0);

        let day: u32 = order
            .get("order_date")
            .and_then(Value::as_str)
            .and_then(|d| d.split('-').nth(2))
            .and_then(|p| p.parse::<u32>().ok())
            .unwrap_or(0);

        let day_data = row.days.entry(day).or_insert(KasbonDayData {
            has_kasbon: false,
            has_cash: false,
            kasbon_amount: 0,
            cash_amount: 0,
            order_count: 0,
        });

        if payment_method(order) == "Kasbon" {
            row.total_kasbon += amount;
            day_data.kasbon_amount += amount;
            day_data.has_kasbon = true;
        } else {
            row.total_cash += amount;
            day_data.cash_amount += amount;
            day_data.has_cash = true;
        }
        row.total_orders_count += 1;
        day_data.order_count += 1;
    }

    let mut result: Vec<KasbonRow> = groups.into_values().collect();
    result.sort_by(|a, b| {
        b.total_kasbon
            .cmp(&a.total_kasbon)
            .then_with(|| a.user_name.to_lowercase().cmp(&b.user_name.to_lowercase()))
            .then_with(|| a.user_name.cmp(&b.user_name))
    });
    result
}
