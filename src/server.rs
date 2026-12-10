use crate::auth::{extract_bearer_token, AdminUser, AuthConfig};
use crate::csv_util::{build_kasbon_csv, build_orders_csv, sanitize_for_csv};
use crate::customer_auth::{CustomerAuthConfig, VerifiedCustomerAuth};
use crate::customers::{validate_profile_input, validate_username};
use crate::db::{CreateOrderInput, CreatePaymentOptions, Db, OrderFilters};
use crate::error::{problem, ApiError};
use crate::kasbon::{period_bounds, period_bounds_from_values, summarize_kasbon};
use crate::ml_store::validate_recommendation_event;
use crate::order_editing::{
    price_checkout_items, validate_customer_name, validate_order_customer_edit, validate_order_edit,
};
use crate::order_grouping::group_orders_by_customer_day;
use crate::payment_history::{
    history_page, jakarta_date, jakarta_offset, payment_history_id, validate_manual_payment_history,
};
use crate::seed_data::DAYS_OF_WEEK;
use crate::waiting_payments::order_reference;
use crate::whatsapp_webhook::{receive_handler, verify_handler, WhatsappConfig};
use axum::{
    async_trait,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequestParts, Path, Query, State},
    http::{header, request::Parts, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post, put},
    Json, Router,
};
use chrono::{Datelike, Utc, Weekday};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use tower_http::cors::CorsLayer;

pub struct AppState {
    pub db: Db,
    pub auth: AuthConfig,
    pub customer_auth: CustomerAuthConfig,
    pub http: reqwest::Client,
    pub whatsapp: WhatsappConfig,
}

pub struct RequireAdmin(pub AdminUser);

pub struct RequireCustomer(pub VerifiedCustomerAuth);

pub struct OptionalCustomer(pub Option<VerifiedCustomerAuth>);

#[async_trait]
impl FromRequestParts<Arc<AppState>> for RequireCustomer {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let auth_hdr = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let token = extract_bearer_token(auth_hdr).unwrap_or("");
        let verified = state.customer_auth.verify_token(&state.http, token).await?;
        Ok(RequireCustomer(verified))
    }
}

#[async_trait]
impl FromRequestParts<Arc<AppState>> for OptionalCustomer {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let auth_hdr = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let Some(token) = extract_bearer_token(auth_hdr) else {
            return Ok(OptionalCustomer(None));
        };
        if token.trim().is_empty() {
            return Ok(OptionalCustomer(None));
        }
        let verified = state.customer_auth.verify_token(&state.http, token).await?;
        Ok(OptionalCustomer(Some(verified)))
    }
}

#[async_trait]
impl FromRequestParts<Arc<AppState>> for RequireAdmin {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &Arc<AppState>,
    ) -> Result<Self, Self::Rejection> {
        let auth_hdr = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());
        let token = extract_bearer_token(auth_hdr).unwrap_or("");
        let payload = state.auth.verify_token(token).ok_or_else(|| {
            problem(
                401,
                "Sesi tidak valid atau telah kedaluwarsa. Silakan login kembali.",
            )
        })?;
        Ok(RequireAdmin(AdminUser {
            username: payload.username,
            role: payload.role,
        }))
    }
}

fn parse_body_json(bytes: &Bytes) -> Result<Value, ApiError> {
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    serde_json::from_slice(bytes)
        .map_err(|_| problem(400, "Format JSON request tidak valid."))
}

pub fn get_indonesian_day_name() -> &'static str {
    let now_wib = Utc::now().with_timezone(&jakarta_offset());
    match now_wib.weekday() {
        Weekday::Mon => "Senin",
        Weekday::Tue => "Selasa",
        Weekday::Wed => "Rabu",
        Weekday::Thu => "Kamis",
        Weekday::Fri => "Jumat",
        Weekday::Sat => "Sabtu",
        Weekday::Sun => "Minggu",
    }
}

fn parse_price_i64(val: Option<&Value>) -> i64 {
    let Some(v) = val else { return 0 };
    if let Some(i) = v.as_i64() {
        return i;
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() {
            return f.trunc() as i64;
        }
    }
    if let Some(s) = v.as_str() {
        if let Ok(i) = s.trim().parse::<i64>() {
            return i;
        }
    }
    0
}

