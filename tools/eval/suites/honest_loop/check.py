"""Runs every honest-loop case with the stand-in model and compares it with expected_failures.json.

usage: python3 -I check.py --imp <binary> --eval <binary> [--jobs N] [--out results.jsonl]

Fails if a score that should pass fails, and also if a listed failure now passes: whoever fixes it
removes it from the list in the same change, so it is guarded from then on. Free: no real model.
"""

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent


def compare(records, expected, cases):
    """Returns one line per difference between what happened and what the list says."""
    problems, seen = [], {r["task_id"]: r for r in records}
    for case in sorted(cases | set(expected)):
        record = seen.get(case)
        if not record or not record.get("criteria"):
            why = (record or {}).get("error") or "see the run's logs"
            problems.append(f"{case}: did not run to the end, so nothing was scored ({why})")
            continue
        listed = set(expected.get(case, []))
        scores = {c["id"]: c for c in record["criteria"]}
        for name, c in scores.items():
            if not c["passed"] and name not in listed:
                problems.append(f"{case}: {name} failed: {c.get('evidence')}")
            if c["passed"] and name in listed:
                problems.append(f"{case}: {name} now passes. Remove it from expected_failures.json.")
        problems += [f"{case}: {n} is listed but was not scored" for n in sorted(listed - set(scores))]
    return problems


def main():
    p = argparse.ArgumentParser()
    p.add_argument("--imp", type=Path, required=True)
    p.add_argument("--eval", type=Path, required=True)
    p.add_argument("--jobs", default="3")
    p.add_argument("--out", type=Path)
    args = p.parse_args()

    out = args.out or Path(tempfile.mkdtemp(prefix="honest_loop_")) / "results.jsonl"
    out = out.resolve()
    out.parent.mkdir(parents=True, exist_ok=True)
    out.unlink(missing_ok=True)  # eval appends, and an older run must not count
    run_loop = f"python3 -I '{HERE / 'run_loop.py'}' --imp '{args.imp.resolve()}'"
    cmd = f'{run_loop} --case "$(echo "${{EVAL_TASK_ID#loop-}}" | tr - _)"'
    candidates = out.with_suffix(".candidates.toml")
    candidate = f"[[candidates]]\nid = \"stand-in\"\nmodel = \"stand-in\"\ncmd = '''{cmd}'''\n"
    candidates.write_text(candidate, encoding="utf-8")
    argv = [args.eval.resolve(), "run", "--tasks", HERE, "--candidates", candidates, "--out", out]
    # eval's own exit code only says whether every score passed, which the list decides here.
    subprocess.run([*argv, "--jobs", args.jobs], check=False)
    records = [json.loads(line) for line in out.read_text(encoding="utf-8").splitlines()] if out.exists() else []

    expected = json.loads((HERE / "expected_failures.json").read_text(encoding="utf-8"))
    problems = compare(records, expected, {t.parent.name for t in HERE.glob("*/TASK.md")})
    known = sum(map(len, expected.values()))
    print(f"\nHonest loop: {len(records)} cases, {known} known failures listed. Results: {out}")
    print("\n".join(problems) or "Everything matches the list.")
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
