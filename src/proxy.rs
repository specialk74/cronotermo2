//! Pagina web di ogni sensore attraverso il Pi: `/sensore/<zona>/...` inoltra a
//! `http://<ip del sensore>/...` (l'indirizzo è quello da cui arriva `/data3`). Così la
//! pagina del sensore si apre anche da fuori casa, via Tailscale in HTTPS, dove la rete di
//! casa non si vede. Nelle pagine HTML i link assoluti (`href="/…"`, `action="/…"`,
//! `url=/…`) vengono riscritti sotto `/sensore/<zona>/`, quindi funzionano anche i moduli.
//! L'aggiornamento del firmware (`/ota`) non passa di qui: il corpo è limitato a 16 KiB.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};

use crate::AppState;

const MAX_BODY: usize = 16 * 1024;

/// `/sensore/<zona>` → `/sensore/<zona>/`
pub async fn root(Path(zona): Path<String>) -> Redirect {
    Redirect::permanent(&format!("/sensore/{zona}/"))
}

pub async fn index(
    st: State<Arc<AppState>>,
    Path(zona): Path<String>,
    method: Method,
    query: RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    forward(st, zona, String::new(), method, query, headers, body).await
}

pub async fn path(
    st: State<Arc<AppState>>,
    Path((zona, rest)): Path<(String, String)>,
    method: Method,
    query: RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    forward(st, zona, rest, method, query, headers, body).await
}

async fn forward(
    State(st): State<Arc<AppState>>,
    zona: String,
    rest: String,
    method: Method,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let fail = |code: StatusCode, msg: String| (code, [(header::CONTENT_TYPE, "text/plain; charset=utf-8")], msg).into_response();
    if method != Method::GET && method != Method::POST {
        return fail(StatusCode::METHOD_NOT_ALLOWED, "solo GET e POST".into());
    }
    if body.len() > MAX_BODY {
        return fail(StatusCode::PAYLOAD_TOO_LARGE, "corpo troppo grande (l'OTA non passa dal Pi)".into());
    }
    let Some(addr) = st.sensors.address(&zona).await else {
        return fail(
            StatusCode::NOT_FOUND,
            format!("indirizzo di {zona} sconosciuto: aspetta che mandi un dato (al massimo un minuto)"),
        );
    };
    let mut url = format!("http://{addr}/{rest}");
    if let Some(q) = query {
        url.push('?');
        url.push_str(&q);
    }
    let mut req = st.http.request(method, &url).timeout(std::time::Duration::from_secs(10)).body(body);
    if let Some(ct) = headers.get(header::CONTENT_TYPE) {
        req = req.header(header::CONTENT_TYPE, ct);
    }
    let reply = match req.send().await {
        Ok(r) => r,
        Err(e) => return fail(StatusCode::BAD_GATEWAY, format!("{zona} ({addr}) non risponde: {e}")),
    };
    let status = reply.status();
    let kind = reply.headers().get(header::CONTENT_TYPE).cloned();
    let bytes = match reply.bytes().await {
        Ok(b) => b,
        Err(e) => return fail(StatusCode::BAD_GATEWAY, format!("risposta di {zona} interrotta: {e}")),
    };
    let html = kind.as_ref().and_then(|k| k.to_str().ok()).is_some_and(|k| k.starts_with("text/html"));
    let body = if html {
        rewrite(&String::from_utf8_lossy(&bytes), &format!("/sensore/{zona}/")).into_bytes()
    } else {
        bytes.to_vec()
    };
    let mut resp = (status, body).into_response();
    if let Some(k) = kind {
        resp.headers_mut().insert(header::CONTENT_TYPE, k);
    }
    resp.headers_mut().insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    resp
}

/// Link assoluti della pagina del sensore → sotto `prefix` (che finisce con `/`).
fn rewrite(html: &str, prefix: &str) -> String {
    let mut out = html.to_string();
    for attr in ["href=", "action=", "src="] {
        for quote in ['"', '\''] {
            let from = format!("{attr}{quote}/");
            // non i link a un altro sito (//host/...)
            let keep = format!("{attr}{quote}//");
            let marker = "\u{0}KEEP\u{0}";
            out = out.replace(&keep, marker).replace(&from, &format!("{attr}{quote}{prefix}")).replace(marker, &keep);
        }
    }
    out.replace(";url=/", &format!(";url={prefix}"))
}

#[cfg(test)]
mod tests {
    use super::rewrite;

    #[test]
    fn rewrites_absolute_links_only() {
        let page = r#"<form action="/config"><a href='/x'>x</a><a href="//other/y">y</a><a href="z">z</a><meta http-equiv="refresh" content="10;url=/">"#;
        let r = rewrite(page, "/sensore/Cantina/");
        assert_eq!(
            r,
            r#"<form action="/sensore/Cantina/config"><a href='/sensore/Cantina/x'>x</a><a href="//other/y">y</a><a href="z">z</a><meta http-equiv="refresh" content="10;url=/sensore/Cantina/">"#
        );
    }
}