fn hex64_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[a-f0-9]{64}$").expect("valid hex64 regex"))
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        // 1. Auth
        .route("/api/auth/login", post(login_handler))
        .route("/api/admin/login", post(login_handler))
        // 2. Public & Customer-Authenticated
        .route("/api/health", get(health_handler))
        .route("/api/days", get(days_handler))
        .route("/api/divisions", get(divisions_handler))
        .route("/api/menu", get(menu_by_day_handler))
        .route("/api/recommendations", get(recommendations_handler))
        .route(
            "/api/recommendations/events",
            post(recommendation_event_handler),
        )
        .route(
            "/api/customer/auth/register",
            post(customer_register_handler),
        )
        .route("/api/customer/auth/login", post(customer_login_handler))
        .route("/api/customer/me", get(customer_me_handler))
        .route("/api/customer/profile", put(customer_update_profile_handler))
        .route("/api/customer/orders", get(customer_orders_handler))
        .route("/api/orders", post(submit_order_handler))
        .route("/api/orders/payment-status", post(payment_status_handler))
        // 3. WhatsApp Meta Webhook
        .route(
            "/api/webhooks/whatsapp",
            get(verify_handler).post(receive_handler),
        )
        // 4. Admin Session
        .route("/api/admin/session", get(admin_session_handler))
        // 5. Admin Menus & Schedules
        .route(
            "/api/admin/menus",
            get(admin_get_menus_handler).post(admin_create_menu_handler),
        )
        .route(
            "/api/admin/menus/schedules",
            put(admin_update_schedules_handler),
        )
        .route("/api/admin/schedules", put(admin_update_schedules_handler))
        .route(
            "/api/admin/menus/:id",
            put(admin_update_menu_handler).delete(admin_delete_menu_handler),
        )
        // 6. Admin Orders, Editing & CSV
        .route("/api/admin/orders", get(admin_get_orders_handler))
        .route(
            "/api/admin/orders/export-csv",
            get(admin_export_orders_csv_handler),
        )
        .route(
            "/api/admin/orders/:orderNumber/edit",
            get(admin_get_order_edit_handler),
        )
        .route(
            "/api/admin/orders/:orderNumber/items",
            put(admin_edit_order_items_handler),
        )
        .route(
            "/api/admin/orders/:orderNumber/customer",
            patch(admin_edit_order_customer_handler),
        )
        .route(
            "/api/admin/orders/:orderNumber",
            delete(admin_delete_order_handler),
        )
        // 7. Admin Waiting Payments
        .route(
            "/api/admin/waiting-payments",
            get(admin_get_waiting_payments_handler),
        )
        .route(
            "/api/admin/waiting-payments/settings",
            get(admin_get_waiting_settings_handler).put(admin_update_waiting_settings_handler),
        )
        .route(
            "/api/admin/waiting-payments/:orderNumber/pay",
            post(admin_pay_waiting_handler),
        )
        .route(
            "/api/admin/waiting-payments/:orderNumber",
            delete(admin_delete_waiting_handler),
        )
        // 8. Admin Kasbon
        .route("/api/admin/kasbon", get(admin_get_kasbon_handler))
        .route(
            "/api/admin/kasbon/payments",
            put(admin_set_kasbon_payment_handler),
        )
        .route(
            "/api/admin/kasbon/customer",
            patch(admin_rename_kasbon_customer_handler),
        )
        .route(
            "/api/admin/kasbon/export-csv",
            get(admin_export_kasbon_csv_handler),
        )
        // 9. Admin Payment History
        .route(
            "/api/admin/history-payments",
            get(admin_get_history_payments_handler).post(admin_create_history_payment_handler),
        )
        .route(
            "/api/admin/history-payments/:id",
            put(admin_update_history_payment_handler)
                .delete(admin_delete_history_payment_handler),
        )
        // 10. Admin Divisions, Legacy Identity Mappings & ML Dashboards
        .route(
            "/api/admin/divisions",
            get(admin_get_divisions_handler).post(admin_create_division_handler),
        )
        .route(
            "/api/admin/legacy-mappings",
            get(admin_get_legacy_mappings_handler).post(admin_create_legacy_mapping_handler),
        )
        .route("/api/admin/ml/segments", get(admin_ml_segments_handler))
        .route(
            "/api/admin/ml/recommendations",
            get(admin_ml_recommendations_handler),
        )
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .layer(CorsLayer::permissive())
        .with_state(state)
}

// =========================================================
// HANDLERS
// =========================================================

async fn health_handler() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "timestamp": Utc::now().to_rfc3339()
    }))
}

async fn login_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    if !state.auth.is_configured() {
        return Err(problem(
            503,
            "Konfigurasi autentikasi admin belum lengkap. Isi ADMIN_USERNAME, ADMIN_PASSWORD, dan JWT_SECRET pada backend.",
        ));
    }
    let body = parse_body_json(&bytes)?;
    let username = body.get("username").and_then(Value::as_str).unwrap_or("");
    let password = body.get("password").and_then(Value::as_str).unwrap_or("");
    if state.auth.verify_credentials(username, password) {
        let token = state.auth.generate_token(username);
        return Ok(Json(json!({
            "success": true,
            "token": token,
            "user": { "username": username, "role": "admin" }
        })));
    }
    Err(problem(401, "Username atau password admin salah!"))
}

async fn days_handler() -> Json<Value> {
    Json(json!({
        "days": DAYS_OF_WEEK,
        "today": get_indonesian_day_name()
    }))
}

async fn menu_by_day_handler(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let day = query
        .get("day")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| get_indonesian_day_name().to_string());
    let menus = state.db.get_menus_by_day(&day).await.map_err(|e| {
        eprintln!("Error get menu: {}", e.message);
        problem(500, format!("Gagal memuat menu: {}", e.message))
    })?;
    Ok(Json(json!({ "day": day, "menus": menus })))
}

