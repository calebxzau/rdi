"""One correlated workflow dispatch, independent per-platform results."""
import json
import os
import re
import secrets
import subprocess
import time

from .config import git, output, require, run

WORKFLOW = "launcher-release.yml"
TITLE = "Launcher portable packages"


def seconds(key, default):
    value = int(os.getenv("RDI_CI_" + key, default))
    require(value > 0, f"RDI_CI_{key}必须为正数")
    return value


def poll(timeout, interval, message):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        yield
        time.sleep(max(0, min(interval, deadline - time.monotonic())))
    raise TimeoutError(message)


def dispatch(repo, build, platforms, interval):
    require(build.branch != "detached", "分离HEAD请使用--run-id")
    remote = git("ls-remote", "origin", f"refs/heads/{build.branch}").split()
    require(remote and remote[0] == build.sha, "远端分支与HEAD不一致，禁止自动推送")
    pick = "all" if len(platforms) > 1 else platforms[0]
    token = secrets.token_hex(16)
    try:
        run("gh", "workflow", "run", WORKFLOW, "-R", repo, "--ref", build.branch,
            "-f", f"platforms={pick}", "-f", f"request_id={token}")
    except subprocess.CalledProcessError as e:
        raise ValueError("触发CI失败，旧工作流请显式指定--run-id，不会自动重发") from e
    for _ in poll(seconds("DISCOVER_TIMEOUT", 180), min(5, interval),
                  f"未找到request_id={token}的任务，请核对后指定--run-id"):
        runs = json.loads(output("gh", "run", "list", "-R", repo, "--workflow", WORKFLOW,
                                 "--branch", build.branch, "--event", "workflow_dispatch",
                                 "--json", "databaseId,displayTitle,headSha,headBranch,event"))
        matches = [r for r in runs if r["headSha"] == build.sha and r["headBranch"] == build.branch
                   and r["event"] == "workflow_dispatch" and r["displayTitle"].endswith(f" [{token}]")]
        require(len(matches) <= 1, "找到多个同request_id任务，请指定--run-id")
        if matches:
            return str(matches[0]["databaseId"])


class Workflow:
    def __init__(self, build, platforms, run_id):
        origin = git("config", "--get", "remote.origin.url")
        match = re.search(r"github\.com[:/]([\w.-]+/[\w.-]+?)(?:\.git)?$", origin)
        require(match, f"无法确定GitHub仓库 {origin}")
        self.repo = match[1]
        interval = seconds("POLL_INTERVAL", 15)
        self.id = run_id or dispatch(self.repo, build, platforms, interval)
        require(re.fullmatch("[1-9][0-9]*", self.id), "run ID无效")
        self.url = f"https://github.com/{self.repo}/actions/runs/{self.id}"
        retry = f"./release.sh prepare {' '.join(platforms)} --run-id {self.id}"
        print(f"等待工作流run {self.id} {self.url}\n中断后可复用 {retry}", flush=True)
        for _ in poll(seconds("WAIT_TIMEOUT", 7200), interval, f"CI等待超时，可复用 {retry}"):
            view = json.loads(output("gh", "run", "view", self.id, "-R", self.repo, "--json",
                                     "databaseId,workflowName,event,headSha,status,url,jobs"))
            require(str(view["databaseId"]) == self.id and view["url"].lower() == self.url.lower()
                    and view["workflowName"] == TITLE and view["event"] == "workflow_dispatch"
                    and view["headSha"] == build.sha, f"run {self.id}与仓库、工作流或提交不匹配")
            if view["status"] == "completed":
                self.jobs = view["jobs"]
                break
        data = json.loads(output("gh", "api", f"repos/{self.repo}/actions/runs/{self.id}/artifacts?per_page=100"))
        self.artifacts = data["artifacts"]
        require(data.get("total_count", len(self.artifacts)) == len(self.artifacts), "CI产物清单不完整")

    def download(self, platform, sha, directory):
        jobs = [j for j in self.jobs if platform in j["name"]]
        require(len(jobs) == 1 and jobs[0]["conclusion"] == "success", f"未找到唯一成功的{platform}任务")
        name = f"rdi-{platform}-{sha}"
        found = [a for a in self.artifacts if a["name"] == name]
        require(found, f"缺少产物 {name}")
        require(len(found) == 1, f"重名产物 {name}")
        require(found[0]["expired"] is False, f"产物已过期 {name}")
        run("gh", "run", "download", self.id, "-R", self.repo, "--name", name, "--dir", directory)
