#!/bin/bash
# Runs rdi-deploy against a throwaway root, the way sshd calls it (SSH_ORIGINAL_COMMAND).
#   bash server/deploy/rdi-deploy-test.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
script="$here/rdi-deploy"
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
export RDI_DEPLOY_ROOT="$root"
unset SSH_CONNECTION SSH_CLIENT RDI_DEPLOY_MAX_BYTES
master="$root/opt/rdi/master"
state="$root/var/lib/rdi-deploy"
versions=(1.7.10-forge 1.20.1-forge 1.20.1-fabric 1.21.1-neoforge)
mkdir -p "$master/client-libs" "$state"
for v in "${versions[@]}"; do mkdir -p "$master/game-libs/$v/mods"; done

passed=0
failed=0
ok() { passed=$((passed + 1)); echo "ok   $1"; }
bad() { failed=$((failed + 1)); echo "FAIL $1"; }

# t <description> <0|1: expected exit> <output regex> <stdin file> <command words...>
t() {
    local desc=$1 want=$2 pattern=$3 input=$4 out code
    shift 4
    out=$(SSH_ORIGINAL_COMMAND="$*" bash "$script" < "$input" 2>&1)
    code=$?
    if { [ "$want" = 0 ] && [ "$code" -eq 0 ]; } || { [ "$want" != 0 ] && [ "$code" -ne 0 ]; }; then
        if [[ "$out" =~ $pattern ]]; then ok "$desc"; return; fi
    fi
    bad "$desc (exit $code): $out"
}

# check <description> <shell test...>
check() {
    local desc=$1
    shift
    if "$@"; then ok "$desc"; else bad "$desc"; fi
}

jar() { local f="$root/in-$1.jar"; printf 'PK\003\004%s' "$1" > "$f"; echo "$f"; }
sha() { sha1sum < "$1" | cut -c1-40; }
same() { cmp -s "$1" "$2"; }
count() { local n; n=$(find "$1" -maxdepth 1 -type f -name '*.jar' 2>/dev/null | wc -l); [ "$n" -eq "$2" ]; }
no_parts() { [ -z "$(find "$root/opt" -name '*.part')" ]; }

live="$master/client-libs/rdi-5-mc-client-1.21.1-neoforge.jar"
kept="$state/archive/core/1.21.1-neoforge"
a=$(jar a); b=$(jar b); c=$(jar c)
sa=$(sha "$a"); sb=$(sha "$b"); sc=$(sha "$c")

t "list with nothing deployed" 0 "core +1\.21\.1-neoforge +missing" /dev/null list
t "first deploy" 0 "^OK core 1\.21\.1-neoforge new -> ${sa:0:8} \(" "$a" core 1.21.1-neoforge "$sa"
check "live jar is the upload" same "$a" "$live"
check "live jar is 644" [ "$(stat -c %a "$live")" = 644 ]
t "same jar again" 0 "^UNCHANGED core 1\.21\.1-neoforge ${sa:0:8}$" "$a" core 1.21.1-neoforge "$sa"
check "nothing kept for an unchanged deploy" count "$kept" 0
t "second deploy" 0 "^OK core 1\.21\.1-neoforge ${sa:0:8} -> ${sb:0:8} " "$b" core 1.21.1-neoforge "$sb"
check "live jar is the second upload" same "$b" "$live"
check "first jar kept" [ -f "$(ls "$kept"/*-"$sa".jar)" ]