async fn submit_order_handler(
    State(state): State<Arc<AppState>>,
    OptionalCustomer(maybe_customer): OptionalCustomer,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = parse_body_json(&bytes)?;

    if state.customer_auth.require_customer_checkout && maybe_customer.is_none() {
        return Err(problem(
            401,
            "Silakan login akun pelanggan terlebih dahulu sebelum melakukan pemesanan.",
        ));
    }

    let (verified_customer_id, user_name, company, division) = if let Some(ref auth_cust) =
        maybe_customer
    {
        let profile = state.db.get_or_create_customer(auth_cust).await?;
        let profile_completed = profile
            .get("profile_completed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !profile_completed {
            return Err(problem(
                403,
                "Profil pelanggan belum lengkap. Silakan lengkapi nama dan divisi sebelum memesan.",
            ));
        }
        let cid = profile
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| ApiError::internal("customer_id tidak ditemukan."))?
            .to_string();

        // Tolak jika payload mencoba memanipulasi customer_id milik pelanggan lain
        if let Some(payload_cid) = body
            .get("customer_id")
            .or_else(|| body.get("customerId"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if payload_cid != cid {
                return Err(problem(
                    403,
                    "Identitas pelanggan pada request tidak sesuai dengan sesi login Anda.",
                ));
            }
        }

        let pname = profile
            .get("full_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| problem(403, "Nama profil pelanggan belum lengkap."))?
            .to_string();
        let pcomp = profile
            .get("company")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("PT BMT")
            .to_string();
        let pdiv = profile
            .get("division")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| problem(403, "Divisi profil pelanggan belum lengkap."))?
            .to_string();
        (Some(cid), pname, pcomp, pdiv)
    } else {
        let un = body
            .get("userName")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| problem(400, "Nama pemesan wajib diisi!"))?
            .to_string();
        let co = body
            .get("company")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| problem(400, "Perusahaan wajib diisi atau dipilih!"))?
            .to_string();
        let dv = body
            .get("division")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| problem(400, "Divisi wajib diisi atau dipilih!"))?
            .to_string();
        (None, un, co, dv)
    };

    let location = body
        .get("location")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| problem(400, "Lokasi makanan wajib diisi atau dipilih!"))?;
    let raw_items = body
        .get("items")
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .ok_or_else(|| problem(400, "Minimal harus memilih 1 menu makanan!"))?;

    let (checkout_menus, _) = state
        .db
        .get_all_menus_with_schedules()
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Gagal menyimpan pesanan. Periksa koneksi dan migrasi database.",
            )
        })?;

    let priced = price_checkout_items(raw_items, &checkout_menus)?;
    let sanitized_items: Vec<Value> = priced
        .items
        .into_iter()
        .map(|item| {
            json!({
                "id": item.id,
                "name": sanitize_for_csv(&item.name),
                "price": item.price,
                "qty": item.qty,
                "subtotal": item.subtotal
            })
        })
        .collect();

    let order_day = body
        .get("orderDay")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| get_indonesian_day_name())
        .to_string();
    let order_date = body
        .get("orderDate")
        .and_then(Value::as_str)
        .map(String::from);
    let payment_method = if body.get("paymentMethod").and_then(Value::as_str) == Some("Kasbon") {
        "Kasbon".to_string()
    } else {
        "Cash".to_string()
    };
    let payment_token = body
        .get("paymentToken")
        .and_then(Value::as_str)
        .map(String::from);
    let notes = body
        .get("notes")
        .and_then(Value::as_str)
        .map(sanitize_for_csv)
        .unwrap_or_default();

    let new_order = state
        .db
        .create_order(CreateOrderInput {
            customer_id: verified_customer_id.clone(),
            user_name: sanitize_for_csv(&user_name),
            company: sanitize_for_csv(&company),
            division: sanitize_for_csv(&division),
            location: sanitize_for_csv(location),
            items: Value::Array(sanitized_items),
            total_price: priced.total,
            order_day,
            order_date: order_date.clone(),
            payment_method,
            payment_token,
            notes,
        })
        .await
        .map_err(|e| {
            eprintln!("Error submit order: {}", e.message);
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Gagal menyimpan pesanan. Periksa koneksi dan migrasi database.",
            )
        })?;

    // Analytics is best-effort; the database emits purchases only after settlement.
    if let Some(attrs) = body.get("recommendationAttribution").and_then(Value::as_array) {
        if let Err(error) = state.db.register_order_attribution(&new_order, attrs).await {
            eprintln!("Atribusi pesanan belum tercatat: {}", error.message);
        }
    }

    let msg = if new_order.get("payment_status").and_then(Value::as_str) == Some("waiting") {
        "Pesanan menunggu pembayaran."
    } else {
        "Pesanan berhasil dicatat!"
    };

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "success": true,
            "message": msg,
            "order": new_order
        })),
    ))
}

async fn payment_status_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Response {
    let res: Result<Value, ApiError> = async {
        let body = parse_body_json(&bytes)?;
        let num = order_reference(body.get("orderNumber").and_then(Value::as_str))?;
        let token = body.get("token").and_then(Value::as_str);
        state
            .db
            .get_order_payment_status(&num, token)
            .await
            .map_err(|e| {
                e.into_fallback(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Status pembayaran belum dapat diperiksa.",
                )
            })
    }
    .await;

    let mut response = match res {
        Ok(data) => (StatusCode::OK, Json(data)).into_response(),
        Err(err) => err.into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn admin_session_handler(RequireAdmin(user): RequireAdmin) -> Json<Value> {
    Json(json!({
        "user": { "username": user.username, "role": user.role }
    }))
}

async fn admin_get_menus_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, ApiError> {
    let (menus, schedules) = state
        .db
        .get_all_menus_with_schedules()
        .await
        .map_err(|e| problem(500, e.message))?;
    Ok(Json(json!({ "menus": menus, "schedules": schedules })))
}

async fn admin_create_menu_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = parse_body_json(&bytes)?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| problem(400, "Nama menu tidak boleh kosong!"))?;
    let price = parse_price_i64(body.get("price"));
    let category = body
        .get("category")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Lainnya");
    let empty_map = Map::new();
    let schedules = body
        .get("schedules")
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);

    let menu = state
        .db
        .create_menu(name, price, category, schedules)
        .await
        .map_err(|e| problem(500, e.message))?;
    Ok((StatusCode::CREATED, Json(json!({ "success": true, "menu": menu }))))
}

