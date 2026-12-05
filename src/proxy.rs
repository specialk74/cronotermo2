//! Pagina web di ogni sensore attraverso il Pi: `/sensore/<zona>/...` inoltra a
//! `http://<ip del sensore>/...` (l'indirizzo è quello da cui arriva `/data3`). Così la
//! pagina del sensore si apre anche da fuori casa, via Tailscale in HTTPS, dove la rete di
//! casa non si vede. Nelle pagine HTML i link assoluti (`href="/…"`, `action="/…"`,
//! `url=/…`) vengono riscritti sotto `/sensore/<zona>/`, quindi funzionano anche i moduli.
//! L'aggiornamento del firmware (`/ota`) non passa di qui: il corpo è limitato a 16 KiB.
//! In cima alla pagina viene aggiunta una barra per tornare a `/plot`: nell'app installata
//! sul telefono (a tutto schermo) non c'è il tasto "indietro" del browser.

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
        let page = rewrite(&String::from_utf8_lossy(&bytes), &format!("/sensore/{zona}/"));
        with_back_bar(&page, &zona).into_bytes()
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

/// Barra in cima alla pagina con il link alla pagina principale. Stile in linea: la pagina
/// del sensore ha il suo CSS, che non deve cambiarla.
fn with_back_bar(html: &str, zona: &str) -> String {
    let bar = format!(
        r#"<div style="position:sticky;top:0;z-index:99;display:flex;align-items:center;gap:10px;margin:0 0 8px;padding:10px 12px;background:#e2402b;color:#fff;font:16px system-ui,sans-serif"><a href="/plot" style="color:#fff;text-decoration:none;font-weight:600">&lsaquo; Cronotermo</a><span style="opacity:.85">{}</span></div>"#,
        crate::plot::esc(zona)
    );
    // subito dopo <body ...>, altrimenti all'inizio
    let lower = html.to_ascii_lowercase();
    match lower.find("<body").and_then(|i| lower[i..].find('>').map(|j| i + j + 1)) {
        Some(at) => format!("{}{bar}{}", &html[..at], &html[at..]),
        None => format!("{bar}{html}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{rewrite, with_back_bar};

    #[test]
    fn back_bar_after_body() {
        let p = with_back_bar(r#"<html><head></head><BODY class="x"><h1>S</h1></body></html>"#, "Cantina");
        assert!(p.starts_with(r#"<html><head></head><BODY class="x"><div style="#));
        assert!(p.contains(r#"<a href="/plot""#));
        assert!(p.contains("Cantina</span></div><h1>S</h1>"));
        // senza <body>: in testa
        assert!(with_back_bar("<h1>S</h1>", "Salone").starts_with("<div style="));
    }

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
