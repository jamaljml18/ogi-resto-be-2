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
    pub async fn get_waiting_payments(&self, page: usize) -> Result<Value, ApiError> {
        self.require_kasbon_backend_key()?;
        if self.config.is_supabase_configured() && self.supabase.is_none() {
            return Err(waiting_failure(None));
        }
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
        Ok(json!({ "payments": payments, "hasMore": has_more, "page": page }))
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

        let employee = employee_orders[0];
        let now = Utc::now().to_rfc3339();
        let record = json!({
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

        let order = json!({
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

            let p_status = waiting
                .get("payment_status")
                .and_then(Value::as_str)
                .unwrap_or("waiting")
                .to_string();
            if let Some(map) = waiting.as_object_mut() {
                map.insert("payment_status".to_string(), Value::String(p_status.clone()));
                if p_status == "waiting" {
                    map.insert(
                        "payment_status_token".to_string(),
                        Value::String(status_token),
                    );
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