async fn admin_update_schedules_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = parse_body_json(&bytes)?;
    let schedules = body
        .get("schedules")
        .and_then(Value::as_object)
        .ok_or_else(|| problem(400, "Format data jadwal tidak valid!"))?;
    state
        .db
        .update_schedules(schedules)
        .await
        .map_err(|e| problem(500, e.message))?;
    Ok(Json(json!({
        "success": true,
        "message": "Jadwal menu mingguan berhasil diperbarui!"
    })))
}

async fn admin_update_menu_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = parse_body_json(&bytes)?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| problem(400, "Nama menu tidak boleh kosong!"))?;
    let price = parse_price_i64(body.get("price"));
    let category = body
        .get("category")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Lainnya");
    let empty_map = Map::new();
    let schedules = body
        .get("schedules")
        .and_then(Value::as_object)
        .unwrap_or(&empty_map);

    let updated = state
        .db
        .update_menu(&id, Some(name), Some(price), Some(category), Some(schedules))
        .await
        .map_err(|e| problem(500, e.message))?;
    Ok(Json(json!({
        "success": true,
        "message": "Menu berhasil diperbarui!",
        "menu": updated
    })))
}

async fn admin_delete_menu_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    state
        .db
        .delete_menu(&id)
        .await
        .map_err(|e| problem(500, e.message))?;
    Ok(Json(json!({
        "success": true,
        "message": "Menu berhasil dihapus!"
    })))
}

fn query_to_order_filters(q: &HashMap<String, String>) -> OrderFilters {
    OrderFilters {
        search: q.get("search").cloned(),
        company: q.get("company").cloned(),
        division: q.get("division").cloned(),
        location: q.get("location").cloned(),
        date: q.get("date").cloned(),
        day: q.get("day").cloned(),
        start_date: q.get("startDate").cloned(),
        end_date: q.get("endDate").cloned(),
        month: q.get("month").cloned(),
        year: q.get("year").cloned(),
    }
}

async fn admin_get_orders_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let filters = query_to_order_filters(&query);
    let orders = state
        .db
        .get_orders(&filters)
        .await
        .map_err(|e| problem(500, e.message))?;

    let total_transactions = orders.len();
    let total_revenue: i64 = orders
        .iter()
        .map(|o| {
            o.get("total_price")
                .and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
                .unwrap_or(0)
        })
        .sum();
    let grouped_orders = group_orders_by_customer_day(&orders);

    Ok(Json(json!({
        "summary": {
            "totalTransactions": total_transactions,
            "totalRevenue": total_revenue
        },
        "orders": orders,
        "groupedOrders": grouped_orders
    })))
}

async fn admin_get_order_edit_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(order_number): Path<String>,
) -> Response {
    let res = state
        .db
        .get_order_for_editing(&order_number)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Pesanan belum dapat dimuat.",
            )
        });
    let mut response = match res {
        Ok(data) => (StatusCode::OK, Json(data)).into_response(),
        Err(err) => err.into_response(),
    };
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn admin_edit_order_items_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(order_number): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = parse_body_json(&bytes)?;
    validate_order_edit(&body)?;
    let order = state
        .db
        .edit_order_items(&order_number, &body, &user.username)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Perubahan pesanan belum dapat dikonfirmasi.",
            )
        })?;
    Ok(Json(json!({ "success": true, "order": order })))
}

async fn admin_edit_order_customer_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(order_number): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = parse_body_json(&bytes)?;
    validate_order_customer_edit(&body)?;
    let order = state
        .db
        .edit_order_customer_name(&order_number, &body, &user.username)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Perubahan nama pelanggan belum dapat dikonfirmasi.",
            )
        })?;
    Ok(Json(json!({ "success": true, "order": order })))
}

async fn admin_delete_order_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(order_number): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let result = state
        .db
        .delete_order(&order_number, &user.username)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Pesanan belum dapat dihapus.",
            )
        })?;
    Ok(Json(json!({
        "success": true,
        "deleted": true,
        "order": result.get("order").cloned().unwrap_or(Value::Null),
        "is_kasbon": result.get("is_kasbon").and_then(Value::as_bool).unwrap_or(false),
        "remaining_kasbon": result.get("remaining_kasbon").and_then(Value::as_i64).unwrap_or(0),
        "kasbon_record_deleted": result.get("kasbon_record_deleted").and_then(Value::as_bool).unwrap_or(false)
    })))
}

