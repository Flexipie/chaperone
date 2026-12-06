#!/usr/bin/env python3
"""Picks the replay set for `chaperone review eval` from the ledger and daisy.

    python3 -I evals/replay.py --ledger <ledger.db> --daisy <daisy-cli> --repos <clones> --out <set.toml>

One entry per merged lane of the pipeline (default lean2) whose first daisy
review raised a finding daisy marks useful with severity risk or blocker: the
review's head (the commit the lane's own reviewer passed), its merge base in
<repos>/<repo name>, the lane's goal from its newest handoff, each such
finding as a `bug` and each of the lane's findings labelled wrong or
did_not_matter as `noise`. Every matcher is written with `words = []`: fill
them by hand from its `what` before any run (`review eval` refuses an empty
one). The set holds the repos' paths and findings text, so --out must be
outside this repo, and the script prints only counts. The ledger is opened
read-only. Python stdlib only.
"""

import argparse
import json
import os
import sqlite3
import subprocess
import sys
from collections import defaultdict

BUG_SEVERITIES = ("risk", "blocker")
NOISE_LABELS = ("wrong", "did_not_matter")


def daisy(cli, *args):
    out = subprocess.run([cli, *args], capture_output=True, text=True, check=True)
    return json.loads(out.stdout)["data"]


def reviews_by_pr(cli):
    """Each PR's finished daisy reviews, oldest first."""
    by_pr, cursor = defaultdict(list), None
    while True:
        args = ["jobs", "list", "--kind", "review", "--limit", "500"]
        page = daisy(cli, *args, *(["--cursor", cursor] if cursor else []))
        for job in page["items"]:
            if job["status"] in ("posted", "reviewed"):
                by_pr[job["pr_ref"]].append(job)
        cursor = page.get("next_cursor")
        if not page.get("has_more") or not cursor:
            break
    return {pr: sorted(jobs, key=lambda j: j["id"]) for pr, jobs in by_pr.items()}


def merge_base(clone, base, head):
    out = subprocess.run(
        ["git", "-C", clone, "merge-base", base, head], capture_output=True, text=True
    )
    return out.stdout.strip() if out.returncode == 0 else None


def noise(db, lane):
    """The lane's findings whose newest label is wrong or did_not_matter."""
    rows = db.execute(
        """select f.path, f.title, json_extract(u.payload_json, '$.label')
           from events u join findings f on f.lane_id = u.lane_id
             and f.check_event_id = json_extract(u.payload_json, '$.check_event_id')
             and f.finding_key = json_extract(u.payload_json, '$.finding_key')
           where u.lane_id = ? and u.kind = 'finding.updated'
             and json_extract(u.payload_json, '$.label') is not null
           order by u.id""",
        (lane,),
    )
    newest = {(path, title): label for path, title, label in rows}
    return [(p, t, label) for (p, t), label in newest.items() if label in NOISE_LABELS]


def matcher(path, what):
    return "{ paths = [%s], words = [], what = %s }" % (json.dumps(path), json.dumps(what))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--ledger", required=True)
    ap.add_argument("--daisy", required=True)
    ap.add_argument("--repos", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--pipeline", default="lean2")
    a = ap.parse_args()
    repo_root = os.path.realpath(os.path.join(os.path.dirname(__file__), ".."))
    out = os.path.realpath(a.out)
    if out.startswith(repo_root + os.sep):
        sys.exit(f"--out {a.out} is inside this repo; the set must never be committed")

    db = sqlite3.connect(f"file:{a.ledger}?mode=ro", uri=True)
    lanes = db.execute(
        """select id, repo_slug, pr_ref from lanes
           where pipeline_id = ? and status = 'done' and pr_ref is not null order by id""",
        (a.pipeline,),
    ).fetchall()
    reviews = reviews_by_pr(a.daisy)
    entries, counts = [], defaultdict(int)
    for lane, repo, pr in lanes:
        counts["lanes"] += 1
        if pr not in reviews:
            counts["no_review"] += 1
            continue
        job = reviews[pr][0]
        found = daisy(a.daisy, "reviews", "get", str(job["id"]))["findings"]
        bugs = [
            f for f in found
            if f["outcome"] == "useful" and f["severity"] in BUG_SEVERITIES and f["path"]
        ]
        if not bugs:
            counts["no_bug"] += 1
            continue
        clone = os.path.join(a.repos, repo.rsplit("/", 1)[-1])
        base = merge_base(clone, job["base_sha"], job["head_sha"])
        if base is None:
            counts["no_merge_base"] += 1
            continue
        goal = db.execute(
            """select json_extract(payload_json, '$.handoff.brief.goal') from events
               where lane_id = ? and json_extract(payload_json, '$.handoff.brief.goal') is not null
               order by id desc limit 1""",
            (lane,),
        ).fetchone()
        lines = [
            "[[entry]]",
            f'name = "lane-{lane}"',
            f"repo = {json.dumps(repo)}",
            f'base = "{base}"',
            f'head = "{job["head_sha"]}"',
            f"goal = {json.dumps(goal[0] if goal else '')}",
            "bug = [",
            *("  %s," % matcher(b["path"], "daisy %s/%s: %s" % (job["id"], b["id"], b["title"])) for b in bugs),
            "]",
        ]
        quiet = noise(db, lane)
        counts["noise_without_path"] += sum(1 for p, _, _ in quiet if not p)
        quiet = [(p, t, label) for p, t, label in quiet if p]
        if quiet:
            lines += ["noise = [", *("  %s," % matcher(p, f"{label}: {t}") for p, t, label in quiet), "]"]
        entries.append("\n".join(lines))
        counts["entries"] += 1
        counts["bugs"] += len(bugs)
        counts["noise"] += len(quiet)
    with open(out, "w") as f:
        f.write("\n\n".join(entries) + "\n")
    print(json.dumps(dict(counts), sort_keys=True))


if __name__ == "__main__":
    main()
