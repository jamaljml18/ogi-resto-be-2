use crate::error::{problem, ApiError, PgError};
use crate::identity::{exact_identity_pattern, identity_part, normalize_company};
use crate::kasbon::{days_in_month, employee_key, order_employee_key, payment_method, period_bounds};
use crate::order_editing::{
    edit_failure, price_edited_items, validate_order_customer_edit, validate_order_edit,
};
use crate::payment_history::{
    jakarta_date, payment_history_filters, payment_history_id, validate_manual_payment_history,
    validate_payment_history,
};
use crate::seed_data::{initial_menus, sort_menus_naturally, MenuItem, DAYS_OF_WEEK};
use crate::waiting_payments::{
    order_reference, settle_local, settle_matching_local, token_hash, waiting_failure,
    waiting_identity,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use rand::RngCore;
use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct DbConfig {
    pub supabase_url: String,
    pub supabase_key: String,
    pub vercel: bool,
    pub store_path: PathBuf,
}

impl DbConfig {
    pub fn from_env() -> Self {
        let raw_url = std::env::var("SUPABASE_URL").unwrap_or_default();
        let trimmed = raw_url.trim().trim_end_matches('/');
        let lower = trimmed.to_lowercase();
        let clean_url = if lower.ends_with("/rest/v1") {
            trimmed[..trimmed.len() - 8].trim_end_matches('/').to_string()
        } else {
            trimmed.to_string()
        };
        let supabase_key = std::env::var("SUPABASE_KEY").unwrap_or_default().trim().to_string();
        let vercel = std::env::var("VERCEL")
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        let store_path = std::env::var("LOCAL_STORE_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data").join("store.json"));

        Self {
            supabase_url: clean_url,
            supabase_key,
            vercel,
            store_path,
        }
    }

    pub fn is_supabase_configured(&self) -> bool {
        !self.supabase_url.is_empty()
            && !self.supabase_key.is_empty()
            && !self.supabase_url.contains("your-project")
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreatePaymentOptions {
    pub message_id: Option<String>,
    pub manual: bool,
    pub admin: Option<String>,
    pub received_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default)]
pub struct OrderFilters {
    pub search: Option<String>,
    pub company: Option<String>,
    pub division: Option<String>,
    pub location: Option<String>,
    pub date: Option<String>,
    pub day: Option<String>,
    pub start_date: Option<String>,
    pub end_date: Option<String>,
    pub month: Option<String>,
    pub year: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CreateOrderInput {
    pub customer_id: Option<String>,
    pub user_name: String,
    pub company: String,
    pub division: String,
    pub location: String,
    pub items: Value,
    pub total_price: i64,
    pub order_day: String,
    pub order_date: Option<String>,
    pub payment_method: String,
    pub payment_token: Option<String>,
    pub notes: String,
}

struct SupabaseClient {
    http: reqwest::Client,
    rest_base: String,
    key: String,
}

pub struct Db {
    config: DbConfig,
    supabase: Option<SupabaseClient>,
    local_lock: Mutex<()>,
    auto_confirm_waiting: AtomicBool,
}

const WAITING_AUTO_CONFIRM_KEY: &str = "waiting_payment_auto_confirm";

fn is_missing_settings_table(err: &PgError) -> bool {
    matches!(err.code.as_deref(), Some("PGRST205") | Some("42P01"))
        || err.message.contains("app_settings")
        || err.message.contains("Could not find the table")
}

fn enc(value: &str) -> String {
    utf8_percent_encode(value, NON_ALPHANUMERIC).to_string()
}

fn escape_ilike_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn pg_in_list(ids: &[String]) -> String {
    let inner = ids
        .iter()
        .map(|id| {
            let escaped = id.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\"")
        })
        .collect::<Vec<_>>()
        .join(",");
    format!("({inner})")
}

impl SupabaseClient {
    fn new(url: &str, key: &str) -> Result<Self, String> {
        let mut headers = HeaderMap::new();
        let key_hdr = HeaderValue::from_str(key).map_err(|e| e.to_string())?;
        let auth_hdr = HeaderValue::from_str(&format!("Bearer {key}")).map_err(|e| e.to_string())?;
        headers.insert("apikey", key_hdr);
        headers.insert(AUTHORIZATION, auth_hdr);
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            rest_base: format!("{url}/rest/v1"),
            key: key.to_string(),
        })
    }

    async fn parse_response(res: reqwest::Response) -> Result<Value, PgError> {
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        if status.is_success() {
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text)
                .map_err(|e| PgError::new(None, format!("Gagal parsing respons Supabase: {e}")));
        }
        if let Ok(v) = serde_json::from_str::<Value>(&text) {
            let code = v.get("code").and_then(Value::as_str).map(String::from);
            let msg = v
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| v.get("error").and_then(Value::as_str))
                .unwrap_or(&text)
                .to_string();
            return Err(PgError::new(code, msg));
        }
        Err(PgError::new(
            None,
            if text.is_empty() {
                format!("HTTP {}", status.as_u16())
            } else {
                text
            },
        ))
    }

    async fn get(
        &self,
        table: &str,
        params: &[(String, String)],
        range: Option<(usize, usize)>,
    ) -> Result<Value, PgError> {
        let url = build_url(&self.rest_base, table, params);
        let mut req = self.http.get(&url);
        if let Some((start, end)) = range {
            req = req
                .header("Range-Unit", "items")
                .header("Range", format!("{start}-{end}"));
        }
        let res = req
            .send()
            .await
            .map_err(|e| PgError::new(None, e.to_string()))?;
        Self::parse_response(res).await
    }

    async fn post(
        &self,
        table: &str,
        params: &[(String, String)],
        body: &Value,
        prefer: Option<&str>,
    ) -> Result<Value, PgError> {
        let url = build_url(&self.rest_base, table, params);
        let mut req = self
            .http
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .json(body);
        if let Some(p) = prefer {
            req = req.header("Prefer", p);
        }
        let res = req
            .send()
            .await
            .map_err(|e| PgError::new(None, e.to_string()))?;
        Self::parse_response(res).await
    }

    async fn patch(
        &self,
        table: &str,
        params: &[(String, String)],
        body: &Value,
        prefer: Option<&str>,
    ) -> Result<Value, PgError> {
        let url = build_url(&self.rest_base, table, params);
        let mut req = self
            .http
            .patch(&url)
            .header(CONTENT_TYPE, "application/json")
            .json(body);
        if let Some(p) = prefer {
            req = req.header("Prefer", p);
        }
        let res = req
            .send()
            .await
            .map_err(|e| PgError::new(None, e.to_string()))?;
        Self::parse_response(res).await
    }

    async fn delete(&self, table: &str, params: &[(String, String)]) -> Result<(), PgError> {
        let url = build_url(&self.rest_base, table, params);
        let res = self
            .http
            .delete(&url)
            .send()
            .await
            .map_err(|e| PgError::new(None, e.to_string()))?;
        Self::parse_response(res).await?;
        Ok(())
    }

    async fn rpc(&self, fn_name: &str, body: &Value) -> Result<Value, PgError> {
        let url = format!("{}/rpc/{fn_name}", self.rest_base);
        let res = self
            .http
            .post(&url)
            .header(CONTENT_TYPE, "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| PgError::new(None, e.to_string()))?;
        Self::parse_response(res).await
    }
}

fn build_url(base: &str, table: &str, params: &[(String, String)]) -> String {
    if params.is_empty() {
        return format!("{base}/{table}");
    }
    let qs = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");
    format!("{base}/{table}?{qs}")
}

impl Db {
    pub fn new(config: DbConfig) -> Self {
        let supabase = if config.is_supabase_configured() {
            match SupabaseClient::new(&config.supabase_url, &config.supabase_key) {
                Ok(client) => {
                    println!("[Database] Menggunakan koneksi Supabase Cloud PostgreSQL.");
                    Some(client)
                }
                Err(err) => {
                    eprintln!("[Database] Gagal menginisialisasi Supabase client: {err}");
                    None
                }
            }
        } else {
            if config.vercel {
                println!("[Database] Supabase wajib dikonfigurasi di Vercel. Penyimpanan JSON lokal dinonaktifkan.");
            } else {
                println!("[Database] Supabase belum dikonfigurasi. Menggunakan JSON development.");
            }
            None
        };

        Self {
            config,
            supabase,
            local_lock: Mutex::new(()),
            auto_confirm_waiting: AtomicBool::new(false),
        }
    }

    pub fn from_env() -> Self {
        Self::new(DbConfig::from_env())
    }

    fn require_kasbon_backend_key(&self) -> Result<(), ApiError> {
        let Some(sb) = &self.supabase else {
            return Ok(());
        };
        let mut role = String::new();
        if sb.key.starts_with("eyJ") {
            if let Some(seg) = sb.key.split('.').nth(1) {
                if let Ok(decoded) = URL_SAFE_NO_PAD.decode(seg) {
                    if let Ok(val) = serde_json::from_slice::<Value>(&decoded) {
                        if let Some(r) = val.get("role").and_then(Value::as_str) {
                            role = r.to_string();
                        }
                    }
                }
            }
        }
        if role == "anon" || role == "authenticated" || sb.key.starts_with("sb_publishable_") {
            return Err(problem(
                503,
                "SUPABASE_KEY backend memakai key publik. Ganti dengan service_role atau secret key Supabase, lalu restart backend.",
            ));
        }
        Ok(())
    }

