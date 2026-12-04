#!/usr/bin/env bash
# Aggiorna un sensore via rete (OTA): compila, crea l'immagine dell'app e la manda a
# POST http://<ip>/ota?token=<OTA_TOKEN di device.env>. Il sensore la controlla, la
# attiva e si riavvia; con GET /version si vede lo slot (OtaN) e la versione nuova.
#
# Uso: tools/ota.sh <esp32|c3> <ip-del-sensore> [immagine.bin già pronta]
#   DEVICE_ENV=altro.env tools/ota.sh c3 192.168.1.90   (un altro sensore)
# Il primo firmware con OTA va flashato via USB (cargo +esp esp32 / cargo c3), che scrive
# anche partitions.csv con i due slot.

set -euo pipefail
cd "$(dirname "$0")/.."
chip=${1:?uso: tools/ota.sh <esp32|c3> <ip> [immagine.bin]}
ip=${2:?manca l\'indirizzo IP del sensore}
image=${3:-}
envfile=${DEVICE_ENV:-device.env}
token=$(sed -n 's/^OTA_TOKEN=//p' "$envfile" | tr -d '"\r ')
[[ -n $token ]] || { echo "OTA_TOKEN vuoto in $envfile" >&2; exit 1; }

if [[ -z $image ]]; then
    case $chip in
        esp32) target=xtensa-esp32-none-elf; espchip=esp32
               # shellcheck source=/dev/null
               source ~/export-esp.sh; cargo +esp build-esp32 ;;
        c3)    target=riscv32imc-unknown-none-elf; espchip=esp32c3; cargo build-c3 ;;
        *)     echo "chip sconosciuto: $chip (esp32 o c3)" >&2; exit 1 ;;
    esac
    image=target/$target/release/cronotermo-sensore.bin
    espflash save-image --chip "$espchip" "target/$target/release/cronotermo-sensore" "$image"
fi

echo "prima:  $(curl -fsS -m 10 "http://$ip/version")"
echo "invio $(wc -c < "$image" | tr -d ' ') byte a $ip..."
curl -fsS -m 300 --data-binary @"$image" -H 'Content-Type: application/octet-stream' "http://$ip/ota?token=$token"
for _ in $(seq 1 30); do
    sleep 2
    if v=$(curl -fsS -m 5 "http://$ip/version" 2>/dev/null); then echo "dopo:   $v"; exit 0; fi
done
echo "il sensore non risponde dopo il riavvio: controlla il monitor seriale" >&2
exit 1