t "sha1 mismatch refused" 1 "sha1不是" "$c" core 1.21.1-neoforge "$sa"
check "live jar untouched after a mismatch" same "$b" "$live"
t "unknown version refused" 1 "不支持的版本" "$c" core 1.12.2-forge "$sc"
t "path in version refused" 1 "不支持的版本" "$c" core ../../../etc "$sc"
t "shell text in version refused" 1 "不支持的版本" "$c" "core 1.21.1-neoforge;id" "$sc"
t "bad sha1 refused" 1 "sha1格式不对" "$c" core 1.21.1-neoforge ZZZ
t "not a jar refused" 1 "不是jar" <(printf 'hello') core 1.21.1-neoforge "$(printf 'hello' | sha1sum | cut -c1-40)"
t "empty upload refused" 1 "sha1不是" /dev/null core 1.21.1-neoforge "$sc"
RDI_DEPLOY_MAX_BYTES=4 t "oversize refused" 1 "上限" "$c" core 1.21.1-neoforge "$sc"
t "unknown command refused" 2 "用法" /dev/null rm -rf /
t "empty command refused" 2 "用法" /dev/null ""
t "newline in command refused" 2 "用法" /dev/null $'list\nrm'
t "extra words refused" 2 "用法" "$c" core 1.21.1-neoforge "$sc" more
check "no temp files left behind" no_parts
check "live jar still the second upload" same "$b" "$live"

mod="$master/game-libs/1.20.1-forge/mods/rdi-5-mc-server-1.20.1-forge.jar"
t "server mod deploy" 0 "^OK server-mod 1\.20\.1-forge new -> ${sc:0:8} " "$c" server-mod 1.20.1-forge "$sc"
check "server mod in its mods folder" same "$c" "$mod"
t "list shows both" 0 "server-mod +1\.20\.1-forge +[0-9]+  $sc" /dev/null list

t "history lists the kept jar" 0 "-$sa\.jar" /dev/null history core 1.21.1-neoforge
t "rollback" 0 "^OK rollback core 1\.21\.1-neoforge ${sb:0:8} -> ${sa:0:8}$" /dev/null rollback core 1.21.1-neoforge
check "rollback restored the first jar" same "$a" "$live"
t "rollback again undoes it" 0 "^OK rollback core 1\.21\.1-neoforge ${sa:0:8} -> ${sb:0:8}$" /dev/null rollback core 1.21.1-neoforge
check "second jar live again" same "$b" "$live"
t "deploy a third jar" 0 "^OK core" "$c" core 1.21.1-neoforge "$sc"
t "rollback to a chosen version" 0 "-> ${sa:0:8}$" /dev/null rollback core 1.21.1-neoforge "${sa:0:8}"
check "chosen version live" same "$a" "$live"
t "rollback to an unknown prefix refused" 1 "找不到" /dev/null rollback core 1.21.1-neoforge 0000000000
t "short prefix refused" 1 "8到40位" /dev/null rollback core 1.21.1-neoforge abc
t "rollback with nothing kept refused" 1 "没有保留" /dev/null rollback server-mod 1.7.10-forge
check "one kept entry per sha1" count "$kept" 3

for i in $(seq 1 13); do
    j=$(jar "fabric$i")
    SSH_ORIGINAL_COMMAND="core 1.20.1-fabric $(sha "$j")" bash "$script" < "$j" > /dev/null 2>&1 || bad "fabric deploy $i"
done
check "only the newest 10 kept" count "$state/archive/core/1.20.1-fabric" 10
check "the oldest kept is the third deploy" [ -n "$(ls "$state/archive/core/1.20.1-fabric" | sort | head -1 | grep "$(sha "$root/in-fabric3.jar")")" ]

# On rdi6 the jars that were there before belong to another user, and protected_hardlinks
# refuses to link them: keep_live then copies. A failing `ln` stands in for that.
shim="$root/shim"
mkdir -p "$shim"
printf '#!/bin/sh\necho "ln: Operation not permitted" >&2\nexit 1\n' > "$shim/ln"
chmod +x "$shim/ln"
d=$(jar d); e=$(jar e)
t "deploy over a jar that cannot be linked" 0 "^OK server-mod 1\.21\.1-neoforge new" "$d" server-mod 1.21.1-neoforge "$(sha "$d")"
PATH="$shim:$PATH" t "replace it with the copy fallback" 0 "^OK server-mod 1\.21\.1-neoforge $(sha "$d" | cut -c1-8) -> " "$e" server-mod 1.21.1-neoforge "$(sha "$e")"
check "copied jar kept intact" same "$d" "$(ls "$state/archive/server-mod/1.21.1-neoforge"/*-"$(sha "$d")".jar)"
check "copy fallback leaves no temp file" [ -z "$(find "$state/archive/server-mod/1.21.1-neoforge" -name '.*' -type f)" ]

