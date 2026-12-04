//! Configurazione del dispositivo.
//!
//! I default vengono da `device.env` in compilazione (build.rs). Quelli cambiati dalla pagina
//! web (`src/web.rs`) sono salvati nella partizione `nvs` della flash e all'avvio prendono il
//! posto dei default. Formato: `CTS1`, lunghezza (u16 LE), testo `CHIAVE=valore` una per riga,
//! primi 8 byte dello SHA-256 del testo. Se il blocco è assente o rovinato valgono i default.
//!
//! Le reti Wi-Fi di `device.env` restano sempre come ultima scelta: una rete sbagliata salvata
//! dalla pagina non rende il sensore irraggiungibile.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use esp_bootloader_esp_idf::partitions::{self, DataPartitionSubType, FlashStorage, PartitionType};
use sha2::{Digest, Sha256};

/// Segreto per la pagina dei parametri e per `POST /ota`; solo da device.env.
pub const OTA_TOKEN: &str = env!("CFG_OTA_TOKEN");

const MAGIC: &[u8; 4] = b"CTS1";
const MAX_LEN: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Config {
    /// Zona: il Pi salva in `<device_id><AAAA><GGG>.csv`.
    pub device_id: String,
    /// `IP:porta` del Raspberry Pi.
    pub server: String,
    pub key_temp: String,
    pub key_pressure: String,
    pub key_humidity: String,
    pub interval_secs: u32,
    pub wifi_ssid: String,
    pub wifi_password: String,
    pub wifi_ssid2: String,
    pub wifi_password2: String,
}

/// Nome nel formato salvato (uguale a device.env), etichetta della pagina, è una password.
pub const FIELDS: [(&str, &str, bool); 10] = [
    ("DEVICE_ID", "Zona (nome del file sul Pi)", false),
    ("SERVER", "Server (IP:porta)", false),
    ("KEY_TEMP", "Colonna temperatura", false),
    ("KEY_PRESSURE", "Colonna pressione", false),
    ("KEY_HUMIDITY", "Colonna umidità", false),
    ("INTERVAL_SECS", "Intervallo di misura (s)", false),
    ("WIFI_SSID", "Rete Wi-Fi", false),
    ("WIFI_PASSWORD", "Password Wi-Fi", true),
    ("WIFI_SSID2", "Rete Wi-Fi di riserva", false),
    ("WIFI_PASSWORD2", "Password Wi-Fi di riserva", true),
];

impl Config {
    pub fn defaults() -> Self {
        Config {
            device_id: env!("CFG_DEVICE_ID").into(),
            server: env!("CFG_SERVER").into(),
            key_temp: env!("CFG_KEY_TEMP").into(),
            key_pressure: env!("CFG_KEY_PRESSURE").into(),
            key_humidity: env!("CFG_KEY_HUMIDITY").into(),
            interval_secs: env!("CFG_INTERVAL_SECS").parse().unwrap_or(60),
            wifi_ssid: env!("CFG_WIFI_SSID").into(),
            wifi_password: env!("CFG_WIFI_PASSWORD").into(),
            wifi_ssid2: env!("CFG_WIFI_SSID2").into(),
            wifi_password2: env!("CFG_WIFI_PASSWORD2").into(),
        }
    }

    pub fn get(&self, key: &str) -> String {
        match key {
            "DEVICE_ID" => self.device_id.clone(),
            "SERVER" => self.server.clone(),
            "KEY_TEMP" => self.key_temp.clone(),
            "KEY_PRESSURE" => self.key_pressure.clone(),
            "KEY_HUMIDITY" => self.key_humidity.clone(),
            "INTERVAL_SECS" => self.interval_secs.to_string(),
            "WIFI_SSID" => self.wifi_ssid.clone(),
            "WIFI_PASSWORD" => self.wifi_password.clone(),
            "WIFI_SSID2" => self.wifi_ssid2.clone(),
            "WIFI_PASSWORD2" => self.wifi_password2.clone(),
            _ => String::new(),
        }
    }

