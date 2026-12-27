//! Limite le dashboard aux appareils listés dans `ALLOWED_IPS`.

use std::net::{IpAddr, SocketAddr};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};

/// `None` : aucune limite.
pub type AllowedIps = Option<Vec<IpAddr>>;

pub fn from_env() -> AllowedIps {
    parse(&std::env::var("ALLOWED_IPS").unwrap_or_default())
}

/// Une adresse illisible arrête le démarrage : mieux vaut ça qu'une limite qui ne s'applique pas.
fn parse(list: &str) -> AllowedIps {
    let ips: Vec<IpAddr> = list
        .split(',')
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
        .map(|ip| ip.parse().unwrap_or_else(|_| panic!("ALLOWED_IPS : adresse invalide « {ip} »")))
        .collect();
    (!ips.is_empty()).then_some(ips)
}

/// La machine elle-même est toujours acceptée.
fn is_allowed(allowed: &AllowedIps, ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || allowed.as_ref().is_none_or(|ips| ips.contains(&ip))
}

/// Se fie à l'adresse de la connexion, jamais à un en-tête comme `X-Forwarded-For`, falsifiable.
pub async fn restrict(
    State(allowed): State<AllowedIps>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    if is_allowed(&allowed, peer.ip()) {
        next.run(request).await
    } else {
        (StatusCode::FORBIDDEN, "Appareil non autorisé").into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_listed_devices_pass() {
        let allowed = parse(" 10.0.0.2, 10.0.0.7 ,");
        for (ip, expected) in [
            ("10.0.0.2", true),
            ("::ffff:10.0.0.7", true),
            ("127.0.0.1", true),
            ("10.0.0.3", false),
            ("10.0.0.20", false),
            ("192.168.1.10", false),
        ] {
            assert_eq!(is_allowed(&allowed, ip.parse().unwrap()), expected, "{ip}");
        }
        assert!(is_allowed(&parse(""), "10.0.0.3".parse().unwrap()));
    }

    #[test]
    #[should_panic(expected = "adresse invalide")]
    fn refuses_a_bad_list() {
        parse("10.0.0.2,10.0.0");
    }
}
