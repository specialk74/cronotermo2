#!/usr/bin/env bash
# Gira SUL Raspberry Pi, da cron: aggiorna via rete (OTA) il firmware dei sensori ESP32 /
# ESP32-C3 con quello dell'ultima release installata da install-release.sh
# (~/cronotermo-rs/firmware/: VERSION, cronotermo-sensore-<chip>.bin, SHA256SUMS).
#
# Per ogni sensore di SENSORS (update.env), uno alla volta:
#   1. GET /version: "cronotermo-sensore <versione> <zona> <slot> <chip> <intervallo>";
#      se la versione è già quella della release, o il sensore è spento, non fa niente;
#   2. POST /ota con l'immagine del suo chip (il sensore la controlla prima di attivarla);
#   3. aspetta che torni in rete con la versione nuova;
#   4. se prima mandava dati al Pi, aspetta che ne arrivino di nuovi (file della zona in
#      DATA_DIR); se non arrivano, POST /rollback: torna al firmware di prima.
# Al primo problema si ferma (gli altri sensori restano com'erano) e avvisa su Telegram;
# quella versione non viene ritentata su quel sensore finché non esce la prossima.
#
# Uso: ~/cronotermo-rs/update-sensors.sh [--auto]   (--auto: da cron, tace se non c'è niente)
#
# Configurazione in update.env:
#   SENSORS="192.168.1.85 192.168.1.90"   indirizzi dei sensori (vuoto: nessun aggiornamento)
#   SENSOR_OTA_TOKEN=...                  OTA_TOKEN del device.env con cui sono stati flashati
#   DATA_DIR=/home/pi/data                dove il server salva i CSV delle zone

set -euo pipefail

DIR=$(cd "$(dirname "$0")" && pwd) # ~/cronotermo-rs
AUTO=0
[[ ${1:-} == --auto ]] && AUTO=1

# shellcheck source=/dev/null
source "$DIR/update.env"
SENSORS=${SENSORS:-}
DATA_DIR=${DATA_DIR:-/home/pi/data}
FIRMWARE_DIR=${FIRMWARE_DIR:-$DIR/firmware}
NOTIFY_SUCCESS=${NOTIFY_SUCCESS:-0}
STATE_DIR=$DIR/.sensori
[[ -n $SENSORS ]] || exit 0

log() { echo "$(date '+%Y-%m-%d %H:%M:%S') sensori: $*"; }
say() { [[ $AUTO == 1 ]] || log "$@"; } # solo a mano: da cron "niente da fare" non si scrive

