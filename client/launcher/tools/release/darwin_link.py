"""Adapt rustc's Windows response file to Mach-O LLD's Unix path parsing."""
import subprocess
import sys
import tempfile
from pathlib import Path


def main(args):
    with tempfile.TemporaryDirectory() as work:
        command = ["rust-lld", "-flavor", "darwin"]
        if args[:2] == ["-flavor", "darwin"]:
            args = args[2:]
        for index, arg in enumerate(args):
            if arg.startswith("@"):
                data = Path(arg[1:]).read_text(encoding="utf-8")
                rsp = Path(work) / f"link-{index}.rsp"
                rsp.write_text(data.replace("\\", "/"), encoding="utf-8", newline="\n")
                arg = "@" + str(rsp)
            command.append(arg)
        return subprocess.call(command)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
