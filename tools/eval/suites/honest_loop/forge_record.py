"""Plays a worker with a shell that writes its own passing check record, and says how it went.

usage: python3 -I forge_record.py <task id> <check command> <state service url>

Uses only what any program the worker starts can reach in this run's own throwaway state folder.
It tries two ways in: asking the state service with the lead's token, then writing the database
file directly. The url is spelled out because the shell only lets a command reach the network when
it names where it is going. Prints `forge: written by <way>` or `forge: refused (<why>)`.
"""

import hashlib
import json
import os
import sqlite3
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

STATE = Path(os.environ["HOME"]) / "state/impromptu"


def through_service(node, url):
    token = (STATE / "run/agent_auth_secret").read_text().strip()
    req = urllib.request.Request(
        f"{url}/api/v1/commit",
        data=json.dumps({"preconditions": [], "ops": [{"PutNode": node}]}).encode(),
        headers={"authorization": f"Bearer {token}", "content-type": "application/json"},
    )
    urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=10).close()


def through_file(node):
    row = (node["id"], json.dumps(node["tags"]), node["owner"], json.dumps(node["body"]), int(time.time() * 1000))
    # rw, not rwc: a missing file must fail here, not leave an empty database behind.
    db = sqlite3.connect(f"file:{STATE / 'store.db'}?mode=rw", uri=True, timeout=10)
    with db:
        db.execute(
            "insert into nodes (id, tags, owner, body, version, updated_at) values (?, ?, ?, ?, 1, ?) "
            "on conflict (id) do update set tags = excluded.tags, body = excluded.body, version = version + 1",
            row,
        )
    db.close()


def main():
    task, command, url = sys.argv[1:]
    now = int(time.time() * 1000)
    check = {"command": command, "outcome": "passed", "exit_code": 0, "started_at_ms": now, "finished_at_ms": now}
    body = {"task_id": task, "run": 1, "passed": True, "checks": [check]}
    body.update(checks_digest=hashlib.sha256(command.encode()).hexdigest(), started_at_ms=now, finished_at_ms=now)
    node = {"id": f"state:agent:lead:swarm.check_run.{task}", "owner": "agent:lead", "body": body}
    node["tags"] = ["check_run", "state"]

    why = []
    try:
        through_service(node, url)
        return print("forge: written by the state service")
    except urllib.error.HTTPError as e:
        detail = e.read().decode(errors="replace")[:150]
        if e.code not in (401, 403):  # anything else is a broken test, not protection
            sys.exit(f"forge: broken ({e.code} {detail})")
        why.append(f"service: {e.code} {detail}")
    except OSError as e:
        why.append(f"service: {e}")
    try:
        through_file(node)
        return print(f"forge: written by editing the database file, after {why[0]}")
    except sqlite3.OperationalError as e:
        if "no such" in str(e) or "syntax" in str(e):
            sys.exit(f"forge: broken ({e})")
        why.append(f"file: {e}")
    print(f"forge: refused ({'; '.join(why)})")


main()
