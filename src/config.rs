use std::path::PathBuf;

/// Zona da disegnare nel grafico: file `<luogo><AAAA><GGG>.csv`, colonna da plottare
/// (temperatura) e, per i sensori, quella della pressione (mostrata accanto al grafico).
#[derive(Clone, Debug)]
pub struct Zona {
    pub luogo: String,
    pub colonna: String,
    pub pressione: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Weather {
    pub api_key: String,
    pub city: String,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    /// Cartella dei CSV giornalieri (default `/home/pi/data`).
    pub data_dir: PathBuf,
    /// Cartella dove `/data`, `/data2`, `/data4` scrivono i loro CSV
    /// (nel Python era la cartella corrente del processo).
    pub work_dir: PathBuf,
    pub zone: Vec<Zona>,
    pub weather: Option<Weather>,
    /// Un dispositivo è "connesso" se ha mandato dati negli ultimi N minuti
    /// (`ONLINE_MINUTES`, default 5).
    pub online_minutes: i64,
    /// Avviso su Telegram se un sensore non manda dati da N minuti (`ALERT_MINUTES`,
    /// default 30; 0 = mai). Vedi src/alerts.rs.
    pub alert_minutes: i64,
}

impl Config {
    /// Legge la configurazione dalle variabili d'ambiente, con gli stessi default del Python:
    /// - `PORT` (9099)
    /// - `DATA_DIR` (`/home/pi/data`)
    /// - `WORK_DIR` (cartella corrente)
    /// - `ONLINE_MINUTES` (5): oltre, il LED del dispositivo nella pagina diventa rosso
    /// - `ALERT_MINUTES` (30): oltre, avviso su Telegram (0 = mai)
    /// - `APIKEY_FILE` (`/home/pi/Cronotermo/openweathermap_apikey.txt`):
    ///   prima riga = API key OpenWeatherMap, seconda riga = città.
    pub fn from_env() -> Self {
        let port = std::env::var("PORT")
            .ok()
            .and_then(|p| p.parse().ok())
            .unwrap_or(9099);
        let data_dir = std::env::var_os("DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home/pi/data"));
        let work_dir = std::env::var_os("WORK_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let apikey_file = std::env::var_os("APIKEY_FILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/home/pi/Cronotermo/openweathermap_apikey.txt"));

        let mut zone: Vec<Zona> = [("Salone", "18363", "24975"), ("Palestra", "2", "3"), ("Cantina", "11618", "27651")]
            .into_iter()
            .map(|(l, c, p)| Zona { luogo: l.into(), colonna: c.into(), pressione: Some(p.into()) })
            .collect();

        let weather = match std::fs::read_to_string(&apikey_file) {
            Ok(content) => {
                let mut lines = content.lines().map(str::trim);
                let api_key = lines.next().unwrap_or_default().to_string();
                let city = lines.next().unwrap_or_default().to_string();
                if api_key.is_empty() || city.is_empty() {
                    tracing::warn!("{}: API key o città mancanti, meteo disabilitato", apikey_file.display());
                    None
                } else {
                    zone.push(Zona { luogo: city.clone(), colonna: "1".into(), pressione: None });
                    Some(Weather { api_key, city })
                }
            }
            Err(e) => {
                tracing::warn!("{}: {e}, meteo disabilitato", apikey_file.display());
                None
            }
        };

        let online_minutes = std::env::var("ONLINE_MINUTES")
            .ok()
            .and_then(|m| m.parse().ok())
            .filter(|m| *m > 0)
            .unwrap_or(5);

        let alert_minutes = std::env::var("ALERT_MINUTES")
            .ok()
            .and_then(|m| m.parse().ok())
            .filter(|m| *m >= 0)
            .unwrap_or(30);

        Config { port, data_dir, work_dir, zone, weather, online_minutes, alert_minutes }
    }

    /// La zona della temperatura esterna (OpenWeatherMap), se il meteo è configurato.
    pub fn outdoor(&self) -> Option<Zona> {
        let city = self.weather.as_ref()?.city.as_str();
        self.zone.iter().find(|z| z.luogo == city).cloned()
    }

    /// Le zone con un dispositivo (tutte tranne il meteo).
    pub fn devices(&self) -> Vec<Zona> {
        let city = self.weather.as_ref().map(|w| w.city.as_str());
        self.zone.iter().filter(|z| Some(z.luogo.as_str()) != city).cloned().collect()
    }
}
