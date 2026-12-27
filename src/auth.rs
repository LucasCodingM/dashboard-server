use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, header};
use lazy_static::lazy_static;
use serde::Deserialize;

pub const COOKIE: &str = "auth_session";
pub const SESSION_DURATION: Duration = Duration::from_secs(7 * 24 * 3600);

lazy_static! {
    /// Jetons valides et leur expiration. En mémoire : un redémarrage déconnecte tout le monde.
    static ref SESSIONS: Mutex<HashMap<String, Instant>> = Mutex::new(HashMap::new());
}

#[derive(Deserialize)]
pub struct LoginRequest {
    pub password: String,
}

/// Crée une session et renvoie son jeton, 256 bits tirés du générateur du système.
pub fn create_session() -> Result<String, getrandom::Error> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();

    let now = Instant::now();
    let mut sessions = SESSIONS.lock().unwrap();
    sessions.retain(|_, expires| *expires > now);
    sessions.insert(token.clone(), now + SESSION_DURATION);
    Ok(token)
}

fn session_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, token)| token)
}

pub fn revoke_session(headers: &HeaderMap) {
    if let Some(token) = session_token(headers) {
        SESSIONS.lock().unwrap().remove(token);
    }
}

pub fn check_auth(headers: &HeaderMap) -> bool {
    session_token(headers).is_some_and(|token| {
        SESSIONS.lock().unwrap().get(token).is_some_and(|expires| *expires > Instant::now())
    })
}

/// Compare sans s'arrêter à la première différence, pour ne rien révéler par la durée.
pub fn same_password(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(value: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, value.parse().unwrap());
        headers
    }

    #[test]
    fn rejects_forged_cookies() {
        assert!(!check_auth(&HeaderMap::new()));
        assert!(!check_auth(&cookie("auth_session=true")));
        assert!(!check_auth(&cookie("auth_session=")));
    }

    #[test]
    fn session_is_valid_until_revoked() {
        let token = create_session().unwrap();
        assert_eq!(token.len(), 64);
        let headers = cookie(&format!("theme=dark; auth_session={token}"));
        assert!(check_auth(&headers));
        assert!(!check_auth(&cookie(&format!("other_auth_session={token}"))));
        revoke_session(&headers);
        assert!(!check_auth(&headers));
    }

    #[test]
    fn compares_passwords() {
        assert!(same_password("secret", "secret"));
        assert!(!same_password("secret", "secreT"));
        assert!(!same_password("secret", "secre"));
    }
}