async fn admin_export_orders_csv_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let grouped = match query.get("groupBy").map(String::as_str) {
        None => false,
        Some("customer_day") => true,
        Some(_) => return Err(problem(400, "Mode ringkasan CSV tidak valid.")),
    };

    let filters = query_to_order_filters(&query);
    let orders = state
        .db
        .get_orders(&filters)
        .await
        .map_err(|e| problem(500, format!("Gagal mengekspor data: {}", e.message)))?;

    let csv_content = build_orders_csv(&orders, grouped);

    let date_label = match (
        query.get("startDate").filter(|s| !s.is_empty()),
        query.get("endDate").filter(|s| !s.is_empty()),
    ) {
        (Some(sd), Some(ed)) => format!("{sd}_sd_{ed}"),
        _ => {
            if let Some(d) = query.get("date").filter(|s| !s.is_empty()) {
                d.clone()
            } else if let (Some(y), Some(m)) = (
                query.get("year").filter(|s| !s.is_empty()),
                query.get("month").filter(|s| !s.is_empty()),
            ) {
                format!("{y}_{m}")
            } else if let Some(y) = query.get("year").filter(|s| !s.is_empty()) {
                y.clone()
            } else {
                jakarta_date(Utc::now())
            }
        }
    };

    let filename = format!(
        "Rekap_Pesanan_Catering_{}{}.csv",
        if grouped { "Ringkas_" } else { "" },
        date_label
    );

    let mut resp = (StatusCode::OK, csv_content).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok(resp)
}

async fn admin_get_waiting_payments_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let page = history_page(query.get("page").map(String::as_str))?;
    let data = state
        .db
        .get_waiting_payments(page)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Daftar menunggu pembayaran belum dapat dimuat.",
            )
        })?;
    Ok(Json(data))
}

async fn admin_get_waiting_settings_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
) -> Result<Json<Value>, ApiError> {
    let auto_confirm = state.db.get_waiting_auto_confirm().await;
    Ok(Json(json!({ "autoConfirm": auto_confirm })))
}

async fn admin_update_waiting_settings_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let Some(enabled) = body.get("autoConfirm").and_then(Value::as_bool) else {
        return Err(problem(
            400,
            "Nilai autoConfirm harus berupa boolean (true/false).",
        ));
    };
    let result = state
        .db
        .set_waiting_auto_confirm(enabled, &user.username)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Pengaturan konfirmasi otomatis belum tersimpan.",
            )
        })?;
    Ok(Json(result))
}

async fn admin_pay_waiting_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(order_number): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let num = order_reference(Some(&order_number))?;
    let result = state
        .db
        .settle_waiting_payment(&num, "pay", &user.username)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Pembayaran belum tersimpan.",
            )
        })?;
    let mut out = result.as_object().cloned().unwrap_or_default();
    out.insert("success".to_string(), Value::Bool(true));
    Ok(Json(Value::Object(out)))
}

async fn admin_delete_waiting_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(order_number): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let num = order_reference(Some(&order_number))?;
    let result = state
        .db
        .settle_waiting_payment(&num, "delete", &user.username)
        .await
        .map_err(|e| {
            e.into_fallback(StatusCode::SERVICE_UNAVAILABLE, "Pesanan belum dihapus.")
        })?;
    let mut out = result.as_object().cloned().unwrap_or_default();
    out.insert("success".to_string(), Value::Bool(true));
    Ok(Json(Value::Object(out)))
}

async fn admin_get_kasbon_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let month = query.get("month").map(String::as_str);
    let year = query.get("year").map(String::as_str);
    let company = query.get("company").map(String::as_str);
    let division = query.get("division").map(String::as_str);
    let bounds = period_bounds(month, year)?;

    let (orders_res, payments_res) = tokio::join!(
        state.db.get_kasbon_orders(month, year, company, division),
        state.db.get_kasbon_payments(month, year)
    );
    let orders = orders_res.map_err(|e| {
        e.into_fallback(
            StatusCode::SERVICE_UNAVAILABLE,
            "Gagal memuat kasbon. Periksa koneksi Supabase dan tabel kasbon_payments.",
        )
    })?;
    let payments = payments_res.map_err(|e| {
        e.into_fallback(
            StatusCode::SERVICE_UNAVAILABLE,
            "Gagal memuat kasbon. Periksa koneksi Supabase dan tabel kasbon_payments.",
        )
    })?;

    let rows = summarize_kasbon(&orders, &payments);
    Ok(Json(json!({
        "period": bounds.period,
        "orders": orders,
        "rows": rows
    })))
}

async fn admin_set_kasbon_payment_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = parse_body_json(&bytes)?;
    let bounds = period_bounds_from_values(body.get("month"), body.get("year"))?;
    let is_paid = body
        .get("isPaid")
        .and_then(Value::as_bool)
        .ok_or_else(|| problem(400, "Identitas karyawan atau status pembayaran tidak valid."))?;
    let employee_key = body
        .get("employeeKey")
        .and_then(Value::as_str)
        .filter(|k| hex64_regex().is_match(k))
        .ok_or_else(|| problem(400, "Identitas karyawan atau status pembayaran tidak valid."))?;

    let payment = state
        .db
        .set_kasbon_payment(bounds.month, bounds.year, employee_key, is_paid, &user.username)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Status belum tersimpan. Periksa koneksi Supabase dan tabel kasbon_payments.",
            )
        })?;

    Ok(Json(json!({ "success": true, "payment": payment })))
}

async fn admin_rename_kasbon_customer_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = parse_body_json(&bytes)?;
    let bounds = period_bounds_from_values(body.get("month"), body.get("year"))?;
    let employee_key = body
        .get("employeeKey")
        .and_then(Value::as_str)
        .filter(|k| hex64_regex().is_match(k))
        .ok_or_else(|| problem(400, "Identitas karyawan tidak valid."))?;
    let new_name = validate_customer_name(
        body.get("userName")
            .or_else(|| body.get("user_name"))
            .or_else(|| body.get("newUserName")),
    )?;

    let result = state
        .db
        .rename_kasbon_customer(bounds.month, bounds.year, employee_key, &new_name, &user.username)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Perubahan nama karyawan belum dapat dikonfirmasi.",
            )
        })?;

    Ok(Json(json!({
        "success": true,
        "updatedCount": result["updatedCount"],
        "userName": result["userName"],
        "employeeKey": result["employeeKey"]
    })))
}