dm="$root/opt/rdi/dm"
dm_names=(dm-master dm-gateway start-dm-master.sh start-dm-gateway.sh)
mkdir -p "$dm/data" "$dm/logs"
printf 'private config' > "$dm/config.toml"
printf 'world' > "$dm/data/save"
printf 'log' > "$dm/logs/service.log"
dm_stage() {
    local version=$1 name digest
    mkdir -p "$root/$version"
    dm_hashes=()
    for name in "${dm_names[@]}"; do
        printf '%s %s\n' "$version" "$name" > "$root/$version/$name"
        digest=$(sha "$root/$version/$name")
        dm_hashes+=("$digest")
        t "stage $version $name" 0 "^OK dm-stage $name $digest$" "$root/$version/$name" dm-stage "$name" "$digest"
    done
}
dm_matches() {
    local name
    for name in "${dm_names[@]}"; do
        same "$root/$1/$name" "$dm/$name" && [ -x "$dm/$name" ] || return 1
    done
}
t "DM status before install" 0 "disk dm-master missing.*dm-previous missing.*process unknown" /dev/null dm-status
t "DM status refuses a path" 2 "用法" /dev/null dm-status config.toml
t "DM rollback refuses a path" 2 "用法" /dev/null dm-rollback ../config.toml
t "DM stage refuses config" 1 "未知DM文件" "$a" dm-stage config.toml "$sa"
t "DM stage refuses traversal" 1 "未知DM文件" "$a" dm-stage ../dm-master "$sa"
t "DM stage refuses bad bytes" 1 "sha1不匹配" "$a" dm-stage dm-master "$sb"
t "DM rollback before install" 1 "没有可回滚" /dev/null dm-rollback
dm_stage v1
first=("${dm_hashes[@]}")
dm_stage v2
second=("${dm_hashes[@]}")
printf '#!/bin/sh\nif [ "$4" = dm-gateway ]; then exit 1; fi\nexec /bin/mv "$@"\n' > "$shim/mv"
chmod +x "$shim/mv"
t "DM release requires four hashes" 2 "用法" /dev/null dm-release "${first[@]:0:3}"
PATH="$shim:$PATH" t "DM first install interrupted" 1 "替换中断" /dev/null dm-release "${first[@]}"
t "DM status flags interrupted first install" 0 "disk dm-master ${first[0]}.*disk dm-gateway missing.*dm-first interrupted" /dev/null dm-status
t "DM interrupted first install rejects a different release" 1 "重试原版本" /dev/null dm-release "${second[@]}"
t "DM interrupted first install rejects rollback" 1 "重试原版本" /dev/null dm-rollback
t "DM first install" 0 "^OK dm-release" /dev/null dm-release "${first[@]}"
check "DM first install includes four executable files" dm_matches v1
check "DM first install clears the retry marker" test ! -e "$state/dm-first"
t "DM first install has no backup" 1 "没有可回滚" /dev/null dm-rollback
bad_stage="$state/dm-stage/${second[3]}/start-dm-gateway.sh"
printf 'corrupt' > "$bad_stage"
t "DM release checks the last staged file" 1 "sha1不匹配" /dev/null dm-release "${second[@]}"
check "bad DM stage leaves all files intact" dm_matches v1
cp "$root/v2/start-dm-gateway.sh" "$bad_stage"
t "DM release rejects a bad digest" 1 "sha1格式" /dev/null dm-release invalid "${second[@]:1}"
t "DM second release" 0 "^OK dm-release" /dev/null dm-release "${second[@]}"
check "DM second release installed all files" dm_matches v2
t "DM status shows disk hashes, verified backup and unknown process" 0 \
    "disk dm-master ${second[0]}.*disk dm-gateway ${second[1]}.*disk start-dm-master.sh ${second[2]}.*disk start-dm-gateway.sh ${second[3]}.*dm-previous verified.*${first[0]}.*process unknown" /dev/null dm-status
