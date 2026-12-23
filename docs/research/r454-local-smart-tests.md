# R454: Local smart tests (coverage selection and a result cache) on chaperone

Status: 2026-12-21. Evidence for issue [#454](https://github.com/Flexipie/chaperone/issues/454), slice 7 of [#458](https://github.com/Flexipie/chaperone/issues/458). It builds on one heavy test job per repo ([#448](https://github.com/Flexipie/chaperone/issues/448)) and on `[tests] changed` ([#450](https://github.com/Flexipie/chaperone/issues/450), [contract](../cli-contract.md)), which is where a selector would plug in.

## Answer

**Don't build either one for chaperone.** Speed up the slow `verify` tests instead.

- **A coverage map is cheap to build and to keep fresh.** One instrumented full run takes 82 s, against 90 s for a plain run, and turning it into a map of tests to files takes 4.6 s more. Rebuilding it after every merge to main would cost about one tests run per merge.
- **It would barely shorten a run.** On the last 20 lanes, the tests the map selects still account for **75%** of test time on average. That figure assumes that files other than `.rs` never feed a test. Done soundly, so that any change to a non-`.rs` input runs everything, it is **86%**. In 17 of the 20 lanes the selection includes the `verify` tests, and that one binary alone takes 48 s of the 89 s wall time.
- **A content-hash result cache would have saved nothing.** Keying on the whole tree, or per crate on its own files and its workspace deps, there was **0 hits in 31 runs (0% of 67 min)**. Even an unsound key that ignores `docs/` and `*.md` gets 2.4 min (3.6%).
- **The cost is per run, not in reruns.** The 20 lanes made 31 tests runs, 1.55 per lane, and 11 of them were reruns. Two of those were lane 352 running the same tree again after a failure, which a cache of passes cannot serve. Every other rerun changed a crate, `plugin/` or `docs/`. Parallel lanes change `chaperone-core` and `chaperone-cli` in almost every PR, so no lane ever starts from a tree some other run already passed.
- **What would pay instead:** `crates/chaperone-cli/tests/verify.rs` is 53 tests and 508 of 878 test-seconds (58%), at about 9.6 s each. Halving those would save more than either system above. That fix is a test change, not a new system.

## Where a `verify` test spent its time (#469)

In git process spawns, not in a wait, a timeout or the ledger. `a_lane_is_ready_only_on_a_commit_verify_passed` started 299 git processes. On macOS `/usr/bin/git` is an xcrun shim: 17.6 ms a call, against 5.8 ms for the git it runs. The tests now put the real git first on `PATH`, and a base branch file is read once per commit and process thread (253 processes).

`cargo nextest run -E 'binary(verify)'`, base against head in alternating pairs with no other lane in a slot: 49.8 s to 22.3 s, and 46.8 s to 21.7 s. All 54 tests pass in both. Another lane's tests running beside it can add half again to either time, so compare only pairs taken on a quiet machine.

## Method

All numbers come from this repo's own ledger (the `check.finished` events with `check = tests` on `Flexipie/chaperone` lanes) and from runs on commit `499b8d3`. The machine is the owner's 12-core laptop, with every heavy step run inside `chaperone slot run`.

### The last 20 lanes

These are the 20 chaperone lanes with the newest tests runs: lanes 352 to 553, from 2026-12-10 to 2026-12-20, 31 runs in total (27 passed, 4 failed). No run had `scope` set, so all of them ran the full suite.

| | minutes | share of 97.6 |
|---|---|---|
| `cargo nextest run` (build and run) | 58.9 | 60% |
| `cargo clippy` | 5.0 | 5% |
| `cargo doc` | 1.9 | 2% |
| `cargo fmt`, checkout | 0.6 | 1% |
| slot wait (lane 428 only, 2 runs, before #448) | 30.4 | 31% |

Run time without the slot wait is 67.2 min, which is 2.2 min per run and 3.4 min per lane.

### The result cache replay

The replay walks every chaperone tests run in ledger order. A passing run adds its keys to a cache, and each run in the window counts as a hit for each key that is already in the cache. Only passing runs are cached, so a failure is never replayed as a pass. Lane 352 shows why that matters: it failed, failed again on a tree with no crate change, then passed. Each run's `tree` field is the content hash, and git still has 132 of the 159 trees (and all 31 trees in the window).

- **Whole tree:** the run's `tree` equals an earlier pass's tree. That gives 0 hits. Docs-only rechecks are already carried by [#449](https://github.com/Flexipie/chaperone/issues/449), so they leave no rows to hit.
- **Per crate, sound:** the key is the crate's own subtree hashes, plus those of the workspace crates it depends on (`chaperone-cli` also gets `chaperone-fake`, which its tests spawn), plus every top-level entry other than `crates/` (`Cargo.lock`, `plugin/`, which `build.rs` embeds, `pipelines/`, which `chaperone-core` compiles in with `include_str!`, and `docs/`, kept because a hash key cannot prove that no test reads it). A hit saves the crate's share of that run's nextest time. That gives 0 hits.
- **Per crate, no docs (unsound upper bound):** the same key without `docs/` and top-level `*.md`. That gives 9 crate hits, worth 2.4 min.

Between consecutive runs in ledger order, `chaperone-core` changed in 25 of 30 pairs and `chaperone-cli` in 26.

### The coverage map

- **Build:** set the environment from `cargo llvm-cov show-env` with a separate `CARGO_TARGET_DIR`. Then run nextest with a target runner script that points `LLVM_PROFILE_FILE` at a file named after the test. nextest runs each test in its own process, and the `chaperone` and `chaperone-fake` binaries a test spawns inherit that variable, so their coverage counts toward the test. The instrumented build took 43 s, against 52 s plain. The run took 82 s (383 passed), against 90 s plain. It left 2,934 raw profile files (383 MB, deleted after use).
- **Map:** for each test, `llvm-profdata merge` and `llvm-cov export -summary-only` against the test's own binary plus `chaperone` and `chaperone-fake`. A test is mapped to every `crates/**` file with at least one covered line. That took 4.6 s for all tests on 6 threads, at 13.9 files per test on average, and the map is 272 KB of JSON.
- **Replay:** for each lane's newest tested head, take `git diff --name-only` against its merge-base with `origin/main`. A test is selected when its files meet the changed `.rs` files. Test-seconds come from one plain run's per-test times (878 test-seconds in total; the run is parallel, so wall time was 89 s).

| lane | `.rs` changed | non-`.rs` inputs changed | tests selected | share, `.rs` only | share, sound |
|---|---|---|---|---|---|
| 553 | 3 | 0 | 180 | 78% | 78% |
| 552 | 7 | 1 | 245 | 89% | 100% |
| 551 | 3 | 1 | 121 | 83% | 100% |
| 548 | 7 | 3 | 135 | 85% | 100% |
| 550 | 4 | 0 | 109 | 73% | 73% |
| 549 | 2 | 0 | 119 | 83% | 83% |
| 428 | 0 | 3 | 0 | 0% | 100% |
| 421 | 5 | 3 | 228 | 93% | 100% |
| 422 | 7 | 0 | 222 | 93% | 93% |
| 393 | 9 | 3 | 339 | 97% | 100% |
| 379 | 6 | 4 | 320 | 95% | 100% |
| 375 | 9 | 5 | 253 | 93% | 100% |
| 373 | 10 | 4 | 317 | 96% | 100% |
| 374 | 3 | 1 | 186 | 83% | 100% |
| 370 | 3 | 1 | 121 | 83% | 100% |
| 371 | 1 | 0 | 4 | 1% | 1% |
| 369 | 7 | 2 | 241 | 89% | 100% |
| 372 | 2 | 0 | 3 | 0% | 0% |
| 352 | 5 | 2 | 133 | 85% | 100% |
| 354 | 7 | 4 | 275 | 95% | 100% |

Wall time follows the slowest binary, not the share. `-E 'binary(verify)'` alone took 48 s, and everything else (`-E 'not binary(verify)'`) took 48 s. So a lane whose selection includes `verify` saves at most about 40 s of nextest run time, which is less than half of the run.

### Limits of these numbers

- The map is built from today's code and applied to diffs up to 11 days old. Files added since then have no tests mapped to them, and tests removed since then are not in the map.
- Coverage sees only Rust. `plugin/`, `pipelines/`, `Cargo.lock`, fixtures and the docs that tests read are not in the map. That is why the sound column falls back to a full run whenever one of them changes (14 of 20 lanes). Mapping them by hand (for example, `plugin/` to the tests that run `install`) would move the result toward the `.rs`-only column, which is still 75%.
- A test added in the lane's own diff is not in the map. A real selector would also run every test in a changed test file.
- These numbers are for chaperone only. Its suite takes 2.2 min a run. The ledger's other repos spend far more on tests (`naiss-ride/mobile-app` has 173 runs totalling 40 h, and `passage` 127 runs totalling 10.2 h), so the answer may differ there and needs its own replay.

## Reproduce

These are the scripts this note ran. They read the ledger read-only and run from a chaperone checkout. `S` is a scratch directory and `W` the checkout.

```bash
# runner.sh: nextest target runner, one profile file set per test
bin="$1"; shift
name=""; prev=""
for a in "$@"; do [ "$prev" = "--exact" ] && name="$a"; prev="$a"; done
[ -z "$name" ] && for a in "$@"; do case "$a" in -*) ;; *) name="$a";; esac; done
export LLVM_PROFILE_FILE="$PROFDIR/$(basename "$bin" | sed 's/-[0-9a-f]*$//')__${name//[^A-Za-z0-9_]/_}-%p-%m.profraw"
exec "$bin" "$@"
```

```bash
# the plain and the instrumented run
chaperone slot run -- bash -c 'cargo nextest run --workspace --locked --no-run; time cargo nextest run --workspace --locked > $S/plain.txt 2>&1'
export CARGO_TARGET_DIR=$W/target/cov PROFDIR=$S/prof CARGO_TARGET_AARCH64_APPLE_DARWIN_RUNNER=$S/runner.sh
eval "$(cargo llvm-cov show-env --sh)"
chaperone slot run -- bash -c 'cargo nextest run --workspace --locked --no-run; time cargo nextest run --workspace --locked'
```

```python
# map.py: per-test coverage map, {test: [files]}
import os, glob, json, subprocess, collections
from concurrent.futures import ThreadPoolExecutor
TOOLS = subprocess.check_output(['rustc','--print','sysroot'], text=True).strip() + '/lib/rustlib/aarch64-apple-darwin/bin/'
D = W + '/target/cov/debug/'
groups = collections.defaultdict(list)
for f in os.listdir(S + '/prof'):
    groups[f.rsplit('-', 2)[0]].append(S + '/prof/' + f)
exes = {os.path.basename(f).rsplit('-', 1)[0]: f for f in glob.glob(D + 'deps/*')
        if os.access(f, os.X_OK) and '.' not in os.path.basename(f)}
def one(key):
    b = key.split('__')[0]
    pd = f'{S}/pd/{key}.profdata'
    subprocess.run([TOOLS+'llvm-profdata','merge','-sparse','-o',pd,*groups[key]], check=True)
    out = subprocess.run([TOOLS+'llvm-cov','export','-summary-only','-instr-profile',pd,
                          exes.get(b, D+b),'-object',D+'chaperone','-object',D+'chaperone-fake'],
                         capture_output=True, text=True)
    return key, [f['filename'][len(W)+1:] for d in json.loads(out.stdout)['data'] for f in d['files']
                 if f['summary']['lines']['covered'] > 0 and f['filename'].startswith(W + '/crates')]
with ThreadPoolExecutor(6) as ex: json.dump(dict(ex.map(one, groups)), open(S + '/map.json', 'w'))
```

```python
# cache.py: replay the ledger's tests runs against a content-hash cache
import sqlite3, json, subprocess, os, collections
db = sqlite3.connect('file:' + os.path.expanduser('~/Library/Application Support/chaperone/ledger.db') + '?mode=ro', uri=True)
rows = db.execute("""select e.id, e.lane_id, e.payload_json from events e join lanes l on l.id = e.lane_id
  where l.repo_slug = 'Flexipie/chaperone' and e.kind = 'check.finished'
  and json_extract(e.payload_json, '$.check') = 'tests' order by e.id""").fetchall()
SHARE = {'chaperone-cli': .856, 'chaperone-core': .078, 'chaperone-fake': .062, 'chaperone-graph': .004}  # of test-seconds, plain run
DEPS = {'chaperone-core': {'chaperone-core'}, 'chaperone-graph': {'chaperone-core', 'chaperone-graph'},
        'chaperone-fake': {'chaperone-core', 'chaperone-fake'}, 'chaperone-cli': set(SHARE)}
def ls(tree, path=''):
    out = subprocess.run(['git', 'ls-tree', f'{tree}:{path}' if path else tree], capture_output=True, text=True)
    return None if out.returncode else {l.split('\t')[1]: l.split()[2] for l in out.stdout.splitlines()}
def keys(tree):  # per crate: every top-level entry but crates/, plus the crates it can see
    top, cr = ls(tree), ls(tree, 'crates')
    if top is None or cr is None: return None
    rest = tuple(sorted((k, v) for k, v in top.items() if k != 'crates'))
    return {c: (rest, tuple(sorted((k, v) for k, v in cr.items() if k in DEPS[c]))) for c in SHARE}
runs = []
for id_, lane, p in rows:
    p = json.loads(p)
    nx = sum(c['ms'] for c in p.get('commands', []) if 'nextest' in c['argv'])
    runs.append(dict(lane=lane, tree=p.get('tree'), res=p.get('result'), el=p.get('elapsed_ms') or 0,
                     nx=nx, k=keys(p['tree']) if p.get('tree') else None))
order = list(dict.fromkeys(r['lane'] for r in reversed(runs)))[:20]
seen_tree, seen = set(), collections.defaultdict(set); tree_saved = crate_saved = 0
for r in runs:
    if r['lane'] in order:
        if r['tree'] in seen_tree: tree_saved += r['el']
        elif r['k']: crate_saved += sum(SHARE[c] * r['nx'] for c in SHARE if r['k'][c] in seen[c])
    if r['res'] == 'pass' and r['k']:
        seen_tree.add(r['tree']); [seen[c].add(r['k'][c]) for c in SHARE]
print(tree_saved, crate_saved)
```

The selection replay joins `map.json` with the per-test times from `plain.txt`. For each lane, it reads the newest tested head from the same events, then diffs that head against `git merge-base <head> origin/main`. The no-docs variant of `cache.py` drops `docs` and `*.md` from `rest`.
