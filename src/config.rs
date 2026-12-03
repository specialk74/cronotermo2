use std::path::PathBuf;

/// Zona da disegnare nel grafico: file `<luogo><AAAA><GGG>.csv`, colonna da plottare.
#[derive(Clone, Debug)]
pub struct Zona {
    pub luogo: String,
    pub colonna: String,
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
}

impl Config {
    /// Legge la configurazione dalle variabili d'ambiente, con gli stessi default del Python:
    /// - `PORT` (9099)
    /// - `DATA_DIR` (`/home/pi/data`)
    /// - `WORK_DIR` (cartella corrente)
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

        let mut zone: Vec<Zona> = [("Salone", "18363"), ("Palestra", "2"), ("Cantina", "11618")]
            .into_iter()
            .map(|(l, c)| Zona { luogo: l.into(), colonna: c.into() })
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
                    zone.push(Zona { luogo: city.clone(), colonna: "1".into() });
                    Some(Weather { api_key, city })
                }
            }
            Err(e) => {
                tracing::warn!("{}: {e}, meteo disabilitato", apikey_file.display());
                None
            }
        };

        Config { port, data_dir, work_dir, zone, weather }
    }
}
