use axum::{
    body::Body,
    http::{header, Method, Request, StatusCode},
};
use hmac::{Hmac, Mac};
use http_body_util::BodyExt;
use ogi_resto_backend::{
    auth::AuthConfig,
    csv_util::{format_rupiah_id, sanitize_for_csv},
    customer_auth::{CustomerAuthConfig, LocalCustomerTokenPayload},
    db::{Db, DbConfig},
    identity::{exact_identity_pattern, normalize_company},
    kasbon::{employee_key, period_bounds},
    payment_history::parse_bayar_caption,
    server::{build_router, AppState},
    whatsapp_webhook::WhatsappConfig,
};
use serde_json::{json, Value};
use sha2::Sha256;
use std::path::PathBuf;
use std::sync::Arc;
use tower::ServiceExt;
use uuid::Uuid;

fn temp_store_path() -> PathBuf {
    std::env::temp_dir().join(format!("ogi-rust-test-{}.json", Uuid::new_v4().simple()))
}

struct TestApp {
    router: axum::Router,
    store_path: PathBuf,
    auth: AuthConfig,
    customer_auth: CustomerAuthConfig,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.store_path);
    }
}

fn create_test_app() -> TestApp {
    create_test_app_with_customer_checkout(false)
}

fn create_test_app_with_customer_checkout(require_customer_checkout: bool) -> TestApp {
    let store_path = temp_store_path();
    let auth = AuthConfig {
        admin_user: "ogi".into(),
        admin_pass: "secret123".into(),
        token_secret: "jwt-secret-key-for-tests".into(),
    };
    let customer_auth = CustomerAuthConfig::for_tests(
        "customer-test-secret-key",
        require_customer_checkout,
    );
    let db = Db::new(DbConfig {
        supabase_url: String::new(),
        supabase_key: String::new(),
        vercel: false,
        store_path: store_path.clone(),
    });
    let whatsapp = WhatsappConfig {
        verify_token: "wa-verify-tok".into(),
        app_secret: "wa-app-secret".into(),
        phone_number_id: "1234567890".into(),
    };
    let state = Arc::new(AppState {
        db,
        auth: auth.clone(),
        customer_auth: customer_auth.clone(),
        http: reqwest::Client::new(),
        whatsapp,
    });
    TestApp {
        router: build_router(state),
        store_path,
        auth,
        customer_auth,
    }
}

async fn send_json(
    router: &axum::Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    let req = if let Some(b) = body {
        builder
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(b.to_string()))
            .unwrap()
    } else {
        builder.body(Body::empty()).unwrap()
    };
    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let parsed = serde_json::from_slice(&bytes).unwrap_or_else(|_| {
        Value::String(String::from_utf8_lossy(&bytes).into_owned())
    });
    (status, headers, parsed)
}

#[test]
fn unit_identity_kasbon_csv_and_caption() {
    assert_eq!(normalize_company("  pt   bmt "), "PT BMT");
    assert_eq!(
        normalize_company("PT. Bright Mobile Telecommuncation"),
        "PT BMT"
    );
    assert_eq!(
        normalize_company("PT Bright Mobile Telecommunications"),
        "PT BMT"
    );
    assert_eq!(normalize_company("PT Contoh"), "PT Contoh");

    assert_eq!(exact_identity_pattern("PT (A+B)."), r"^PT \(A\+B\)\.$");

    assert_eq!(sanitize_for_csv("=SUM(A1:A2)"), "'=SUM(A1:A2)");
    assert_eq!(sanitize_for_csv("+123"), "'+123");
    assert_eq!(sanitize_for_csv("Budi"), "Budi");
    assert_eq!(format_rupiah_id(15000), "15.000");
    assert_eq!(format_rupiah_id(1250000), "1.250.000");

    let dec = period_bounds(Some("12"), Some("2026")).unwrap();
    assert_eq!(dec.period, "2026-12-01");
    assert_eq!(dec.next_month, "2027-01-01");
    assert!(period_bounds(Some("13"), Some("2026")).is_err());

    // Case-insensitive employee key consistency
    assert_eq!(
        employee_key("Hanan", "PT BMT", "HR"),
        employee_key("  hanan ", "pt bmt", "hr")
    );

    let cap = parse_bayar_caption(Some("/bayar\nBudi Santoso\nPT Bright Mobile Telecommuncation\nProduksi")).unwrap().unwrap();
    assert_eq!(cap["user_name"], "Budi Santoso");
    assert_eq!(cap["company"], "PT BMT");
    assert_eq!(cap["division"], "Produksi");
    assert!(parse_bayar_caption(Some("halo biasa")).unwrap().is_none());
    assert!(parse_bayar_caption(Some("/bayar\nhanya dua baris")).is_err());
}

