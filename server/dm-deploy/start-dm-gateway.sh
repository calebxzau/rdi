#!/bin/sh
# Starts dm-gateway with the settings in dm.env next to this script. Start dm-master first.
# Logs go to ./logs (one file per UTC day, 14 kept).
set -eu
cd "$(dirname "$0")"
set -a
. ./dm.env
set +a
# The log pruning reads ./logs at start; without it the first start prints a harmless error.
mkdir -p logs
exec ./dm-gateway \
  --master "http://127.0.0.1:${DM_MASTER_PORT}" \
  --tunnel-listen "0.0.0.0:${DM_TUNNEL_PORT}" \
  --game-bind 0.0.0.0 \
  --game-ports "${DM_GAME_PORTS}"
