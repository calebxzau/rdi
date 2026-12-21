#!/usr/bin/env bash
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
[[ $EUID -eq 0 && $(uname -sm) == 'Linux x86_64' ]]
cd "$(dirname "$0")"
master=/opt/rdi/master
libs=$master/client-libs
for tool in runuser setfacl flock sha256sum python3; do command -v "$tool" >/dev/null; done
id rdi-deploy >/dev/null
test -f /usr/local/bin/rdi-deploy
test "$(realpath "$master")" = "$master"
jar="$master/ihq.jar"
[[ -f "$jar" && ! -L "$jar" && $(stat -c %h "$jar") == 1 ]] || {
    echo "Expected a regular Master JAR with one link: $jar" >&2
    exit 1
}
test ! -L "$libs/mc-core"
mkdir -p "$libs/mc-core"
for dir in "$libs/launcher" "$libs/updaters" "$libs/mc-core"; do
    test -d "$dir"
    test "$(realpath "$dir")" = "$dir"
    test -z "$(find -P "$dir" -type l -print -quit)"
done
bash -n rdi-deploy
/usr/bin/python3 -I -c 'import sys; assert sys.version_info >= (3, 9)
for name in ("master-release","launcher-release"): compile(open(name,"rb").read(), name, "exec")'
for dir in /opt /opt/rdi "$master" "$libs"; do
    runuser -u rdi-deploy -- test -x "$dir" || setfacl -m u:rdi-deploy:--x "$dir"
done
setfacl -m u:rdi-deploy:rw- "$jar"
runuser -u rdi-deploy -- test -w "$jar"
install -d -o root -g root -m 755 /usr/local/libexec
# Replace executables atomically so concurrent readers never see partial scripts.
put() {
    local src=$1 dest=$2 mode=$3 temp
    temp=$(mktemp "$(dirname "$dest")/.rdi-install.XXXXXXXX")
    install -o root -g root -m "$mode" "$src" "$temp"
    mv -Tf "$temp" "$dest"
}
put rdi-release /usr/local/libexec/rdi-release 755
put master-release /usr/local/libexec/rdi-master-release 755
put launcher-release /usr/local/libexec/rdi-launcher-release 755
for dir in "$libs/launcher" "$libs/updaters" "$libs/mc-core"; do
    find -P "$dir" -type d -exec setfacl -m u:rdi-deploy:rwx -- {} +
    find -P "$dir" -type f -exec setfacl -m u:rdi-deploy:r-- -- {} +
done
if [[ -f "$libs/launcher/.rdi-release.lock" ]]; then
    setfacl -m u:rdi-deploy:rw- "$libs/launcher/.rdi-release.lock"
fi
runuser -u rdi-deploy -- /usr/local/libexec/rdi-release cleanup --server "$libs/launcher" --dry-run
runuser -u rdi-deploy -- /usr/local/libexec/rdi-master-release master-status
runuser -u rdi-deploy -- /usr/local/libexec/rdi-launcher-release launcher-status
put rdi-deploy /usr/local/bin/rdi-deploy 755
echo "OK rdi-deploy installed, Master JAR: $jar"
