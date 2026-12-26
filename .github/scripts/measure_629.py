"""Temporary (#629): where the first read's 20 s go on macOS."""
import argparse, os, re, subprocess, sys, tempfile, threading, time
from concurrent.futures import ThreadPoolExecutor

OUT = os.path.abspath("out")
os.makedirs(OUT, exist_ok=True)


def write(path, text="#!/bin/sh\nexit 0\n"):
    with open(path + ".new", "w") as f:
        f.write(text)
    os.chmod(path + ".new", 0o755)
    os.rename(path + ".new", path)


def timed(path):
    at = time.time()
    subprocess.run([path], check=True)
    return time.time() - at


def show(name, took):
    took = sorted(took)
    print(f"{name}: n {len(took)} median {took[len(took) // 2] * 1000:.0f} ms max {took[-1] * 1000:.0f} ms", flush=True)


def first():
    for at_once in (1, 8, 24, 100):
        with tempfile.TemporaryDirectory() as d, ThreadPoolExecutor(at_once) as pool:
            paths = [f"{d}/s{i}" for i in range(100)]
            for i, p in enumerate(paths):
                write(p, f"#!/bin/sh\n# {i} {time.time()}\nexit 0\n")
            for turn in ("first", "second"):
                show(f"{at_once} at once, {turn} start", list(pool.map(timed, paths)))


def beside(kind, stop, took):
    def work(n):
        with tempfile.TemporaryDirectory() as d:
            write(f"{d}/s")
            timed(f"{d}/s")
            i = 0
            while not stop.is_set():
                i += 1
                if kind == "new":
                    write(f"{d}/s", f"#!/bin/sh\n# {n} {i} {time.time()}\nexit 0\n")
                try:
                    took.append(timed(f"{d}/s"))
                except OSError:  # "Text file busy", on Linux
                    pass

    threads = [threading.Thread(target=work, args=(n,)) for n in range(12)]
    [t.start() for t in threads]
    return threads


def loop(a):
    cmd = ["cargo", "test", "--locked", "--no-fail-fast"]
    cmd += ["--workspace"] if a.workspace else ["-p", "chaperone-cli", "--test", "machines"]
    if a.threads:
        cmd += ["--", f"--test-threads={a.threads}"]
    failed = 0
    for n in range(1, a.times + 1):
        env = dict(os.environ)
        trace = f"{OUT}/{a.name}-{n}.trace"
        if a.trace:
            env["CHAPERONE_TRACE"] = trace
        stop, took, threads = threading.Event(), [], []
        if a.beside:
            threads = beside(a.beside, stop, took)
        at = time.time()
        log = f"{OUT}/{a.name}-{n}.log"
        with open(log, "w") as f:
            code = subprocess.run(cmd, stdout=f, stderr=subprocess.STDOUT, env=env).returncode
        secs = time.time() - at
        stop.set()
        [t.join() for t in threads]
        text = open(log, errors="replace").read()
        bad = sorted(set(re.findall(r"^test (\S+) \.\.\. FAILED", text, re.M)))
        failed += code != 0
        print(f"{a.name} {n}: exit {code} in {secs:.0f} s, failed {bad}", flush=True)
        for line in text.splitlines():
            if "panicked at" in line or "did not answer" in line:
                print("   ", line[:400], flush=True)
        if took:
            show("    beside it", took)
        if a.trace:
            slowest(trace)
    print(f"{a.name}: {failed} of {a.times} runs failed", flush=True)


def slowest(trace):
    """Each child's time to its first sign of life and to its end."""
    spawned, rows = {}, []
    for line in open(trace, errors="replace"):
        at, pid, what = line.rstrip("\n").split(" ", 2)
        at = float(at)
        if what.startswith("spawn "):
            spawned[pid, what.split(" ", 1)[1]] = at
        if what.startswith(("spawned ", "exited ", "pipes ")):
            kind, program = what.split(" ")[:2]
            began = spawned.get((pid, program))
            if began:
                rows.append((at - began, kind, program, pid, what))
    for kind in ("spawned", "exited", "pipes"):
        for row in sorted((r for r in rows if r[1] == kind), reverse=True)[:3]:
            print(f"    {row[0]:.2f} s to {row[4]} (of {row[3]})", flush=True)


p = argparse.ArgumentParser()
sub = p.add_subparsers(dest="what")
sub.add_parser("first")
q = sub.add_parser("loop")
q.add_argument("name")
q.add_argument("times", type=int)
q.add_argument("--threads", type=int)
q.add_argument("--trace", action="store_true")
q.add_argument("--workspace", action="store_true")
q.add_argument("--beside", choices=["new", "old"])
a = p.parse_args()
first() if a.what == "first" else loop(a)