    fn ensure_local_store(&self) -> Result<(), ApiError> {
        if self.config.vercel {
            return Err(problem(
                503,
                "Supabase wajib dikonfigurasi di Vercel. Penyimpanan JSON lokal tidak tersedia pada serverless.",
            ));
        }
        if let Some(parent) = self.config.store_path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent)
                    .map_err(|e| ApiError::internal(format!("Gagal membuat folder data: {e}")))?;
            }
        }
        if !self.config.store_path.exists() {
            let menus = initial_menus();
            let mut schedules = Map::new();
            for m in &menus {
                let mut days = Map::new();
                for d in DAYS_OF_WEEK {
                    days.insert(d.to_string(), Value::Bool(true));
                }
                schedules.insert(m.id.clone(), Value::Object(days));
            }
            let initial = json!({
                "menus": menus,
                "schedules": schedules,
                "orders": []
            });
            let pretty = serde_json::to_string_pretty(&initial)
                .map_err(|e| ApiError::internal(e.to_string()))?;
            fs::write(&self.config.store_path, pretty)
                .map_err(|e| ApiError::internal(format!("Gagal menulis store lokal: {e}")))?;
        }
        Ok(())
    }

    fn read_local_store(&self) -> Result<Value, ApiError> {
        self.ensure_local_store()?;
        let raw = fs::read_to_string(&self.config.store_path)
            .map_err(|e| ApiError::internal(format!("Gagal membaca store lokal: {e}")))?;
        match serde_json::from_str::<Value>(&raw) {
            Ok(v) if v.is_object() => Ok(v),
            _ => Ok(json!({
                "menus": initial_menus(),
                "schedules": {},
                "orders": []
            })),
        }
    }

    fn write_local_store(&self, data: &Value) -> Result<(), ApiError> {
        self.ensure_local_store()?;
        let pretty =
            serde_json::to_string_pretty(data).map_err(|e| ApiError::internal(e.to_string()))?;
        fs::write(&self.config.store_path, pretty)
            .map_err(|e| ApiError::internal(format!("Gagal menyimpan store lokal: {e}")))
    }

    fn parse_menus_vec(val: &Value) -> Vec<MenuItem> {
        val.as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| serde_json::from_value::<MenuItem>(v.clone()).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    // =========================================================
    // ORDER ITEM EDITING
    // =========================================================
    pub async fn get_order_for_editing(&self, number: &str) -> Result<Value, ApiError> {
        order_reference(Some(number))?;
        self.require_kasbon_backend_key()?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(edit_failure(None));
        }
        let (order_opt, menus) = if let Some(sb) = &self.supabase {
            let order_params = [
                ("select".into(), "*".into()),
                ("order_number".into(), format!("eq.{}", enc(number))),
                ("limit".into(), "1".into()),
            ];
            let catalog_params = [
                ("select".into(), "id,name,price,category,is_active".into()),
                ("order".into(), "id.asc".into()),
            ];
            let (row_res, catalog_res) = tokio::join!(
                sb.get("orders", &order_params, None),
                sb.get("menus", &catalog_params, None)
            );
            let row_val = row_res.map_err(|e| edit_failure(Some(&e)))?;
            let cat_val = catalog_res.map_err(|e| edit_failure(Some(&e)))?;
            let order = row_val
                .as_array()
                .and_then(|arr| arr.first())
                .cloned();
            if let Some(ref ord) = order {
                let valid_rev = ord
                    .get("revision")
                    .and_then(|v| {
                        v.as_i64()
                            .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
                    })
                    .is_some();
                if !valid_rev {
                    return Err(edit_failure(Some(&PgError::new(
                        Some("42703".into()),
                        "revision missing",
                    ))));
                }
            }
            (order, Self::parse_menus_vec(&cat_val))
        } else {
            let _guard = self.local_lock.lock().await;
            let store = self.read_local_store()?;
            let order = store
                .get("orders")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|r| r.get("order_number").and_then(Value::as_str) == Some(number))
                        .cloned()
                })
                .map(|mut ord| {
                    if let Some(obj) = ord.as_object_mut() {
                        if obj.get("revision").and_then(Value::as_i64).is_none() {
                            obj.insert("revision".to_string(), Value::from(1));
                        }
                    }
                    ord
                });
            let menus = Self::parse_menus_vec(store.get("menus").unwrap_or(&Value::Null));
            (order, menus)
        };

        let Some(order) = order_opt else {
            return Err(problem(404, "Pesanan tidak ditemukan."));
        };
        let active_menus: Vec<MenuItem> = menus.into_iter().filter(|m| m.is_active).collect();
        Ok(json!({ "order": order, "menus": active_menus }))
    }

    async fn ensure_kasbon_unpaid_supabase(
        sb: &SupabaseClient,
        order: &Value,
        new_user_name: Option<&str>,
    ) -> Result<(), ApiError> {
        if payment_method(order) != "Kasbon" {
            return Ok(());
        }
        let period_prefix: String = order
            .get("order_date")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(7)
            .collect();
        if period_prefix.len() < 7 {
            return Ok(());
        }
        let period_month = format!("{period_prefix}-01");
        let old_key = order_employee_key(order);
        let company = order.get("company").and_then(Value::as_str).unwrap_or("");
        let division = order.get("division").and_then(Value::as_str).unwrap_or("");
        let new_key = new_user_name.map(|name| employee_key(name, company, division));

        let paid_rows = sb
            .get(
                "kasbon_payments",
                &[
                    ("select".into(), "user_name,company,division,is_paid".into()),
                    ("period_month".into(), format!("eq.{period_month}")),
                    ("is_paid".into(), "eq.true".into()),
                ],
                None,
            )
            .await
            .map_err(|e| edit_failure(Some(&e)))?;

        let blocked = paid_rows
            .as_array()
            .map(|arr| {
                arr.iter().any(|row| {
                    if !row.get("is_paid").and_then(Value::as_bool).unwrap_or(false) {
                        return false;
                    }
                    let row_key = employee_key(
                        row.get("user_name").and_then(Value::as_str).unwrap_or(""),
                        row.get("company").and_then(Value::as_str).unwrap_or(""),
                        row.get("division").and_then(Value::as_str).unwrap_or(""),
                    );
                    row_key == old_key || new_key.as_deref() == Some(row_key.as_str())
                })
            })
            .unwrap_or(false);

        if blocked {
            return Err(edit_failure(Some(&PgError::new(
                None,
                "ORDER_KASBON_ALREADY_PAID",
            ))));
        }
        Ok(())
    }

    fn ensure_kasbon_unpaid_local(
        store: &Value,
        order: &Value,
        new_user_name: Option<&str>,
    ) -> Result<(), ApiError> {
        if payment_method(order) != "Kasbon" {
            return Ok(());
        }
        let old_key = order_employee_key(order);
        let company = order.get("company").and_then(Value::as_str).unwrap_or("");
        let division = order.get("division").and_then(Value::as_str).unwrap_or("");
        let new_key = new_user_name.map(|name| employee_key(name, company, division));
        let period_month = format!(
            "{}-01",
            order
                .get("order_date")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(7)
                .collect::<String>()
        );
        let already_paid = store
            .get("kasbon_payments")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter().any(|row| {
                    let rk = row.get("employee_key").and_then(Value::as_str);
                    let matches_employee =
                        rk == Some(old_key.as_str()) || (new_key.is_some() && rk == new_key.as_deref());
                    matches_employee
                        && row.get("period_month").and_then(Value::as_str)
                            == Some(period_month.as_str())
                        && row.get("is_paid").and_then(Value::as_bool).unwrap_or(false)
                })
            })
            .unwrap_or(false);
        if already_paid {
            return Err(edit_failure(Some(&PgError::new(
                None,
                "ORDER_KASBON_ALREADY_PAID",
            ))));
        }
        Ok(())
    }

    pub async fn edit_order_customer_name(
        &self,
        number: &str,
        body: &Value,
        admin: &str,
    ) -> Result<Value, ApiError> {
        order_reference(Some(number))?;
        self.require_kasbon_backend_key()?;
        let validated = validate_order_customer_edit(body)?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(edit_failure(None));
        }

        if let Some(sb) = &self.supabase {
            let fetched = sb
                .get(
                    "orders",
                    &[
                        ("select".into(), "*".into()),
                        ("order_number".into(), format!("eq.{}", enc(number))),
                        ("limit".into(), "1".into()),
                    ],
                    None,
                )
                .await
                .map_err(|e| edit_failure(Some(&e)))?;
            let order_snapshot = fetched
                .as_array()
                .and_then(|a| a.first())
                .cloned()
                .ok_or_else(|| problem(404, "Pesanan tidak ditemukan."))?;

            let current_rev = order_snapshot
                .get("revision")
                .and_then(Value::as_i64)
                .unwrap_or(1);
            if current_rev != validated.revision {
                return Err(edit_failure(Some(&PgError::new(
                    None,
                    "ORDER_EDIT_CONFLICT",
                ))));
            }

            Self::ensure_kasbon_unpaid_supabase(sb, &order_snapshot, Some(&validated.user_name))
                .await?;

            let updated = sb
                .patch(
                    "orders",
                    &[
                        ("order_number".into(), format!("eq.{}", enc(number))),
                        ("revision".into(), format!("eq.{}", validated.revision)),
                        ("select".into(), "*".into()),
                    ],
                    &json!({
                        "user_name": validated.user_name,
                        "updated_by": admin
                    }),
                    Some("return=representation"),
                )
                .await
                .map_err(|e| edit_failure(Some(&e)))?;

            let row = updated
                .as_array()
                .and_then(|a| a.first())
                .cloned()
                .ok_or_else(|| {
                    edit_failure(Some(&PgError::new(None, "ORDER_EDIT_CONFLICT")))
                })?;
            return Ok(row);
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let order_idx = store
            .get("orders")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .position(|r| r.get("order_number").and_then(Value::as_str) == Some(number))
            })
            .ok_or_else(|| problem(404, "Pesanan tidak ditemukan."))?;

        let order_snapshot = store["orders"][order_idx].clone();
        let current_rev = order_snapshot
            .get("revision")
            .and_then(Value::as_i64)
            .unwrap_or(1);
        if current_rev != validated.revision {
            return Err(edit_failure(Some(&PgError::new(
                None,
                "ORDER_EDIT_CONFLICT",
            ))));
        }

        Self::ensure_kasbon_unpaid_local(&store, &order_snapshot, Some(&validated.user_name))?;

        let now = Utc::now().to_rfc3339();
        let updated_order = {
            let ord = &mut store["orders"][order_idx];
            if let Some(map) = ord.as_object_mut() {
                map.insert("user_name".to_string(), Value::String(validated.user_name));
                map.insert("revision".to_string(), Value::from(validated.revision + 1));
                map.insert("updated_at".to_string(), Value::String(now));
                map.insert("updated_by".to_string(), Value::String(admin.to_string()));
            }
            ord.clone()
        };

        self.write_local_store(&store)?;
        Ok(updated_order)
    }

    /// Menghapus pesanan dari tabel `orders` beserta audit/atribusi terkait,
    /// serta menyinkronkan/menghapus data `kasbon_payments` pada Kasbon Bulanan.
    pub async fn delete_order(&self, number: &str, admin: &str) -> Result<Value, ApiError> {
        order_reference(Some(number))?;
        self.require_kasbon_backend_key()?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::service_unavailable(
                "Koneksi database belum siap untuk menghapus pesanan.",
            ));
        }

        if let Some(sb) = &self.supabase {
            // Jalur utama: RPC atomik PostgreSQL (migrasi 015)
            match sb
                .rpc(
                    "delete_order_and_sync_kasbon",
                    &json!({
                        "p_order_number": number,
                        "p_actor": admin
                    }),
                )
                .await
            {
                Ok(data) if !data.is_null() => return Ok(data),
                Ok(_) => {
                    return Err(ApiError::from_u16(404, "Pesanan tidak ditemukan."));
                }
                Err(err) => {
                    let msg_upper = err.message.to_uppercase();
                    if msg_upper.contains("ORDER_NOT_FOUND") {
                        return Err(ApiError::from_u16(404, "Pesanan tidak ditemukan."));
                    }
                    // Fallback aman lewat PostgREST bila migrasi 015 belum dijalankan di Supabase
                    let is_missing_rpc = matches!(
                        err.code.as_deref(),
                        Some("PGRST202") | Some("42883")
                    ) || err.message.contains("delete_order_and_sync_kasbon");
                    if !is_missing_rpc {
                        return Err(ApiError::service_unavailable(format!(
                            "Gagal menghapus pesanan: {}",
                            err.message
                        )));
                    }
                }
            }

            // Fallback PostgREST terurut
            let fetched = sb
                .get(
                    "orders",
                    &[
                        ("select".into(), "*".into()),
                        ("order_number".into(), format!("eq.{}", enc(number))),
                        ("limit".into(), "1".into()),
                    ],
                    None,
                )
                .await
                .map_err(|e| ApiError::service_unavailable(e.message))?;
            let Some(order_row) = fetched.as_array().and_then(|a| a.first()).cloned() else {
                return Err(ApiError::from_u16(404, "Pesanan tidak ditemukan."));
            };

            let order_id = order_row
                .get("id")
                .and_then(|v| v.as_i64().map(|n| n.to_string()).or_else(|| v.as_str().map(String::from)))
                .ok_or_else(|| ApiError::internal("ID pesanan tidak valid."))?;

            // 1. Hapus dependensi FK ON DELETE RESTRICT & atribusi ML
            let _ = sb
                .delete("order_item_changes", &[("order_id".into(), format!("eq.{}", enc(&order_id)))])
                .await;
            let _ = sb
                .delete("ml_order_attributions", &[("order_number".into(), format!("eq.{}", enc(number)))])
                .await;
            let _ = sb
                .delete(
                    "ml_recommendation_events",
                    &[
                        ("event_type".into(), "eq.purchase".into()),
                        ("order_number".into(), format!("eq.{}", enc(number))),
                    ],
                )
                .await;

            // 2. Hapus pesanan dari public.orders
            sb.delete("orders", &[("id".into(), format!("eq.{}", enc(&order_id)))])
                .await
                .map_err(|e| ApiError::service_unavailable(format!("Gagal menghapus pesanan: {}", e.message)))?;

            // 3. Sinkronkan Kasbon Bulanan apabila pesanan adalah Kasbon
            let is_kasbon = order_row
                .get("payment_method")
                .and_then(Value::as_str)
                .map(|m| m.eq_ignore_ascii_case("Kasbon"))
                .unwrap_or(false);
            let mut remaining_kasbon: i64 = 0;
            let mut kasbon_deleted = false;

            if is_kasbon {
                let order_date = order_row
                    .get("order_date")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if order_date.len() >= 7 {
                    let year = &order_date[0..4];
                    let month = &order_date[5..7];
                    if let Ok(bounds) = period_bounds(Some(month), Some(year)) {
                        let emp_key = order_employee_key(&order_row);
                        let month_orders = sb
                            .get(
                                "orders",
                                &[
                                    ("select".into(), "user_name,company,division,total_price,payment_method,order_date".into()),
                                    ("payment_method".into(), "eq.Kasbon".into()),
                                    ("order_date".into(), format!("gte.{}", bounds.period)),
                                    ("order_date".into(), format!("lt.{}", bounds.next_month)),
                                ],
                                None,
                            )
                            .await
                            .ok()
                            .and_then(|v| v.as_array().cloned())
                            .unwrap_or_default();

                        remaining_kasbon = month_orders
                            .iter()
                            .filter(|o| order_employee_key(o) == emp_key)
                            .map(|o| o.get("total_price").and_then(Value::as_i64).unwrap_or(0))
                            .sum();

                        if remaining_kasbon <= 0 {
                            let _ = sb
                                .delete(
                                    "kasbon_payments",
                                    &[
                                        ("employee_key".into(), format!("eq.{}", enc(&emp_key))),
                                        ("period_month".into(), format!("eq.{}", enc(&bounds.period))),
                                    ],
                                )
                                .await;
                            kasbon_deleted = true;
                        } else {
                            let _ = sb
                                .patch(
                                    "kasbon_payments",
                                    &[
                                        ("employee_key".into(), format!("eq.{}", enc(&emp_key))),
                                        ("period_month".into(), format!("eq.{}", enc(&bounds.period))),
                                    ],
                                    &json!({
                                        "kasbon_amount": remaining_kasbon,
                                        "updated_at": Utc::now().to_rfc3339(),
                                        "updated_by": admin
                                    }),
                                    None,
                                )
                                .await;
                        }
                    }
                }
            }

            return Ok(json!({
                "deleted": true,
                "order": order_row,
                "is_kasbon": is_kasbon,
                "remaining_kasbon": remaining_kasbon,
                "kasbon_record_deleted": kasbon_deleted
            }));
        }

        // Mode Local JSON Store (development & automated tests)
        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let order_idx = store
            .get("orders")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .position(|o| o.get("order_number").and_then(Value::as_str) == Some(number))
            })
            .ok_or_else(|| ApiError::from_u16(404, "Pesanan tidak ditemukan."))?;

        let removed = store["orders"]
            .as_array_mut()
            .unwrap()
            .remove(order_idx);

        if let Some(arr) = store.get_mut("order_item_changes").and_then(Value::as_array_mut) {
            arr.retain(|c| c.get("order_number").and_then(Value::as_str) != Some(number));
        }
        if let Some(arr) = store.get_mut("ml_order_attributions").and_then(Value::as_array_mut) {
            arr.retain(|c| c.get("order_number").and_then(Value::as_str) != Some(number));
        }
        if let Some(arr) = store.get_mut("ml_recommendation_events").and_then(Value::as_array_mut) {
            arr.retain(|e| {
                !(e.get("event_type").and_then(Value::as_str) == Some("purchase")
                    && e.get("order_number").and_then(Value::as_str) == Some(number))
            });
        }

        let is_kasbon = removed
            .get("payment_method")
            .and_then(Value::as_str)
            .map(|m| m.eq_ignore_ascii_case("Kasbon"))
            .unwrap_or(false);
        let mut remaining_kasbon: i64 = 0;
        let mut kasbon_deleted = false;

        if is_kasbon {
            let order_date = removed
                .get("order_date")
                .and_then(Value::as_str)
                .unwrap_or("");
            if order_date.len() >= 7 {
                let year = &order_date[0..4];
                let month = &order_date[5..7];
                if let Ok(bounds) = period_bounds(Some(month), Some(year)) {
                    let emp_key = order_employee_key(&removed);
                    remaining_kasbon = store
                        .get("orders")
                        .and_then(Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter(|o| {
                                    o.get("payment_method")
                                        .and_then(Value::as_str)
                                        .map(|m| m.eq_ignore_ascii_case("Kasbon"))
                                        .unwrap_or(false)
                                        && o.get("order_date")
                                            .and_then(Value::as_str)
                                            .map(|d| d >= bounds.period.as_str() && d < bounds.next_month.as_str())
                                            .unwrap_or(false)
                                        && order_employee_key(o) == emp_key
                                })
                                .map(|o| o.get("total_price").and_then(Value::as_i64).unwrap_or(0))
                                .sum()
                        })
                        .unwrap_or(0);

                    if let Some(kp_arr) = store
                        .get_mut("kasbon_payments")
                        .and_then(Value::as_array_mut)
                    {
                        if remaining_kasbon <= 0 {
                            kp_arr.retain(|p| {
                                !(p.get("employee_key").and_then(Value::as_str) == Some(emp_key.as_str())
                                    && p.get("period_month").and_then(Value::as_str)
                                        == Some(bounds.period.as_str()))
                            });
                            kasbon_deleted = true;
                        } else {
                            let now = Utc::now().to_rfc3339();
                            for p in kp_arr.iter_mut() {
                                if p.get("employee_key").and_then(Value::as_str) == Some(emp_key.as_str())
                                    && p.get("period_month").and_then(Value::as_str)
                                        == Some(bounds.period.as_str())
                                {
                                    p["kasbon_amount"] = json!(remaining_kasbon);
                                    p["updated_at"] = json!(now);
                                    p["updated_by"] = json!(admin);
                                }
                            }
                        }
                    }
                }
            }
        }

        self.write_local_store(&store)?;
        Ok(json!({
            "deleted": true,
            "order": removed,
            "is_kasbon": is_kasbon,
            "remaining_kasbon": remaining_kasbon,
            "kasbon_record_deleted": kasbon_deleted
        }))
    }

    pub async fn edit_order_items(
        &self,
        number: &str,
        body: &Value,
        admin: &str,
    ) -> Result<Value, ApiError> {
        order_reference(Some(number))?;
        self.require_kasbon_backend_key()?;
        let validated = validate_order_edit(body)?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(edit_failure(None));
        }
        if let Some(sb) = &self.supabase {
            if let Some(ref new_name) = validated.user_name {
                let fetched = sb
                    .get(
                        "orders",
                        &[
                            ("select".into(), "order_number,user_name,company,division,order_date,payment_method,revision".into()),
                            ("order_number".into(), format!("eq.{}", enc(number))),
                            ("limit".into(), "1".into()),
                        ],
                        None,
                    )
                    .await
                    .map_err(|e| edit_failure(Some(&e)))?;
                if let Some(snapshot) = fetched.as_array().and_then(|a| a.first()) {
                    Self::ensure_kasbon_unpaid_supabase(sb, snapshot, Some(new_name)).await?;
                }
            }
            let data = sb
                .rpc(
                    "edit_order_items",
                    &json!({
                        "p_order_number": number,
                        "p_expected_revision": validated.revision,
                        "p_items": validated.items,
                        "p_actor": admin
                    }),
                )
                .await
                .map_err(|e| edit_failure(Some(&e)))?;
            if data.is_null() {
                return Err(edit_failure(None));
            }
            if let Some(ref new_name) = validated.user_name {
                let current_name = data
                    .get("user_name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                if current_name != new_name.as_str() {
                    let next_rev = data
                        .get("revision")
                        .and_then(Value::as_i64)
                        .unwrap_or(validated.revision + 1);
                    let patched = sb
                        .patch(
                            "orders",
                            &[
                                ("order_number".into(), format!("eq.{}", enc(number))),
                                ("revision".into(), format!("eq.{next_rev}")),
                                ("select".into(), "*".into()),
                            ],
                            &json!({
                                "user_name": new_name,
                                "updated_by": admin
                            }),
                            Some("return=representation"),
                        )
                        .await
                        .map_err(|e| edit_failure(Some(&e)))?;
                    if let Some(row) = patched.as_array().and_then(|a| a.first()).cloned() {
                        return Ok(row);
                    }
                    return Err(edit_failure(Some(&PgError::new(
                        None,
                        "ORDER_EDIT_CONFLICT",
                    ))));
                }
            }
            return Ok(data);
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let menus = Self::parse_menus_vec(store.get("menus").unwrap_or(&Value::Null));

        let order_idx = store
            .get("orders")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .position(|r| r.get("order_number").and_then(Value::as_str) == Some(number))
            })
            .ok_or_else(|| problem(404, "Pesanan tidak ditemukan."))?;

        let order_snapshot = store["orders"][order_idx].clone();
        let current_rev = order_snapshot
            .get("revision")
            .and_then(Value::as_i64)
            .unwrap_or(1);
        if current_rev != validated.revision {
            return Err(edit_failure(Some(&PgError::new(
                None,
                "ORDER_EDIT_CONFLICT",
            ))));
        }

        Self::ensure_kasbon_unpaid_local(&store, &order_snapshot, validated.user_name.as_deref())?;

        let priced = price_edited_items(&validated.items, &menus)?;
        let now = Utc::now().to_rfc3339();
        let after_items_val =
            serde_json::to_value(&priced.items).map_err(|e| ApiError::internal(e.to_string()))?;

        let change_entry = json!({
            "order_id": order_snapshot.get("id").cloned().unwrap_or(Value::Null),
            "order_number": number,
            "before_items": order_snapshot.get("items").cloned().unwrap_or(json!([])),
            "after_items": after_items_val,
            "before_total": order_snapshot.get("total_price").cloned().unwrap_or(json!(0)),
            "after_total": priced.total,
            "edited_by": admin,
            "edited_at": now
        });

        if store.get("order_item_changes").and_then(Value::as_array).is_none() {
            if let Some(obj) = store.as_object_mut() {
                obj.insert("order_item_changes".to_string(), json!([]));
            }
        }
        if let Some(changes) = store
            .get_mut("order_item_changes")
            .and_then(Value::as_array_mut)
        {
            changes.push(change_entry);
        }

        let updated_order = {
            let ord = &mut store["orders"][order_idx];
            if let Some(map) = ord.as_object_mut() {
                if let Some(new_name) = validated.user_name {
                    map.insert("user_name".to_string(), Value::String(new_name));
                }
                map.insert("items".to_string(), after_items_val);
                map.insert("total_price".to_string(), Value::from(priced.total));
                map.insert("revision".to_string(), Value::from(validated.revision + 1));
                map.insert("updated_at".to_string(), Value::String(now));
                map.insert("updated_by".to_string(), Value::String(admin.to_string()));
            }
            ord.clone()
        };

        self.write_local_store(&store)?;
        Ok(updated_order)
    }

    // =========================================================
    // WAITING PAYMENTS
    // =========================================================
    pub async fn get_waiting_auto_confirm(&self) -> bool {
        if let Some(sb) = &self.supabase {
            match sb
                .get(
                    "app_settings",
                    &[
                        ("select".into(), "value".into()),
                        ("key".into(), format!("eq.{WAITING_AUTO_CONFIRM_KEY}")),
                    ],
                    Some((0, 0)),
                )
                .await
            {
                Ok(data) => {
                    let enabled = data
                        .as_array()
                        .and_then(|arr| arr.first())
                        .and_then(|row| row.get("value"))
                        .and_then(|v| v.get("enabled"))
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    self.auto_confirm_waiting.store(enabled, Ordering::Relaxed);
                    return enabled;
                }
                Err(_) => {
                    return self.auto_confirm_waiting.load(Ordering::Relaxed);
                }
            }
        }

        let _guard = self.local_lock.lock().await;
        let enabled = self
            .read_local_store()
            .ok()
            .and_then(|store| {
                store
                    .get("app_settings")
                    .and_then(|s| s.get(WAITING_AUTO_CONFIRM_KEY))
                    .and_then(|entry| entry.get("enabled"))
                    .and_then(Value::as_bool)
            })
            .unwrap_or(false);
        self.auto_confirm_waiting.store(enabled, Ordering::Relaxed);
        enabled
    }

    pub async fn set_waiting_auto_confirm(
        &self,
        enabled: bool,
        admin: &str,
    ) -> Result<Value, ApiError> {
        self.require_kasbon_backend_key()?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(waiting_failure(None));
        }

        let now = Utc::now().to_rfc3339();
        let actor = if admin.trim().is_empty() {
            "admin"
        } else {
            admin.trim()
        };
        let mut persisted = true;

        if let Some(sb) = &self.supabase {
            let row = json!({
                "key": WAITING_AUTO_CONFIRM_KEY,
                "value": { "enabled": enabled },
                "updated_at": now,
                "updated_by": actor
            });
            match sb
                .post(
                    "app_settings",
                    &[("on_conflict".into(), "key".into())],
                    &row,
                    Some("resolution=merge-duplicates,return=representation"),
                )
                .await
            {
                Ok(_) => {}
                Err(err) if is_missing_settings_table(&err) => {
                    persisted = false;
                }
                Err(err) => return Err(waiting_failure(Some(&err))),
            }
        } else {
            let _guard = self.local_lock.lock().await;
            let mut store = self.read_local_store()?;
            if store.get("app_settings").and_then(Value::as_object).is_none() {
                store["app_settings"] = json!({});
            }
            if let Some(settings) = store["app_settings"].as_object_mut() {
                settings.insert(
                    WAITING_AUTO_CONFIRM_KEY.to_string(),
                    json!({
                        "enabled": enabled,
                        "updated_at": now,
                        "updated_by": actor
                    }),
                );
            }
            self.write_local_store(&store)?;
        }

        self.auto_confirm_waiting.store(enabled, Ordering::Relaxed);

        let mut auto_settled_count: usize = 0;
        if enabled {
            let pending_numbers: Vec<String> = if let Some(sb) = &self.supabase {
                let data = sb
                    .get(
                        "waiting_payments",
                        &[
                            ("select".into(), "order_number".into()),
                            ("order".into(), "created_at.asc,id.asc".into()),
                        ],
                        None,
                    )
                    .await
                    .map_err(|e| waiting_failure(Some(&e)))?;
                data.as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|row| {
                                row.get("order_number")
                                    .and_then(Value::as_str)
                                    .map(String::from)
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            } else {
                let _guard = self.local_lock.lock().await;
                let store = self.read_local_store()?;
                store
                    .get("waiting_payments")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|row| {
                                row.get("order_number")
                                    .and_then(Value::as_str)
                                    .map(String::from)
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };

            let settle_actor = format!("auto-confirm:{actor}");
            for ord_num in pending_numbers {
                match self
                    .settle_waiting_payment(&ord_num, "pay", &settle_actor)
                    .await
                {
                    Ok(res) => {
                        if res.get("status").and_then(Value::as_str) == Some("paid") {
                            auto_settled_count += 1;
                        }
                    }
                    Err(err) if err.status == axum::http::StatusCode::NOT_FOUND
                        || err.status == axum::http::StatusCode::CONFLICT =>
                    {
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        Ok(json!({
            "success": true,
            "autoConfirm": enabled,
            "autoSettledCount": auto_settled_count,
            "persisted": persisted
        }))
    }

    pub async fn get_waiting_payments(&self, page: usize) -> Result<Value, ApiError> {
        self.require_kasbon_backend_key()?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(waiting_failure(None));
        }
        let auto_confirm = self.get_waiting_auto_confirm().await;
        let offset = (page.saturating_sub(1)) * 50;
        let rows: Vec<Value> = if let Some(sb) = &self.supabase {
            let data = sb
                .get(
                    "waiting_payments",
                    &[
                        (
                            "select".into(),
                            "id,order_number,user_name,company,division,location,items,total_price,order_day,order_date,payment_method,notes,created_at".into(),
                        ),
                        ("order".into(), "created_at.desc,id.desc".into()),
                    ],
                    Some((offset, offset + 50)),
                )
                .await
                .map_err(|e| waiting_failure(Some(&e)))?;
            data.as_array().cloned().unwrap_or_default()
        } else {
            let _guard = self.local_lock.lock().await;
            let store = self.read_local_store()?;
            let mut list = store
                .get("waiting_payments")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            list.sort_by(|a, b| {
                let ca = a.get("created_at").and_then(Value::as_str).unwrap_or("");
                let cb = b.get("created_at").and_then(Value::as_str).unwrap_or("");
                cb.cmp(ca).then_with(|| {
                    let ia = a.get("id").and_then(Value::as_i64).unwrap_or(0);
                    let ib = b.get("id").and_then(Value::as_i64).unwrap_or(0);
                    ib.cmp(&ia)
                })
            });
            list.into_iter().skip(offset).take(51).collect()
        };

        let has_more = rows.len() > 50;
        let payments: Vec<Value> = rows.into_iter().take(50).collect();
        Ok(json!({
            "payments": payments,
            "hasMore": has_more,
            "page": page,
            "autoConfirm": auto_confirm
        }))
    }

    pub async fn settle_waiting_payment(
        &self,
        number: &str,
        action: &str,
        actor: &str,
    ) -> Result<Value, ApiError> {
        order_reference(Some(number))?;
        if action != "pay" && action != "delete" {
            return Err(problem(400, "Aksi pembayaran tidak valid."));
        }
        self.require_kasbon_backend_key()?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(waiting_failure(None));
        }
        if let Some(sb) = &self.supabase {
            let data = sb
                .rpc(
                    "settle_waiting_order",
                    &json!({
                        "p_order_number": number,
                        "p_action": action,
                        "p_admin": actor
                    }),
                )
                .await
                .map_err(|e| waiting_failure(Some(&e)))?;
            if data.is_null() {
                return Err(waiting_failure(None));
            }
            return Ok(data);
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let result = settle_local(&mut store, number, action, actor)?;
        self.write_local_store(&store)?;
        Ok(result)
    }

    pub async fn get_order_payment_status(
        &self,
        number: &str,
        token: Option<&str>,
    ) -> Result<Value, ApiError> {
        order_reference(Some(number))?;
        let hash = token_hash(token)?;
        self.require_kasbon_backend_key()?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(waiting_failure(None));
        }
        let row = if let Some(sb) = &self.supabase {
            let data = sb
                .get(
                    "order_payment_status",
                    &[
                        ("select".into(), "status,updated_at".into()),
                        ("order_number".into(), format!("eq.{}", enc(number))),
                        ("status_token_hash".into(), format!("eq.{}", enc(&hash))),
                        ("limit".into(), "1".into()),
                    ],
                    None,
                )
                .await
                .map_err(|e| waiting_failure(Some(&e)))?;
            data.as_array().and_then(|arr| arr.first()).cloned()
        } else {
            let _guard = self.local_lock.lock().await;
            let store = self.read_local_store()?;
            store
                .get("order_payment_status")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|v| {
                            v.get("order_number").and_then(Value::as_str) == Some(number)
                                && v.get("status_token_hash").and_then(Value::as_str)
                                    == Some(hash.as_str())
                        })
                        .cloned()
                })
        };

        let Some(row) = row else {
            return Err(problem(404, "Status pesanan tidak ditemukan."));
        };
        let status = row
            .get("status")
            .and_then(Value::as_str)
            .filter(|s| matches!(*s, "waiting" | "paid" | "deleted"))
            .ok_or_else(|| waiting_failure(None))?;

        Ok(json!({
            "order_number": number,
            "status": status,
            "updated_at": row.get("updated_at").cloned().unwrap_or(Value::Null)
        }))
    }

    // =========================================================
    // PAYMENT HISTORY
    // =========================================================
    pub async fn get_payment_history(
        &self,
        page: usize,
        raw_filters: &HashMap<String, String>,
    ) -> Result<Value, ApiError> {
        self.require_kasbon_backend_key()?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::service_unavailable("Koneksi Supabase tidak tersedia."));
        }
        let filters = payment_history_filters(raw_filters)?;
        let offset = (page.saturating_sub(1)) * 50;

        let payments: Vec<Value> = if let Some(sb) = &self.supabase {
            let mut params = vec![
                (
                    "select".into(),
                    "id,user_name,company,division,payment_date,created_at,whatsapp_message_id,updated_at,updated_by".into(),
                ),
                ("deleted_at".into(), "is.null".into()),
                ("order".into(), "payment_date.desc,id.desc".into()),
            ];
            if let Some(ref s) = filters.search {
                let pat = format!("%{}%", escape_ilike_literal(s));
                params.push(("user_name".into(), format!("ilike.{}", enc(&pat))));
            }
            if let Some(ref c) = filters.company {
                params.push((
                    "company".into(),
                    format!("imatch.{}", enc(&exact_identity_pattern(c))),
                ));
            }
            if let Some(ref d) = filters.division {
                params.push((
                    "division".into(),
                    format!("imatch.{}", enc(&exact_identity_pattern(d))),
                ));
            }
            if let Some(ref sd) = filters.start_date {
                params.push(("payment_date".into(), format!("gte.{}", enc(sd))));
            }
            if let Some(ref ed) = filters.end_date {
                params.push(("payment_date".into(), format!("lte.{}", enc(ed))));
            }
            let data = sb
                .get("history_payments", &params, Some((offset, offset + 50)))
                .await
                .map_err(|e| ApiError::service_unavailable(e.message))?;
            data.as_array().cloned().unwrap_or_default()
        } else {
            let _guard = self.local_lock.lock().await;
            let store = self.read_local_store()?;
            let mut list: Vec<Value> = store
                .get("history_payments")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter(|p| {
                    let deleted = p
                        .get("deleted_at")
                        .map(|v| !v.is_null() && v.as_str() != Some(""))
                        .unwrap_or(false);
                    if deleted {
                        return false;
                    }
                    if let Some(ref s) = filters.search {
                        let name = p
                            .get("user_name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_lowercase();
                        if !name.contains(&s.to_lowercase()) {
                            return false;
                        }
                    }
                    if let Some(ref c) = filters.company {
                        let pc = p.get("company").and_then(Value::as_str).unwrap_or("");
                        if identity_part(pc) != identity_part(c) {
                            return false;
                        }
                    }
                    if let Some(ref d) = filters.division {
                        let pd = p.get("division").and_then(Value::as_str).unwrap_or("");
                        if identity_part(pd) != identity_part(d) {
                            return false;
                        }
                    }
                    let pd = p.get("payment_date").and_then(Value::as_str).unwrap_or("");
                    if let Some(ref sd) = filters.start_date {
                        if pd < sd.as_str() {
                            return false;
                        }
                    }
                    if let Some(ref ed) = filters.end_date {
                        if pd > ed.as_str() {
                            return false;
                        }
                    }
                    true
                })
                .collect();

            list.sort_by(|a, b| {
                let da = a.get("payment_date").and_then(Value::as_str).unwrap_or("");
                let db = b.get("payment_date").and_then(Value::as_str).unwrap_or("");
                db.cmp(da).then_with(|| {
                    let ia = a.get("id").and_then(Value::as_i64).unwrap_or(0);
                    let ib = b.get("id").and_then(Value::as_i64).unwrap_or(0);
                    ib.cmp(&ia)
                })
            });
            list.into_iter().skip(offset).take(51).collect()
        };

        let has_more = payments.len() > 50;
        let sliced: Vec<Value> = payments.into_iter().take(50).collect();
        Ok(json!({ "payments": sliced, "hasMore": has_more, "page": page }))
    }

    pub async fn create_payment_history(
        &self,
        input: &Value,
        opts: CreatePaymentOptions,
    ) -> Result<Option<Value>, ApiError> {
        self.require_kasbon_backend_key()?;
        let received_date = opts.received_at.unwrap_or_else(Utc::now);
        let mut record = if opts.manual {
            validate_manual_payment_history(input)?
        } else {
            validate_payment_history(input, received_date)?
        };
        if opts.manual {
            record.updated_by = opts.admin.clone();
        }
        if let Some(ref msg_id) = opts.message_id {
            if msg_id.is_empty() || msg_id.len() > 255 {
                return Err(problem(400, "ID pesan WhatsApp tidak valid."));
            }
            record.whatsapp_message_id = Some(msg_id.clone());
        }
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::service_unavailable("Koneksi Supabase tidak tersedia."));
        }

        let record_val =
            serde_json::to_value(&record).map_err(|e| ApiError::internal(e.to_string()))?;

        if let Some(sb) = &self.supabase {
            let actor = if opts.manual {
                opts.admin.as_deref().unwrap_or("admin")
            } else {
                "WhatsApp"
            };
            let data = sb
                .rpc(
                    "record_payment_and_settle_waiting",
                    &json!({
                        "p_record": record_val,
                        "p_message_id": opts.message_id,
                        "p_received_at": received_date.to_rfc3339(),
                        "p_actor": actor
                    }),
                )
                .await
                .map_err(|e| waiting_failure(Some(&e)))?;
            if data.is_null() {
                return Ok(None);
            }
            return Ok(Some(data));
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if store.get("history_payments").and_then(Value::as_array).is_none() {
            if let Some(obj) = store.as_object_mut() {
                obj.insert("history_payments".to_string(), json!([]));
            }
        }
        if let Some(ref msg_id) = opts.message_id {
            let exists = store["history_payments"]
                .as_array()
                .map(|arr| {
                    arr.iter().any(|p| {
                        p.get("whatsapp_message_id").and_then(Value::as_str)
                            == Some(msg_id.as_str())
                    })
                })
                .unwrap_or(false);
            if exists {
                return Ok(None);
            }
        }

        let next_id = store["history_payments"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| r.get("id").and_then(Value::as_i64))
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
            + 1;

        let mut payment = record_val.clone();
        if let Some(obj) = payment.as_object_mut() {
            obj.insert("id".to_string(), Value::from(next_id));
            obj.insert("created_at".to_string(), Value::String(Utc::now().to_rfc3339()));
        }

        if let Some(arr) = store
            .get_mut("history_payments")
            .and_then(Value::as_array_mut)
        {
            arr.push(payment.clone());
        }

        let actor = if opts.manual {
            opts.admin.as_deref().unwrap_or("admin")
        } else {
            "WhatsApp"
        };
        let settled =
            settle_matching_local(&mut store, &record_val, next_id, received_date, actor)?;

        self.write_local_store(&store)?;
        if let Some(obj) = payment.as_object_mut() {
            obj.insert(
                "settled_orders".to_string(),
                Value::Array(settled.into_iter().map(Value::String).collect()),
            );
        }
        Ok(Some(payment))
    }

    pub async fn update_payment_history(
        &self,
        id: &str,
        input: &Value,
        admin: Option<&str>,
    ) -> Result<Value, ApiError> {
        self.require_kasbon_backend_key()?;
        payment_history_id(id)?;
        let validated = validate_manual_payment_history(input)?;
        let now = Utc::now().to_rfc3339();
        let record = json!({
            "user_name": validated.user_name,
            "company": validated.company,
            "division": validated.division,
            "payment_date": validated.payment_date,
            "updated_at": now,
            "updated_by": admin
        });
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::service_unavailable("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            let data = sb
                .patch(
                    "history_payments",
                    &[
                        ("id".into(), format!("eq.{}", enc(id))),
                        ("deleted_at".into(), "is.null".into()),
                    ],
                    &record,
                    Some("return=representation"),
                )
                .await
                .map_err(|e| ApiError::service_unavailable(e.message))?;
            if let Some(row) = data.as_array().and_then(|arr| arr.first()) {
                return Ok(row.clone());
            }
            return Err(problem(
                404,
                "Riwayat pembayaran tidak ditemukan atau sudah dihapus.",
            ));
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let found = store
            .get_mut("history_payments")
            .and_then(Value::as_array_mut)
            .and_then(|arr| {
                arr.iter_mut().find(|row| {
                    let row_id = row.get("id").map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    });
                    let deleted = row
                        .get("deleted_at")
                        .map(|v| !v.is_null() && v.as_str() != Some(""))
                        .unwrap_or(false);
                    row_id.as_deref() == Some(id) && !deleted
                })
            })
            .map(|row| {
                if let (Some(dst), Some(src)) = (row.as_object_mut(), record.as_object()) {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                row.clone()
            });

        if let Some(updated) = found {
            self.write_local_store(&store)?;
            return Ok(updated);
        }
        Err(problem(
            404,
            "Riwayat pembayaran tidak ditemukan atau sudah dihapus.",
        ))
    }

    pub async fn delete_payment_history(
        &self,
        id: &str,
        admin: Option<&str>,
    ) -> Result<Value, ApiError> {
        self.require_kasbon_backend_key()?;
        payment_history_id(id)?;
        let now = Utc::now().to_rfc3339();
        let record = json!({
            "deleted_at": now,
            "updated_at": now,
            "updated_by": admin
        });
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::service_unavailable("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            let data = sb
                .patch(
                    "history_payments",
                    &[
                        ("id".into(), format!("eq.{}", enc(id))),
                        ("deleted_at".into(), "is.null".into()),
                        ("select".into(), "id".into()),
                    ],
                    &record,
                    Some("return=representation"),
                )
                .await
                .map_err(|e| ApiError::service_unavailable(e.message))?;
            if let Some(row) = data.as_array().and_then(|arr| arr.first()) {
                return Ok(row.clone());
            }
            return Err(problem(
                404,
                "Riwayat pembayaran tidak ditemukan atau sudah dihapus.",
            ));
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let found_id = store
            .get_mut("history_payments")
            .and_then(Value::as_array_mut)
            .and_then(|arr| {
                arr.iter_mut().find(|row| {
                    let row_id = row.get("id").map(|v| match v {
                        Value::String(s) => s.clone(),
                        other => other.to_string(),
                    });
                    let deleted = row
                        .get("deleted_at")
                        .map(|v| !v.is_null() && v.as_str() != Some(""))
                        .unwrap_or(false);
                    row_id.as_deref() == Some(id) && !deleted
                })
            })
            .map(|row| {
                if let (Some(dst), Some(src)) = (row.as_object_mut(), record.as_object()) {
                    for (k, v) in src {
                        dst.insert(k.clone(), v.clone());
                    }
                }
                row.get("id").cloned().unwrap_or(Value::Null)
            });

        if let Some(pid) = found_id {
            self.write_local_store(&store)?;
            return Ok(json!({ "id": pid }));
        }
        Err(problem(
            404,
            "Riwayat pembayaran tidak ditemukan atau sudah dihapus.",
        ))
    }

    // =========================================================
    // KASBON
    // =========================================================
    pub async fn get_kasbon_orders(
        &self,
        month: Option<&str>,
        year: Option<&str>,
        company: Option<&str>,
        division: Option<&str>,
    ) -> Result<Vec<Value>, ApiError> {
        let norm_company = company.map(normalize_company);
        let bounds = period_bounds(month, year)?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::service_unavailable("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            let mut orders: Vec<Value> = Vec::new();
            let mut offset = 0usize;
            loop {
                let mut params = vec![
                    ("select".into(), "*".into()),
                    ("order_date".into(), format!("gte.{}", enc(&bounds.period))),
                    ("order_date".into(), format!("lt.{}", enc(&bounds.next_month))),
                    ("order".into(), "id.asc".into()),
                ];
                if let Some(ref c) = norm_company {
                    if !c.is_empty() && c != "Semua" {
                        params.push((
                            "company".into(),
                            format!("imatch.{}", enc(&exact_identity_pattern(c))),
                        ));
                    }
                }
                if let Some(d) = division {
                    if !d.is_empty() && d != "Semua" {
                        params.push((
                            "division".into(),
                            format!("imatch.{}", enc(&exact_identity_pattern(d))),
                        ));
                    }
                }
                let data = sb
                    .get("orders", &params, Some((offset, offset + 999)))
                    .await
                    .map_err(|e| ApiError::service_unavailable(e.message))?;
                let batch = data.as_array().cloned().unwrap_or_default();
                let count = batch.len();
                orders.extend(batch);
                if count < 1000 {
                    break;
                }
                offset += 1000;
            }
            return Ok(orders);
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let filtered = store
            .get("orders")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|order| {
                let od = order.get("order_date").and_then(Value::as_str).unwrap_or("");
                if od < bounds.period.as_str() || od >= bounds.next_month.as_str() {
                    return false;
                }
                if let Some(ref c) = norm_company {
                    if !c.is_empty() && c != "Semua" {
                        let oc = order.get("company").and_then(Value::as_str).unwrap_or("");
                        if identity_part(oc) != identity_part(c) {
                            return false;
                        }
                    }
                }
                if let Some(d) = division {
                    if !d.is_empty() && d != "Semua" {
                        let od_div = order.get("division").and_then(Value::as_str).unwrap_or("");
                        if identity_part(od_div) != identity_part(d) {
                            return false;
                        }
                    }
                }
                true
            })
            .collect();
        Ok(filtered)
    }

    pub async fn get_kasbon_payments(
        &self,
        month: Option<&str>,
        year: Option<&str>,
    ) -> Result<Vec<Value>, ApiError> {
        self.require_kasbon_backend_key()?;
        let bounds = period_bounds(month, year)?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::service_unavailable("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            let mut payments = Vec::new();
            let mut offset = 0usize;
            loop {
                let data = sb
                    .get(
                        "kasbon_payments",
                        &[
                            ("select".into(), "*".into()),
                            ("period_month".into(), format!("eq.{}", enc(&bounds.period))),
                            ("order".into(), "employee_key.asc".into()),
                        ],
                        Some((offset, offset + 999)),
                    )
                    .await
                    .map_err(|e| ApiError::service_unavailable(e.message))?;
                let batch = data.as_array().cloned().unwrap_or_default();
                let count = batch.len();
                payments.extend(batch);
                if count < 1000 {
                    break;
                }
                offset += 1000;
            }
            return Ok(payments);
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let filtered = store
            .get("kasbon_payments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| {
                p.get("period_month").and_then(Value::as_str) == Some(bounds.period.as_str())
            })
            .collect();
        Ok(filtered)
    }

    pub async fn set_kasbon_payment(
        &self,
        month: u32,
        year: i32,
        key: &str,
        is_paid: bool,
        admin: &str,
    ) -> Result<Value, ApiError> {
        self.require_kasbon_backend_key()?;
        let m_str = month.to_string();
        let y_str = year.to_string();
        let bounds = period_bounds(Some(&m_str), Some(&y_str))?;
        let orders = self
            .get_kasbon_orders(Some(&m_str), Some(&y_str), None, None)
            .await?;

        let employee_orders: Vec<&Value> = orders
            .iter()
            .filter(|order| order_employee_key(order) == key && payment_method(order) == "Kasbon")
            .collect();

        let amount: i64 = employee_orders
            .iter()
            .map(|o| {
                o.get("total_price")
                    .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                    .unwrap_or(0)
            })
            .sum();

        if employee_orders.is_empty() || amount <= 0 {
            return Err(problem(
                404,
                "Tagihan kasbon karyawan pada periode ini tidak ditemukan.",
            ));
        }

        let owners: std::collections::HashSet<&str> = employee_orders.iter()
            .filter_map(|o| o.get("customer_id").and_then(Value::as_str)).collect();
        let owner = if owners.len() == 1 && employee_orders.iter().all(|o| o.get("customer_id").and_then(Value::as_str).is_some()) {
            owners.iter().next().copied()
        } else { None };
        let employee = employee_orders[0];
        let now = Utc::now().to_rfc3339();
        let record = json!({
            "customer_id": owner,
            "employee_key": key,
            "period_month": bounds.period,
            "user_name": employee.get("user_name").and_then(Value::as_str).unwrap_or(""),
            "company": employee.get("company").and_then(Value::as_str).unwrap_or(""),
            "division": employee.get("division").and_then(Value::as_str).unwrap_or(""),
            "kasbon_amount": amount,
            "is_paid": is_paid,
            "paid_at": if is_paid { Value::String(now.clone()) } else { Value::Null },
            "updated_at": now,
            "updated_by": admin
        });

        if let Some(sb) = &self.supabase {
            let data = sb
                .post(
                    "kasbon_payments",
                    &[("on_conflict".into(), "employee_key,period_month".into())],
                    &record,
                    Some("resolution=merge-duplicates,return=representation"),
                )
                .await
                .map_err(|e| ApiError::service_unavailable(e.message))?;
            if let Some(row) = data.as_array().and_then(|arr| arr.first()) {
                return Ok(row.clone());
            }
            return Ok(data);
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if store.get("kasbon_payments").and_then(Value::as_array).is_none() {
            if let Some(obj) = store.as_object_mut() {
                obj.insert("kasbon_payments".to_string(), json!([]));
            }
        }
        if let Some(arr) = store
            .get_mut("kasbon_payments")
            .and_then(Value::as_array_mut)
        {
            arr.retain(|p| {
                !(p.get("employee_key").and_then(Value::as_str) == Some(key)
                    && p.get("period_month").and_then(Value::as_str)
                        == Some(bounds.period.as_str()))
            });
            arr.push(record.clone());
        }
        self.write_local_store(&store)?;
        Ok(record)
    }

    pub async fn rename_kasbon_customer(
        &self,
        month: u32,
        year: i32,
        key: &str,
        new_name: &str,
        admin: &str,
    ) -> Result<Value, ApiError> {
        self.require_kasbon_backend_key()?;
        let m_str = month.to_string();
        let y_str = year.to_string();
        let bounds = period_bounds(Some(&m_str), Some(&y_str))?;

        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(edit_failure(None));
        }

        if let Some(sb) = &self.supabase {
            let orders = self
                .get_kasbon_orders(Some(&m_str), Some(&y_str), None, None)
                .await?;
            let matching_orders: Vec<&Value> = orders
                .iter()
                .filter(|order| order_employee_key(order) == key)
                .collect();
            if matching_orders.is_empty() {
                return Err(problem(
                    404,
                    "Data karyawan pada periode ini tidak ditemukan.",
                ));
            }

            let sample = matching_orders[0];
            let company = sample.get("company").and_then(Value::as_str).unwrap_or("");
            let division = sample.get("division").and_then(Value::as_str).unwrap_or("");
            let new_key = employee_key(new_name, company, division);

            let paid_rows = self.get_kasbon_payments(Some(&m_str), Some(&y_str)).await?;
            let is_blocked_paid = paid_rows.iter().any(|row| {
                if !row.get("is_paid").and_then(Value::as_bool).unwrap_or(false) {
                    return false;
                }
                let rk = row
                    .get("employee_key")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .unwrap_or_else(|| {
                        employee_key(
                            row.get("user_name").and_then(Value::as_str).unwrap_or(""),
                            row.get("company").and_then(Value::as_str).unwrap_or(""),
                            row.get("division").and_then(Value::as_str).unwrap_or(""),
                        )
                    });
                rk == key || rk == new_key
            });
            if is_blocked_paid {
                return Err(edit_failure(Some(&PgError::new(
                    None,
                    "ORDER_KASBON_ALREADY_PAID",
                ))));
            }

            let order_numbers: Vec<String> = matching_orders
                .iter()
                .filter_map(|o| o.get("order_number").and_then(Value::as_str).map(String::from))
                .collect();
            if order_numbers.is_empty() {
                return Err(problem(
                    404,
                    "Data pesanan karyawan pada periode ini tidak ditemukan.",
                ));
            }

            let mut updated_count: usize = 0;
            for chunk in order_numbers.chunks(80) {
                let updated = sb
                    .patch(
                        "orders",
                        &[
                            ("order_number".into(), format!("in.{}", enc(&pg_in_list(chunk)))),
                            ("select".into(), "order_number".into()),
                        ],
                        &json!({
                            "user_name": new_name,
                            "updated_by": admin
                        }),
                        Some("return=representation"),
                    )
                    .await
                    .map_err(|e| edit_failure(Some(&e)))?;
                updated_count += updated.as_array().map(Vec::len).unwrap_or(chunk.len());
            }

            return Ok(json!({
                "updatedCount": updated_count,
                "userName": new_name,
                "employeeKey": new_key
            }));
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;

        let matching_indices: Vec<usize> = store
            .get("orders")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .filter_map(|(idx, ord)| {
                        let od = ord.get("order_date").and_then(Value::as_str).unwrap_or("");
                        if od >= bounds.period.as_str()
                            && od < bounds.next_month.as_str()
                            && order_employee_key(ord) == key
                        {
                            Some(idx)
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        if matching_indices.is_empty() {
            return Err(problem(
                404,
                "Data karyawan pada periode ini tidak ditemukan.",
            ));
        }

        let sample = store["orders"][matching_indices[0]].clone();
        let company = sample.get("company").and_then(Value::as_str).unwrap_or("");
        let division = sample.get("division").and_then(Value::as_str).unwrap_or("");
        let new_key = employee_key(new_name, company, division);

        let is_blocked_paid = store
            .get("kasbon_payments")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter().any(|row| {
                    let rk = row.get("employee_key").and_then(Value::as_str);
                    (rk == Some(key) || rk == Some(new_key.as_str()))
                        && row.get("period_month").and_then(Value::as_str)
                            == Some(bounds.period.as_str())
                        && row.get("is_paid").and_then(Value::as_bool).unwrap_or(false)
                })
            })
            .unwrap_or(false);

        if is_blocked_paid {
            return Err(edit_failure(Some(&PgError::new(
                None,
                "ORDER_KASBON_ALREADY_PAID",
            ))));
        }

        let now = Utc::now().to_rfc3339();
        if let Some(orders_arr) = store.get_mut("orders").and_then(Value::as_array_mut) {
            for &idx in &matching_indices {
                if let Some(map) = orders_arr[idx].as_object_mut() {
                    let rev = map.get("revision").and_then(Value::as_i64).unwrap_or(1);
                    map.insert("user_name".to_string(), Value::String(new_name.to_string()));
                    map.insert("revision".to_string(), Value::from(rev + 1));
                    map.insert("updated_at".to_string(), Value::String(now.clone()));
                    map.insert("updated_by".to_string(), Value::String(admin.to_string()));
                }
            }
        }

        self.write_local_store(&store)?;
        Ok(json!({
            "updatedCount": matching_indices.len(),
            "userName": new_name,
            "employeeKey": new_key
        }))
    }

    // =========================================================
    // MENUS & SCHEDULES
    // =========================================================
    pub async fn get_menus_by_day(&self, day_name: &str) -> Result<Vec<MenuItem>, ApiError> {
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::internal("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            let sched_data = sb
                .get(
                    "menu_schedules",
                    &[
                        ("select".into(), "menu_id,is_available".into()),
                        ("day_name".into(), format!("eq.{}", enc(day_name))),
                        ("is_available".into(), "eq.true".into()),
                    ],
                    None,
                )
                .await
                .map_err(|e| ApiError::internal(e.message))?;

            let ids: Vec<String> = sched_data
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|s| s.get("menu_id").and_then(Value::as_str).map(String::from))
                        .collect()
                })
                .unwrap_or_default();

            if ids.is_empty() {
                return Ok(Vec::new());
            }

            let menu_data = sb
                .get(
                    "menus",
                    &[
                        ("select".into(), "*".into()),
                        ("id".into(), format!("in.{}", enc(&pg_in_list(&ids)))),
                        ("is_active".into(), "eq.true".into()),
                        ("order".into(), "id.asc".into()),
                    ],
                    None,
                )
                .await
                .map_err(|e| ApiError::internal(e.message))?;

            return Ok(sort_menus_naturally(Self::parse_menus_vec(&menu_data)));
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let menus = Self::parse_menus_vec(store.get("menus").unwrap_or(&Value::Null));
        let schedules = store.get("schedules").and_then(Value::as_object);
        let filtered: Vec<MenuItem> = menus
            .into_iter()
            .filter(|m| {
                if !m.is_active {
                    return false;
                }
                match schedules.and_then(|s| s.get(&m.id)).and_then(Value::as_object) {
                    Some(menu_sched) => menu_sched
                        .get(day_name)
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    None => true,
                }
            })
            .collect();
        Ok(sort_menus_naturally(filtered))
    }

    pub async fn get_all_menus_with_schedules(
        &self,
    ) -> Result<(Vec<MenuItem>, Value), ApiError> {
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::internal(
                "Koneksi Supabase gagal dibuat. Periksa konfigurasi backend.",
            ));
        }
        if let Some(sb) = &self.supabase {
            let menus_val = sb
                .get(
                    "menus",
                    &[("select".into(), "*".into()), ("order".into(), "id.asc".into())],
                    None,
                )
                .await
                .map_err(|e| {
                    ApiError::internal(format!("Gagal memuat menu dari Supabase: {}", e.message))
                })?;

            let sched_val = sb
                .get("menu_schedules", &[("select".into(), "*".into())], None)
                .await
                .map_err(|e| {
                    ApiError::internal(format!(
                        "Gagal memuat jadwal menu dari Supabase: {}",
                        e.message
                    ))
                })?;

            let mut sched_map: Map<String, Value> = Map::new();
            if let Some(arr) = sched_val.as_array() {
                for s in arr {
                    let Some(mid) = s.get("menu_id").and_then(Value::as_str) else {
                        continue;
                    };
                    let Some(day) = s.get("day_name").and_then(Value::as_str) else {
                        continue;
                    };
                    let avail = s
                        .get("is_available")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let entry = sched_map
                        .entry(mid.to_string())
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(day_map) = entry.as_object_mut() {
                        day_map.insert(day.to_string(), Value::Bool(avail));
                    }
                }
            }

            return Ok((
                sort_menus_naturally(Self::parse_menus_vec(&menus_val)),
                Value::Object(sched_map),
            ));
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let menus = sort_menus_naturally(Self::parse_menus_vec(
            store.get("menus").unwrap_or(&Value::Null),
        ));
        let schedules = store.get("schedules").cloned().unwrap_or_else(|| json!({}));
        Ok((menus, schedules))
    }

    pub async fn create_menu(
        &self,
        name: &str,
        price: i64,
        category: &str,
        schedules: &Map<String, Value>,
    ) -> Result<MenuItem, ApiError> {
        let id = format!(
            "m-{}-{}",
            Utc::now().timestamp_millis(),
            Uuid::new_v4().simple()
        );
        let new_menu = MenuItem {
            id: id.clone(),
            name: name.to_string(),
            price,
            category: if category.is_empty() {
                "Lainnya".to_string()
            } else {
                category.to_string()
            },
            is_active: true,
            created_at: None,
        };

        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::internal(
                "Koneksi Supabase gagal dibuat. Periksa konfigurasi backend.",
            ));
        }
        if let Some(sb) = &self.supabase {
            let menu_val =
                serde_json::to_value(&new_menu).map_err(|e| ApiError::internal(e.to_string()))?;
            sb.post("menus", &[], &menu_val, None)
                .await
                .map_err(|e| {
                    ApiError::internal(format!("Gagal menyimpan menu di Supabase: {}", e.message))
                })?;

            let sched_rows: Vec<Value> = DAYS_OF_WEEK
                .iter()
                .map(|day| {
                    let avail = schedules
                        .get(*day)
                        .map(|v| match v {
                            Value::Bool(b) => *b,
                            Value::Null => false,
                            _ => true,
                        })
                        .unwrap_or(true);
                    json!({
                        "menu_id": id,
                        "day_name": day,
                        "is_available": avail
                    })
                })
                .collect();

            if let Err(sched_err) = sb
                .post("menu_schedules", &[], &Value::Array(sched_rows), None)
                .await
            {
                if let Err(rb_err) = sb
                    .delete("menus", &[("id".into(), format!("eq.{}", enc(&id)))])
                    .await
                {
                    eprintln!(
                        "Gagal membatalkan menu setelah jadwal gagal disimpan: {}",
                        rb_err.message
                    );
                }
                return Err(ApiError::internal(format!(
                    "Gagal menyimpan jadwal menu di Supabase: {}",
                    sched_err.message
                )));
            }
            return Ok(new_menu);
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let mut menus = Self::parse_menus_vec(store.get("menus").unwrap_or(&Value::Null));
        menus.push(new_menu.clone());
        let sorted = sort_menus_naturally(menus);
        store["menus"] = serde_json::to_value(&sorted).map_err(|e| ApiError::internal(e.to_string()))?;

        let mut day_map = Map::new();
        for day in DAYS_OF_WEEK {
            let avail = schedules
                .get(day)
                .map(|v| v.as_bool().unwrap_or(true))
                .unwrap_or(true);
            day_map.insert(day.to_string(), Value::Bool(avail));
        }
        if store.get("schedules").and_then(Value::as_object).is_none() {
            store["schedules"] = json!({});
        }
        store["schedules"][&id] = Value::Object(day_map);
        self.write_local_store(&store)?;
        Ok(new_menu)
    }

    pub async fn update_menu(
        &self,
        id: &str,
        name: Option<&str>,
        price: Option<i64>,
        category: Option<&str>,
        schedules: Option<&Map<String, Value>>,
    ) -> Result<Value, ApiError> {
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::internal("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            let mut update_data = Map::new();
            if let Some(n) = name.filter(|s| !s.is_empty()) {
                update_data.insert("name".to_string(), Value::String(n.trim().to_string()));
            }
            if let Some(p) = price {
                update_data.insert("price".to_string(), Value::from(p));
            }
            if let Some(c) = category.filter(|s| !s.is_empty()) {
                update_data.insert("category".to_string(), Value::String(c.trim().to_string()));
            }

            if !update_data.is_empty() {
                sb.patch(
                    "menus",
                    &[("id".into(), format!("eq.{}", enc(id)))],
                    &Value::Object(update_data.clone()),
                    None,
                )
                .await
                .map_err(|e| ApiError::internal(e.message))?;
            }

            if let Some(sched) = schedules {
                if !sched.is_empty() {
                    let rows: Vec<Value> = sched
                        .iter()
                        .map(|(day_name, is_avail)| {
                            json!({
                                "menu_id": id,
                                "day_name": day_name,
                                "is_available": is_avail.as_bool().unwrap_or(false)
                            })
                        })
                        .collect();
                    sb.post(
                        "menu_schedules",
                        &[("on_conflict".into(), "menu_id,day_name".into())],
                        &Value::Array(rows),
                        Some("resolution=merge-duplicates"),
                    )
                    .await
                    .map_err(|e| ApiError::internal(e.message))?;
                }
            }

            update_data.insert("id".to_string(), Value::String(id.to_string()));
            return Ok(Value::Object(update_data));
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let mut menus = Self::parse_menus_vec(store.get("menus").unwrap_or(&Value::Null));
        let mut found = false;
        for m in &mut menus {
            if m.id == id {
                found = true;
                if let Some(n) = name.filter(|s| !s.is_empty()) {
                    m.name = n.trim().to_string();
                }
                if let Some(p) = price {
                    m.price = p;
                }
                if let Some(c) = category.filter(|s| !s.is_empty()) {
                    m.category = c.trim().to_string();
                }
                break;
            }
        }
        let sorted = sort_menus_naturally(menus);
        store["menus"] = serde_json::to_value(&sorted).map_err(|e| ApiError::internal(e.to_string()))?;

        if let Some(sched) = schedules {
            if store.get("schedules").and_then(Value::as_object).is_none() {
                store["schedules"] = json!({});
            }
            let entry = store["schedules"]
                .as_object_mut()
                .unwrap()
                .entry(id.to_string())
                .or_insert_with(|| json!({}));
            if let Some(map) = entry.as_object_mut() {
                for (k, v) in sched {
                    map.insert(k.clone(), v.clone());
                }
            }
        }

        self.write_local_store(&store)?;
        if found {
            if let Some(m) = sorted.into_iter().find(|m| m.id == id) {
                return serde_json::to_value(m).map_err(|e| ApiError::internal(e.to_string()));
            }
        }
        Ok(json!({
            "id": id,
            "name": name,
            "price": price,
            "category": category
        }))
    }

    pub async fn delete_menu(&self, id: &str) -> Result<(), ApiError> {
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::internal("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            sb.delete("menus", &[("id".into(), format!("eq.{}", enc(id)))])
                .await
                .map_err(|e| ApiError::internal(e.message))?;
            return Ok(());
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if let Some(arr) = store.get_mut("menus").and_then(Value::as_array_mut) {
            arr.retain(|m| m.get("id").and_then(Value::as_str) != Some(id));
        }
        if let Some(sched) = store.get_mut("schedules").and_then(Value::as_object_mut) {
            sched.remove(id);
        }
        self.write_local_store(&store)?;
        Ok(())
    }

    pub async fn update_schedules(&self, new_schedules: &Map<String, Value>) -> Result<(), ApiError> {
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::internal("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            let mut rows = Vec::new();
            for (menu_id, days_val) in new_schedules {
                if let Some(days) = days_val.as_object() {
                    for (day_name, is_avail) in days {
                        rows.push(json!({
                            "menu_id": menu_id,
                            "day_name": day_name,
                            "is_available": is_avail.as_bool().unwrap_or(false)
                        }));
                    }
                }
            }
            if !rows.is_empty() {
                sb.post(
                    "menu_schedules",
                    &[("on_conflict".into(), "menu_id,day_name".into())],
                    &Value::Array(rows),
                    Some("resolution=merge-duplicates"),
                )
                .await
                .map_err(|e| ApiError::internal(e.message))?;
            }
            return Ok(());
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if store.get("schedules").and_then(Value::as_object).is_none() {
            store["schedules"] = json!({});
        }
        if let Some(map) = store["schedules"].as_object_mut() {
            for (k, v) in new_schedules {
                map.insert(k.clone(), v.clone());
            }
        }
        self.write_local_store(&store)?;
        Ok(())
    }

    // =========================================================
    // ORDERS
    // =========================================================
    pub async fn create_order(&self, payload: CreateOrderInput) -> Result<Value, ApiError> {
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::service_unavailable("Koneksi Supabase tidak tersedia."));
        }

        let mut suffix_bytes = [0u8; 4];
        rand::thread_rng().fill_bytes(&mut suffix_bytes);
        let random_suffix = hex::encode_upper(suffix_bytes);
        let now = Utc::now();
        let order_number = format!("ORD-{}-{}", now.timestamp_millis(), random_suffix);
        let local_date_str = jakarta_date(now);
        let final_date = payload
            .order_date
            .as_deref()
            .map(str::trim)
            .filter(|d| {
                d.len() == 10
                    && d.as_bytes()[4] == b'-'
                    && d.as_bytes()[7] == b'-'
                    && d.bytes().enumerate().all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
            })
            .map(String::from)
            .unwrap_or(local_date_str);

        let safe_order_day: String = payload.order_day.trim().chars().take(20).collect();
        let safe_order_day = if safe_order_day.is_empty() {
            "Senin".to_string()
        } else {
            safe_order_day
        };
        let pm = if payload.payment_method == "Kasbon" {
            "Kasbon"
        } else {
            "Cash"
        };
        let notes = payload.notes.trim().to_string();

        let mut order = json!({
            "order_number": order_number,
            "user_name": payload.user_name.trim(),
            "company": normalize_company(&payload.company),
            "division": payload.division.trim(),
            "location": payload.location.trim(),
            "items": payload.items,
            "total_price": payload.total_price,
            "order_day": safe_order_day,
            "order_date": final_date,
            "payment_method": pm,
            "notes": notes,
            "created_at": now.to_rfc3339()
        });
        if let Some(ref cid) = payload.customer_id {
            if !cid.trim().is_empty() {
                order["customer_id"] = json!(cid.trim());
            }
        }

        if pm == "Cash" {
            self.require_kasbon_backend_key()?;
            let status_token = match payload.payment_token.filter(|t| !t.is_empty()) {
                Some(t) => t,
                None => {
                    let mut buf = [0u8; 32];
                    rand::thread_rng().fill_bytes(&mut buf);
                    hex::encode(buf)
                }
            };
            let status_hash = token_hash(Some(&status_token))?;

            let mut waiting = if let Some(sb) = &self.supabase {
                let data = sb
                    .rpc(
                        "create_waiting_order",
                        &json!({
                            "p_order": order,
                            "p_token_hash": status_hash
                        }),
                    )
                    .await
                    .map_err(|e| waiting_failure(Some(&e)))?;
                if data.is_null() {
                    return Err(waiting_failure(None));
                }
                data
            } else {
                let _guard = self.local_lock.lock().await;
                let mut store = self.read_local_store()?;
                if store.get("waiting_payments").and_then(Value::as_array).is_none() {
                    store["waiting_payments"] = json!([]);
                }
                if store
                    .get("order_payment_status")
                    .and_then(Value::as_array)
                    .is_none()
                {
                    store["order_payment_status"] = json!([]);
                }

                let previous = store["order_payment_status"]
                    .as_array()
                    .and_then(|arr| {
                        arr.iter()
                            .find(|v| {
                                v.get("status_token_hash").and_then(Value::as_str)
                                    == Some(status_hash.as_str())
                            })
                            .cloned()
                    });

                if let Some(prev) = previous {
                    let prev_status = prev.get("status").and_then(Value::as_str).unwrap_or("");
                    let prev_num = prev
                        .get("order_number")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    let source = if prev_status == "paid" {
                        &store["orders"]
                    } else {
                        &store["waiting_payments"]
                    };
                    let found = source.as_array().and_then(|arr| {
                        arr.iter()
                            .find(|v| v.get("order_number").and_then(Value::as_str) == Some(prev_num))
                            .cloned()
                    });
                    let Some(mut found) = found else {
                        return Err(problem(
                            409,
                            "Pesanan sebelumnya sudah diproses. Muat ulang halaman.",
                        ));
                    };
                    if prev_status == "deleted"
                        || waiting_identity(&found) != waiting_identity(&order)
                    {
                        return Err(problem(
                            409,
                            "Pesanan sebelumnya sudah diproses. Muat ulang halaman.",
                        ));
                    }
                    if let Some(map) = found.as_object_mut() {
                        map.insert(
                            "payment_status".to_string(),
                            Value::String(prev_status.to_string()),
                        );
                        if prev_status == "waiting" {
                            map.insert(
                                "payment_status_token".to_string(),
                                Value::String(status_token),
                            );
                        }
                    }
                    return Ok(found);
                }

                let target_id = waiting_identity(&order);
                let has_waiting = store["waiting_payments"]
                    .as_array()
                    .map(|arr| arr.iter().any(|v| waiting_identity(v) == target_id))
                    .unwrap_or(false);
                if has_waiting {
                    return Err(problem(
                        409,
                        "Masih ada pesanan menunggu untuk nama, perusahaan, dan divisi ini. Selesaikan pesanan tersebut terlebih dahulu.",
                    ));
                }

                let next_id = store["waiting_payments"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|r| r.get("id").and_then(Value::as_i64))
                            .max()
                            .unwrap_or(0)
                    })
                    .unwrap_or(0)
                    + 1;

                let mut waiting_row = order.clone();
                if let Some(map) = waiting_row.as_object_mut() {
                    map.insert("id".to_string(), Value::from(next_id));
                }
                let created_at = order
                    .get("created_at")
                    .cloned()
                    .unwrap_or_else(|| Value::String(now.to_rfc3339()));
                store["waiting_payments"]
                    .as_array_mut()
                    .unwrap()
                    .push(waiting_row.clone());
                store["order_payment_status"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({
                        "order_number": order_number,
                        "status_token_hash": status_hash,
                        "status": "waiting",
                        "created_at": created_at,
                        "updated_at": created_at
                    }));
                self.write_local_store(&store)?;
                waiting_row
            };

            let mut p_status = waiting
                .get("payment_status")
                .and_then(Value::as_str)
                .unwrap_or("waiting")
                .to_string();
            if p_status == "waiting" && self.get_waiting_auto_confirm().await {
                let waiting_num = waiting
                    .get("order_number")
                    .and_then(Value::as_str)
                    .unwrap_or(&order_number)
                    .to_string();
                self.settle_waiting_payment(&waiting_num, "pay", "auto-confirm")
                    .await?;
                p_status = "paid".to_string();
            }
            if let Some(map) = waiting.as_object_mut() {
                map.insert("payment_status".to_string(), Value::String(p_status.clone()));
                if p_status == "waiting" {
                    map.insert(
                        "payment_status_token".to_string(),
                        Value::String(status_token),
                    );
                } else {
                    map.remove("payment_status_token");
                }
            }
            return Ok(waiting);
        }

        // Kasbon order -> directly into orders
        if let Some(sb) = &self.supabase {
            match sb
                .post("orders", &[], &order, Some("return=representation"))
                .await
            {
                Ok(data) => {
                    return Ok(data
                        .as_array()
                        .and_then(|arr| arr.first())
                        .cloned()
                        .unwrap_or(order));
                }
                Err(err)
                    if err.message.contains("payment_method")
                        || err.message.contains("notes") =>
                {
                    let mut fallback = order.clone();
                    if let Some(map) = fallback.as_object_mut() {
                        map.remove("payment_method");
                        map.remove("notes");
                        let mut items = map
                            .get("items")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        items.push(json!({
                            "_meta": true,
                            "payment_method": pm,
                            "notes": notes
                        }));
                        map.insert("items".to_string(), Value::Array(items));
                    }
                    let fb_data = sb
                        .post("orders", &[], &fallback, Some("return=representation"))
                        .await
                        .map_err(|e| ApiError::service_unavailable(e.message))?;
                    let mut out = fb_data
                        .as_array()
                        .and_then(|arr| arr.first())
                        .cloned()
                        .unwrap_or(fallback);
                    if let Some(map) = out.as_object_mut() {
                        map.insert("payment_method".to_string(), Value::String(pm.to_string()));
                        map.insert("notes".to_string(), Value::String(notes));
                    }
                    return Ok(out);
                }
                Err(err) => return Err(ApiError::service_unavailable(err.message)),
            }
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if store.get("orders").and_then(Value::as_array).is_none() {
            store["orders"] = json!([]);
        }
        let next_id = store["orders"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|r| r.get("id").and_then(Value::as_i64))
                    .max()
                    .unwrap_or(0)
            })
            .unwrap_or(0)
            + 1;
        let mut stored_order = order.clone();
        if let Some(map) = stored_order.as_object_mut() {
            map.insert("id".to_string(), Value::from(next_id));
            map.insert("revision".to_string(), Value::from(1));
        }
        store["orders"]
            .as_array_mut()
            .unwrap()
            .insert(0, stored_order.clone());
        self.write_local_store(&store)?;
        Ok(stored_order)
    }

    pub async fn get_orders(&self, filters: &OrderFilters) -> Result<Vec<Value>, ApiError> {
        let norm_company = filters.company.as_deref().map(normalize_company);
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(ApiError::internal("Koneksi Supabase tidak tersedia."));
        }
        if let Some(sb) = &self.supabase {
            let mut params = vec![
                ("select".into(), "*".into()),
                ("order".into(), "created_at.desc".into()),
            ];
            if let Some(ref c) = norm_company {
                if !c.is_empty() && c != "Semua" {
                    params.push((
                        "company".into(),
                        format!("imatch.{}", enc(&exact_identity_pattern(c))),
                    ));
                }
            }
            if let Some(ref d) = filters.division {
                if !d.is_empty() && d != "Semua" {
                    params.push((
                        "division".into(),
                        format!("imatch.{}", enc(&exact_identity_pattern(d))),
                    ));
                }
            }
            if let Some(ref loc) = filters.location {
                if !loc.is_empty() && loc != "Semua" {
                    params.push(("location".into(), format!("eq.{}", enc(loc))));
                }
            }
            if let Some(ref day) = filters.day {
                if !day.is_empty() && day != "Semua" {
                    params.push(("order_day".into(), format!("ilike.{}", enc(&format!("%{day}%")))));
                }
            }
            if let Some(ref search) = filters.search {
                if !search.is_empty() {
                    params.push((
                        "user_name".into(),
                        format!("ilike.{}", enc(&format!("%{search}%"))),
                    ));
                }
            }

            let has_start = filters.start_date.as_deref().is_some_and(|s| !s.is_empty());
            let has_end = filters.end_date.as_deref().is_some_and(|s| !s.is_empty());
            let has_date = filters.date.as_deref().is_some_and(|s| !s.is_empty());

            if let Some(ref sd) = filters.start_date {
                if !sd.is_empty() {
                    params.push(("order_date".into(), format!("gte.{}", enc(sd))));
                }
            }
            if let Some(ref ed) = filters.end_date {
                if !ed.is_empty() {
                    params.push(("order_date".into(), format!("lte.{}", enc(ed))));
                }
            }
            if !has_start && !has_end && has_date {
                if let Some(ref d) = filters.date {
                    params.push(("order_date".into(), format!("eq.{}", enc(d))));
                }
            }
            if !has_start && !has_end && !has_date {
                if let Some(ref y) = filters.year {
                    if !y.is_empty() && y != "Semua" {
                        if let Some(ref m) = filters.month {
                            if !m.is_empty() && m != "Semua" {
                                if let (Ok(y_num), Ok(m_num)) =
                                    (y.parse::<i32>(), m.parse::<u32>())
                                {
                                    if (1..=12).contains(&m_num) {
                                        let last_day = days_in_month(y_num, m_num);
                                        params.push((
                                            "order_date".into(),
                                            format!("gte.{y_num:04}-{m_num:02}-01"),
                                        ));
                                        params.push((
                                            "order_date".into(),
                                            format!("lte.{y_num:04}-{m_num:02}-{last_day:02}"),
                                        ));
                                    }
                                }
                            } else {
                                params.push(("order_date".into(), format!("gte.{y}-01-01")));
                                params.push(("order_date".into(), format!("lte.{y}-12-31")));
                            }
                        } else {
                            params.push(("order_date".into(), format!("gte.{y}-01-01")));
                            params.push(("order_date".into(), format!("lte.{y}-12-31")));
                        }
                    }
                }
            }

            let data = sb
                .get("orders", &params, None)
                .await
                .map_err(|e| ApiError::internal(e.message))?;

            let rows = data
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .map(|mut ord| {
                    let mut pm = ord
                        .get("payment_method")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    let mut nt = ord
                        .get("notes")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(String::from);
                    if let Some(items) = ord.get("items").and_then(Value::as_array) {
                        if let Some(meta) = items
                            .iter()
                            .find(|it| it.get("_meta").and_then(Value::as_bool).unwrap_or(false))
                        {
                            if pm.is_none() {
                                pm = meta
                                    .get("payment_method")
                                    .and_then(Value::as_str)
                                    .map(String::from);
                            }
                            if nt.is_none() {
                                nt = meta.get("notes").and_then(Value::as_str).map(String::from);
                            }
                        }
                    }
                    if let Some(map) = ord.as_object_mut() {
                        map.insert(
                            "payment_method".to_string(),
                            Value::String(pm.unwrap_or_else(|| "Cash".to_string())),
                        );
                        map.insert("notes".to_string(), Value::String(nt.unwrap_or_default()));
                    }
                    ord
                })
                .collect();
            return Ok(rows);
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let has_start = filters.start_date.as_deref().is_some_and(|s| !s.is_empty());
        let has_end = filters.end_date.as_deref().is_some_and(|s| !s.is_empty());
        let has_date = filters.date.as_deref().is_some_and(|s| !s.is_empty());

        let result = store
            .get("orders")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|ord| {
                if let Some(ref s) = filters.search {
                    if !s.is_empty() {
                        let name = ord
                            .get("user_name")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_lowercase();
                        if !name.contains(&s.to_lowercase()) {
                            return false;
                        }
                    }
                }
                if let Some(ref c) = norm_company {
                    if !c.is_empty() && c != "Semua" {
                        let oc = ord.get("company").and_then(Value::as_str).unwrap_or("");
                        if identity_part(oc) != identity_part(c) {
                            return false;
                        }
                    }
                }
                if let Some(ref d) = filters.division {
                    if !d.is_empty() && d != "Semua" {
                        let od = ord.get("division").and_then(Value::as_str).unwrap_or("");
                        if identity_part(od) != identity_part(d) {
                            return false;
                        }
                    }
                }
                if let Some(ref loc) = filters.location {
                    if !loc.is_empty() && loc != "Semua" {
                        let ol = ord
                            .get("location")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_lowercase();
                        if ol != loc.to_lowercase() {
                            return false;
                        }
                    }
                }
                if let Some(ref day) = filters.day {
                    if !day.is_empty() && day != "Semua" {
                        let oday = ord
                            .get("order_day")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_lowercase();
                        if !oday.contains(&day.to_lowercase()) {
                            return false;
                        }
                    }
                }

                let o_date = ord
                    .get("order_date")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| {
                        ord.get("created_at")
                            .and_then(Value::as_str)
                            .and_then(|s| s.split('T').next())
                            .unwrap_or("")
                            .to_string()
                    });

                if let Some(ref sd) = filters.start_date {
                    if !sd.is_empty() && o_date.as_str() < sd.as_str() {
                        return false;
                    }
                }
                if let Some(ref ed) = filters.end_date {
                    if !ed.is_empty() && o_date.as_str() > ed.as_str() {
                        return false;
                    }
                }
                if !has_start && !has_end && has_date {
                    if let Some(ref d) = filters.date {
                        if o_date != *d {
                            return false;
                        }
                    }
                }
                if !has_start && !has_end && !has_date {
                    if let Some(ref y) = filters.year {
                        if !y.is_empty() && y != "Semua" {
                            if let Some(ref m) = filters.month {
                                if !m.is_empty() && m != "Semua" {
                                    let m_pad = format!("{:0>2}", m);
                                    if !o_date.starts_with(&format!("{y}-{m_pad}")) {
                                        return false;
                                    }
                                } else if !o_date.starts_with(y.as_str()) {
                                    return false;
                                }
                            } else if !o_date.starts_with(y.as_str()) {
                                return false;
                            }
                        }
                    }
                }
                true
            })
            .map(|mut ord| {
                let pm = payment_method(&ord);
                if let Some(map) = ord.as_object_mut() {
                    map.insert("payment_method".to_string(), Value::String(pm));
                    let nt = map
                        .get("notes")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    map.insert("notes".to_string(), Value::String(nt));
                }
                ord
            })
            .collect();

        Ok(result)
    }
}


