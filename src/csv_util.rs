use crate::kasbon::{days_in_month, employee_key, KasbonRow};
use crate::order_grouping::group_orders_by_customer_day;
use serde_json::Value;
use std::collections::HashMap;

/// Proteksi CSV Injection
pub fn sanitize_for_csv(input: &str) -> String {
    let trimmed = input.trim();
    if let Some(first) = trimmed.chars().next() {
        if matches!(first, '=' | '+' | '-' | '@' | '\t' | '\r') {
            return format!("'{trimmed}");
        }
    }
    trimmed.to_string()
}

pub fn csv_cell(value: &str) -> String {
    let sanitized = sanitize_for_csv(value).replace('"', "\"\"");
    format!("\"{sanitized}\"")
}

/// Format integer with Indonesian dot thousand separators (e.g. 15000 -> "15.000")
pub fn format_rupiah_id(num: i64) -> String {
    let neg = num < 0;
    let digits = num.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if neg {
        out.push('-');
    }
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push('.');
        }
        out.push(ch);
    }
    out
}

fn val_str<'a>(obj: &'a Value, key: &str) -> &'a str {
    obj.get(key).and_then(Value::as_str).unwrap_or("")
}

fn val_i64(obj: &Value, key: &str) -> i64 {
    obj.get(key)
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_f64().map(|f| f as i64))
                .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .unwrap_or(0)
}

pub fn build_orders_csv(orders: &[Value], grouped: bool) -> String {
    let mut user_daily_totals: HashMap<String, i64> = HashMap::new();
    for ord in orders {
        let ek = employee_key(
            val_str(ord, "user_name"),
            val_str(ord, "company"),
            val_str(ord, "division"),
        );
        let od = val_str(ord, "order_date");
        let u_key = serde_json::to_string(&[ek.as_str(), od]).unwrap_or_default();
        *user_daily_totals.entry(u_key).or_insert(0) += val_i64(ord, "total_price");
    }

    let grouped_vec;
    let export_orders: &[Value] = if grouped {
        grouped_vec = group_orders_by_customer_day(orders);
        &grouped_vec
    } else {
        orders
    };

    let mut headers = vec![
        "No",
        "Nomor Pesanan",
        "Tanggal",
        "Hari",
        "Nama Pemesan",
        "Perusahaan",
        "Divisi",
        "Lokasi Makanan",
        "Metode Pembayaran",
        "Catatan / Request",
        "Rincian Menu",
        "Total Harga (Rp)",
        "Total Bayar Harian Pemesan (Rp)",
    ];
    if grouped {
        headers.extend([
            "Jumlah Pesanan",
            "Total Cash / Transfer (Rp)",
            "Total Kasbon (Rp)",
        ]);
    }

    let mut rows: Vec<String> = Vec::with_capacity(export_orders.len() + 1);
    rows.push(headers.join(";"));

    for (index, ord) in export_orders.iter().enumerate() {
        let items_detail = ord
            .get("items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter(|it| {
                        it.is_object() && !it.get("_meta").and_then(Value::as_bool).unwrap_or(false)
                    })
                    .map(|it| {
                        let name = val_str(it, "name");
                        let qty = val_i64(it, "qty");
                        format!("{name} ({qty}x)")
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();

        let ek = employee_key(
            val_str(ord, "user_name"),
            val_str(ord, "company"),
            val_str(ord, "division"),
        );
        let od = val_str(ord, "order_date");
        let u_key = serde_json::to_string(&[ek.as_str(), od]).unwrap_or_default();
        let total_price = val_i64(ord, "total_price");
        let daily_total = *user_daily_totals.get(&u_key).unwrap_or(&total_price);

        let order_number_display = if grouped {
            ord.get("order_numbers")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" | ")
                })
                .unwrap_or_default()
        } else {
            val_str(ord, "order_number").to_string()
        };

        let pm = val_str(ord, "payment_method");
        let pm = if pm.is_empty() { "Cash" } else { pm };
        let notes = val_str(ord, "notes");
        let notes = if notes.is_empty() { "-" } else { notes };

        let mut row = vec![
            (index + 1).to_string(),
            csv_cell(&order_number_display),
            csv_cell(od),
            csv_cell(val_str(ord, "order_day")),
            csv_cell(val_str(ord, "user_name")),
            csv_cell(val_str(ord, "company")),
            csv_cell(val_str(ord, "division")),
            csv_cell(val_str(ord, "location")),
            csv_cell(pm),
            csv_cell(notes),
            csv_cell(&items_detail),
            total_price.to_string(),
            daily_total.to_string(),
        ];

        if grouped {
            row.push(val_i64(ord, "order_count").to_string());
            row.push(val_i64(ord, "cash_total").to_string());
            row.push(val_i64(ord, "kasbon_total").to_string());
        }

        rows.push(row.join(";"));
    }

    format!("\u{FEFF}{}", rows.join("\r\n"))
}

pub fn build_kasbon_csv(users: &[KasbonRow], month: u32, year: i32) -> String {
    let total_days = days_in_month(year, month);
    let mut headers: Vec<String> = vec![
        "No".into(),
        "Nama Pemesan".into(),
        "Perusahaan".into(),
        "Divisi".into(),
    ];
    for day in 1..=total_days {
        headers.push(format!("Tgl {day}"));
    }
    headers.push("Total Kasbon Bulan Ini (Rp)".into());
    headers.push("Sudah Bayar".into());
    headers.push("Tanggal Konfirmasi".into());

    let mut rows: Vec<String> = Vec::with_capacity(users.len() + 1);
    rows.push(
        headers
            .iter()
            .map(|h| csv_cell(h))
            .collect::<Vec<_>>()
            .join(";"),
    );

    for (index, user) in users.iter().enumerate() {
        let mut row: Vec<String> = vec![
            (index + 1).to_string(),
            user.user_name.clone(),
            user.company.clone(),
            user.division.clone(),
        ];
        for day in 1..=total_days {
            let mut parts: Vec<String> = Vec::new();
            if let Some(data) = user.days.get(&day) {
                if data.has_kasbon {
                    parts.push(format!("Kasbon (Rp {})", format_rupiah_id(data.kasbon_amount)));
                }
                if data.has_cash {
                    parts.push(format!("Cash (Rp {})", format_rupiah_id(data.cash_amount)));
                }
            }
            row.push(if parts.is_empty() {
                "-".to_string()
            } else {
                parts.join(" / ")
            });
        }
        row.push(user.total_kasbon.to_string());
        row.push(
            if user.total_kasbon > 0 {
                if user.is_paid {
                    "Sudah bayar"
                } else {
                    "Belum bayar"
                }
            } else {
                "-"
            }
            .to_string(),
        );
        row.push(user.paid_at.clone().unwrap_or_default());

        rows.push(row.iter().map(|v| csv_cell(v)).collect::<Vec<_>>().join(";"));
    }

    format!("\u{FEFF}{}", rows.join("\r\n"))
}
