use crate::error::{problem, ApiError, PgError};
use crate::seed_data::MenuItem;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

pub const INT32_MAX: i64 = 2_147_483_647;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidatedEditItem {
    pub id: String,
    pub qty: i64,
    pub expected_price: i64,
}

#[derive(Debug, Clone)]
pub struct ValidatedOrderEdit {
    pub revision: i64,
    pub items: Vec<ValidatedEditItem>,
    pub user_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ValidatedCustomerEdit {
    pub revision: i64,
    pub user_name: String,
}

pub fn validate_customer_name(value: Option<&Value>) -> Result<String, ApiError> {
    let raw = value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| problem(400, "Nama pelanggan tidak boleh kosong."))?;
    if raw.chars().count() > 255 {
        return Err(problem(400, "Nama pelanggan maksimal 255 karakter."));
    }
    Ok(raw.to_string())
}

pub fn validate_order_customer_edit(body: &Value) -> Result<ValidatedCustomerEdit, ApiError> {
    let revision = exact_safe_integer(body.get("revision"))
        .filter(|&r| r >= 1)
        .ok_or_else(|| problem(400, "Versi pesanan tidak valid. Buka ulang editor."))?;
    let user_name =
        validate_customer_name(body.get("userName").or_else(|| body.get("user_name")))?;
    Ok(ValidatedCustomerEdit {
        revision,
        user_name,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PricedItem {
    pub id: String,
    pub name: String,
    pub price: i64,
    pub qty: i64,
    pub subtotal: i64,
}

#[derive(Debug, Clone)]
pub struct PricedOrderItems {
    pub items: Vec<PricedItem>,
    pub total: i64,
}

fn exact_safe_integer(value: Option<&Value>) -> Option<i64> {
    let v = value?;
    if let Some(i) = v.as_i64() {
        return Some(i);
    }
    if let Some(u) = v.as_u64() {
        return i64::try_from(u).ok();
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
            return Some(f as i64);
        }
    }
    None
}

pub fn validate_order_edit(body: &Value) -> Result<ValidatedOrderEdit, ApiError> {
    let revision = exact_safe_integer(body.get("revision"))
        .filter(|&r| r >= 1)
        .ok_or_else(|| problem(400, "Versi pesanan tidak valid. Buka ulang editor."))?;

    let raw_items = body
        .get("items")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty() && arr.len() <= 50)
        .ok_or_else(|| problem(400, "Pilih antara 1 dan 50 menu."))?;

    let mut seen: HashSet<String> = HashSet::new();
    let mut items = Vec::with_capacity(raw_items.len());

    for item in raw_items {
        if !item.is_object() {
            return Err(problem(
                400,
                "Menu, jumlah (1-999), atau harga pembanding tidak valid.",
            ));
        }
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty() && s.len() <= 50)
            .ok_or_else(|| {
                problem(
                    400,
                    "Menu, jumlah (1-999), atau harga pembanding tidak valid.",
                )
            })?;
        let qty = exact_safe_integer(item.get("qty"))
            .filter(|&q| (1..=999).contains(&q))
            .ok_or_else(|| {
                problem(
                    400,
                    "Menu, jumlah (1-999), atau harga pembanding tidak valid.",
                )
            })?;
        let expected_price = exact_safe_integer(item.get("expectedPrice"))
            .filter(|&p| (0..=INT32_MAX).contains(&p))
            .ok_or_else(|| {
                problem(
                    400,
                    "Menu, jumlah (1-999), atau harga pembanding tidak valid.",
                )
            })?;

        if !seen.insert(id.to_string()) {
            return Err(problem(
                400,
                "Menu yang sama cukup dicatat sekali. Gabungkan jumlahnya.",
            ));
        }

        items.push(ValidatedEditItem {
            id: id.to_string(),
            qty,
            expected_price,
        });
    }

    let user_name = match body.get("userName").or_else(|| body.get("user_name")) {
        Some(v) if !v.is_null() => Some(validate_customer_name(Some(v))?),
        _ => None,
    };

    Ok(ValidatedOrderEdit {
        revision,
        items,
        user_name,
    })
}

pub fn price_edited_items(
    items: &[ValidatedEditItem],
    menus: &[MenuItem],
) -> Result<PricedOrderItems, ApiError> {
    let catalog: HashMap<&str, &MenuItem> = menus.iter().map(|m| (m.id.as_str(), m)).collect();
    let mut total: i64 = 0;
    let mut priced = Vec::with_capacity(items.len());

    for item in items {
        let menu = catalog
            .get(item.id.as_str())
            .copied()
            .filter(|m| m.is_active)
            .ok_or_else(|| {
                problem(
                    422,
                    "Menu tidak tersedia. Muat ulang daftar menu dan pilih pengganti.",
                )
            })?;

        if menu.price < 0 || menu.price != item.expected_price {
            return Err(problem(
                409,
                "Harga menu telah berubah. Muat ulang editor sebelum menyimpan.",
            ));
        }

        let subtotal = menu
            .price
            .checked_mul(item.qty)
            .ok_or_else(|| problem(400, "Total pesanan melebihi batas yang didukung."))?;
        total = total
            .checked_add(subtotal)
            .ok_or_else(|| problem(400, "Total pesanan melebihi batas yang didukung."))?;
        if total > INT32_MAX {
            return Err(problem(400, "Total pesanan melebihi batas yang didukung."));
        }

        priced.push(PricedItem {
            id: menu.id.clone(),
            name: menu.name.clone(),
            price: menu.price,
            qty: item.qty,
            subtotal,
        });
    }

    Ok(PricedOrderItems {
        items: priced,
        total,
    })
}