telegram() {
    [[ -n ${TELEGRAM_CONFIG:-} && -f $TELEGRAM_CONFIG ]] || return 0
    local token chat
    token=$(sed -n 's/^ *TELEGRAM_TOKEN *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    chat=$(sed -n 's/^ *TELEGRAM_CHAT_ID *[=:] *//p' "$TELEGRAM_CONFIG" | head -1 | tr -d '\r ')
    [[ -n $token && -n $chat ]] || return 0
    curl -s -m 20 -o /dev/null "https://api.telegram.org/bot$token/sendMessage" \
        --data-urlencode "chat_id=$chat" --data-urlencode "text=$1" || true
}

exec 8>"$DIR/.update-sensors.lock"
flock -n 8 || { [[ $AUTO == 1 ]] && exit 0; echo "Un altro aggiornamento dei sensori è in corso" >&2; exit 1; }

[[ -f $FIRMWARE_DIR/VERSION ]] || { say "nessun firmware in $FIRMWARE_DIR (arriva con la prossima release)"; exit 0; }
FW=$(tr -d ' \n' < "$FIRMWARE_DIR/VERSION")
: "${SENSOR_OTA_TOKEN:?manca SENSOR_OTA_TOKEN in update.env}"
mkdir -p "$STATE_DIR"

# "cronotermo-sensore 0.1.7 Cantina Ota0 esp32 60" → variabili; falso se non risponde
read_version() { # $1 ip
    local line
    line=$(curl -fsS -m 10 "http://$1/version" 2>/dev/null) || return 1
    read -r name ver zone slot chip interval <<<"$line"
    [[ $name == cronotermo-sensore && -n $ver ]]
}

wait_version() { # $1 ip, $2 versione attesa, $3 secondi
    local start=$SECONDS
    while (( SECONDS - start < $3 )); do
        sleep 5
        read_version "$1" && [[ $ver == "$2" ]] && return 0
    done
    return 1
}

# il file più recente della zona è più nuovo di $2 (un file di riferimento)?
data_after() { # $1 zona, $2 riferimento
    [[ -n $(find "$DATA_DIR" -maxdepth 1 -name "$1[0-9]*.csv" -newer "$2" -print -quit 2>/dev/null) ]]
}

for ip in $SENSORS; do
    if ! read_version "$ip"; then
        say "$ip non risponde: salto"
        continue
    fi
    [[ $ver == "$FW" ]] && { say "$ip ($zone) ha già $FW"; continue; }
    if [[ -z ${chip:-} ]]; then
        log "$ip ($zone, $ver): firmware troppo vecchio (non dice il chip), aggiornalo una volta con tools/ota.sh"
        continue
    fi
    failed=$STATE_DIR/$ip.fallita
    [[ -f $failed && $(cat "$failed") == "$FW" ]] && continue

    image=$FIRMWARE_DIR/cronotermo-sensore-$chip.bin
    [[ -f $image ]] || { log "$ip ($zone): nessuna immagine per $chip nella release $FW"; continue; }
    (cd "$FIRMWARE_DIR" && sha256sum -c --quiet --ignore-missing SHA256SUMS) \
        || { log "checksum del firmware sbagliato: non aggiorno nessun sensore"; exit 1; }

    old=$ver
    interval=${interval:-60}
    # mandava dati di recente? (allora dopo l'aggiornamento devono continuare ad arrivare)
    recent=$STATE_DIR/riferimento
    touch -d "$(( 2 * interval + 120 )) seconds ago" "$recent"
    was_sending=0
    data_after "$zone" "$recent" && was_sending=1

    log "$ip ($zone, $chip): $old → $FW"
    code=$(curl -sS -m 300 -o "$STATE_DIR/risposta" -w '%{http_code}' --data-binary @"$image" \
        -H 'Content-Type: application/octet-stream' "http://$ip/ota?token=$SENSOR_OTA_TOKEN" 2>&1) || true
    reply="HTTP $code $(tr -d '\n' < "$STATE_DIR/risposta" 2>/dev/null)"
    if [[ $code != 200 ]]; then
        log "  invio non riuscito: $reply"
        echo "$FW" > "$failed"
        telegram "⚠️ Cronotermo: il sensore $zone ($ip) non ha accettato il firmware $FW: $reply. È rimasto alla $old."
        exit 1
    fi
    log "  $reply"

    if ! wait_version "$ip" "$FW" 180; then
        echo "$FW" > "$failed"
        if read_version "$ip"; then
            log "  dopo il riavvio è alla $ver invece della $FW"
            telegram "⚠️ Cronotermo: il sensore $zone ($ip) dopo l'aggiornamento è alla $ver invece della $FW"
        else
            log "  non torna in rete dopo l'aggiornamento"
            telegram "🚨 Cronotermo: il sensore $zone ($ip) non torna in rete dopo l'aggiornamento al firmware $FW: serve ricollegarlo via USB (cargo +esp esp32 / cargo c3)"
        fi
        exit 1
    fi

    if [[ $was_sending == 1 ]]; then
        touch "$recent" # da qui: dati mandati dal firmware nuovo
        start=$SECONDS
        until data_after "$zone" "$recent"; do
            if (( SECONDS - start > 2 * interval + 120 )); then
                log "  nessun dato da $zone dopo l'aggiornamento: torno alla $old"
                echo "$FW" > "$failed"
                curl -fsS -m 30 -X POST "http://$ip/rollback?token=$SENSOR_OTA_TOKEN" || true
                if wait_version "$ip" "$old" 180; then
                    telegram "⚠️ Cronotermo: con il firmware $FW il sensore $zone ($ip) non mandava dati: è tornato alla $old"
                else
                    telegram "🚨 Cronotermo: con il firmware $FW il sensore $zone ($ip) non manda dati e il ritorno alla $old non è riuscito: serve un intervento"
                fi
                exit 1
            fi
            sleep 10
        done
        log "  dati di nuovo in arrivo da $zone"
    fi
    rm -f "$failed"
    log "  $ip ($zone) aggiornato a $FW"
    [[ $NOTIFY_SUCCESS == 1 ]] && telegram "✅ Cronotermo: sensore $zone aggiornato al firmware $FW"
done
exit 0