impl Db {
    // =========================================================
    // DIVISIONS, CUSTOMERS & PROFILE MANAGEMENT
    // =========================================================
    pub async fn get_divisions(&self) -> Result<Vec<String>, ApiError> {
        if let Some(sb) = &self.supabase {
            let params = vec![
                ("select".into(), "name,sort_order".into()),
                ("is_active".into(), "eq.true".into()),
                ("order".into(), "sort_order.asc,name.asc".into()),
            ];
            if let Ok(data) = sb.get("divisions", &params, None).await {
                if let Some(arr) = data.as_array() {
                    let list: Vec<String> = arr
                        .iter()
                        .filter_map(|v| v.get("name").and_then(Value::as_str).map(String::from))
                        .collect();
                    if !list.is_empty() {
                        return Ok(list);
                    }
                }
            }
            return Ok(crate::customers::DEFAULT_DIVISIONS
                .iter()
                .map(|s| s.to_string())
                .collect());
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        if let Some(arr) = store.get("divisions").and_then(Value::as_array) {
            let list: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str().map(String::from))
                .collect();
            if !list.is_empty() {
                return Ok(list);
            }
        }
        Ok(crate::customers::DEFAULT_DIVISIONS
            .iter()
            .map(|s| s.to_string())
            .collect())
    }

