"""WSL entry point for launcher releases. All server writes go through rdi-release."""
import argparse
import re
import signal
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

sys.dont_write_bytecode = True

from tools.release import build, ssh
from tools.release.artifact import Candidate
from tools.release.config import Build, Paths, PLATFORMS, TOOL, WIN, require, run, version, win
from tools.release.github import Workflow

FAILURES = (OSError, ValueError, KeyError, TypeError, RuntimeError, subprocess.CalledProcessError)


def parse(argv):
    parser = argparse.ArgumentParser(prog="./release.sh", allow_abbrev=False,
                                     epilog="示例 ./release.sh prepare windows-x64")
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ("prepare", "publish", "rollback", "cleanup"):
        sub = commands.add_parser(name, allow_abbrev=False)
        if name in ("prepare", "publish"):
            sub.add_argument("platforms", nargs="*", metavar="PLATFORM", help="、".join(PLATFORMS))
        if name == "rollback":
            sub.add_argument("platforms", nargs=1, choices=PLATFORMS)
            sub.add_argument("version", type=version)
        if name == "prepare":
            sub.add_argument("--run-id", help="复用指定GitHub Actions任务")
        else:
            group = sub.add_mutually_exclusive_group(required=True)
            group.add_argument("--dry-run", action="store_true", help="只读预演")
            group.add_argument("--confirm", action="store_true", help="正式执行")
    args = parser.parse_args(argv)
    for flag in ("--dry-run", "--confirm", "--run-id"):
        require(sum(arg.split("=")[0] == flag for arg in argv) <= 1, f"重复参数 {flag}")
    if args.command == "cleanup":
        args.platforms = []
    elif not args.platforms:
        args.platforms = list(PLATFORMS)
    require(set(args.platforms) <= set(PLATFORMS) and len(set(args.platforms)) == len(args.platforms),
            "平台无效或重复")
    if args.command == "prepare" and args.run_id is not None:
        require(re.fullmatch("[1-9][0-9]*", args.run_id) and set(args.platforms) - {WIN},
                "--run-id仅用于Unix平台，必须为正整数")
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
    build.release_tool()
    paths.mirror.mkdir(parents=True, exist_ok=True)
    candidates = {p: Candidate(paths, identity, p) for p in args.platforms}
    results = {}
    pending = []
    for p, item in candidates.items():
        item.folder.parent.mkdir(parents=True, exist_ok=True)
        if item.folder.exists() or item.folder.is_symlink():
            try:
                item.verify(args.run_id)
                item.prepare(item.folder)
                print(f"[{p}] REUSED")
                results[p] = True
                continue
            except FAILURES as error:
                print(f"[{p}] 缓存不可用 {explain(error)}")
                item.quarantine()
        pending.append(p)

    with ThreadPoolExecutor(max_workers=1) as pool:
        windows = None
        if WIN in pending:
            pending.remove(WIN)
            windows = pool.submit(attempt, WIN, candidates[WIN].stage, lambda folder: build.windows(folder, cache))
        if pending:
            try:
                ci = Workflow(identity, pending, args.run_id)
            except FAILURES as error:
                print(f"CI准备失败 {explain(error)}", file=sys.stderr)
                results.update(dict.fromkeys(pending, False))
            else:
                def stage(platform):
                    candidates[platform].stage(lambda folder: ci.download(platform, identity.sha, folder), ci)

                for p in pending:
                    results[p] = attempt(p, stage, p)
        if windows:
            results[WIN] = windows.result()
    identity.check()
    for platform, ok in results.items():
        if ok:
            print(f"[{platform}] READY {candidates[platform].folder}")
    return results


def execute(args):
    paths = Paths.load(args.command, args.platforms)
    if args.command == "prepare":
        return prepare(paths, Build.current(), args)
    mode = "--confirm" if args.confirm else "--dry-run"
    if paths.server is None:
        print(f"通过SSH调用rdi-deploy {mode}", flush=True)
        if args.command == "cleanup":
            ssh.remote("launcher-cleanup", mode)
            return {"cleanup": True}
        identity = Build.current() if args.command == "publish" else None
        target = identity.version if identity else args.version
        return {p: attempt(p, ssh.switch, paths, identity, p, target, mode) for p in args.platforms}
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

    return {p: attempt(p, switch, p) for p in args.platforms}


def main(argv):
    try:
        args = parse(argv)
    except SystemExit as error:
        return int(bool(error.code))
    results = execute(args)
    failed = [p for p, ok in results.items() if not ok]
    if failed:
        print("失败 " + "、".join(failed), file=sys.stderr)
        if args.command in ("prepare", "publish"):
            if args.command == "prepare":
                mode = f" --run-id {args.run_id}" if args.run_id and set(failed) - {WIN} else ""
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
