//! Job periodico: ogni minuto legge la temperatura esterna da OpenWeatherMap e la salva
//! nel file giornaliero della città (colonna `1`), come `sensor()` nel Python.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::{MissedTickBehavior, interval_at};

use crate::AppState;
use crate::config::Weather;

const BASE_URL: &str = "https://api.openweathermap.org/data/2.5/weather";

pub async fn run(state: Arc<AppState>, weather: Weather) {
    let client = match reqwest::Client::builder().timeout(Duration::from_secs(20)).build() {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("impossibile creare il client HTTP: {e}");
            return;
        }
    };
    let period = Duration::from_secs(60);
    let mut tick = interval_at(tokio::time::Instant::now() + period, period);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        match fetch_temperature(&client, &weather).await {
            Ok(celsius) => {
                let mut values = Map::new();
                values.insert("1".into(), json!(celsius));
                if let Err(e) = state.write_day_row(&weather.city, &values).await {
                    tracing::error!("scrittura temperatura {}: {e}", weather.city);
                }
            }
            Err(e) => tracing::warn!("Error in the HTTP request: {e}"),
        }
    }
}

async fn fetch_temperature(client: &reqwest::Client, w: &Weather) -> Result<f64, String> {
    let resp = client
        .get(BASE_URL)
        .query(&[("q", w.city.as_str()), ("appid", w.api_key.as_str())])
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    if !resp.status().is_success() {
        return Err(format!("status {}", resp.status()));
    }
    let data: Value = resp.json().await.map_err(|e| e.without_url().to_string())?;
    let kelvin = data["main"]["temp"].as_f64().ok_or("campo main.temp mancante")?;
    Ok(kelvin - 273.15)
}
