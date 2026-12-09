#!/bin/sh
# Starts dm-master with the settings in dm.env next to this script.
# Data goes to ./data, logs to ./logs (one file per UTC day, 14 kept).
set -eu
cd "$(dirname "$0")"
set -a
. ./dm.env
set +a
# The log pruning reads ./logs at start; without it the first start prints a harmless error.
mkdir -p logs
exec ./dm-master \
  --http-listen "0.0.0.0:${DM_MASTER_PORT}" \
  --data-dir ./data \
  --public-host "${DM_PUBLIC_HOST}" \
  --tunnel-port "${DM_TUNNEL_PORT}"
