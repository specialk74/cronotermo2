# Cronotermo

Riscrittura in Rust di `app2.py` (Flask) che gira sul Raspberry Pi: riceve le misure
dei sensori, salva la temperatura esterna da OpenWeatherMap ogni minuto e mostra il
grafico del giorno su `/plot`.

| Endpoint | |
|---|---|
| `POST /predict` | `{"value": f}` → `{"prediction": f}` (inversa della retta di riscaldamento) |
| `POST /data` | `{"token": t, "value": [v]}` → accoda `<WORK_DIR>/<t>.csv` |
| `POST /data2` | lista di `{"token", "value"}` → accoda `<WORK_DIR>/data.csv` |
| `POST /data3` | `{"id": zona, "<colonna>": v, ...}` → `<DATA_DIR>/<zona><AAAA><GGG>.csv` |
| `POST /data4` | `{"id": zona, ...}` → accoda `<WORK_DIR>/<zona>.csv` |
| `GET /plot[?days=N][&watt]` | pagina con il grafico (SVG) del giorno, N giorni fa |
| `GET /version` | versione del programma |

Configurazione con variabili d'ambiente: `PORT` (9099), `DATA_DIR` (`/home/pi/data`),
`WORK_DIR` (cartella corrente), `APIKEY_FILE`
(`/home/pi/Cronotermo/openweathermap_apikey.txt`: prima riga API key, seconda la città).
Log: `RUST_LOG=cronotermo=debug`.

## Sviluppo

```sh
cargo test
cargo clippy --all-targets -- -D warnings
PORT=19099 DATA_DIR=/tmp/data cargo run
```

## Pipeline e release

`.github/workflows/ci.yml`, a ogni push: clippy, test, build per il Pi
(`armv7-unknown-linux-musleabihf`, binario statico, con `cargo zigbuild`).
Ogni push su `main` è una versione (`tools/version.sh`: MAJOR.MINOR da Cargo.toml, PATCH +
numero di commit) pubblicata come GitHub Release `vX.Y.Z` con
`cronotermo-X.Y.Z-armv7-unknown-linux-musleabihf.tar.gz` (binario, unit systemd,
`install-release.sh`) e il suo `.sha256`. Si tengono le ultime 5 release.

Dependabot apre ogni lunedì le pull request di aggiornamento; minori e patch vengono unite
da sole se la CI passa, e diventano una release.

## Aggiornamento automatico sul Pi

In `~/cronotermo-rs` sul Pi:

- `install-release.sh --auto`, da cron ogni 5 minuti, chiede a GitHub l'ultima release. Se è
  più nuova di quella in funzione (`/version`), la scarica e controlla checksum e versione
  del binario. Poi salva in `backup/` il binario e l'unit attuali, installa quelli nuovi
  (`/etc/systemd/system/cronotermo.service`) e riavvia il servizio. Infine verifica servizio
  attivo, `/plot`, `/version` e `/predict`.
- Se la verifica fallisce rimette il binario e l'unit di prima. Al primo passaggio è il vecchio
  `app2.py`, la cui unit è in `/lib/systemd/system`. Poi si segna la versione in
  `.release-fallita` per non ritentarla ogni 5 minuti e avvisa su Telegram, se configurato.
- `install-release.sh --release 0.1.3` installa quella versione, anche più vecchia, per tornare
  indietro a mano.
- Log: `~/cronotermo-rs/auto-update.log`.

Installazione (una volta):

```sh
mkdir -p ~/cronotermo-rs && cd ~/cronotermo-rs
curl -fsSLO https://raw.githubusercontent.com/specialk74/cronotermo-rs/main/tools/install-release.sh
chmod +x install-release.sh
curl -fsSL -o update.env https://raw.githubusercontent.com/specialk74/cronotermo-rs/main/tools/update.env.example
( crontab -l; echo '*/5 * * * * $HOME/cronotermo-rs/install-release.sh --auto >> $HOME/cronotermo-rs/auto-update.log 2>&1' ) | crontab -
```

Il servizio gira come root, come prima, perché i CSV in `/home/pi/data` sono di root.
Lo script usa `sudo -n systemctl` (l'utente `pi` ha sudo senza password).
