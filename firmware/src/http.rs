//! Client HTTP/1.1 minimale su un socket TCP di embassy-net: una richiesta per connessione
//! (`Connection: close`), come serve per parlare con il server cronotermo sul Pi.

use core::fmt::Write as _;
use core::net::Ipv4Addr;

use embassy_net::Stack;
use embassy_net::tcp::TcpSocket;
use embassy_time::Duration;
use embedded_io_async::Write;

#[derive(Debug)]
#[allow(dead_code, reason = "i campi servono solo al Debug dei log")]
pub enum Error {
    Connect(embassy_net::tcp::ConnectError),
    Io(embassy_net::tcp::Error),
    /// Risposta senza una riga di stato HTTP valida.
    BadResponse,
    /// Richiesta più grande del buffer.
    TooLarge,
}

pub struct Response<'b> {
    pub status: u16,
    pub body: &'b str,
}

/// Esegue `method path` su `server` e legge la risposta in `buf`.
pub async fn request<'b>(
    stack: Stack<'_>,
    server: (Ipv4Addr, u16),
    method: &str,
    path: &str,
    body: Option<&str>,
    buf: &'b mut [u8],
) -> Result<Response<'b>, Error> {
    let mut rx = [0u8; 1024];
    let mut tx = [0u8; 1024];
    let mut socket = TcpSocket::new(stack, &mut rx, &mut tx);
    socket.set_timeout(Some(Duration::from_secs(10)));
    socket.connect(server).await.map_err(Error::Connect)?;

    let mut head: heapless::String<256> = heapless::String::new();
    let (ip, port) = server;
    write!(head, "{method} {path} HTTP/1.1\r\nHost: {ip}:{port}\r\nConnection: close\r\nUser-Agent: cronotermo-sensore\r\n")
        .map_err(|_| Error::TooLarge)?;
    if let Some(body) = body {
        write!(head, "Content-Type: application/json\r\nContent-Length: {}\r\n", body.len())
            .map_err(|_| Error::TooLarge)?;
    }
    head.push_str("\r\n").map_err(|_| Error::TooLarge)?;
    socket.write_all(head.as_bytes()).await.map_err(Error::Io)?;
    if let Some(body) = body {
        socket.write_all(body.as_bytes()).await.map_err(Error::Io)?;
    }
    socket.flush().await.map_err(Error::Io)?;

    // tutta la risposta, fino alla chiusura della connessione (o a buffer pieno)
    let mut len = 0;
    while len < buf.len() {
        match socket.read(&mut buf[len..]).await {
            Ok(0) => break,
            Ok(n) => len += n,
            Err(e) => return Err(Error::Io(e)),
        }
    }
    socket.close();

    let text = core::str::from_utf8(&buf[..len]).map_err(|_| Error::BadResponse)?;
    let status = text
        .strip_prefix("HTTP/1.")
        .and_then(|s| s.get(2..5))
        .and_then(|s| s.parse().ok())
        .ok_or(Error::BadResponse)?;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text, ""));
    // il sensore non ha un orologio: l'ora la dà il Pi (serve al registro dei riavvii)
    if let Some(t) = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("date"))
        .and_then(|(_, v)| crate::bootlog::parse_http_date(v.trim()))
    {
        crate::bootlog::set_time(t);
    }
    Ok(Response { status, body })
}
