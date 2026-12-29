"""WSL entry point for launcher releases. All server writes go through rdi-release."""
import argparse
import signal
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from functools import partial

sys.dont_write_bytecode = True

from tools.release import build, github, remote_build, retention, ssh
from tools.release.artifact import Candidate
from tools.release.config import Build, Paths, PLATFORMS, TOOL, WIN, require, run, version, win

FAILURES = (OSError, ValueError, KeyError, TypeError, RuntimeError, subprocess.CalledProcessError)


def parse(argv):
    parser = argparse.ArgumentParser(prog="./release.sh", allow_abbrev=False,
                                     epilog="示例 ./release.sh prepare windows-x64")
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("prepare", "test", "publish", "rollback", "cleanup", "cleanup-local"):
        sub = commands.add_parser(name, allow_abbrev=False)
        if name in ("prepare", "test", "publish", "cleanup-local"):
            sub.add_argument("platforms", nargs="*", metavar="PLATFORM",
                             help="、".join(PLATFORMS))
        if name == "prepare":
            sub.add_argument("--builder", choices=("rdi6", "local"), default="rdi6",
                             help="默认通过rdi-build在rdi6构建，可显式选择local")
        if name == "rollback":
            sub.add_argument("platforms", nargs=1, choices=PLATFORMS)
            sub.add_argument("version", type=version)
        if name == "test":
            sub.add_argument("--confirm", action="store_true", required=True, help="上传安装器或便携包到GitHub临时草稿并测试")
        elif name != "prepare":
            group = sub.add_mutually_exclusive_group(required=True)
            group.add_argument("--dry-run", action="store_true", help="只读预演")
            group.add_argument("--confirm", action="store_true", help="正式执行")
    args = parser.parse_args(argv)
    for flag in ("--dry-run", "--confirm"):
        require(sum(arg.split("=")[0] == flag for arg in argv) <= 1, f"重复参数 {flag}")
    if args.command == "cleanup":
        args.platforms = []
    elif not args.platforms:
        args.platforms = list(PLATFORMS)
    require(set(args.platforms) <= set(PLATFORMS) and len(set(args.platforms)) == len(args.platforms),
            "平台无效或重复")
    return args


def explain(error):
    if isinstance(error, subprocess.CalledProcessError):
        return f"{error.cmd[0]}退出码{error.returncode}，请检查上方输出"
    return str(error)


def attempt(platform, operation, *args):
    try:
        operation(*args)
        return True
    except FAILURES as error:
        print(f"[{platform}] 失败 {explain(error)}", file=sys.stderr)
        return False


def prepare(paths, identity, args):
    identity.check()
    cache = paths.root / "build-cache" / WIN
    build.release_tool(cache)
    paths.mirror.mkdir(parents=True, exist_ok=True)
    candidates = {p: Candidate(paths, identity, p) for p in args.platforms}
    results = {}
    pending = []
    for p, item in candidates.items():
        item.folder.parent.mkdir(parents=True, exist_ok=True)
        if item.folder.exists() or item.folder.is_symlink():
            try:
                item.verify()
                item.prepare(item.folder)
                print(f"[{p}] REUSED")
                results[p] = True
                continue
            except FAILURES as error:
                print(f"[{p}] 缓存不可用 {explain(error)}")
                item.quarantine()
        pending.append(p)

    if pending and args.builder == "rdi6":
        with remote_build.session(paths, identity, pending) as remote:
            for platform in pending:
                fetch = partial(remote.fetch, platform)
                results[platform] = attempt(platform, candidates[platform].stage, fetch, True)
            require(not remote.worker_status or not all(results[p] for p in pending),
                    f"构建机异常退出 {remote.worker_status}，请检查构建日志")
    elif pending:
        build_local(paths, identity, candidates, pending, results, cache)
    identity.check()
    for platform, ok in results.items():
        if ok:
            print(f"[{platform}] READY {candidates[platform].folder}")
    return results


def build_local(paths, identity, candidates, pending, results, cache):
    with ThreadPoolExecutor(max_workers=1) as pool:
        windows = None
        if WIN in pending:
            pending.remove(WIN)
            windows = pool.submit(attempt, WIN, candidates[WIN].stage, lambda folder: build.windows(folder, cache))
        for p in pending:
            def produce(folder, platform=p):
                build.unix(platform, identity.sha, folder, paths.root / "build-cache" / platform)

            results[p] = attempt(p, candidates[p].stage, produce)
        if windows:
            results[WIN] = windows.result()


def execute(args):
    paths = Paths.load(args.command, args.platforms)
    if args.command == "cleanup-local":
        return {p: attempt(p, retention.clean, paths, p, args.confirm) for p in args.platforms}

    def publish_or_rollback(operation):
        results = {}
        for platform in args.platforms:
            ok = attempt(platform, operation, platform)
            results[platform] = ok
            if ok and args.command == "publish" and args.confirm:
                try:
                    retention.clean(paths, platform, True)
                except FAILURES as error:
                    print(f"[{platform}] 已发布，本地清理失败 {explain(error)}。"
                          f"重试 ./release.sh cleanup-local {platform} --confirm", file=sys.stderr)
        return results

    if args.command == "prepare":
        return prepare(paths, Build.current(), args)
    if args.command == "test":
        identity = Build.current()
        identity.check()
        return github.test_candidates(paths, identity, args.platforms)
    mode = "--confirm" if args.confirm else "--dry-run"
    if paths.server is None:
        print(f"通过SSH调用rdi-deploy {mode}", flush=True)
        if args.command == "cleanup":
            ssh.remote("launcher-cleanup", mode)
            return {"cleanup": True}
        identity = Build.current() if args.command == "publish" else None
        target = identity.version if identity else args.version
        return publish_or_rollback(lambda p: ssh.switch(paths, identity, p, target, mode))
    require(TOOL.is_file(), f"缺少{TOOL}，请先构建rdi-release")
    print(f"目标服务器 {paths.server} {mode}", flush=True)
    server = ["--server", win(paths.server)]
    if args.command == "cleanup":
        run(TOOL, "cleanup", *server, mode)
        return {"cleanup": True}
    identity = Build.current() if args.command == "publish" else None

    def switch(platform):
        common = [*server, "--mirror", win(paths.mirror), "--platform", platform,
                  "--version", identity.version if identity else args.version, mode]
        if platform == WIN:
            common.extend(["--updater", win(paths.updater)])
        if identity:
            Candidate(paths, identity, platform).deploy(common, args.confirm)
        else:
            run(TOOL, "rollback", *common)

    return publish_or_rollback(switch)


def main(argv):
    try:
        args = parse(argv)
    except SystemExit as error:
        return int(bool(error.code))
    results = execute(args)
    failed = [p for p, ok in results.items() if not ok]
    if failed:
        print("失败 " + "、".join(failed), file=sys.stderr)
        if args.command in ("prepare", "test", "publish"):
            if args.command == "prepare":
                mode = " --builder local" if args.builder == "local" else ""
            else:
                mode = " --confirm" if args.confirm else " --dry-run"
            print(f"重试 ./release.sh {args.command} {' '.join(failed)}{mode}", file=sys.stderr)
        return 2 if any(results.values()) else 1
    return 0


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    try:
        sys.exit(main(sys.argv[1:]))
    except KeyboardInterrupt:
        sys.exit(130)
    except FAILURES as error:
        sys.exit(f"操作失败 {explain(error)}")