    /// Imposta un campo controllandone il valore; errore in italiano per la pagina.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
        let value = value.trim();
        if value.contains(['\n', '\r']) {
            return Err(alloc::format!("{key}: a capo non ammesso"));
        }
        let column = |v: &str| -> Result<String, String> {
            if v.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                Ok(v.into())
            } else {
                Err(alloc::format!("{key}: solo lettere, cifre, _ e -"))
            }
        };
        match key {
            "DEVICE_ID" => {
                if value.is_empty() || !value.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
                    return Err("Zona: obbligatoria, solo lettere, cifre, _ e -".into());
                }
                self.device_id = value.into();
            }
            "SERVER" => {
                parse_server(value).ok_or("Server: atteso IP:porta, es. 192.168.1.187:9099")?;
                self.server = value.into();
            }
            "KEY_TEMP" => {
                if value.is_empty() {
                    return Err("Colonna temperatura: obbligatoria".into());
                }
                self.key_temp = column(value)?;
            }
            "KEY_PRESSURE" => self.key_pressure = column(value)?,
            "KEY_HUMIDITY" => self.key_humidity = column(value)?,
            "INTERVAL_SECS" => {
                self.interval_secs = value
                    .parse()
                    .ok()
                    .filter(|v| (5..=3600).contains(v))
                    .ok_or("Intervallo: da 5 a 3600 secondi")?;
            }
            "WIFI_SSID" | "WIFI_SSID2" => {
                if value.len() > 32 {
                    return Err("Rete Wi-Fi: al massimo 32 caratteri".into());
                }
                if key == "WIFI_SSID" {
                    if value.is_empty() {
                        return Err("Rete Wi-Fi: obbligatoria".into());
                    }
                    self.wifi_ssid = value.into();
                } else {
                    self.wifi_ssid2 = value.into();
                }
            }
            "WIFI_PASSWORD" | "WIFI_PASSWORD2" => {
                if !value.is_empty() && !(8..=63).contains(&value.len()) {
                    return Err("Password Wi-Fi: da 8 a 63 caratteri (vuota = rete aperta)".into());
                }
                if key == "WIFI_PASSWORD" {
                    self.wifi_password = value.into();
                } else {
                    self.wifi_password2 = value.into();
                }
            }
            _ => return Err(alloc::format!("campo sconosciuto {key}")),
        }
        Ok(())
    }

    pub fn server_addr(&self) -> Option<(core::net::Ipv4Addr, u16)> {
        parse_server(&self.server)
    }

    /// Reti da provare in ordine: quelle configurate, poi quelle di device.env.
    pub fn networks(&self) -> Vec<(String, String)> {
        let d = Config::defaults();
        let mut list: Vec<(String, String)> = Vec::new();
        for (s, p) in [
            (&self.wifi_ssid, &self.wifi_password),
            (&self.wifi_ssid2, &self.wifi_password2),
            (&d.wifi_ssid, &d.wifi_password),
            (&d.wifi_ssid2, &d.wifi_password2),
        ] {
            if !s.is_empty() && !list.iter().any(|(ls, lp)| ls == s && lp == p) {
                list.push((s.clone(), p.clone()));
            }
        }
        list
    }

    fn serialize(&self) -> String {
        let mut text = String::new();
        for (key, _, _) in FIELDS {
            text.push_str(key);
            text.push('=');
            text.push_str(&self.get(key));
            text.push('\n');
        }
        text
    }

    fn parse(text: &str) -> Self {
        let mut cfg = Config::defaults();
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                // un valore non più valido resta quello di default
                let _ = cfg.set(k, v);
            }
        }
        cfg
    }
}

fn parse_server(s: &str) -> Option<(core::net::Ipv4Addr, u16)> {
    let (ip, port) = s.split_once(':')?;
    Some((ip.parse().ok()?, port.parse().ok().filter(|p| *p > 0)?))
}

fn checksum(text: &[u8]) -> [u8; 8] {
    let digest = Sha256::digest(text);
    let mut out = [0u8; 8];
    out.copy_from_slice(&digest[..8]);
    out
}

fn with_nvs<R>(
    flash: &mut FlashStorage<'_>,
    f: impl FnOnce(&mut partitions::FlashRegion<'_, '_>) -> Result<R, partitions::Error>,
) -> Result<R, partitions::Error> {
    let mut pt_buf = [0u8; partitions::PARTITION_TABLE_MAX_LEN];
    let pt = partitions::read_partition_table(flash, &mut pt_buf)?;
    let entry = pt
        .find_partition(PartitionType::Data(DataPartitionSubType::Nvs))?
        .ok_or(partitions::Error::Invalid)?;
    f(&mut entry.as_flash_region(flash))
}

/// Configurazione salvata, oppure i default; il bool dice se era salvata.
pub fn load(flash: &mut FlashStorage<'_>) -> (Config, bool) {
    let stored = with_nvs(flash, |region| {
        let mut head = [0u8; 6];
        region.read(0, &mut head)?;
        if &head[..4] != MAGIC {
            return Ok(None);
        }
        let len = u16::from_le_bytes([head[4], head[5]]) as usize;
        if len > MAX_LEN {
            return Ok(None);
        }
        let mut data = alloc::vec![0u8; len + 8];
        region.read(6, &mut data)?;
        let (text, sum) = data.split_at(len);
        if checksum(text) != sum {
            return Ok(None);
        }
        Ok(core::str::from_utf8(text).ok().map(Config::parse))
    });
    match stored {
        Ok(Some(cfg)) => (cfg, true),
        Ok(None) => (Config::defaults(), false),
        Err(e) => {
            log::warn!("configurazione: partizione nvs non leggibile ({e:?}), uso i default");
            (Config::defaults(), false)
        }
    }
}

pub fn save(flash: &mut FlashStorage<'_>, cfg: &Config) -> Result<(), partitions::Error> {
    let text = cfg.serialize();
    let mut block = Vec::with_capacity(text.len() + 14);
    block.extend_from_slice(MAGIC);
    block.extend_from_slice(&(text.len() as u16).to_le_bytes());
    block.extend_from_slice(text.as_bytes());
    block.extend_from_slice(&checksum(text.as_bytes()));
    with_nvs(flash, |region| region.write(0, &block))
}

/// Torna ai default di device.env cancellando il blocco salvato.
pub fn reset(flash: &mut FlashStorage<'_>) -> Result<(), partitions::Error> {
    with_nvs(flash, |region| region.write(0, &[0xFF; 6]))
}