pub fn price_checkout_items(
    raw_items: &[Value],
    menus: &[MenuItem],
) -> Result<PricedOrderItems, ApiError> {
    if raw_items.is_empty() || raw_items.len() > 50 {
        return Err(problem(400, "Pilih antara 1 dan 50 menu."));
    }

    let catalog: HashMap<&str, &MenuItem> = menus
        .iter()
        .filter(|m| m.is_active)
        .map(|m| (m.id.as_str(), m))
        .collect();

    let mut intent = Vec::with_capacity(raw_items.len());

    for item in raw_items {
        if !item.is_object() {
            return Err(problem(400, "Item pesanan tidak valid."));
        }
        let menu = if let Some(id) = item.get("id").and_then(Value::as_str) {
            catalog.get(id).copied()
        } else {
            let target_name = item.get("name").and_then(Value::as_str).unwrap_or("");
            let matches: Vec<&MenuItem> = menus
                .iter()
                .filter(|m| m.is_active && m.name == target_name)
                .collect();
            if matches.len() == 1 {
                Some(matches[0])
            } else {
                None
            }
        };

        let menu = menu.ok_or_else(|| {
            problem(
                422,
                "Menu tidak tersedia. Muat ulang halaman dan pilih menu kembali.",
            )
        })?;

        // Accept numeric or numeric-string qty like JS Number(item.qty)
        let qty_val = item.get("qty").and_then(|v| {
            if let Some(i) = v.as_i64() {
                Some(Value::from(i))
            } else if let Some(f) = v.as_f64() {
                if f.is_finite() && f.fract() == 0.0 {
                    Some(Value::from(f as i64))
                } else {
                    None
                }
            } else if let Some(s) = v.as_str() {
                s.trim().parse::<i64>().ok().map(Value::from)
            } else {
                None
            }
        });

        intent.push(serde_json::json!({
            "id": menu.id,
            "qty": qty_val,
            "expectedPrice": menu.price
        }));
    }

    let validated = validate_order_edit(&serde_json::json!({
        "revision": 1,
        "items": intent
    }))?;

    price_edited_items(&validated.items, menus)
}

pub fn edit_failure(error: Option<&PgError>) -> ApiError {
    let messages: &[(&str, u16, &str)] = &[
        ("ORDER_NOT_FOUND", 404, "Pesanan tidak ditemukan."),
        (
            "ORDER_EDIT_CONFLICT",
            409,
            "Pesanan telah diubah admin lain. Buka ulang editor untuk melihat versi terbaru.",
        ),
        (
            "ORDER_PRICE_CHANGED",
            409,
            "Harga menu telah berubah. Muat ulang editor sebelum menyimpan.",
        ),
        (
            "ORDER_KASBON_ALREADY_PAID",
            409,
            "Kasbon periode ini sudah lunas. Batalkan status lunas terlebih dahulu sebelum mengedit pesanan.",
        ),
        (
            "ORDER_MENU_UNAVAILABLE",
            422,
            "Menu tidak tersedia. Muat ulang daftar menu dan pilih pengganti.",
        ),
        (
            "ORDER_TOTAL_OVERFLOW",
            400,
            "Total pesanan melebihi batas yang didukung.",
        ),
        ("ORDER_INVALID_ITEMS", 400, "Data perubahan menu tidak valid."),
        (
            "ORDER_DUPLICATE_MENU",
            400,
            "Menu yang sama cukup dicatat sekali.",
        ),
        (
            "ORDER_NO_KASBON",
            409,
            "Tidak ada tagihan kasbon yang dapat dikonfirmasi.",
        ),
    ];

    if let Some(err) = error {
        for &(code, status, message) in messages {
            if err.message.contains(code) {
                return problem(status, message);
            }
        }
        if let Some(pg_code) = err.code.as_deref() {
            if matches!(pg_code, "42703" | "42P01" | "42883" | "PGRST202" | "PGRST205") {
                return problem(
                    503,
                    "Editor pesanan belum tersedia. Jalankan migrasi 007_order_item_editing.sql di Supabase.",
                );
            }
        }
    }

    problem(
        503,
        "Perubahan pesanan belum dapat dikonfirmasi. Muat ulang riwayat sebelum mencoba lagi.",
    )
}