t "DM same version preserves backup" 0 "^UNCHANGED dm-release" /dev/null dm-release "${second[@]}"
printf 'corrupt' > "$state/dm-previous/start-dm-gateway.sh"
t "DM status flags corrupt backup" 0 "dm-previous invalid" /dev/null dm-status
t "DM rollback rejects corrupt backup" 1 "备份校验失败" /dev/null dm-rollback
check "corrupt backup leaves DM files intact" dm_matches v2
cp "$root/v1/start-dm-gateway.sh" "$state/dm-previous/start-dm-gateway.sh"
cp "$state/dm-previous/sha1" "$root/manifest"
printf 'invalid  ../../config.toml\n' >> "$state/dm-previous/sha1"
t "DM rollback rejects an altered manifest" 1 "备份校验失败" /dev/null dm-rollback
cp "$root/manifest" "$state/dm-previous/sha1"
t "DM rollback" 0 "^OK dm-rollback" /dev/null dm-rollback
check "DM rollback restores all files" dm_matches v1
t "DM rollback again undoes it" 0 "^OK dm-rollback" /dev/null dm-rollback
check "second DM rollback restores the second release" dm_matches v2

PATH="$shim:$PATH" t "DM interrupted publish" 1 "替换中断" /dev/null dm-release "${first[@]}"
t "DM status flags interrupted publish" 0 "dm-pending verified" /dev/null dm-status
t "DM refuses to overwrite an interrupted backup" 1 "上次发布中断" /dev/null dm-release "${first[@]}"
rm "$shim/mv"
printf '#!/bin/sh\nif [ -d "%s/dm-pending" ]; then exit 1; fi\nexec /bin/rm "$@"\n' "$state" > "$shim/rm"
chmod +x "$shim/rm"
PATH="$shim:$PATH" t "DM rollback detaches pending backup before cleanup" 0 "^OK dm-rollback" /dev/null dm-rollback
check "DM recovery restores a complete version" dm_matches v2
t "DM recovery preserves earlier backup" 0 "dm-previous verified.*dm-pending missing" /dev/null dm-status
mv "$dm/dm-master" "$root/live-master"
ln -s config.toml "$dm/dm-master"
t "DM status flags symlinks" 0 "disk dm-master invalid" /dev/null dm-status
t "DM release rejects symlink targets" 1 "目标不是普通文件" /dev/null dm-release "${first[@]}"
t "DM rollback rejects symlink targets" 1 "目标不是普通文件" /dev/null dm-rollback
mv -Tf "$root/live-master" "$dm/dm-master"
check "DM config untouched" same "$dm/config.toml" <(printf 'private config')
check "DM world untouched" same "$dm/data/save" <(printf 'world')
check "DM logs untouched" same "$dm/logs/service.log" <(printf 'log')
check "DM temporary files removed" [ -z "$(find "$dm" "$state" -name '.dm-*')" ]

check "log has the deploys" [ "$(grep -c $'\tOK ' "$state/deploy.log")" -ge 15 ]
check "log has the refusals" grep -q $'\tFAIL \\[core 1.21.1-neoforge ZZZ\\]' "$state/deploy.log"
check "no temp files left at the end" no_parts

out=$(SSH_CONNECTION="10.0.0.1 1 10.0.0.2 22" SSH_ORIGINAL_COMMAND="core 1.21.1-neoforge $sa" bash "$script" < "$a" 2>&1)
check "test root ignored inside an ssh session" grep -q "目标目录不存在：/opt/rdi/master/client-libs" <<< "$out"

echo "passed $passed, failed $failed"
[ "$failed" -eq 0 ]
