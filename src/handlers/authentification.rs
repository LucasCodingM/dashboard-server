use std::time::Duration;

use axum::{
    extract::Form,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use tokio::sync::Mutex;

use crate::auth::{self, COOKIE, LoginRequest, SESSION_DURATION};

/// Les tentatives passent une par une et chaque échec coûte une seconde,
/// ce qui limite les essais de mots de passe en série.
static ATTEMPT: Mutex<()> = Mutex::const_new(());

/// `Secure` seulement derrière un proxy HTTPS : en HTTP, le navigateur refuserait le cookie.
fn cookie(headers: &HeaderMap, value: &str, max_age: u64) -> String {
    let https = headers.get("x-forwarded-proto").is_some_and(|proto| proto == "https");
    let secure = if https { "; Secure" } else { "" };
    format!("{COOKIE}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}")
}

pub async fn login_handler(headers: HeaderMap, Form(payload): Form<LoginRequest>) -> Response {
    let admin_password = std::env::var("ADMIN_PASSWORD").unwrap_or_else(|_| {
        eprintln!("ADMIN_PASSWORD n'est pas défini dans le fichier .env");
        String::new()
    });

    let _attempt = ATTEMPT.lock().await;
    if admin_password.is_empty() || !auth::same_password(&payload.password, &admin_password) {
        tokio::time::sleep(Duration::from_secs(1)).await;
        return Redirect::to("/").into_response();
    }

    match auth::create_session() {
        Ok(token) => {
            let cookie = cookie(&headers, &token, SESSION_DURATION.as_secs());
            ([(header::SET_COOKIE, cookie)], Redirect::to("/")).into_response()
        }
        Err(e) => {
            eprintln!("Impossible de créer une session : {e}");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

pub async fn logout_handler(headers: HeaderMap) -> impl IntoResponse {
    auth::revoke_session(&headers);
    ([(header::SET_COOKIE, cookie(&headers, "", 0))], Redirect::to("/"))
}
