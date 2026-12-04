//! Configurazione del dispositivo, da `device.env` al momento della compilazione (build.rs).

pub const DEVICE_ID: &str = env!("CFG_DEVICE_ID");
/// `IP:porta` del Raspberry Pi.
pub const SERVER: &str = env!("CFG_SERVER");
pub const KEY_TEMP: &str = env!("CFG_KEY_TEMP");
pub const KEY_PRESSURE: &str = env!("CFG_KEY_PRESSURE");
pub const KEY_HUMIDITY: &str = env!("CFG_KEY_HUMIDITY");
/// Segreto per `POST /ota?token=...`; vuoto = aggiornamento via rete disabilitato.
pub const OTA_TOKEN: &str = env!("CFG_OTA_TOKEN");
pub const INTERVAL_SECS: &str = env!("CFG_INTERVAL_SECS");

/// Reti Wi-Fi da provare in ordine (SSID, password); SSID vuoto = non usata.
pub const NETWORKS: [(&str, &str); 2] = [
    (env!("CFG_WIFI_SSID"), env!("CFG_WIFI_PASSWORD")),
    (env!("CFG_WIFI_SSID2"), env!("CFG_WIFI_PASSWORD2")),
];

pub fn interval_secs() -> u64 {
    INTERVAL_SECS.parse().unwrap_or(60).max(5)
}

/// `SERVER` scomposto in indirizzo e porta.
pub fn server() -> Option<(core::net::Ipv4Addr, u16)> {
    let (ip, port) = SERVER.split_once(':')?;
    Some((ip.parse().ok()?, port.parse().ok()?))
}
