use ogi_resto_backend::{
    auth::AuthConfig,
    customer_auth::CustomerAuthConfig,
    db::Db,
    server::{build_router, AppState},
    whatsapp_webhook::WhatsappConfig,
};
use std::net::SocketAddr;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.trim().parse().ok())
        .unwrap_or(5000);

    let state = Arc::new(AppState {
        db: Db::from_env(),
        auth: AuthConfig::from_env(),
        customer_auth: CustomerAuthConfig::from_env(),
        http: reqwest::Client::new(),
        whatsapp: WhatsappConfig::from_env(),
    });

    let app = build_router(state);
    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("gagal bind port server");

    println!("[Backend Server Rust] Berjalan pada http://localhost:{port}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server error");
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
    println!("[Backend Server Rust] Menerima sinyal berhenti, menutup server...");
}