#[tokio::test]
async fn auth_and_public_endpoints() {
    let app = create_test_app();

    let (status, _, health) = send_json(&app.router, Method::GET, "/api/health", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health["status"], "ok");

    let (status, _, days) = send_json(&app.router, Method::GET, "/api/days", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(days["days"].as_array().unwrap().len(), 7);

    let (status, _, menu_res) =
        send_json(&app.router, Method::GET, "/api/menu?day=Senin", None, None).await;
    assert_eq!(status, StatusCode::OK);
    let menus = menu_res["menus"].as_array().unwrap();
    assert_eq!(menus.len(), 47);
    assert_eq!(menus[0]["id"], "m-1");
    assert_eq!(menus[0]["category"], "Karbohidrat");

    // Wrong login
    let (status, _, _) = send_json(
        &app.router,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "username": "ogi", "password": "wrong" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Valid login
    let (status, _, login) = send_json(
        &app.router,
        Method::POST,
        "/api/admin/login",
        None,
        Some(json!({ "username": "ogi", "password": "secret123" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let token = login["token"].as_str().unwrap();

    // Query token must be rejected
    let (status, _, _) = send_json(
        &app.router,
        Method::GET,
        &format!("/api/admin/session?token={token}"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Bearer token accepted
    let (status, _, sess) =
        send_json(&app.router, Method::GET, "/api/admin/session", Some(token), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(sess["user"]["username"], "ogi");

    // Expired token rejected
    let expired = app.auth.generate_token_with_exp("ogi", 1_000);
    let (status, _, _) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/session",
        Some(&expired),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn cash_waiting_flow_and_whatsapp_webhook_settlement() {
    let app = create_test_app();
    let token = app.auth.generate_token("ogi");

    // Submit Cash order with tampered price (should be ignored; m-1=5000, m-21=8000)
    let client_token = "a".repeat(64);
    let (status, _, created) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Budi Santoso",
            "company": "PT Bright Mobile Telecommuncation",
            "division": "Produksi",
            "location": "Office",
            "items": [
                { "id": "m-1", "qty": 2, "price": 1 },
                { "id": "m-21", "qty": 1, "price": 1 }
            ],
            "totalPrice": 3,
            "orderDay": "Senin",
            "orderDate": "2026-12-03",
            "paymentMethod": "Cash",
            "paymentToken": client_token,
            "notes": "=SUM(1,2)"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let ord = &created["order"];
    assert_eq!(ord["total_price"], 18000);
    assert_eq!(ord["company"], "PT BMT");
    assert_eq!(ord["notes"], "'=SUM(1,2)");
    assert_eq!(ord["payment_status"], "waiting");
    let order_number = ord["order_number"].as_str().unwrap().to_string();

    // Idempotent retry with same paymentToken returns same order
    let (status, _, retry) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Budi Santoso",
            "company": "PT BMT",
            "division": "Produksi",
            "location": "Office",
            "items": [{ "id": "m-1", "qty": 2 }],
            "orderDay": "Senin",
            "orderDate": "2026-12-03",
            "paymentMethod": "Cash",
            "paymentToken": client_token
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(retry["order"]["order_number"], order_number);

    // Duplicate waiting identity with different token -> 409
    let (status, _, _) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "budi santoso",
            "company": "pt bmt",
            "division": "PRODUKSI",
            "location": "Office",
            "items": [{ "id": "m-1", "qty": 1 }],
            "paymentMethod": "Cash",
            "paymentToken": "b".repeat(64)
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Capability polling -> waiting + no-store
    let (status, headers, poll) = send_json(
        &app.router,
        Method::POST,
        "/api/orders/payment-status",
        None,
        Some(json!({ "orderNumber": order_number, "token": client_token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(poll["status"], "waiting");

    // Admin sees waiting payment
    let (status, _, wait_list) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/waiting-payments?page=1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(wait_list["payments"].as_array().unwrap().len(), 1);

    // Meta webhook verify
    let req = Request::builder()
        .method(Method::GET)
        .uri("/api/webhooks/whatsapp?hub.mode=subscribe&hub.verify_token=wa-verify-tok&hub.challenge=CHAL123")
        .body(Body::empty())
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(body.as_ref(), b"CHAL123");

    // Meta webhook POST settles waiting payment automatically
    let webhook_payload = json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "changes": [{
                "field": "messages",
                "value": {
                    "metadata": { "phone_number_id": "1234567890" },
                    "messages": [{
                        "id": "wamid.test1",
                        "type": "image",
                        "image": {
                            "id": "img-1",
                            "caption": "/bayar\nbudi santoso\npt bmt\nproduksi"
                        }
                    }]
                }
            }]
        }]
    })
    .to_string();

    let mut mac = Hmac::<Sha256>::new_from_slice(b"wa-app-secret").unwrap();
    mac.update(webhook_payload.as_bytes());
    let sig = format!("sha256={}", hex::encode(mac.finalize().into_bytes()));

    let req = Request::builder()
        .method(Method::POST)
        .uri("/api/webhooks/whatsapp")
        .header("x-hub-signature-256", &sig)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(webhook_payload.clone()))
        .unwrap();
    let resp = app.router.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let counts: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(counts["saved"], 1);

    // Duplicate delivery -> duplicates: 1
    let req2 = Request::builder()
        .method(Method::POST)
        .uri("/api/webhooks/whatsapp")
        .header("x-hub-signature-256", &sig)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(webhook_payload))
        .unwrap();
    let resp2 = app.router.clone().oneshot(req2).await.unwrap();
    let counts2: Value =
        serde_json::from_slice(&resp2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(counts2["duplicates"], 1);

    // Polling now shows paid!
    let (status, _, poll2) = send_json(
        &app.router,
        Method::POST,
        "/api/orders/payment-status",
        None,
        Some(json!({ "orderNumber": order_number, "token": client_token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(poll2["status"], "paid");
}

#[tokio::test]
async fn kasbon_editing_and_csv_exports() {
    let app = create_test_app();
    let token = app.auth.generate_token("ogi");

    // Create Kasbon order
    let (status, _, created) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Hanan",
            "company": "PT BMT",
            "division": "IT",
            "location": "Office",
            "items": [{ "id": "m-1", "qty": 1 }, { "id": "m-45", "qty": 1 }],
            "orderDay": "Kamis",
            "orderDate": "2026-12-03",
            "paymentMethod": "Kasbon"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let order_number = created["order"]["order_number"].as_str().unwrap().to_string();
    assert_eq!(created["order"]["total_price"], 5000);

    // Edit order items -> revision 1 -> 2
    let (status, headers, edit_data) = send_json(
        &app.router,
        Method::GET,
        &format!("/api/admin/orders/{order_number}/edit"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers.get(header::CACHE_CONTROL).unwrap(), "no-store");
    assert_eq!(edit_data["order"]["revision"], 1);

    let (status, _, edited) = send_json(
        &app.router,
        Method::PUT,
        &format!("/api/admin/orders/{order_number}/items"),
        Some(&token),
        Some(json!({
            "revision": 1,
            "items": [
                { "id": "m-1", "qty": 2, "expectedPrice": 5000 },
                { "id": "m-21", "qty": 1, "expectedPrice": 8000 }
            ]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(edited["order"]["total_price"], 18000);
    assert_eq!(edited["order"]["revision"], 2);

    // Stale revision -> 409
    let (status, _, _) = send_json(
        &app.router,
        Method::PUT,
        &format!("/api/admin/orders/{order_number}/items"),
        Some(&token),
        Some(json!({
            "revision": 1,
            "items": [{ "id": "m-1", "qty": 1, "expectedPrice": 5000 }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Kasbon report & mark paid
    let (status, _, kasbon) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/kasbon?month=12&year=2026",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ek = kasbon["rows"][0]["employeeKey"].as_str().unwrap().to_string();
    assert_eq!(kasbon["rows"][0]["totalKasbon"], 18000);

    let (status, _, paid) = send_json(
        &app.router,
        Method::PUT,
        "/api/admin/kasbon/payments",
        Some(&token),
        Some(json!({ "month": 12, "year": 2026, "employeeKey": ek, "isPaid": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(paid["payment"]["is_paid"], true);

    // Editing a paid kasbon order must be rejected with 409
    let (status, _, _) = send_json(
        &app.router,
        Method::PUT,
        &format!("/api/admin/orders/{order_number}/items"),
        Some(&token),
        Some(json!({
            "revision": 2,
            "items": [{ "id": "m-1", "qty": 1, "expectedPrice": 5000 }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Export Orders CSV (grouped) & Kasbon CSV
    let (status, headers, csv_val) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/orders/export-csv?groupBy=customer_day&date=2026-12-03",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(headers
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap()
        .contains("Ringkas_2026-12-03.csv"));
    let csv_str = csv_val.as_str().unwrap();
    assert!(csv_str.starts_with('\u{FEFF}'));
    assert!(csv_str.contains("Total Kasbon (Rp)"));

    let (status, _, kcsv) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/kasbon/export-csv?month=12&year=2026",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let kcsv_str = kcsv.as_str().unwrap();
    assert!(kcsv_str.starts_with('\u{FEFF}'));
    assert!(kcsv_str.contains("Kasbon (Rp 18.000)"));
    assert!(kcsv_str.contains("Sudah bayar"));
}

#[tokio::test]
async fn menus_crud_and_payment_history_crud() {
    let app = create_test_app();
    let token = app.auth.generate_token("ogi");

    // Create menu
    let (status, _, created) = send_json(
        &app.router,
        Method::POST,
        "/api/admin/menus",
        Some(&token),
        Some(json!({
            "name": "Rendang Sapi",
            "price": 12000,
            "category": "Lauk",
            "schedules": { "Senin": true, "Selasa": false }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let menu_id = created["menu"]["id"].as_str().unwrap().to_string();

    // Update schedules route
    let (status, _, _) = send_json(
        &app.router,
        Method::PUT,
        "/api/admin/menus/schedules",
        Some(&token),
        Some(json!({ "schedules": { menu_id.clone(): { "Senin": false, "Selasa": true } } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Update menu
    let (status, _, upd) = send_json(
        &app.router,
        Method::PUT,
        &format!("/api/admin/menus/{menu_id}"),
        Some(&token),
        Some(json!({ "name": "Rendang Spesial", "price": 15000, "category": "Lauk" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(upd["menu"]["name"], "Rendang Spesial");

    // Delete menu
    let (status, _, _) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/api/admin/menus/{menu_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Manual payment history create / list / update / delete
    let (status, _, created_hp) = send_json(
        &app.router,
        Method::POST,
        "/api/admin/history-payments",
        Some(&token),
        Some(json!({
            "user_name": "Siti",
            "company": "pt bmt",
            "division": "Finance",
            "payment_date": "2026-12-03"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let hp_id = created_hp["payment"]["id"].as_i64().unwrap();
    assert_eq!(created_hp["payment"]["company"], "PT BMT");

    let (status, _, list_hp) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/history-payments?page=1&month=12&year=2026&company=PT+BMT",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list_hp["payments"].as_array().unwrap().len(), 1);

    let (status, _, upd_hp) = send_json(
        &app.router,
        Method::PUT,
        &format!("/api/admin/history-payments/{hp_id}"),
        Some(&token),
        Some(json!({
            "user_name": "Siti Aisyah",
            "company": "PT BMT",
            "division": "Finance",
            "payment_date": "2026-12-03"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(upd_hp["payment"]["user_name"], "Siti Aisyah");

    let (status, _, _) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/api/admin/history-payments/{hp_id}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, list_after) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/history-payments?page=1",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list_after["payments"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn fail_closed_guards_and_manual_waiting_settlement() {
    // 1. Unconfigured auth returns 503 on login
    let store_path = temp_store_path();
    let state = Arc::new(AppState {
        db: Db::new(DbConfig {
            supabase_url: String::new(),
            supabase_key: String::new(),
            vercel: false,
            store_path: store_path.clone(),
        }),
        auth: AuthConfig {
            admin_user: String::new(),
            admin_pass: String::new(),
            token_secret: String::new(),
        },
        customer_auth: CustomerAuthConfig::for_tests("test", false),
        http: reqwest::Client::new(),
        whatsapp: WhatsappConfig::default(),
    });
    let router = build_router(state);
    let (status, _, _) = send_json(
        &router,
        Method::POST,
        "/api/auth/login",
        None,
        Some(json!({ "username": "ogi", "password": "x" })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let _ = std::fs::remove_file(&store_path);

    // 2. Public Supabase key (sb_publishable_) rejected with 503
    let auth = AuthConfig {
        admin_user: "ogi".into(),
        admin_pass: "secret".into(),
        token_secret: "tok-secret".into(),
    };
    let pub_state = Arc::new(AppState {
        db: Db::new(DbConfig {
            supabase_url: "https://example.supabase.co".into(),
            supabase_key: "sb_publishable_dummy".into(),
            vercel: false,
            store_path: temp_store_path(),
        }),
        auth: auth.clone(),
        customer_auth: CustomerAuthConfig::for_tests("test", false),
        http: reqwest::Client::new(),
        whatsapp: WhatsappConfig::default(),
    });
    let pub_router = build_router(pub_state);
    let token = auth.generate_token("ogi");
    let (status, _, err) = send_json(
        &pub_router,
        Method::GET,
        "/api/admin/waiting-payments",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(err["error"].as_str().unwrap().contains("key publik"));

    // 3. Vercel refuses local store
    let vercel_state = Arc::new(AppState {
        db: Db::new(DbConfig {
            supabase_url: String::new(),
            supabase_key: String::new(),
            vercel: true,
            store_path: temp_store_path(),
        }),
        auth: auth.clone(),
        customer_auth: CustomerAuthConfig::for_tests("test", false),
        http: reqwest::Client::new(),
        whatsapp: WhatsappConfig::default(),
    });
    let vercel_router = build_router(vercel_state);
    let (status, _, _) = send_json(
        &vercel_router,
        Method::GET,
        "/api/admin/waiting-payments",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

    // 4. Manual admin pay & delete + idempotency + conflict
    let app = create_test_app();
    let tok = app.auth.generate_token("ogi");
    let ctok = "c".repeat(64);
    let (status, _, c1) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Andi",
            "company": "PT BMT",
            "division": "QA",
            "location": "Office",
            "items": [{ "id": "m-1", "qty": 1 }],
            "paymentMethod": "Cash",
            "paymentToken": ctok
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let ord_num = c1["order"]["order_number"].as_str().unwrap().to_string();

    // Admin delete -> deleted
    let (status, _, del_res) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/api/admin/waiting-payments/{ord_num}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(del_res["status"], "deleted");

    // Opposite action (pay after delete) -> 409
    let (status, _, _) = send_json(
        &app.router,
        Method::POST,
        &format!("/api/admin/waiting-payments/{ord_num}/pay"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Same action (delete again) -> idempotent 200
    let (status, _, del_again) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/api/admin/waiting-payments/{ord_num}"),
        Some(&tok),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(del_again["status"], "deleted");

    // Polling reports deleted
    let (status, _, poll) = send_json(
        &app.router,
        Method::POST,
        "/api/orders/payment-status",
        None,
        Some(json!({ "orderNumber": ord_num, "token": ctok })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(poll["status"], "deleted");
}

#[tokio::test]
async fn edit_order_customer_name_updates_history_and_csv() {
    let app = create_test_app();
    let token = app.auth.generate_token("ogi");

    // 1. Create Kasbon order with a typo in customer name
    let (status, _, created) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Budy Santoso",
            "company": "PT BMT",
            "division": "Finance",
            "location": "Office",
            "items": [{ "id": "m-1", "qty": 1 }],
            "orderDay": "Kamis",
            "orderDate": "2026-12-03",
            "paymentMethod": "Kasbon"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let order_number = created["order"]["order_number"].as_str().unwrap().to_string();

    // 2. Empty customer name -> 400
    let (status, _, _) = send_json(
        &app.router,
        Method::PATCH,
        &format!("/api/admin/orders/{order_number}/customer"),
        Some(&token),
        Some(json!({ "revision": 1, "userName": "   " })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 3. Rename customer via PATCH /customer -> revision 1 -> 2
    let (status, _, renamed) = send_json(
        &app.router,
        Method::PATCH,
        &format!("/api/admin/orders/{order_number}/customer"),
        Some(&token),
        Some(json!({ "revision": 1, "userName": "  Budi Santoso  " })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["order"]["user_name"], "Budi Santoso");
    assert_eq!(renamed["order"]["revision"], 2);
    assert_eq!(renamed["order"]["total_price"], 5000);

    // 4. Stale revision -> 409
    let (status, _, _) = send_json(
        &app.router,
        Method::PATCH,
        &format!("/api/admin/orders/{order_number}/customer"),
        Some(&token),
        Some(json!({ "revision": 1, "userName": "Budi Lain" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // 5. Update both customer name and menu items via PUT /items -> revision 2 -> 3
    let (status, _, combined) = send_json(
        &app.router,
        Method::PUT,
        &format!("/api/admin/orders/{order_number}/items"),
        Some(&token),
        Some(json!({
            "revision": 2,
            "userName": "Budi S.",
            "items": [{ "id": "m-1", "qty": 2, "expectedPrice": 5000 }]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(combined["order"]["user_name"], "Budi S.");
    assert_eq!(combined["order"]["total_price"], 10000);
    assert_eq!(combined["order"]["revision"], 3);

    // 6. Verify Riwayat Pesanan & Laporan CSV (detailed + grouped) reflect updated name
    let (status, _, history) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/orders?date=2026-12-03",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(history["orders"][0]["user_name"], "Budi S.");
    assert_eq!(history["groupedOrders"][0]["user_name"], "Budi S.");

    let (status, _, csv_detail) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/orders/export-csv?date=2026-12-03",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let csv_detail_str = csv_detail.as_str().unwrap();
    assert!(csv_detail_str.contains("\"Budi S.\""));
    assert!(!csv_detail_str.contains("Budy Santoso"));

    let (status, _, csv_grouped) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/orders/export-csv?groupBy=customer_day&date=2026-12-03",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(csv_grouped.as_str().unwrap().contains("\"Budi S.\""));

    // 7. Paid Kasbon period blocks customer name change -> 409
    let (status, _, kasbon) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/kasbon?month=12&year=2026",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let ek = kasbon["rows"][0]["employeeKey"].as_str().unwrap().to_string();
    let (status, _, _) = send_json(
        &app.router,
        Method::PUT,
        "/api/admin/kasbon/payments",
        Some(&token),
        Some(json!({ "month": 12, "year": 2026, "employeeKey": ek, "isPaid": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send_json(
        &app.router,
        Method::PATCH,
        &format!("/api/admin/orders/{order_number}/customer"),
        Some(&token),
        Some(json!({ "revision": 3, "userName": "Budi Baru" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn rename_kasbon_customer_updates_all_period_orders_and_blocks_paid() {
    let app = create_test_app();
    let token = app.auth.generate_token("ogi");

    // Create 2 Kasbon orders in Dec 2026 for same employee with typo
    for day in ["2026-12-03", "2026-12-04"] {
        let (status, _, _) = send_json(
            &app.router,
            Method::POST,
            "/api/orders",
            None,
            Some(json!({
                "userName": "Rizki Pratama Typo",
                "company": "PT BMT",
                "division": "IT",
                "location": "Office",
                "items": [{ "id": "m-1", "qty": 1 }],
                "orderDay": "Kamis",
                "orderDate": day,
                "paymentMethod": "Kasbon"
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    let (status, _, kasbon_before) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/kasbon?month=12&year=2026",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let old_key = kasbon_before["rows"][0]["employeeKey"].as_str().unwrap().to_string();

    // Rename employee across the period
    let (status, _, renamed) = send_json(
        &app.router,
        Method::PATCH,
        "/api/admin/kasbon/customer",
        Some(&token),
        Some(json!({
            "month": 12,
            "year": 2026,
            "employeeKey": old_key,
            "userName": "  Rizki Pratama  "
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(renamed["updatedCount"], 2);
    assert_eq!(renamed["userName"], "Rizki Pratama");
    let new_key = renamed["employeeKey"].as_str().unwrap().to_string();

    // Verify Kasbon, Kasbon CSV, and Orders history all show updated name
    let (status, _, kasbon_after) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/kasbon?month=12&year=2026",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(kasbon_after["rows"].as_array().unwrap().len(), 1);
    assert_eq!(kasbon_after["rows"][0]["userName"], "Rizki Pratama");
    assert_eq!(kasbon_after["rows"][0]["totalKasbon"], 10000);

    let (status, _, kcsv) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/kasbon/export-csv?month=12&year=2026",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(kcsv.as_str().unwrap().contains("\"Rizki Pratama\""));

    let (status, _, orders_after) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/orders?month=12&year=2026",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(orders_after["orders"]
        .as_array()
        .unwrap()
        .iter()
        .all(|o| o["user_name"] == "Rizki Pratama"));

    // Mark Kasbon paid -> further rename must return 409
    let (status, _, _) = send_json(
        &app.router,
        Method::PUT,
        "/api/admin/kasbon/payments",
        Some(&token),
        Some(json!({ "month": 12, "year": 2026, "employeeKey": new_key, "isPaid": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = send_json(
        &app.router,
        Method::PATCH,
        "/api/admin/kasbon/customer",
        Some(&token),
        Some(json!({
            "month": 12,
            "year": 2026,
            "employeeKey": new_key,
            "userName": "Rizki Baru"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
}


fn make_customer_token(
    app: &TestApp,
    sub: &str,
    email: &str,
    email_verified: bool,
    exp_offset_ms: i64,
) -> String {
    app.customer_auth
        .generate_local_test_token(&LocalCustomerTokenPayload {
            scope: "customer".into(),
            sub: sub.into(),
            email: email.into(),
            email_verified,
            provider: "email".into(),
            suggested_name: "Budi Google".into(),
            exp: chrono::Utc::now().timestamp_millis() + exp_offset_ms,
        })
        .expect("generate local customer token")
}

#[tokio::test]
async fn customer_auth_profile_and_authorization_boundaries() {
    let app = create_test_app_with_customer_checkout(true);

    // 1. Unverified email blocked with 403
    let unverified = make_customer_token(&app, "auth-u1", "unverified@bmt.co.id", false, 60_000);
    let (status, _, _) = send_json(&app.router, Method::GET, "/api/customer/me", Some(&unverified), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // 2. Expired token blocked with 401
    let expired = make_customer_token(&app, "auth-u1", "budi@bmt.co.id", true, -5_000);
    let (status, _, _) = send_json(&app.router, Method::GET, "/api/customer/me", Some(&expired), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // 3. Valid customer token cannot access admin endpoints
    let tok = make_customer_token(&app, "auth-u1", "budi@bmt.co.id", true, 60_000);
    let (admin_status, _, _) = send_json(&app.router, Method::GET, "/api/admin/orders", Some(&tok), None).await;
    assert_eq!(admin_status, StatusCode::UNAUTHORIZED);

    // 4. First /api/customer/me creates incomplete profile
    let (me_status, _, me_body) = send_json(&app.router, Method::GET, "/api/customer/me", Some(&tok), None).await;
    assert_eq!(me_status, StatusCode::OK);
    assert_eq!(me_body["profile_completed"], false);
    assert_eq!(me_body["customer"]["company"], "PT BMT");

    // 5. Completing profile with blank company preserves default PT BMT
    let (prof_status, _, prof_body) = send_json(
        &app.router,
        Method::PUT,
        "/api/customer/profile",
        Some(&tok),
        Some(json!({
            "full_name": "Budi Santoso",
            "company": "",
            "division": "IT",
            "default_location": "Office"
        })),
    )
    .await;
    assert_eq!(prof_status, StatusCode::OK);
    assert_eq!(prof_body["profile_completed"], true);
    assert_eq!(prof_body["customer"]["company"], "PT BMT");
    assert_eq!(prof_body["customer"]["division"], "IT");
}

#[tokio::test]
async fn customer_checkout_uses_verified_profile_and_rejects_spoofing() {
    let app = create_test_app_with_customer_checkout(true);

    // Unauthenticated checkout blocked when CUSTOMER_AUTH_REQUIRED=true
    let (unauth_status, _, _) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Anon",
            "company": "PT BMT",
            "division": "IT",
            "location": "Office",
            "paymentMethod": "Kasbon",
            "items": [{ "id": "m-1", "qty": 1 }]
        })),
    )
    .await;
    assert_eq!(unauth_status, StatusCode::UNAUTHORIZED);

    // Incomplete profile blocked at checkout
    let tok_a = make_customer_token(&app, "auth-a", "a@bmt.co.id", true, 60_000);
    let (inc_status, _, _) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        Some(&tok_a),
        Some(json!({
            "location": "Office",
            "paymentMethod": "Kasbon",
            "items": [{ "id": "m-1", "qty": 1 }]
        })),
    )
    .await;
    assert_eq!(inc_status, StatusCode::FORBIDDEN);

    // Complete profile A and B
    let (_, _, prof_a) = send_json(
        &app.router,
        Method::PUT,
        "/api/customer/profile",
        Some(&tok_a),
        Some(json!({ "full_name": "Andi Pratama", "company": "PT BMT", "division": "IT" })),
    )
    .await;
    let cid_a = prof_a["customer"]["id"].as_str().unwrap().to_string();

    let tok_b = make_customer_token(&app, "auth-b", "b@bmt.co.id", true, 60_000);
    let (_, _, prof_b) = send_json(
        &app.router,
        Method::PUT,
        "/api/customer/profile",
        Some(&tok_b),
        Some(json!({ "full_name": "Siti Rahma", "company": "PT BMT", "division": "HR" })),
    )
    .await;
    let cid_b = prof_b["customer"]["id"].as_str().unwrap().to_string();

    // Spoofing customer_id in payload is rejected with 403
    let (spoof_status, _, _) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        Some(&tok_a),
        Some(json!({
            "customer_id": cid_b,
            "location": "Office",
            "paymentMethod": "Kasbon",
            "items": [{ "id": "m-1", "qty": 1 }]
        })),
    )
    .await;
    assert_eq!(spoof_status, StatusCode::FORBIDDEN);

    // Valid checkout ignores manipulated userName/division and uses verified profile A
    let (ok_status, _, order_res) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        Some(&tok_a),
        Some(json!({
            "userName": "Nama Palsu",
            "company": "PT Palsu",
            "division": "PALSU",
            "location": "Office",
            "paymentMethod": "Kasbon",
            "items": [{ "id": "m-1", "qty": 1 }]
        })),
    )
    .await;
    assert_eq!(ok_status, StatusCode::CREATED);
    assert_eq!(order_res["order"]["customer_id"], cid_a);
    assert_eq!(order_res["order"]["user_name"], "Andi Pratama");
    assert_eq!(order_res["order"]["division"], "IT");

    // Updating profile A later does NOT rewrite historical order snapshot
    let (upd_status, _, _) = send_json(
        &app.router,
        Method::PUT,
        "/api/customer/profile",
        Some(&tok_a),
        Some(json!({ "full_name": "Andi Pratama", "company": "PT BMT", "division": "GA" })),
    )
    .await;
    assert_eq!(upd_status, StatusCode::OK);

    // Customer A sees their order with original snapshot; Customer B sees 0 orders
    let (_, _, orders_a) = send_json(&app.router, Method::GET, "/api/customer/orders", Some(&tok_a), None).await;
    assert_eq!(orders_a["orders"].as_array().unwrap().len(), 1);
    assert_eq!(orders_a["orders"][0]["division"], "IT");

    let (_, _, orders_b) = send_json(&app.router, Method::GET, "/api/customer/orders", Some(&tok_b), None).await;
    assert_eq!(orders_b["orders"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn legacy_mapping_and_recommendations_fallback_with_dedup_events() {
    let app = create_test_app();
    let admin_tok = app.auth.generate_token("ogi");

    // Legacy order without customer_id
    let (ord_status, _, _) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Dewi Lama",
            "company": "PT BMT",
            "division": "BPM",
            "location": "Office",
            "paymentMethod": "Kasbon",
            "items": [{ "id": "m-1", "qty": 2 }, { "id": "m-45", "qty": 1 }]
        })),
    )
    .await;
    assert_eq!(ord_status, StatusCode::CREATED);

    // Recommendations exclude non-food (m-45 Sendok) and return popular_baseline fallback
    let (rec_status, _, rec_body) = send_json(
        &app.router,
        Method::GET,
        "/api/recommendations?day=Senin&limit=6",
        None,
        None,
    )
    .await;
    assert_eq!(rec_status, StatusCode::OK);
    assert_eq!(rec_body["source"], "popular_baseline");
    let recs = rec_body["recommendations"].as_array().unwrap();
    assert!(!recs.is_empty());
    assert!(recs.iter().all(|r| r["menu_id"] != "m-45"));

    // Event deduplication: same event_id sent twice records only once
    let ev_payload = json!({
        "event_id": "imp:req-1:m-1",
        "menu_id": "m-1",
        "event_type": "impression",
        "request_id": "req-1",
        "model_version": "popular_baseline_live",
        "source": "popular_baseline"
    });
    let (e1, _, b1) = send_json(&app.router, Method::POST, "/api/recommendations/events", None, Some(ev_payload.clone())).await;
    assert_eq!(e1, StatusCode::CREATED);
    assert_eq!(b1["recorded"], true);
    let (e2, _, b2) = send_json(&app.router, Method::POST, "/api/recommendations/events", None, Some(ev_payload)).await;
    assert_eq!(e2, StatusCode::CREATED);
    assert_eq!(b2["recorded"], false);

    // Admin maps legacy order traceably to newly registered customer
    let cust_tok = make_customer_token(&app, "auth-dewi", "dewi@bmt.co.id", true, 60_000);
    let (_, _, prof) = send_json(
        &app.router,
        Method::PUT,
        "/api/customer/profile",
        Some(&cust_tok),
        Some(json!({ "full_name": "Dewi Lama", "company": "PT BMT", "division": "BPM" })),
    )
    .await;
    let cid = prof["customer"]["id"].as_str().unwrap();
    let (map_status, _, map_body) = send_json(
        &app.router,
        Method::POST,
        "/api/admin/legacy-mappings",
        Some(&admin_tok),
        Some(json!({
            "customer_id": cid,
            "legacy_user_name": "Dewi Lama",
            "legacy_company": "PT BMT",
            "legacy_division": "BPM",
            "notes": "Terverifikasi oleh admin"
        })),
    )
    .await;
    assert_eq!(map_status, StatusCode::CREATED);
    assert_eq!(map_body["mapping"]["matched_orders_count"], 1);
}


#[tokio::test]
async fn customer_username_uniqueness_and_unknown_identifier_login_fails_closed() {
    let app = create_test_app_with_customer_checkout(true);

    let tok_1 = make_customer_token(&app, "auth-u-name-1", "u1@bmt.co.id", true, 60_000);
    let (s1, _, b1) = send_json(
        &app.router,
        Method::PUT,
        "/api/customer/profile",
        Some(&tok_1),
        Some(json!({
            "full_name": "Raka Pratama",
            "username": "raka.pratama",
            "company": "PT BMT",
            "division": "IT"
        })),
    )
    .await;
    assert_eq!(s1, StatusCode::OK);
    assert_eq!(b1["customer"]["username"], "raka.pratama");

    // Duplicate username (case-insensitive) rejected with 409
    let tok_2 = make_customer_token(&app, "auth-u-name-2", "u2@bmt.co.id", true, 60_000);
    let (s2, _, _) = send_json(
        &app.router,
        Method::PUT,
        "/api/customer/profile",
        Some(&tok_2),
        Some(json!({
            "full_name": "Raka Lain",
            "username": "RAKA.PRATAMA",
            "company": "PT BMT",
            "division": "HR"
        })),
    )
    .await;
    assert_eq!(s2, StatusCode::CONFLICT);

    // Invalid username containing '@' rejected with 400
    let (s3, _, _) = send_json(
        &app.router,
        Method::PUT,
        "/api/customer/profile",
        Some(&tok_2),
        Some(json!({
            "full_name": "Raka Lain",
            "username": "raka@bmt.co.id",
            "company": "PT BMT",
            "division": "HR"
        })),
    )
    .await;
    assert_eq!(s3, StatusCode::BAD_REQUEST);

    // Unknown username on /api/customer/auth/login returns generic 401 (no email enumeration)
    let (s4, _, _) = send_json(
        &app.router,
        Method::POST,
        "/api/customer/auth/login",
        None,
        Some(json!({
            "identifier": "tidak.terdaftar",
            "password": "password123"
        })),
    )
    .await;
    assert_eq!(s4, StatusCode::UNAUTHORIZED);
}


#[tokio::test]
async fn customer_cannot_claim_other_kasbon_by_editing_profile() {
    let app = create_test_app_with_customer_checkout(true);
    let victim = make_customer_token(&app, "victim", "victim@example.invalid", true, 60_000);
    let attacker = make_customer_token(&app, "attacker", "attacker@example.invalid", true, 60_000);
    let profile = json!({"full_name":"Victim", "company":"PT BMT", "division":"IT"});
    let (_,_,v) = send_json(&app.router,Method::PUT,"/api/customer/profile",Some(&victim),Some(profile.clone())).await;
    let cid = v["customer"]["id"].clone();
    send_json(&app.router,Method::PUT,"/api/customer/profile",Some(&attacker),Some(profile)).await;
    let mut store: Value = serde_json::from_str(&std::fs::read_to_string(&app.store_path).unwrap()).unwrap();
    store["kasbon_payments"] = json!([{"customer_id":cid,"employee_key":employee_key("Victim","PT BMT","IT"),"period_month":"2026-12-01","is_paid":true,"kasbon_amount":42000}]);
    std::fs::write(&app.store_path,serde_json::to_vec(&store).unwrap()).unwrap();
    let (status,_,a) = send_json(&app.router,Method::GET,"/api/customer/orders",Some(&attacker),None).await;
    assert_eq!(status,StatusCode::OK); assert!(a["kasbon_payments"].as_array().unwrap().is_empty());
    let (_,_,v) = send_json(&app.router,Method::GET,"/api/customer/orders",Some(&victim),None).await;
    assert_eq!(v["kasbon_payments"].as_array().unwrap().len(),1);
}

#[tokio::test]
async fn browser_purchase_events_are_rejected_even_without_auth() {
    let app = create_test_app();
    let (status,_,_) = send_json(&app.router,Method::POST,"/api/recommendations/events",None,
        Some(json!({"event_id":"fake","event_type":"purchase","menu_id":"m-1","request_id":"fake"}))).await;
    assert_eq!(status,StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn username_supabase_filter_is_exact_regex_not_ilike() {
    use axum::{extract::Query, routing::get, Json, Router};
    use std::collections::HashMap;
    let mock = Router::new().route("/rest/v1/customers",get(|Query(q): Query<HashMap<String,String>>| async move {
        assert_eq!(q.get("username").map(String::as_str),Some(r"imatch.^raka\.pratama_1$"));
        Json(json!([{"id":"test-id","username":"raka.pratama_1","email":"test@example.invalid"}]))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr=listener.local_addr().unwrap();
    let server=tokio::spawn(async move { axum::serve(listener,mock).await.unwrap(); });
    let db=Db::new(DbConfig { supabase_url:format!("http://{addr}"),supabase_key:"test-server-key".into(),vercel:false,store_path:temp_store_path() });
    assert!(db.find_customer_by_username("RAKA.PRATAMA_1").await.unwrap().is_some());
    assert!(db.is_username_taken("raka.pratama_1",None).await.unwrap());
    server.abort();
}

#[test]
fn kasbon_status_keeps_historical_groups_separate() {
    let mut orders=vec![json!({"user_name":"A","company":"PT BMT","division":"IT","payment_method":"Kasbon","order_date":"2026-12-02"}),
        json!({"user_name":"A","company":"PT BMT","division":"HR","payment_method":"Kasbon","order_date":"2026-12-02"})];
    let payments=vec![json!({"employee_key":employee_key("A","PT BMT","IT"),"period_month":"2026-12-01","is_paid":true})];
    ogi_resto_backend::customers::annotate_kasbon_status(&mut orders,&payments);
    assert_eq!(orders[0]["kasbon_is_paid"],true); assert_eq!(orders[1]["kasbon_is_paid"],false);
}

#[tokio::test]
async fn local_purchase_waits_for_settlement_and_is_idempotent() {
    let app=create_test_app();
    let (_,_,r)=send_json(&app.router,Method::POST,"/api/orders",None,Some(json!({
        "userName":"Buyer","company":"PT BMT","division":"IT","location":"Lobby",
        "paymentMethod":"Cash","items":[{"id":"m-1","qty":1}],"orderDate":"2026-12-10"
    }))).await;
    let order=r["order"].clone(); assert!(order["order_number"].is_string(),"{r}");
    let db=Db::new(DbConfig{supabase_url:String::new(),supabase_key:String::new(),vercel:false,store_path:app.store_path.clone()});
    db.record_recommendation_event(None,&json!({"event_id":"impression-test","menu_id":"m-1","event_type":"impression","request_id":"req-test","source":"popular_baseline","model_version":"test"})).await.unwrap();
    db.register_order_attribution(&order,&[json!({"menu_id":"m-1","request_id":"req-test"}),json!({"menu_id":"m-2","request_id":"req-test"})]).await.unwrap();
    let read=|| -> Value {serde_json::from_str(&std::fs::read_to_string(&app.store_path).unwrap()).unwrap()};
    assert!(!read()["ml_recommendation_events"].as_array().unwrap().iter().any(|e| e["event_type"]=="purchase"));
    let num=order["order_number"].as_str().unwrap();
    db.settle_waiting_payment(num,"pay","admin").await.unwrap();
    db.settle_waiting_payment(num,"pay","admin").await.unwrap();
    let purchases=read()["ml_recommendation_events"].as_array().unwrap().iter().filter(|e| e["event_type"]=="purchase").cloned().collect::<Vec<_>>();
    assert_eq!(purchases.len(),1);assert_eq!(purchases[0]["purchase_verified"],true);
}

#[tokio::test]
async fn admin_delete_order_syncs_kasbon_bulanan() {
    let app = create_test_app();
    let token = app.auth.generate_token("ogi");

    // 1. Buat 2 pesanan Kasbon pada bulan yang sama untuk karyawan yang sama
    let (s1, _, r1) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Deden",
            "company": "PT BMT",
            "division": "Production",
            "location": "Office",
            "items": [{ "id": "m-1", "qty": 1 }],
            "orderDay": "Kamis",
            "orderDate": "2026-12-03",
            "paymentMethod": "Kasbon"
        })),
    )
    .await;
    assert_eq!(s1, StatusCode::CREATED);
    let ord1 = r1["order"]["order_number"].as_str().unwrap().to_string();

    let (s2, _, r2) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Deden",
            "company": "PT BMT",
            "division": "Production",
            "location": "Office",
            "items": [{ "id": "m-2", "qty": 1 }],
            "orderDay": "Jumat",
            "orderDate": "2026-12-04",
            "paymentMethod": "Kasbon"
        })),
    )
    .await;
    assert_eq!(s2, StatusCode::CREATED);
    let ord2 = r2["order"]["order_number"].as_str().unwrap().to_string();

    // 2. Non-admin tidak boleh menghapus pesanan -> 401
    let (unauth, _, _) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/api/admin/orders/{ord1}"),
        None,
        None,
    )
    .await;
    assert_eq!(unauth, StatusCode::UNAUTHORIZED);

    // 3. Catat status pembayaran kasbon bulanan
    let emp_key = employee_key("Deden", "PT BMT", "Production");
    let (sp, _, _) = send_json(
        &app.router,
        Method::PUT,
        "/api/admin/kasbon/payment",
        Some(&token),
        Some(json!({
            "month": 12,
            "year": 2026,
            "employeeKey": emp_key,
            "isPaid": true
        })),
    )
    .await;
    assert_eq!(sp, StatusCode::OK);

    // 4. Hapus pesanan pertama -> sisa kasbon berkurang, baris kasbon_payments diperbarui
    let (sd1, _, d1) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/api/admin/orders/{ord1}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(sd1, StatusCode::OK);
    assert_eq!(d1["deleted"], true);
    assert_eq!(d1["is_kasbon"], true);
    assert_eq!(d1["remaining_kasbon"], 3000);
    assert_eq!(d1["kasbon_record_deleted"], false);

    // 5. Hapus pesanan kedua (terakhir) -> kasbon bulanan kosong & kasbon_payments ikut terhapus
    let (sd2, _, d2) = send_json(
        &app.router,
        Method::DELETE,
        &format!("/api/admin/orders/{ord2}"),
        Some(&token),
        None,
    )
    .await;
    assert_eq!(sd2, StatusCode::OK);
    assert_eq!(d2["remaining_kasbon"], 0);
    assert_eq!(d2["kasbon_record_deleted"], true);

    let (sk, _, kasbon_after) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/kasbon?month=12&year=2026",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(sk, StatusCode::OK);
    assert_eq!(kasbon_after["orders"].as_array().unwrap().len(), 0);
    assert_eq!(kasbon_after["payments"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn admin_waiting_payment_auto_confirm_toggle() {
    let app = create_test_app();
    let token = app.auth.generate_token("ogi");

    // 1. Default harus false (manual / Bot WA)
    let (s_get, _, settings_default) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/waiting-payments/settings",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s_get, StatusCode::OK);
    assert_eq!(settings_default["autoConfirm"], false);

    // Non-admin ditolak (401)
    let (s_unauth, _, _) = send_json(
        &app.router,
        Method::PUT,
        "/api/admin/waiting-payments/settings",
        None,
        Some(json!({ "autoConfirm": true })),
    )
    .await;
    assert_eq!(s_unauth, StatusCode::UNAUTHORIZED);

    // 2. Saat false, pesanan Cash masuk ke waiting_payments
    let (s_cash1, _, cash1) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Andi Cash",
            "company": "PT BMT",
            "division": "ME",
            "location": "Office",
            "items": [{ "id": "m-1", "qty": 1 }],
            "orderDay": "Kamis",
            "orderDate": "2026-12-10",
            "paymentMethod": "Cash"
        })),
    )
    .await;
    assert_eq!(s_cash1, StatusCode::CREATED);
    assert_eq!(cash1["order"]["payment_status"], "waiting");

    let (s_list1, _, list1) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/waiting-payments",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s_list1, StatusCode::OK);
    assert_eq!(list1["autoConfirm"], false);
    assert_eq!(list1["payments"].as_array().unwrap().len(), 1);

    // 3. Aktifkan toggle autoConfirm = true -> pesanan menunggu sebelumnya langsung lunas
    let (s_on, _, on_res) = send_json(
        &app.router,
        Method::PUT,
        "/api/admin/waiting-payments/settings",
        Some(&token),
        Some(json!({ "autoConfirm": true })),
    )
    .await;
    assert_eq!(s_on, StatusCode::OK);
    assert_eq!(on_res["autoConfirm"], true);
    assert_eq!(on_res["autoSettledCount"], 1);

    // 4. Pesanan Cash baru saat toggle = true langsung berstatus paid tanpa waiting
    let (s_cash2, _, cash2) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Budi Otomatis",
            "company": "PT BMT",
            "division": "Finance",
            "location": "Office",
            "items": [{ "id": "m-2", "qty": 1 }],
            "orderDay": "Kamis",
            "orderDate": "2026-12-10",
            "paymentMethod": "Cash"
        })),
    )
    .await;
    assert_eq!(s_cash2, StatusCode::CREATED);
    assert_eq!(cash2["order"]["payment_status"], "paid");
    assert!(cash2["order"].get("payment_status_token").is_none());

    let (s_orders, _, orders_res) = send_json(
        &app.router,
        Method::GET,
        "/api/admin/orders?date=2026-12-10",
        Some(&token),
        None,
    )
    .await;
    assert_eq!(s_orders, StatusCode::OK);
    assert_eq!(orders_res["orders"].as_array().unwrap().len(), 2);

    // 5. Matikan kembali toggle (false) -> pesanan Cash berikutnya kembali waiting
    let (s_off, _, off_res) = send_json(
        &app.router,
        Method::PUT,
        "/api/admin/waiting-payments/settings",
        Some(&token),
        Some(json!({ "autoConfirm": false })),
    )
    .await;
    assert_eq!(s_off, StatusCode::OK);
    assert_eq!(off_res["autoConfirm"], false);

    let (s_cash3, _, cash3) = send_json(
        &app.router,
        Method::POST,
        "/api/orders",
        None,
        Some(json!({
            "userName": "Citra Manual",
            "company": "PT BMT",
            "division": "HR",
            "location": "Office",
            "items": [{ "id": "m-1", "qty": 1 }],
            "orderDay": "Kamis",
            "orderDate": "2026-12-10",
            "paymentMethod": "Cash"
        })),
    )
    .await;
    assert_eq!(s_cash3, StatusCode::CREATED);
    assert_eq!(cash3["order"]["payment_status"], "waiting");
}