    pub async fn create_division(&self, raw_name: &str) -> Result<String, ApiError> {
        let name = raw_name.trim();
        if name.is_empty() || name.chars().count() > 255 {
            return Err(problem(400, "Nama divisi wajib diisi (maksimal 255 karakter)."));
        }
        if let Some(sb) = &self.supabase {
            let res = sb
                .post(
                    "divisions",
                    &[],
                    &json!({ "name": name, "is_active": true }),
                    Some("return=representation"),
                )
                .await
                .map_err(|e| {
                    if e.code.as_deref() == Some("23505") {
                        problem(409, "Divisi tersebut sudah ada di daftar.")
                    } else {
                        ApiError::internal(format!("Gagal menambah divisi: {}", e.message))
                    }
                })?;
            let saved = res
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.get("name"))
                .and_then(Value::as_str)
                .unwrap_or(name)
                .to_string();
            return Ok(saved);
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if store.get("divisions").and_then(Value::as_array).is_none() {
            store["divisions"] = json!(crate::customers::DEFAULT_DIVISIONS);
        }
        let arr = store["divisions"].as_array_mut().unwrap();
        if arr
            .iter()
            .any(|v| v.as_str().map(|s| s.eq_ignore_ascii_case(name)).unwrap_or(false))
        {
            return Err(problem(409, "Divisi tersebut sudah ada di daftar."));
        }
        arr.push(json!(name));
        self.write_local_store(&store)?;
        Ok(name.to_string())
    }