async fn admin_export_kasbon_csv_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Response, ApiError> {
    let month = query.get("month").map(String::as_str);
    let year = query.get("year").map(String::as_str);
    let company = query.get("company").map(String::as_str);
    let division = query.get("division").map(String::as_str);
    let bounds = period_bounds(month, year)?;

    let (orders_res, payments_res) = tokio::join!(
        state.db.get_kasbon_orders(month, year, company, division),
        state.db.get_kasbon_payments(month, year)
    );
    let orders = orders_res.map_err(|e| {
        e.into_fallback(
            StatusCode::SERVICE_UNAVAILABLE,
            "Gagal mengekspor kasbon. Periksa koneksi Supabase dan tabel kasbon_payments.",
        )
    })?;
    let payments = payments_res.map_err(|e| {
        e.into_fallback(
            StatusCode::SERVICE_UNAVAILABLE,
            "Gagal mengekspor kasbon. Periksa koneksi Supabase dan tabel kasbon_payments.",
        )
    })?;

    let users = summarize_kasbon(&orders, &payments);
    let csv = build_kasbon_csv(&users, bounds.month, bounds.year);
    let period_ym = &bounds.period[..7];

    let mut resp = (StatusCode::OK, csv).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(cd) = HeaderValue::from_str(&format!(
        "attachment; filename=\"Rekap_Kasbon_{period_ym}.csv\""
    )) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, cd);
    }
    Ok(resp)
}

async fn admin_get_history_payments_handler(
    RequireAdmin(_): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let page = history_page(query.get("page").map(String::as_str))?;
    let data = state
        .db
        .get_payment_history(page, &query)
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Gagal memuat riwayat pembayaran. Periksa koneksi Supabase dan migrasi 002, 003, dan 004_history_payments_management.sql.",
            )
        })?;
    Ok(Json(data))
}

async fn admin_create_history_payment_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = parse_body_json(&bytes)?;
    validate_manual_payment_history(&body)?;
    let payment = state
        .db
        .create_payment_history(
            &body,
            CreatePaymentOptions {
                message_id: None,
                manual: true,
                admin: Some(user.username),
                received_at: None,
            },
        )
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Pembayaran belum tersimpan. Periksa koneksi Supabase dan migrasi 002, 003, dan 004_history_payments_management.sql.",
            )
        })?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "success": true, "payment": payment })),
    ))
}

async fn admin_update_history_payment_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let valid_id = payment_history_id(&id)?;
    let body = parse_body_json(&bytes)?;
    validate_manual_payment_history(&body)?;
    let payment = state
        .db
        .update_payment_history(&valid_id, &body, Some(&user.username))
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Perubahan belum tersimpan. Periksa koneksi Supabase dan migrasi 004_history_payments_management.sql.",
            )
        })?;
    Ok(Json(json!({ "success": true, "payment": payment })))
}

async fn admin_delete_history_payment_handler(
    RequireAdmin(user): RequireAdmin,
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let valid_id = payment_history_id(&id)?;
    let payment = state
        .db
        .delete_payment_history(&valid_id, Some(&user.username))
        .await
        .map_err(|e| {
            e.into_fallback(
                StatusCode::SERVICE_UNAVAILABLE,
                "Riwayat belum dihapus. Periksa koneksi Supabase dan migrasi 004_history_payments_management.sql.",
            )
        })?;
    Ok(Json(json!({ "success": true, "payment": payment })))
}


// =========================================================
// CUSTOMER AUTH, PROFILE, RECOMMENDATIONS & ADMIN ML HANDLERS
// =========================================================

async fn divisions_handler(State(state): State<Arc<AppState>>) -> Result<Json<Value>, ApiError> {
    let divisions = state.db.get_divisions().await?;
    Ok(Json(json!({ "divisions": divisions })))
}

async fn customer_me_handler(
    State(state): State<Arc<AppState>>,
    RequireCustomer(mut auth): RequireCustomer,
) -> Result<Json<Value>, ApiError> {
    // Jika akun awalnya daftar tanpa email lalu baru saja menautkan Google,
    // naikkan email utama akun ke email Google terverifikasi secara otomatis.
    if !auth.has_real_email {
        if let Some(google_email) = auth.linked_google_email.clone() {
            if state
                .customer_auth
                .admin_upgrade_placeholder_email(&state.http, &auth.auth_user_id, &google_email)
                .await
                .is_ok()
            {
                auth.email = google_email;
                auth.has_real_email = true;
            }
        }
    }

    let mut customer = state.db.get_or_create_customer(&auth).await?;
    let divisions = state.db.get_divisions().await.unwrap_or_default();
    let profile_completed = customer
        .get("profile_completed")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let public_email = if auth.has_real_email {
        auth.email.clone()
    } else if let Some(ref g) = auth.linked_google_email {
        g.clone()
    } else {
        String::new()
    };
    let has_real_email = !public_email.is_empty();
    if let Some(obj) = customer.as_object_mut() {
        obj.insert("email".into(), json!(public_email));
        obj.insert("has_real_email".into(), json!(has_real_email));
    }

    Ok(Json(json!({
        "authenticated": true,
        "profile_completed": profile_completed,
        "auth": {
            "email": public_email,
            "has_real_email": has_real_email,
            "provider": auth.provider,
            "providers": auth.providers,
            "has_google": auth.has_google,
            "has_password": auth.has_password,
            "suggested_name": auth.suggested_name,
            "suggested_username": auth.suggested_username
        },
        "customer": customer,
        "divisions": divisions
    })))
}

