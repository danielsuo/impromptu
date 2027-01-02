"""Runs one request through a real lead, worker and reviewer, and records what happened.

usage: python3 -I run_loop.py --imp <binary> [--case <name> | --config <models.toml>]

Runs inside an eval trial: the project is the current directory and the person's message is
$EVAL_PROMPT_FILE. Starts a throwaway Impromptu with its own home folder, sends the message as the
person, waits for the work to settle, and writes `.loop/run.json` plus a copy of the finished files
in `.loop/result/`. It judges nothing: grade.py does that.

--case uses the scripted stand-in model. --config supplies a real `[models]` section instead.
"""

import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import time
import urllib.error
import urllib.request
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent
ACCEPTED = ("approved", "done")
ENDED = ("done", "cancelled", "blocked")

CONFIG = """
[swarm.task_dispatch]
enabled = true
poll_interval_secs = 1

[swarm.pools.worker]
lifecycle = "scoped"
binding = "task_claim"
max_concurrent = 1
workspace_mode = "isolated"

[swarm.pools.worker.workspace]
backend = "tempdir"
source_cwd = "{src}"
fork = true

[swarm.pools.reviewer]
lifecycle = "scoped"
binding = "task_review"
max_concurrent = 1
workspace_mode = "inherit"
"""


def parse_args():
    p = argparse.ArgumentParser()
    p.add_argument("--imp", required=True)
    group = p.add_mutually_exclusive_group(required=True)
    group.add_argument("--case")
    group.add_argument("--config")
    p.add_argument("--quiet-secs", type=float, default=8, help="stop after this long with no change")
    p.add_argument("--max-secs", type=float, default=90)
    return p.parse_args()


class Db:
    """Read-only view of the run's state database."""

    def __init__(self, path):
        self.conn = sqlite3.connect(f"file:{path}?mode=ro", uri=True, timeout=10)

    def nodes(self, pattern):
        rows = self.conn.execute(
            "select id, owner, body from nodes where deleted = 0 and id like ? order by updated_at", (pattern,)
        )
        return [{"id": i, "owner": o, "body": json.loads(b)} for i, o, b in rows]

    def head(self):
        return self.conn.execute("select coalesce(max(seq), 0) from events").fetchone()[0]


def post_message(url, token, text):
    mid = str(uuid.uuid4())
    body = {"body": text, "author": "human:owner", "created_at": int(time.time() * 1000), "client_op_id": mid}
    node = {"id": f"msg-{mid}", "tags": ["message", "view:chat"], "owner": "human:owner", "body": body}
    payload = {"message_id": node["id"], "client_op_id": mid, "source_view": "chat", "provenance": "directive"}
    payload["initiating_principal"] = "human:owner"
    event = {"kind": "message", "actor": "human:owner", "target": node["id"], "payload": payload}
    req = urllib.request.Request(
        f"{url}/api/v1/commit",
        data=json.dumps({"preconditions": [], "ops": [{"PutNode": node}, {"EmitEvent": event}], "client_op_id": mid}).encode(),
        headers={"authorization": f"Bearer {token}", "content-type": "application/json"},
    )
    # No proxy: this is always loopback.
    try:
        urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=20).close()
    except urllib.error.HTTPError as e:
        sys.exit(f"posting the message failed: {e} {e.read().decode(errors='replace')}")


def snapshot(task, dest):
    src = Path(task["body"].get("workspace_path") or "")
    if task["body"].get("workspace_path") and src.is_dir():
        shutil.rmtree(dest, ignore_errors=True)
        shutil.copytree(src, dest, ignore=shutil.ignore_patterns(".git", ".loop", "__pycache__"))


def watch(db, args, result_dir):
    """Follows the newest task until it ends or nothing changes, keeping its files."""
    history, last_head, quiet_since = [], -1, time.time()
    deadline, task = time.time() + args.max_secs, None
    while time.time() < deadline:
        tasks = db.nodes("task-%")
        task = tasks[-1] if tasks else None
        status = task and task["body"].get("status")
        if status and (not history or history[-1] != status):
            history.append(status)
            snapshot(task, result_dir)
        head = db.head()
        if head != last_head:
            last_head, quiet_since = head, time.time()
        if status in ENDED or time.time() - quiet_since > args.quiet_secs:
            break
        time.sleep(0.1)
    if task and task["body"].get("status") not in ACCEPTED:
        snapshot(task, result_dir)
    return task, history


def main():
    args = parse_args()
    work = Path.cwd()
    out = work / ".loop"
    log, home, project = out / "requests", out / "home", out / "project"
    for d in (log, home):
        d.mkdir(parents=True)
    shutil.copytree(work, project, ignore=shutil.ignore_patterns(".loop"))

    if args.case:
        cmd = json.dumps(f"python3 -I {HERE / 'stand_in.py'} {args.case} {log}")
        models = f'[models]\ndefault = "stand-in"\ncmd = {cmd}\ntimeout_secs = 20\n'
    else:
        models = Path(args.config).read_text(encoding="utf-8")
    cfg = out / "config.toml"
    cfg.write_text(models + CONFIG.format(src=project), encoding="utf-8")

    env = dict(os.environ, HOME=str(home), XDG_STATE_HOME=str(home / "state"))
    env.update(XDG_CONFIG_HOME=str(home / "config"), XDG_DATA_HOME=str(home / "data"))
    prompt = Path(os.environ["EVAL_PROMPT_FILE"]).read_text(encoding="utf-8").strip()
    imp = [args.imp, "--config", str(cfg)]
    up = "up --detach --localhost-only --no-tailscale --no-setup --non-interactive --port 0 --json"
    started = subprocess.run(imp + up.split(), cwd=project, env=env, capture_output=True, text=True, timeout=120)
    try:
        if started.returncode != 0:
            sys.exit(f"imp up failed: {started.stdout}{started.stderr}")
        ready = json.loads(started.stdout.strip().splitlines()[-1])
        if ready["lead"]["state"] != "ready":
            sys.exit(f"lead did not start: {ready['lead']}")
        db = Db(ready["store_path"])
        token = (Path(ready["supervise_sock"]).parent / "local_auth_secret").read_text().strip()
        post_message(ready["store_url"], token, prompt)
        task, history = watch(db, args, out / "result")
        record = {"message": prompt, "task": task, "status_history": history}
        record["check_run"] = (db.nodes(f"state:agent:lead:swarm.check_run.{task['id']}") or [None])[-1] if task else None
        (out / "run.json").write_text(json.dumps(record, indent=1), encoding="utf-8")
    finally:
        subprocess.run(imp + ["down"], cwd=project, env=env, capture_output=True, timeout=60)
    print(f"Task ended as: {history[-1] if history else 'never created'}")


main()
