"""Test verified release candidates in a single, explicitly requested Actions run."""
import json
import os
import re
import secrets
import time

from .artifact import Candidate
from .config import INSTALLER, WIN, git, output, require, run

WORKFLOW = "launcher-release.yml"
TITLE = "Launcher portable tests"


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


def dispatch(repo, build, draft, token, hashes):
    args = ["gh", "workflow", "run", WORKFLOW, "-R", repo, "--ref", build.branch,
            "-f", f"draft_id={draft}", "-f", f"request_id={token}", "-f", f"version={build.version}"]
    for platform, checksum in hashes.items():
        args.extend(["-f", f"{platform}={checksum}"])
    run(*args)
    interval = seconds("POLL_INTERVAL", 15)
    for _ in poll(seconds("DISCOVER_TIMEOUT", 180), min(5, interval), f"未找到request_id={token}的任务"):
        runs = json.loads(output("gh", "run", "list", "-R", repo, "--workflow", WORKFLOW,
                                 "--branch", build.branch, "--event", "workflow_dispatch",
                                 "--json", "databaseId,displayTitle,headSha,headBranch,event"))
        matches = [r for r in runs if r["headSha"] == build.sha and r["headBranch"] == build.branch
                   and r["event"] == "workflow_dispatch" and r["displayTitle"].endswith(f" [{token}]")]
        require(len(matches) <= 1, "找到多个同request_id任务")
        if matches:
            run_id = str(matches[0]["databaseId"])
            break
    require(re.fullmatch("[1-9][0-9]*", run_id), "run ID无效")
    url = f"https://github.com/{repo}/actions/runs/{run_id}"
    print(f"等待原生测试 {url}", flush=True)
    for _ in poll(seconds("WAIT_TIMEOUT", 3600), interval, f"CI等待超时 {url}"):
        view = json.loads(output("gh", "run", "view", run_id, "-R", repo, "--json",
                                 "databaseId,workflowName,event,headSha,status,url,jobs,conclusion"))
        require(str(view["databaseId"]) == run_id and view["url"].lower() == url.lower()
                and view["workflowName"] == TITLE and view["event"] == "workflow_dispatch"
                and view["headSha"] == build.sha, f"run {run_id}与仓库、工作流或提交不匹配")
        if view["status"] == "completed":
            results = {}
            for p in hashes:
                jobs = [j for j in view["jobs"] if j["name"] == f"test {p}"]
                results[p] = len(jobs) == 1 and jobs[0]["conclusion"] == "success"
                print(f"[{p}] {'PASS' if results[p] else 'FAIL'} {url}")
            require(not all(results.values()) or view["conclusion"] == "success", "工作流未通过")
            return results


def test_candidates(paths, build, platforms):
    archives, hashes = [], {}
    for p in platforms:
        item = Candidate(paths, build, p)
        verified = item.verify()
        if p == WIN:
            hashes[p] = verified["installer_sha256"]
            archives.append(item.folder / INSTALLER)
        else:
            hashes[p] = verified["portable_sha256"]
            archives.append(item.folder / f"rdi-{build.version}-{p}.tar.gz")
    origin = git("config", "--get", "remote.origin.url")
    match = re.fullmatch(r"(?:https://github\.com/|git@github\.com:)([\w.-]+/[\w.-]+?)(?:\.git)?", origin)
    require(match, "无法确定GitHub仓库")
    repo = match[1]
    require(build.branch != "detached", "请在已推送的分支上运行测试")
    remote = git("ls-remote", "origin", f"refs/heads/{build.branch}").split()
    require(remote and remote[0] == build.sha, "远端分支与HEAD不一致，禁止自动推送")

    token = secrets.token_hex(16)
    tag = f"launcher-test-{token}"
    api = f"repos/{repo}/releases"
    draft = json.loads(output("gh", "api", api, "-F", "draft=true", "-f", f"tag_name={tag}",
                              "-f", f"target_commitish={build.sha}", "-f", f"name={tag}"))
    draft_id = str(draft["id"])
    require(draft["draft"] is True and draft["tag_name"] == tag and draft_id.isdecimal(), "测试草稿身份异常")
    print(f"临时测试草稿 {tag} (ID {draft_id})", flush=True)
    try:
        run("gh", "release", "upload", tag, "-R", repo, *archives)
        return dispatch(repo, build, draft_id, token, hashes)
    finally:
        current = json.loads(output("gh", "api", f"{api}/{draft_id}"))
        require(current["draft"] is True and current["tag_name"] == tag
                and all(a["name"] in {p.name for p in archives} for a in current["assets"]),
                f"测试草稿已变更，已保留 {tag}")
        run("gh", "api", "-X", "DELETE", f"{api}/{draft_id}")
