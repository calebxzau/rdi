#!/usr/bin/env bash
set -euo pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
source_dir=${1:-"$root/../../rdi-release/dm"}
key=${RDI_DEPLOY_KEY:-"$HOME/.ssh/rdi-deploy"}
host=${RDI_DEPLOY_HOST:-rdi-deploy@rdi6}
names=(dm-master dm-gateway start-dm-master.sh start-dm-gateway.sh)
hashes=()
for name in "${names[@]}"; do
    digest=$(sha1sum < "$source_dir/$name")
    hashes+=("${digest%% *}")
done
remote=(ssh -T -o BatchMode=yes -o IdentitiesOnly=yes -i "$key" "$host")
for i in "${!names[@]}"; do
    "${remote[@]}" dm-stage "${names[i]}" "${hashes[i]}" < "$source_dir/${names[i]}"
done
"${remote[@]}" dm-release "${hashes[@]}"
