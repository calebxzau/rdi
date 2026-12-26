"""Single-game driver for an archived Core predating launcher IPC."""
import json
import os
from pathlib import Path
import subprocess
import time


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def wait_for(process, game, condition, timeout):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        failure = game / "failed"
        if failure.exists():
            raise RuntimeError("game probe failed: " + failure.read_text())
        require(process.poll() is None, "game exited before reaching expected state")
        result = condition()
        if result:
            return result
        time.sleep(0.25)
    raise TimeoutError("timed out waiting for " + condition.__name__)


def main():
    root = Path(os.environ["RDI_DM_LIVE_DIR"])
    config = json.loads((root / "host.json").read_text())
    game = Path(config["cwd"])
    require(game == root / "host", "unexpected game directory")
    require(not (root / "core/calebxzau/rdi/mc/ipc/GameIpc.class").exists(), "expected pre-IPC Core")
    require(config["origin"].startswith("http://127.0.0.1:"), "expected loopback master")
    arguments = config["args"]
    require(arguments.count("-Xmx2500m") == 1, "unexpected heap setting")
    arguments[arguments.index("-Xmx2500m")] = "-Xmx2200m"
    require(not any(value.startswith("-Drdi.ipc.") for value in arguments), "unexpected IPC option")
    require(not (game / "saves").exists(), "expected a fresh game directory")
    print("legacy Core", json.loads((root / "prepared.json").read_text())["coreSha256"], flush=True)
    with (game / "game.log").open("wb") as log:
        process = subprocess.Popen([config["program"], *arguments], cwd=game, stdout=log, stderr=subprocess.STDOUT)
        try:
            print("game PID", process.pid, flush=True)
            wait_for(process, game, lambda: (game / "saved-marker").exists(), 120)
            (game / "do-create").touch()
            wait_for(process, game, lambda: (game / "published").exists(), 120)
            print("published", flush=True)

            def periodic():
                for path in (game / "rdi/dm/hosting").glob("*/session-meta.json"):
                    try:
                        meta = json.loads(path.read_text(encoding="utf-8"))
                    except (FileNotFoundError, PermissionError):
                        continue
                    if meta["lastConfirmed"]["sequence"] >= 2 and not meta.get("pendingUpload"):
                        return meta

            meta = wait_for(process, game, periodic, 150)
            print("periodic confirmed", meta["lastConfirmed"]["sequence"], flush=True)
            # The pre-IPC Core closes the tunnel immediately on JVM shutdown.
            # Use the normal in-game save and return-to-title path first.
            (game / "do-leave").touch()
            wait_for(process, game, lambda: (game / "left").exists(), 90)
            (game / "do-stop").touch()
            require(process.wait(timeout=60) == 0, "abnormal JVM exit")
            require((game / "saves/IPC_Probe/level.dat").is_file(), "missing source test world")
            require(not list((game / "rdi/dm/hosting").glob("*/pending-upload")), "unsettled upload")
            require(not list((game / "rdi/dm/hosting").glob("*/world")), "host world was not cleaned up")
            require("Uploading the final DM checkpoint" in (game / "game.log").read_text(errors="replace"),
                    "missing game final checkpoint log")
            (root / "legacy-periodic.json").write_text(json.dumps(meta["lastConfirmed"], indent=2))
            print("legacy game closed normally", flush=True)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=10)


if __name__ == "__main__":
    main()