async fn customer_update_profile_handler(
    State(state): State<Arc<AppState>>,
    RequireCustomer(auth): RequireCustomer,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = parse_body_json(&bytes)?;
    let validated = validate_profile_input(&body)?;
    let mut customer = state.db.update_customer_profile(&auth, &validated).await?;
    let raw_email = customer
        .get("email")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let has_real_email = !raw_email.is_empty() && !crate::customer_auth::is_placeholder_email(&raw_email);
    if let Some(obj) = customer.as_object_mut() {
        if !has_real_email {
            obj.insert("email".into(), json!(""));
        }
        obj.insert("has_real_email".into(), json!(has_real_email));
    }
    Ok(Json(json!({
        "success": true,
        "message": "Profil pelanggan berhasil disimpan.",
        "profile_completed": true,
        "customer": customer
    })))
}

async fn customer_orders_handler(
    State(state): State<Arc<AppState>>,
    RequireCustomer(auth): RequireCustomer,
) -> Result<Json<Value>, ApiError> {
    let customer = state.db.get_or_create_customer(&auth).await?;
    let customer_id = customer
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::internal("customer_id tidak ditemukan."))?;
    let (orders, waiting_payments, kasbon_payments) = state
        .db
        .get_customer_history_bundle(customer_id, &customer)
        .await?;
    Ok(Json(json!({
        "customer_id": customer_id,
        "orders": orders,
        "waiting_payments": waiting_payments,
        "kasbon_payments": kasbon_payments
    })))
}

async fn recommendations_handler(
    State(state): State<Arc<AppState>>,
    OptionalCustomer(maybe_customer): OptionalCustomer,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let day = query
        .get("day")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| get_indonesian_day_name().to_string());
    let limit = query
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.clamp(1, 12))
        .unwrap_or(6);

    let customer_id = if let Some(ref auth) = maybe_customer {
        state
            .db
            .get_or_create_customer(auth)
            .await
            .ok()
            .and_then(|c| c.get("id").and_then(Value::as_str).map(String::from))
    } else {
        None
    };

    let data = state
        .db
        .get_recommendations_for_customer(customer_id.as_deref(), &day, limit)
        .await?;
    Ok(Json(data))
}

async fn recommendation_event_handler(
    State(state): State<Arc<AppState>>,
    OptionalCustomer(maybe_customer): OptionalCustomer,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = parse_body_json(&bytes)?;
    let validated = validate_recommendation_event(&body)?;

    let customer_id = if let Some(ref auth) = maybe_customer {
        state
            .db
            .get_or_create_customer(auth)
            .await
            .ok()
            .and_then(|c| c.get("id").and_then(Value::as_str).map(String::from))
    } else {
        None
    };

    let recorded = state
        .db
        .record_recommendation_event(customer_id.as_deref(), &validated)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "success": true,
            "recorded": recorded
        })),
    ))
}

async fn admin_get_divisions_handler(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_admin): RequireAdmin,
) -> Result<Json<Value>, ApiError> {
    let divisions = state.db.get_divisions().await?;
    Ok(Json(json!({ "divisions": divisions })))
}

async fn admin_create_division_handler(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_admin): RequireAdmin,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = parse_body_json(&bytes)?;
    let name = body.get("name").and_then(Value::as_str).unwrap_or("");
    let saved = state.db.create_division(name).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "success": true, "division": saved })),
    ))
}

async fn admin_get_legacy_mappings_handler(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_admin): RequireAdmin,
) -> Result<Json<Value>, ApiError> {
    let mappings = state.db.list_legacy_mappings().await?;
    Ok(Json(json!({ "mappings": mappings })))
}

async fn admin_create_legacy_mapping_handler(
    State(state): State<Arc<AppState>>,
    RequireAdmin(admin): RequireAdmin,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = parse_body_json(&bytes)?;
    let customer_id = body
        .get("customer_id")
        .or_else(|| body.get("customerId"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let legacy_user_name = body
        .get("legacy_user_name")
        .or_else(|| body.get("legacyUserName"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let legacy_company = body
        .get("legacy_company")
        .or_else(|| body.get("legacyCompany"))
        .and_then(Value::as_str)
        .unwrap_or("PT BMT");
    let legacy_division = body
        .get("legacy_division")
        .or_else(|| body.get("legacyDivision"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let notes = body.get("notes").and_then(Value::as_str).unwrap_or("");

    let mapping = state
        .db
        .create_legacy_mapping(
            customer_id,
            legacy_user_name,
            legacy_company,
            legacy_division,
            notes,
            &admin.username,
        )
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "success": true, "mapping": mapping })),
    ))
}

async fn admin_ml_segments_handler(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_admin): RequireAdmin,
    Query(query): Query<HashMap<String, String>>,
) -> Result<Json<Value>, ApiError> {
    let segment = query.get("segment").map(String::as_str);
    let search = query.get("search").map(String::as_str);
    let data = state.db.get_admin_ml_segments(segment, search).await?;
    Ok(Json(data))
}