    pub async fn get_or_create_customer(
        &self,
        auth: &crate::customer_auth::VerifiedCustomerAuth,
    ) -> Result<Value, ApiError> {
        if let Some(sb) = &self.supabase {
            let params = vec![
                ("select".into(), "*".into()),
                ("auth_user_id".into(), format!("eq.{}", enc(&auth.auth_user_id))),
                ("limit".into(), "1".into()),
            ];
            let existing = sb
                .get("customers", &params, None)
                .await
                .map_err(|e| ApiError::internal(format!("Gagal membaca profil pelanggan: {}", e.message)))?;
            if let Some(row) = existing.as_array().and_then(|a| a.first()) {
                // Sinkronkan email/provider bila akun baru saja menautkan Google atau memverifikasi email baru
                let row_email = row.get("email").and_then(Value::as_str).unwrap_or("");
                let row_provider = row.get("auth_provider").and_then(Value::as_str).unwrap_or("");
                let needs_sync = !row_email.eq_ignore_ascii_case(&auth.email)
                    || (!auth.provider.is_empty() && row_provider != auth.provider);
                if needs_sync {
                    if let Some(cid) = row.get("id").and_then(Value::as_str) {
                        let sync_params = vec![("id".into(), format!("eq.{}", enc(cid)))];
                        if let Ok(patched) = sb
                            .patch(
                                "customers",
                                &sync_params,
                                &json!({
                                    "email": auth.email,
                                    "auth_provider": auth.provider
                                }),
                                Some("return=representation"),
                            )
                            .await
                        {
                            if let Some(updated_row) = patched.as_array().and_then(|a| a.first()) {
                                return Ok(updated_row.clone());
                            }
                        }
                    }
                }
                return Ok(row.clone());
            }

            let mut create_body = json!({
                "auth_user_id": auth.auth_user_id,
                "email": auth.email,
                "auth_provider": auth.provider,
                "full_name": auth.suggested_name,
                "company": "PT BMT",
                "division": "",
                "default_location": "",
                "profile_completed": false
            });
            if let Ok(username) = crate::customers::validate_username(&auth.suggested_username) {
                if !self.is_username_taken(&username, None).await? { create_body["username"] = json!(username); }
            }
            let created = sb.post("customers", &[("on_conflict".into(), "auth_user_id".into())],
                &create_body, Some("resolution=ignore-duplicates,return=representation")).await;
            let created = match created {
                Ok(value) if value.as_array().map(|a| a.is_empty()).unwrap_or(false) => {
                    sb.get("customers", &params, None).await
                },
                Err(error) if error.code.as_deref() == Some("23505") => {
                    // A username conflict must not prevent the owner from completing their profile.
                    if let Some(body) = create_body.as_object_mut() { body.remove("username"); }
                    match sb.post("customers", &[("on_conflict".into(), "auth_user_id".into())],
                        &create_body, Some("resolution=ignore-duplicates,return=representation")).await {
                        Ok(value) if value.as_array().map(|a| a.is_empty()).unwrap_or(false) => sb.get("customers", &params, None).await,
                        other => other,
                    }
                },
                other => other,
            }.map_err(|e| ApiError::internal(format!("Gagal membuat akun pelanggan: {}", e.message)))?;

            return created
                .as_array()
                .and_then(|a| a.first())
                .cloned()
                .ok_or_else(|| ApiError::internal("Profil pelanggan baru tidak dikembalikan database."));
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if store.get("customers").and_then(Value::as_array).is_none() {
            store["customers"] = json!([]);
        }
        if let Some(existing) = store["customers"].as_array().and_then(|arr| {
            arr.iter()
                .find(|c| {
                    c.get("auth_user_id").and_then(Value::as_str) == Some(auth.auth_user_id.as_str())
                })
                .cloned()
        }) {
            return Ok(existing);
        }

        let now = Utc::now().to_rfc3339();
        let row = json!({
            "id": Uuid::new_v4().to_string(),
            "auth_user_id": auth.auth_user_id,
            "email": auth.email,
            "username": if auth.suggested_username.trim().is_empty() { Value::Null } else { json!(auth.suggested_username.trim().to_lowercase()) },
            "auth_provider": auth.provider,
            "full_name": auth.suggested_name,
            "company": "PT BMT",
            "division": "",
            "default_location": "",
            "profile_completed": false,
            "created_at": now,
            "updated_at": now
        });
        store["customers"].as_array_mut().unwrap().push(row.clone());
        self.write_local_store(&store)?;
        Ok(row)
    }

    pub async fn update_customer_profile(
        &self,
        auth: &crate::customer_auth::VerifiedCustomerAuth,
        input: &crate::customers::ValidatedProfileInput,
    ) -> Result<Value, ApiError> {
        let current = self.get_or_create_customer(auth).await?;
        let customer_id = current
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::internal("customer_id tidak ditemukan."))?
            .to_string();
        let was_completed = current
            .get("profile_completed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let old_name = current
            .get("full_name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let old_company = current
            .get("company")
            .and_then(Value::as_str)
            .unwrap_or("PT BMT")
            .to_string();
        let old_division = current
            .get("division")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let change_type = crate::customers::infer_profile_change_type(
            was_completed,
            &old_company,
            &old_division,
            input,
        );

        if let Some(ref uname) = input.username {
            if self.is_username_taken(uname, Some(&customer_id)).await? {
                return Err(problem(
                    409,
                    "Nama pengguna tersebut sudah dipakai akun lain. Pilih nama pengguna lain.",
                ));
            }
        }

        if let Some(sb) = &self.supabase {
            let mut patch_body = json!({
                "full_name": input.full_name,
                "company": input.company,
                "division": input.division,
                "default_location": input.default_location,
                "profile_completed": true
            });
            if let Some(ref uname) = input.username {
                patch_body["username"] = json!(uname);
            }
            let updated = sb.rpc("update_customer_profile_with_history", &json!({
                "p_customer_id": customer_id, "p_profile": patch_body,
                "p_change_type": change_type, "p_actor": auth.email
            })).await.map_err(|e| {
                if e.code.as_deref() == Some("23505") { problem(409, "Nama pengguna tersebut sudah dipakai akun lain.") }
                else { ApiError::internal(format!("Gagal menyimpan profil: {}", e.message)) }
            })?;
            return Ok(updated);
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        let now = Utc::now().to_rfc3339();
        let mut updated_row = Value::Null;
        if let Some(arr) = store.get_mut("customers").and_then(Value::as_array_mut) {
            for item in arr.iter_mut() {
                if item.get("id").and_then(Value::as_str) == Some(customer_id.as_str()) {
                    item["full_name"] = json!(input.full_name);
                    if let Some(ref uname) = input.username {
                        item["username"] = json!(uname);
                    }
                    item["company"] = json!(input.company);
                    item["division"] = json!(input.division);
                    item["default_location"] = json!(input.default_location);
                    item["profile_completed"] = json!(true);
                    item["updated_at"] = json!(now);
                    updated_row = item.clone();
                    break;
                }
            }
        }
        if store
            .get("customer_profile_history")
            .and_then(Value::as_array)
            .is_none()
        {
            store["customer_profile_history"] = json!([]);
        }
        store["customer_profile_history"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "customer_id": customer_id,
                "change_type": change_type,
                "before_full_name": old_name,
                "after_full_name": input.full_name,
                "before_company": old_company,
                "after_company": input.company,
                "before_division": old_division,
                "after_division": input.division,
                "changed_by": auth.email,
                "changed_at": now
            }));
        self.write_local_store(&store)?;
        Ok(updated_row)
    }

    pub async fn get_customer_orders(&self, customer_id: &str) -> Result<Vec<Value>, ApiError> {
        if let Some(sb) = &self.supabase {
            let params = vec![
                ("select".into(), "*".into()),
                ("customer_id".into(), format!("eq.{}", enc(customer_id))),
                ("order".into(), "order_date.desc,created_at.desc".into()),
                ("limit".into(), "500".into()),
            ];
            let data = sb
                .get("orders", &params, None)
                .await
                .map_err(|e| ApiError::internal(format!("Gagal mengambil pesanan pelanggan: {}", e.message)))?;
            return Ok(data.as_array().cloned().unwrap_or_default());
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let mut rows: Vec<Value> = store
            .get("orders")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|o| o.get("customer_id").and_then(Value::as_str) == Some(customer_id))
            .collect();
        rows.sort_by(|a, b| {
            let ac = a.get("created_at").and_then(Value::as_str).unwrap_or("");
            let bc = b.get("created_at").and_then(Value::as_str).unwrap_or("");
            bc.cmp(ac)
        });
        Ok(rows)
    }

    pub async fn get_customer_history_bundle(
        &self,
        customer_id: &str,
        _customer: &Value,
    ) -> Result<(Vec<Value>, Vec<Value>, Vec<Value>), ApiError> {
        let mut orders = self.get_customer_orders(customer_id).await?;

        if let Some(sb) = &self.supabase {
            let wait_params = vec![
                ("select".into(), "id,order_number,customer_id,user_name,company,division,location,items,total_price,order_day,order_date,payment_method,notes,created_at".into()),
                ("customer_id".into(), format!("eq.{}", enc(customer_id))),
                ("order".into(), "created_at.desc".into()),
                ("limit".into(), "50".into()),
            ];
            let waiting_payments = sb
                .get("waiting_payments", &wait_params, None)
                .await.map_err(|e| ApiError::service_unavailable(format!("Riwayat pembayaran sementara tidak tersedia: {}", e.message)))?
                .as_array().cloned().unwrap_or_default();

            let mut kasbon_map: std::collections::HashMap<String, Value> = std::collections::HashMap::new();
            let kp_by_cid = sb
                .get(
                    "kasbon_payments",
                    &[
                        ("select".into(), "*".into()),
                        ("customer_id".into(), format!("eq.{}", enc(customer_id))),
                        ("order".into(), "period_month.desc".into()),
                        ("limit".into(), "60".into()),
                    ],
                    None,
                )
                .await.map_err(|e| ApiError::service_unavailable(format!("Riwayat pembayaran sementara tidak tersedia: {}", e.message)))?
                .as_array().cloned().unwrap_or_default();
            for row in kp_by_cid {
                let pm = row.get("period_month").and_then(Value::as_str).unwrap_or("");
                let ek = row.get("employee_key").and_then(Value::as_str).unwrap_or("");
                kasbon_map.insert(format!("{}:{}", pm, ek), row);
            }
            let mut kasbon_payments: Vec<Value> = kasbon_map.into_values().collect();
            kasbon_payments.sort_by(|a, b| {
                let pa = a.get("period_month").and_then(Value::as_str).unwrap_or("");
                let pb = b.get("period_month").and_then(Value::as_str).unwrap_or("");
                pb.cmp(pa)
            });

            crate::customers::annotate_kasbon_status(&mut orders, &kasbon_payments);
            return Ok((orders, waiting_payments, kasbon_payments));
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let mut waiting_payments: Vec<Value> = store
            .get("waiting_payments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|w| w.get("customer_id").and_then(Value::as_str) == Some(customer_id))
            .collect();
        waiting_payments.sort_by(|a, b| {
            let ac = a.get("created_at").and_then(Value::as_str).unwrap_or("");
            let bc = b.get("created_at").and_then(Value::as_str).unwrap_or("");
            bc.cmp(ac)
        });

        let mut kasbon_payments: Vec<Value> = store
            .get("kasbon_payments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| {
                p.get("customer_id").and_then(Value::as_str) == Some(customer_id)
            })
            .collect();
        kasbon_payments.sort_by(|a, b| {
            let pa = a.get("period_month").and_then(Value::as_str).unwrap_or("");
            let pb = b.get("period_month").and_then(Value::as_str).unwrap_or("");
            pb.cmp(pa)
        });

        crate::customers::annotate_kasbon_status(&mut orders, &kasbon_payments);
        Ok((orders, waiting_payments, kasbon_payments))
    }

    pub async fn list_legacy_mappings(&self) -> Result<Vec<Value>, ApiError> {
        if let Some(sb) = &self.supabase {
            let params = vec![
                ("select".into(), "*".into()),
                ("order".into(), "mapped_at.desc".into()),
                ("limit".into(), "200".into()),
            ];
            let data = sb.get("customer_legacy_mappings", &params, None).await;
            return Ok(data.ok().and_then(|v| v.as_array().cloned()).unwrap_or_default());
        }
        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        Ok(store
            .get("customer_legacy_mappings")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    pub async fn create_legacy_mapping(
        &self,
        customer_id: &str,
        legacy_user_name: &str,
        legacy_company: &str,
        legacy_division: &str,
        notes: &str,
        mapped_by: &str,
    ) -> Result<Value, ApiError> {
        let name = legacy_user_name.trim();
        let company = normalize_company(legacy_company);
        let division = legacy_division.trim();
        if customer_id.trim().is_empty() || name.is_empty() || company.is_empty() || division.is_empty() {
            return Err(problem(
                400,
                "customer_id, legacy_user_name, legacy_company, dan legacy_division wajib diisi.",
            ));
        }

        if let Some(sb) = &self.supabase {
            return sb.rpc("map_legacy_customer", &json!({
                "p_customer_id": customer_id, "p_name": name, "p_company": company,
                "p_division": division, "p_notes": notes.trim(), "p_actor": mapped_by
            })).await.map_err(|e| ApiError::internal(format!("Pemetaan gagal: {}", e.message)));
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if !store.get("customers").and_then(Value::as_array).map(|rows| rows.iter().any(|c| c["id"].as_str() == Some(customer_id))).unwrap_or(false) {
            return Err(problem(404, "Pelanggan tujuan tidak ditemukan."));
        }
        let matches = |o: &Value| identity_part(o["user_name"].as_str().unwrap_or("")) == identity_part(name)
            && identity_part(&normalize_company(o["company"].as_str().unwrap_or(""))) == identity_part(&company)
            && identity_part(o["division"].as_str().unwrap_or("")) == identity_part(division);
        for table in ["orders", "waiting_payments", "history_payments", "kasbon_payments"] {
            if store.get(table).and_then(Value::as_array).map(|rows| rows.iter().any(|o| matches(o) && o.get("customer_id").and_then(Value::as_str).map(|id| id != customer_id).unwrap_or(false))).unwrap_or(false) {
                return Err(problem(409, "Identitas lama sudah terhubung ke pelanggan lain. Tinjau secara manual."));
            }
        }
        let mut count = 0i64;
        if let Some(orders) = store.get_mut("orders").and_then(Value::as_array_mut) {
            for ord in orders.iter_mut() {
                let has_cid = ord
                    .get("customer_id")
                    .and_then(Value::as_str)
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                if has_cid {
                    continue;
                }
                let on = ord.get("user_name").and_then(Value::as_str).unwrap_or("");
                let oc = normalize_company(ord.get("company").and_then(Value::as_str).unwrap_or(""));
                let od = ord.get("division").and_then(Value::as_str).unwrap_or("");
                if identity_part(on) == identity_part(name)
                    && identity_part(&oc) == identity_part(&company)
                    && identity_part(od) == identity_part(division)
                {
                    ord["customer_id"] = json!(customer_id);
                    count += 1;
                }
            }
        }
        for table in ["waiting_payments", "history_payments", "kasbon_payments"] {
            if let Some(rows) = store.get_mut(table).and_then(Value::as_array_mut) {
                for row in rows { if matches(row) { row["customer_id"] = json!(customer_id); } }
            }
        }
        if store
            .get("customer_legacy_mappings")
            .and_then(Value::as_array)
            .is_none()
        {
            store["customer_legacy_mappings"] = json!([]);
        }
        let row = json!({
            "id": store["customer_legacy_mappings"].as_array().map(|a| a.len() + 1).unwrap_or(1),
            "customer_id": customer_id,
            "legacy_user_name": name,
            "legacy_company": company,
            "legacy_division": division,
            "matched_orders_count": count,
            "notes": notes.trim(),
            "mapped_by": mapped_by,
            "mapped_at": Utc::now().to_rfc3339()
        });
        store["customer_legacy_mappings"]
            .as_array_mut()
            .unwrap()
            .push(row.clone());
        self.write_local_store(&store)?;
        Ok(row)
    }

    // =========================================================
    // ML RECOMMENDATIONS, EVENTS & ADMIN DASHBOARDS
    // =========================================================
    pub async fn get_recommendations_for_customer(
        &self,
        customer_id: Option<&str>,
        day: &str,
        limit: usize,
    ) -> Result<Value, ApiError> {
        let available_menus: Vec<Value> = self
            .get_menus_by_day(day)
            .await?
            .into_iter()
            .filter_map(|m| serde_json::to_value(m).ok())
            .collect();
        let orders = self
            .get_orders(&OrderFilters::default())
            .await
            .unwrap_or_default();
        let request_id = format!("rec-{}", Uuid::new_v4());

        if let Some(sb) = &self.supabase {
            let run_params = vec![
                ("select".into(), "*".into()),
                ("is_active".into(), "eq.true".into()),
                ("model_type".into(), "in.(item_cf,implicit_als)".into()),
                ("order".into(), "published_at.desc".into()),
                ("limit".into(), "1".into()),
            ];
            if let Ok(run_res) = sb.get("ml_model_runs", &run_params, None).await {
                if let Some(run) = run_res.as_array().and_then(|a| a.first()) {
                    let run_id = run.get("run_id").and_then(Value::as_str).unwrap_or("");
                    let model_version = run
                        .get("model_version")
                        .and_then(Value::as_str)
                        .unwrap_or("item_cf");
                    let model_type = run
                        .get("model_type")
                        .and_then(Value::as_str)
                        .unwrap_or("item_cf");
                    if !run_id.is_empty() {
                        let mut ml_rows: Vec<Value> = Vec::new();
                        if let Some(cid) = customer_id {
                            let rec_params = vec![
                                ("select".into(), "*".into()),
                                ("run_id".into(), format!("eq.{}", enc(run_id))),
                                ("customer_id".into(), format!("eq.{}", enc(cid))),
                                ("order".into(), "rank.asc".into()),
                                ("limit".into(), "30".into()),
                            ];
                            if let Ok(rows) = sb.get("ml_menu_recommendations", &rec_params, None).await {
                                ml_rows = rows.as_array().cloned().unwrap_or_default();
                            }
                        }
                        if !ml_rows.is_empty() {
                            let items = crate::ml_store::filter_and_hydrate_ml_recommendations(
                                &ml_rows,
                                &available_menus,
                                &orders,
                                limit,
                            );
                            return Ok(json!({
                                "request_id": request_id,
                                "day": day,
                                "model_version": model_version,
                                "source": model_type,
                                "is_personalized": items.iter().any(|i| i.get("source").and_then(Value::as_str) == Some(model_type)),
                                "published_at": run.get("published_at").cloned().unwrap_or(Value::Null),
                                "recommendations": items
                            }));
                        }
                    }
                }
            }
        }

        let fallback = crate::ml_store::build_popular_fallback_recommendations(
            &available_menus,
            &orders,
            limit,
        );
        Ok(json!({
            "request_id": request_id,
            "day": day,
            "model_version": "popular_baseline_live",
            "source": "popular_baseline",
            "is_personalized": false,
            "published_at": Value::Null,
            "recommendations": fallback
        }))
    }

    pub async fn register_order_attribution(&self, order: &Value, attrs: &[Value]) -> Result<(), ApiError> {
        let number = order["order_number"].as_str().unwrap_or("");
        if let Some(sb) = &self.supabase {
            sb.rpc("register_order_attribution", &json!({"p_order_number": number, "p_attributions": attrs})).await
                .map_err(|e| ApiError::internal(e.message))?;
            return Ok(());
        }
        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if !store["ml_order_attributions"].is_array() { store["ml_order_attributions"] = json!([]); }
        for attr in attrs.iter().take(20) {
            let mid = attr["menu_id"].as_str().unwrap_or("");
            let rid = attr["request_id"].as_str().unwrap_or("");
            let impression = store.get("ml_recommendation_events").and_then(Value::as_array).and_then(|events| events.iter().find(|ev|
                ev["event_type"] == "impression" && ev["menu_id"].as_str() == Some(mid) && ev["request_id"].as_str() == Some(rid)
                && ev.get("customer_id").unwrap_or(&Value::Null) == order.get("customer_id").unwrap_or(&Value::Null)
            )).cloned();
            let in_order = order["items"].as_array().map(|items| items.iter().any(|it| it["id"].as_str() == Some(mid))).unwrap_or(false);
            if !in_order { continue; }
            if let Some(mut ev) = impression {
                ev["order_number"] = json!(number);
                ev["event_id"] = json!(format!("pur:{number}:{mid}"));
                ev["event_type"] = json!("purchase");
                ev["order_date"] = order["order_date"].clone();
                ev["purchase_verified"] = json!(true);
                let pending = store["ml_order_attributions"].as_array_mut().unwrap();
                if !pending.iter().any(|a| a["event_id"] == ev["event_id"]) { pending.push(ev); }
            }
        }
        crate::ml_store::emit_local_purchase_events(&mut store, number);
        self.write_local_store(&store)?;
        Ok(())
    }

    pub async fn record_recommendation_event(
        &self,
        customer_id: Option<&str>,
        event: &Value,
    ) -> Result<bool, ApiError> {
        let mut record = event.clone();
        if let Some(cid) = customer_id {
            record["customer_id"] = json!(cid);
        }
        let event_id = record
            .get("event_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if let Some(sb) = &self.supabase {
            let res = sb
                .post(
                    "ml_recommendation_events",
                    &[("on_conflict".into(), "event_id".into())],
                    &record,
                    Some("resolution=ignore-duplicates,return=representation"),
                )
                .await
                .map_err(|e| ApiError::internal(format!("Gagal mencatat event rekomendasi: {}", e.message)))?;
            let inserted = res.as_array().map(|a| !a.is_empty()).unwrap_or(false);
            return Ok(inserted);
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if store
            .get("ml_recommendation_events")
            .and_then(Value::as_array)
            .is_none()
        {
            store["ml_recommendation_events"] = json!([]);
        }
        let arr = store["ml_recommendation_events"].as_array_mut().unwrap();
        if arr
            .iter()
            .any(|e| e.get("event_id").and_then(Value::as_str) == Some(event_id.as_str()))
        {
            return Ok(false);
        }
        record["created_at"] = json!(Utc::now().to_rfc3339());
        arr.push(record);
        self.write_local_store(&store)?;
        Ok(true)
    }

    pub async fn get_admin_ml_segments(
        &self,
        segment_filter: Option<&str>,
        search: Option<&str>,
    ) -> Result<Value, ApiError> {
        if let Some(sb) = &self.supabase {
            let run_params = vec![
                ("select".into(), "*".into()),
                ("model_type".into(), "eq.rfm_kmeans".into()),
                ("is_active".into(), "eq.true".into()),
                ("limit".into(), "1".into()),
            ];
            let run = sb
                .get("ml_model_runs", &run_params, None)
                .await
                .ok()
                .and_then(|v| v.as_array().and_then(|a| a.first()).cloned());

            let Some(run) = run else {
                return Ok(json!({
                    "has_model": false,
                    "status": "not_trained",
                    "message": "Model segmentasi RFM K-Means belum dijalankan. Jalankan pipeline Python di 6/ml untuk menerbitkan hasil segmentasi.",
                    "summaries": [],
                    "customers": []
                }));
            };

            let run_id = run.get("run_id").and_then(Value::as_str).unwrap_or("");
            let summaries = sb
                .get(
                    "ml_segment_summaries",
                    &[
                        ("select".into(), "*".into()),
                        ("run_id".into(), format!("eq.{}", enc(run_id))),
                        ("order".into(), "customer_count.desc".into()),
                    ],
                    None,
                )
                .await
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();

            let seg_rows = sb
                .get(
                    "ml_customer_segments",
                    &[
                        ("select".into(), "*".into()),
                        ("run_id".into(), format!("eq.{}", enc(run_id))),
                        ("order".into(), "monetary_total.desc".into()),
                        ("limit".into(), "500".into()),
                    ],
                    None,
                )
                .await
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();

            let cust_rows = sb
                .get(
                    "customers",
                    &[("select".into(), "id,full_name,company,division,email".into())],
                    None,
                )
                .await
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            let cust_map: HashMap<String, Value> = cust_rows
                .into_iter()
                .filter_map(|c| {
                    let id = c.get("id").and_then(Value::as_str)?.to_string();
                    Some((id, c))
                })
                .collect();

            let q = search.unwrap_or("").trim().to_lowercase();
            let sf = segment_filter.unwrap_or("").trim();

            let customers: Vec<Value> = seg_rows
                .into_iter()
                .map(|mut row| {
                    if let Some(cid) = row.get("customer_id").and_then(Value::as_str) {
                        if let Some(c) = cust_map.get(cid) {
                            row["full_name"] = c.get("full_name").cloned().unwrap_or(json!(""));
                            row["company"] = c.get("company").cloned().unwrap_or(json!(""));
                            row["division"] = c.get("division").cloned().unwrap_or(json!(""));
                        }
                    }
                    row
                })
                .filter(|row| {
                    if !sf.is_empty() && sf != "Semua" {
                        let lbl = row
                            .get("segment_label")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if lbl != sf {
                            return false;
                        }
                    }
                    if !q.is_empty() {
                        let hay = format!(
                            "{} {} {} {}",
                            row.get("full_name").and_then(Value::as_str).unwrap_or(""),
                            row.get("company").and_then(Value::as_str).unwrap_or(""),
                            row.get("division").and_then(Value::as_str).unwrap_or(""),
                            row.get("segment_label").and_then(Value::as_str).unwrap_or("")
                        )
                        .to_lowercase();
                        return hay.contains(&q);
                    }
                    true
                })
                .collect();

            return Ok(json!({
                "has_model": true,
                "status": "published",
                "run": run,
                "summaries": summaries,
                "customers": customers
            }));
        }

        Ok(json!({
            "has_model": false,
            "status": "not_trained",
            "message": "Mode lokal belum memiliki snapshot segmentasi. Jalankan pipeline Python di 6/ml.",
            "summaries": [],
            "customers": []
        }))
    }

    pub async fn get_admin_ml_recommendations(&self) -> Result<Value, ApiError> {
        let menus = self
            .get_all_menus_with_schedules()
            .await
            .map(|(m, _)| m)
            .unwrap_or_default();
        let menu_names: HashMap<String, String> = menus
            .into_iter()
            .map(|m| (m.id, m.name))
            .collect();

        if let Some(sb) = &self.supabase {
            let runs = sb
                .get(
                    "ml_model_runs",
                    &[
                        ("select".into(), "*".into()),
                        ("model_type".into(), "in.(item_cf,implicit_als)".into()),
                        ("order".into(), "created_at.desc".into()),
                        ("limit".into(), "5".into()),
                    ],
                    None,
                )
                .await
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();

            let active_run = runs
                .iter()
                .find(|r| r.get("is_active").and_then(Value::as_bool) == Some(true))
                .cloned();

            let events = sb
                .get(
                    "ml_recommendation_events",
                    &[
                        ("select".into(), "event_type,menu_id,source,model_version,purchase_verified".into()),
                        ("limit".into(), "5000".into()),
                    ],
                    None,
                )
                .await
                .ok()
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();

            let (mut impressions, mut clicks, mut add_to_cart, mut purchases) = (0i64, 0i64, 0i64, 0i64);
            let mut top_menus_map: HashMap<String, (i64, i64, i64)> = HashMap::new();
            for ev in &events {
                if ev["event_type"] == "purchase" && ev["purchase_verified"] != true { continue; }
                let et = ev.get("event_type").and_then(Value::as_str).unwrap_or("");
                let mid = ev.get("menu_id").and_then(Value::as_str).unwrap_or("").to_string();
                let entry = top_menus_map.entry(mid).or_insert((0, 0, 0));
                match et {
                    "impression" => {
                        impressions += 1;
                        entry.0 += 1;
                    }
                    "click" => {
                        clicks += 1;
                        entry.1 += 1;
                    }
                    "add_to_cart" => {
                        add_to_cart += 1;
                    }
                    "purchase" => {
                        purchases += 1;
                        entry.2 += 1;
                    }
                    _ => {}
                }
            }

            let mut top_recommended: Vec<Value> = top_menus_map
                .into_iter()
                .map(|(mid, (imp, clk, pur))| {
                    json!({
                        "menu_id": mid,
                        "menu_name": menu_names.get(&mid).cloned().unwrap_or(mid.clone()),
                        "impressions": imp,
                        "clicks": clk,
                        "purchases": pur
                    })
                })
                .collect();
            top_recommended.sort_by(|a, b| {
                let ai = a.get("impressions").and_then(Value::as_i64).unwrap_or(0);
                let bi = b.get("impressions").and_then(Value::as_i64).unwrap_or(0);
                bi.cmp(&ai)
            });
            top_recommended.truncate(10);

            let mut segment_affinity: Vec<Value> = Vec::new();
            if let Some(ref run) = active_run {
                if let Some(run_id) = run.get("run_id").and_then(Value::as_str) {
                    segment_affinity = sb
                        .get(
                            "ml_segment_menu_affinity",
                            &[
                                ("select".into(), "*".into()),
                                ("run_id".into(), format!("eq.{}", enc(run_id))),
                                ("order".into(), "order_count.desc".into()),
                                ("limit".into(), "60".into()),
                            ],
                            None,
                        )
                        .await
                        .ok()
                        .and_then(|v| v.as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|mut row| {
                            if let Some(mid) = row.get("menu_id").and_then(Value::as_str) {
                                row["menu_name"] = json!(menu_names.get(mid).cloned().unwrap_or_else(|| mid.to_string()));
                            }
                            row
                        })
                        .collect();
                }
            }

            return Ok(json!({
                "has_model": active_run.is_some(),
                "active_run": active_run,
                "recent_runs": runs,
                "funnel": {
                    "impressions": impressions,
                    "clicks": clicks,
                    "add_to_cart": add_to_cart,
                    "purchases": purchases
                },
                "top_recommended_menus": top_recommended,
                "segment_affinity": segment_affinity
            }));
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let events = store
            .get("ml_recommendation_events")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let (mut impressions, mut clicks, mut add_to_cart, mut purchases) = (0i64, 0i64, 0i64, 0i64);
        for ev in &events {
            if ev["event_type"] == "purchase" && ev["purchase_verified"] != true { continue; }
            match ev.get("event_type").and_then(Value::as_str).unwrap_or("") {
                "impression" => impressions += 1,
                "click" => clicks += 1,
                "add_to_cart" => add_to_cart += 1,
                "purchase" => purchases += 1,
                _ => {}
            }
        }
        Ok(json!({
            "has_model": false,
            "active_run": Value::Null,
            "recent_runs": [],
            "funnel": {
                "impressions": impressions,
                "clicks": clicks,
                "add_to_cart": add_to_cart,
                "purchases": purchases
            },
            "top_recommended_menus": [],
            "segment_affinity": []
        }))
    }
}


impl Db {
    pub async fn is_username_taken(
        &self,
        username: &str,
        exclude_customer_id: Option<&str>,
    ) -> Result<bool, ApiError> {
        let norm = username.trim().to_lowercase();
        if norm.is_empty() {
            return Ok(false);
        }
        if let Some(sb) = &self.supabase {
            let params = vec![
                ("select".into(), "id,username".into()),
                ("username".into(), format!("imatch.{}", enc(&exact_identity_pattern(&norm)))),
                ("limit".into(), "5".into()),
            ];
            let res = sb.get("customers", &params, None).await.map_err(|e| {
                if e.message.contains("username") {
                    problem(
                        503,
                        "Kolom username belum ada di database. Jalankan migrasi 012_customer_username.sql di Supabase.",
                    )
                } else {
                    ApiError::internal(format!("Gagal memeriksa ketersediaan nama pengguna: {}", e.message))
                }
            })?;
            let taken = res
                .as_array()
                .map(|arr| {
                    arr.iter().any(|row| {
                        let id = row.get("id").and_then(Value::as_str).unwrap_or("");
                        exclude_customer_id.map(|ex| ex != id).unwrap_or(true)
                    })
                })
                .unwrap_or(false);
            return Ok(taken);
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let taken = store
            .get("customers")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter().any(|row| {
                    let id = row.get("id").and_then(Value::as_str).unwrap_or("");
                    let u = row.get("username").and_then(Value::as_str).unwrap_or("");
                    u.eq_ignore_ascii_case(&norm)
                        && exclude_customer_id.map(|ex| ex != id).unwrap_or(true)
                })
            })
            .unwrap_or(false);
        Ok(taken)
    }

    pub async fn find_customer_by_username(&self, username: &str) -> Result<Option<Value>, ApiError> {
        let norm = username.trim().to_lowercase();
        if norm.is_empty() {
            return Ok(None);
        }
        if let Some(sb) = &self.supabase {
            let params = vec![
                ("select".into(), "id,auth_user_id,email,username,full_name".into()),
                ("username".into(), format!("imatch.{}", enc(&exact_identity_pattern(&norm)))),
                ("limit".into(), "2".into()),
            ];
            let res = sb.get("customers", &params, None).await.map_err(|e| {
                if e.message.contains("username") {
                    problem(
                        503,
                        "Kolom username belum ada di database. Jalankan migrasi 012_customer_username.sql di Supabase.",
                    )
                } else {
                    ApiError::internal(format!("Gagal mencari nama pengguna: {}", e.message))
                }
            })?;
            let rows = res.as_array().cloned().unwrap_or_default();
            if rows.len() == 1 {
                return Ok(rows.into_iter().next());
            }
            return Ok(None);
        }

        let _guard = self.local_lock.lock().await;
        let store = self.read_local_store()?;
        let matches: Vec<Value> = store
            .get("customers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|row| {
                row.get("username")
                    .and_then(Value::as_str)
                    .map(|u| u.eq_ignore_ascii_case(&norm))
                    .unwrap_or(false)
            })
            .collect();
        if matches.len() == 1 {
            Ok(matches.into_iter().next())
        } else {
            Ok(None)
        }
    }

    pub async fn upsert_initial_customer_on_signup(
        &self,
        auth_user_id: &str,
        email: &str,
        full_name: &str,
        username: Option<&str>,
    ) -> Result<(), ApiError> {
        if let Some(sb) = &self.supabase {
            let mut body = json!({
                "auth_user_id": auth_user_id,
                "email": email,
                "auth_provider": "email",
                "full_name": full_name,
                "company": "PT BMT",
                "division": "",
                "default_location": "",
                "profile_completed": false
            });
            if let Some(u) = username.filter(|s| !s.trim().is_empty()) {
                body["username"] = json!(u.trim().to_lowercase());
            }
            sb
                .post(
                    "customers",
                    &[("on_conflict".into(), "auth_user_id".into())],
                    &body,
                    Some("resolution=ignore-duplicates,return=minimal"),
                )
                .await.map_err(|e| if e.code.as_deref() == Some("23505") { problem(409, "Nama pengguna sudah digunakan. Login dengan email lalu pilih nama pengguna lain.") } else { ApiError::internal(e.message) })?;
            return Ok(());
        }

        let _guard = self.local_lock.lock().await;
        let mut store = self.read_local_store()?;
        if store.get("customers").and_then(Value::as_array).is_none() {
            store["customers"] = json!([]);
        }
        let now = Utc::now().to_rfc3339();
        let arr = store["customers"].as_array_mut().unwrap();
        if let Some(existing) = arr
            .iter_mut()
            .find(|c| c.get("auth_user_id").and_then(Value::as_str) == Some(auth_user_id))
        {
            existing["full_name"] = json!(full_name);
            if let Some(u) = username.filter(|s| !s.trim().is_empty()) {
                existing["username"] = json!(u.trim().to_lowercase());
            }
            existing["updated_at"] = json!(now);
        } else {
            arr.push(json!({
                "id": Uuid::new_v4().to_string(),
                "auth_user_id": auth_user_id,
                "email": email,
                "username": username.map(|u| u.trim().to_lowercase()),
                "auth_provider": "email",
                "full_name": full_name,
                "company": "PT BMT",
                "division": "",
                "default_location": "",
                "profile_completed": false,
                "created_at": now,
                "updated_at": now
            }));
        }
        self.write_local_store(&store)?;
        Ok(())
    }
}
