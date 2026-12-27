#!/bin/bash
# Déploie le dernier commit de main. L'image est construite sur le serveur (x86_64) :
# aucune compilation croisée n'est nécessaire depuis un Mac ARM.
set -euo pipefail

# « server » est l'alias défini dans ~/.ssh/config
SERVER="${SERVER:-server}"
DEST="${DEST:-/home/lucas/app/dashboard-server}"

cd "$(dirname "$0")"

if [ -n "$(git status --porcelain)" ]; then
    echo "Des modifications ne sont pas commitées : elles ne seraient pas déployées." >&2
    exit 1
fi

git fetch --quiet origin main
if [ "$(git rev-parse HEAD)" != "$(git rev-parse origin/main)" ]; then
    echo "Ta version locale diffère de origin/main : fais un git push (ou git pull) d'abord." >&2
    exit 1
fi

echo "--- Mise à jour et construction sur $SERVER ---"
# L'ancien conteneur tourne pendant la construction, et reste en place si elle échoue.
ssh -T "$SERVER" "cd '$DEST' && git pull --ff-only && docker compose build && docker compose up -d && docker compose ps"

echo "--- Déployé ---"