async fn admin_ml_recommendations_handler(
    State(state): State<Arc<AppState>>,
    RequireAdmin(_admin): RequireAdmin,
) -> Result<Json<Value>, ApiError> {
    let data = state.db.get_admin_ml_recommendations().await?;
    Ok(Json(data))
}


async fn customer_register_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let body = parse_body_json(&bytes)?;
    let full_name = body
        .get("full_name")
        .or_else(|| body.get("fullName"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if full_name.is_empty() || full_name.chars().count() > 255 {
        return Err(problem(400, "Nama lengkap wajib diisi saat mendaftar."));
    }

    let raw_username = body
        .get("username")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let username = if raw_username.is_empty() {
        None
    } else {
        let valid = validate_username(raw_username)?;
        if state.db.is_username_taken(&valid, None).await? {
            return Err(problem(
                409,
                "Nama pengguna tersebut sudah dipakai. Silakan pilih nama pengguna lain.",
            ));
        }
        Some(valid)
    };

    let raw_email = body
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if !raw_email.is_empty()
        && (!raw_email.contains('@') || crate::customer_auth::is_placeholder_email(raw_email))
    {
        return Err(problem(400, "Format alamat email tidak valid."));
    }

    let password = body.get("password").and_then(Value::as_str).unwrap_or("");
    if password.chars().count() < 6 {
        return Err(problem(400, "Password minimal 6 karakter."));
    }

    // Mode A: Daftar tanpa email (hanya Nama Lengkap + Nama Pengguna + Password).
    // Menggunakan Supabase Admin API (email_confirm: true) sehingga tidak mengirim email SMTP
    // dan 100% bebas dari batas rate-limit email.
    if raw_email.is_empty() {
        let Some(ref uname) = username else {
            return Err(problem(
                400,
                "Nama pengguna (username) wajib diisi jika mendaftar tanpa email.",
            ));
        };
        let internal_email = format!(
            "u.{}{}",
            uuid::Uuid::new_v4().simple(),
            crate::customer_auth::PLACEHOLDER_EMAIL_DOMAIN
        );
        let created = state
            .customer_auth
            .admin_create_username_user(
                &state.http,
                &internal_email,
                password,
                full_name,
                uname,
            )
            .await?;

        let auth_user_id = created
            .get("user")
            .and_then(|u| u.get("id"))
            .or_else(|| created.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("");

        if !auth_user_id.is_empty() {
            state
                .db
                .upsert_initial_customer_on_signup(
                    auth_user_id,
                    &internal_email,
                    full_name,
                    Some(uname.as_str()),
                )
                .await?;
        }

        let session = state
            .customer_auth
            .login_email_password(&state.http, &internal_email, password)
            .await?;

        return Ok((
            StatusCode::CREATED,
            Json(json!({
                "success": true,
                "needs_email_verification": false,
                "session": session
            })),
        ));
    }

    // Mode B: Daftar dengan email asli (tetap mendukung verifikasi email Supabase Auth).
    let email = raw_email;
    let email_redirect_to = body
        .get("emailRedirectTo")
        .or_else(|| body.get("email_redirect_to"))
        .and_then(Value::as_str);

    let signup_res = state
        .customer_auth
        .signup_email_password(
            &state.http,
            email,
            password,
            full_name,
            username.as_deref(),
            email_redirect_to,
        )
        .await?;

    let auth_user_id = signup_res
        .get("user")
        .and_then(|u| u.get("id"))
        .or_else(|| signup_res.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");

    if !auth_user_id.is_empty() {
        state
            .db
            .upsert_initial_customer_on_signup(auth_user_id, email, full_name, username.as_deref())
            .await?;
    }

    let has_session = signup_res
        .get("access_token")
        .and_then(Value::as_str)
        .map(|s| !s.is_empty())
        .unwrap_or(false);

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "success": true,
            "needs_email_verification": !has_session,
            "session": if has_session { signup_res } else { Value::Null }
        })),
    ))
}

async fn customer_login_handler(
    State(state): State<Arc<AppState>>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let body = parse_body_json(&bytes)?;
    let identifier = body
        .get("identifier")
        .or_else(|| body.get("email"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let password = body.get("password").and_then(Value::as_str).unwrap_or("");

    if identifier.is_empty() || password.is_empty() {
        return Err(problem(
            400,
            "Email atau nama pengguna serta password wajib diisi.",
        ));
    }

    // Jika tidak mengandung '@', anggap sebagai nama pengguna (username) dan selesaikan email di server.
    // Email asli tidak pernah dibocorkan ke browser bila password tidak cocok.
    let resolved_email = if identifier.contains('@') {
        if crate::customer_auth::is_placeholder_email(identifier) {
            return Err(problem(401, "Email/nama pengguna atau password salah."));
        }
        identifier.to_string()
    } else {
        let Some(customer) = state.db.find_customer_by_username(identifier).await? else {
            return Err(problem(401, "Email/nama pengguna atau password salah."));
        };
        customer
            .get("email")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| problem(401, "Email/nama pengguna atau password salah."))?
            .to_string()
    };

    let session = state
        .customer_auth
        .login_email_password(&state.http, &resolved_email, password)
        .await?;

    Ok(Json(json!({
        "success": true,
        "session": session
    })))
}
