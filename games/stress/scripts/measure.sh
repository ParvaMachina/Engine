#!/usr/bin/env bash
# Measures the engine on the stress world and writes the results to one directory: the point
# with the `economy` load the tick budget is stated at, the main point as it is and with the
# `ai` and `knowledge` loads, and what explains them. The point with the economy is also run on
# 4 and 8 threads (`--threads`), and the sandbox on 1 and 4, to see what threads give and cost.
#
#   games/stress/scripts/measure.sh                  the main point and what explains it
#   games/stress/scripts/measure.sh --matrix         the same, then one axis changed at a time
#   games/stress/scripts/measure.sh --out <dir>      write to a new or empty directory
#
# The default directory is <cargo target>/measure/<time>. It holds `summary.md`, the JSON
# document of every run in `raw/`, and `environment.json`. Build release binaries of this
# repository, then run them; nothing is downloaded (the dependencies must already be in the
# cargo cache). Only files under the output directory are written or removed, apart from the
# build itself. Close other programs first: the summary says when the machine was busy.
#
# What no command reports (the sampling of a column, the full hash of the world, the turns and
# candidates of the actors) comes from release tests run at the end; they need the dev
# dependencies in the cargo cache, and the summary says so when one could not run.
#
# Needs bash, python3 (3.9 or later) and cargo. Peak memory is the `ru_maxrss` of each
# process (what `/usr/bin/time` prints), read with wait4 so that macOS and Linux agree.
set -eu

repo_root=$(CDPATH='' cd -- "$(dirname -- "$0")/../../.." && pwd -P)

command -v python3 >/dev/null 2>&1 || { echo "measure.sh: python3 is needed" >&2; exit 2; }
command -v cargo >/dev/null 2>&1 || { echo "measure.sh: cargo is needed" >&2; exit 2; }

exec python3 -I - "$repo_root" "$@" <<'PYTHON'
import argparse
import datetime
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time

REPO = sys.argv[1]

# The main point is the `s30k` profile as it is (30,000 provinces, 1,000 actors, 100,000
# cohorts, 10,000 queued events) on the synthetic map of seed 1.
MAIN_PROVINCES = 30000
MAIN_QUEUE = 10000
BUDGET_P50_NS = 4_000_000
BUDGET_P99_NS = 8_000_000
# The `ai` system's Decide stage, per run, with both optional loads.
BUDGET_AI_P50_NS = 800_000
LOADED = {"with": "ai,knowledge"}
# The point of the tick budget with a real economy: it takes the place of the artificial
# `monthly` load and its cohorts. The same world without it is what its cost is taken from.
ECONOMY = {"with": "ai,knowledge,economy", "without": "monthly", "cohorts": 0}
ECONOMY_BASE = {"with": "ai,knowledge", "without": "monthly", "cohorts": 0}
# What the whole economy may add to the median tick.
BUDGET_ECONOMY_P50_NS = 800_000
# The thread counts of the point with the economy, beside one thread.
THREADS = (4, 8)
# The sandbox is compared on one and on four threads, the default of its client, over years
# enough for its short ticks to add up.
SANDBOX_THREADS = (1, 4)
SANDBOX_YEARS = 20
THRESHOLD = 0.15
# The least uncertainty of a share: between whole invocations on one machine the same
# difference has moved by about two points of the p99 tick.
SHARE_MARGIN = 0.02

# Years each run simulates and how often it is repeated. A year has 12 heavy (monthly) ticks
# out of 365, so the 99th percentile is one of them.
MAIN_YEARS, MAIN_REPS = 2, 5
AXIS_YEARS, AXIS_REPS = 1, 3
SAVE_REPS = 5
AUTOSAVE_INTERVAL = 30

# Other processes using more than this together (percent of one core) make a measurement suspect.
BUSY_CPU_PERCENT = 100.0
SPREAD_LIMIT = 0.15


def fail(message):
    print("measure.sh: " + message, file=sys.stderr)
    sys.exit(1)


def note(message):
    print(message, file=sys.stderr, flush=True)


def capture(argv):
    try:
        done = subprocess.run(argv, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=REPO)
    except OSError:
        return None
    if done.returncode != 0:
        return None
    return done.stdout.decode("utf-8", "replace").strip()


def other_cpu():
    """CPU in use by other processes (percent of one core) and the three largest of them."""
    listing = capture(["ps", "-A", "-o", "pid=,%cpu=,comm="])
    if listing is None:
        return None, []
    ours = {os.getpid(), os.getppid()}
    total, rows = 0.0, []
    for line in listing.splitlines():
        parts = line.split(None, 2)
        if len(parts) < 3:
            continue
        try:
            pid, cpu = int(parts[0]), float(parts[1].replace(",", "."))
        except ValueError:
            continue
        name = os.path.basename(parts[2])
        if pid in ours or name in ("ps", "(ps)"):
            continue
        total += cpu
        rows.append((cpu, name))
    rows.sort(reverse=True)
    return round(total, 1), ["%s %.0f%%" % (name, cpu) for cpu, name in rows[:3] if cpu >= 5]


def load_sample(label):
    cpu, top = other_cpu()
    return {"at": label, "load1": round(os.getloadavg()[0], 2), "other_cpu_percent": cpu, "top": top}


def environment():
    system = platform.system()
    env = {
        "date": datetime.datetime.now().astimezone().isoformat(timespec="seconds"),
        "os": platform.platform(),
        "cores": os.cpu_count(),
        "rustc": capture(["rustc", "--version"]),
        "commit": capture(["git", "--no-optional-locks", "rev-parse", "--short", "HEAD"]),
        "uncommitted_files": None,
        "cpu": platform.processor() or platform.machine(),
        "memory_bytes": None,
        "power": None,
        "power_settings": {},
        "low_power": False,
    }
    status = capture(["git", "--no-optional-locks", "status", "--porcelain"])
    if status is not None:
        env["uncommitted_files"] = len(status.splitlines())
    if system == "Darwin":
        env["cpu"] = capture(["sysctl", "-n", "machdep.cpu.brand_string"]) or env["cpu"]
        memory = capture(["sysctl", "-n", "hw.memsize"])
        env["memory_bytes"] = int(memory) if memory else None
        battery = capture(["pmset", "-g", "batt"])
        settings = capture(["pmset", "-g"]) or ""
        # `lowpowermode` on some Macs, `powermode` on others; 1 is taken to mean Low Power
        # Mode in both. The raw values are kept and printed, so a reader can check.
        for line in settings.splitlines():
            parts = line.split()
            if len(parts) >= 2 and parts[0] in ("powermode", "lowpowermode"):
                env["power_settings"][parts[0]] = parts[1]
        env["low_power"] = "1" in env["power_settings"].values()
        if battery:
            env["power"] = "AC" if "AC Power" in battery else "BATTERY"
    else:
        try:
            with open("/proc/cpuinfo") as info:
                for line in info:
                    if line.startswith("model name"):
                        env["cpu"] = line.split(":", 1)[1].strip()
                        break
            with open("/proc/meminfo") as info:
                env["memory_bytes"] = int(info.readline().split()[1]) * 1024
        except (OSError, ValueError, IndexError):
            pass
    return env


class Runner:
    """Runs the built binaries, keeps their JSON, and times and sizes each process."""

    def __init__(self, stress, parva, sandbox, out):
        self.stress, self.parva, self.sandbox, self.out = stress, parva, sandbox, out
        self.raw = os.path.join(out, "raw")
        self.work = os.path.join(out, "work")
        os.makedirs(self.raw)
        os.makedirs(self.work)

    def path(self, name):
        return os.path.join(self.work, name)

    def process(self, label, argv):
        document = os.path.join(self.raw, label + ".json")
        errors = os.path.join(self.work, "stderr.txt")
        with open(document, "wb") as stdout, open(errors, "wb") as stderr:
            start = time.perf_counter()
            child = subprocess.Popen(argv, stdout=stdout, stderr=stderr, cwd=self.work)
            _, status, usage = os.wait4(child.pid, 0)
            wall = time.perf_counter() - start
        child.returncode = os.waitstatus_to_exitcode(status)
        with open(document, "rb") as handle:
            text = handle.read().decode("utf-8", "replace")
        try:
            envelope = json.loads(text)
        except ValueError:
            envelope = None
        if child.returncode != 0 or not envelope or not envelope.get("ok"):
            with open(errors, "rb") as handle:
                tail = handle.read().decode("utf-8", "replace")[-2000:]
            fail("`%s` failed with exit %s\n%s\n%s" % (
                " ".join(argv), child.returncode, text[-2000:], tail))
        # ru_maxrss is in bytes on macOS and in KiB on Linux.
        rss = usage.ru_maxrss * (1 if platform.system() == "Darwin" else 1024)
        return {"result": envelope["result"], "wall_s": wall, "rss_bytes": rss}

    def map(self, provinces):
        target = self.path("map-%d.pmap" % provinces)
        if not os.path.exists(target):
            self.process("gen-map-%d" % provinces, [
                self.parva, "gen-map", "--provinces", str(provinces), "--seed", "1",
                "-o", target, "--format", "json"])
        return target

    def game(self, label, world, command):
        argv = [self.stress, "--map", self.map(world.get("provinces", MAIN_PROVINCES)),
                "--profile", world.get("profile", "s30k")]
        for key in ("actors", "cohorts", "queue"):
            if key in world:
                argv += ["--" + key, str(world[key])]
        for key in ("with", "without"):
            if key in world:
                argv += ["--" + key, world[key]]
        return self.process(label, argv + command + ["--format", "json"])

    def measure(self, label, kind, world, years, threads=None):
        """One run of `kind`: `bench`, `plain`, `held`, `autosave`, or `sandbox` (the bench of
        the sandbox game, which takes no world). `threads` is for the two benches."""
        count = [] if threads is None else ["--threads", str(threads)]
        if kind == "bench":
            return self.game(label, world, ["bench", "--years", str(years)] + count)
        if kind == "sandbox":
            return self.process(label, [self.sandbox, "bench", "--years", str(years)] + count
                                + ["--format", "json"])
        data = self.path("data-" + label)
        command = ["run", "--years", str(years), "--measure", "--data-dir", data,
                   "--set", "recovery.enabled=false"]
        # Watching content that nothing changes only moves the run into the engine's host,
        # which publishes a snapshot after every tick and so holds one while the next runs.
        if kind == "held":
            command += ["--mode", "dev", "--watch-content"]
        if kind == "autosave":
            command += ["--autosave", "--set", "autosave.interval_ticks=%d" % AUTOSAVE_INTERVAL]
        done = self.game(label, world, command)
        shutil.rmtree(data, ignore_errors=True)
        return done


class Case:
    def __init__(self, name, kind, world, years, reps, threads=None):
        self.name, self.kind, self.world = name, kind, world
        self.years, self.reps, self.threads = years, reps, threads
        self.runs = []


def run_cases(runner, cases, loads, label):
    """Runs every case `reps` times, one repetition of all of them after the other, so that a
    slow spell of the machine does not fall on one case only."""
    total = sum(case.reps for case in cases)
    done = 0
    for rep in range(max(case.reps for case in cases)):
        loads.append(load_sample("%s, repetition %d" % (label, rep + 1)))
        for case in cases:
            if rep >= case.reps:
                continue
            done += 1
            note("[%s %d/%d] %s %s #%d" % (label, done, total, case.name, case.kind, rep + 1))
            case.runs.append(runner.measure(
                "%s.%s.%d" % (case.name, case.kind, rep + 1), case.kind, case.world, case.years,
                case.threads))


# --- Reading the results ------------------------------------------------------------------

def median(values):
    ordered = sorted(values)
    middle = len(ordered) // 2
    if len(ordered) % 2:
        return ordered[middle]
    return (ordered[middle - 1] + ordered[middle]) / 2


class Stat:
    """The repetitions of one number."""

    def __init__(self, values):
        self.values = list(values)
        self.mid = median(self.values)
        self.low, self.high = min(self.values), max(self.values)

    def spread(self):
        return (self.high - self.low) / self.mid if self.mid else 0.0

    def usual(self):
        """The lowest and highest without the one furthest out on each side, when there are
        enough runs to leave them out: one slow run must not decide a verdict."""
        ordered = sorted(self.values)
        if len(ordered) >= 5:
            ordered = ordered[1:-1]
        return ordered[0], ordered[-1]

    def ms(self):
        return "%.2f (%.2f-%.2f)" % (self.mid / 1e6, self.low / 1e6, self.high / 1e6)


def stat(case, read):
    return Stat(read(run) for run in case.runs)


def is_bench(case):
    return case.kind in ("bench", "sandbox")


def tick(case, key):
    if is_bench(case):
        return stat(case, lambda run: run["result"]["tick_time"][key])
    return stat(case, lambda run: run["result"]["metrics"]["tick_time"][key])


def phase(case, name, key):
    def read(run):
        for entry in run["result"]["phases"]:
            if entry["phase"] == name:
                return entry[key]
        return 0
    return stat(case, read)


def system(case, name, stage, key, required=False):
    """A stage of a system. A run without it reads as 0, unless it is `required`: a verdict
    must not pass on a number that is not there."""
    def read(run):
        result = run["result"]
        systems = result["systems"] if is_bench(case) else result["metrics"]["systems"]
        for entry in systems:
            if entry["name"] == name and entry["stage"] == stage:
                return entry[key]
        if required:
            fail("no `%s` %s stage in a run of %s %s" % (name, stage, case.name, case.kind))
        return 0
    return stat(case, read)


def ai_decide(case):
    """The number the AI budget is stated at."""
    return system(case, "ai", "decide", "p50_ns", required=True)


def disagreements(cases):
    """The reference numbers whose repetitions are further apart than the limit."""
    found = []
    for name, kind, label in (("main", "bench", "main point"),
                              ("loaded", "bench", "main point with ai and knowledge"),
                              ("economy", "bench", "point with the economy"),
                              ("economy-base", "bench", "its reference without the economy"),
                              ("main", "plain", "reference of the differences"),
                              ("main-1y", "bench", "reference of the axes")) + tuple(
                              ("economy-%dt" % count, "bench",
                               "point with the economy on %d threads" % count)
                              for count in THREADS):
        case = cases.get((name, kind))
        if case is None:
            continue
        for key, what in (("p50_ns", "p50"), ("p99_ns", "p99")):
            spread = tick(case, key).spread()
            if spread > SPREAD_LIMIT:
                found.append("%s %s spread %.0f %%" % (label, what, spread * 100))
    loaded = cases.get(("loaded", "bench"))
    if loaded is not None:
        spread = ai_decide(loaded).spread()
        if spread > SPREAD_LIMIT:
            found.append("AI Decide p50 spread %.0f %%" % (spread * 100))
    return found


def rss(case):
    return stat(case, lambda run: run["rss_bytes"])


def mib(value):
    return "%.1f" % (value / (1024 * 1024))


def table(header, rows):
    lines = ["| " + " | ".join(header) + " |", "|" + "---|" * len(header)]
    lines += ["| " + " | ".join(str(cell) for cell in row) + " |" for row in rows]
    return lines + [""]


def check_hashes(cases):
    """Runs of one world and length must end in one hash, however they were run, on any number
    of threads too."""
    seen = {}
    for case in cases:
        key = (case.kind == "sandbox", tuple(sorted(case.world.items())), case.years)
        for run in case.runs:
            found = run["result"]["final_hash"]
            if seen.setdefault(key, found) != found:
                fail("hashes differ for %s %s: %s and %s" % (
                    case.name, case.kind, seen[key], found))


def threads_section(cases):
    """What more threads give the point with the economy, and cost the sandbox."""
    runs = [(1, cases[("economy", "bench")])]
    runs += [(count, cases[("economy-%dt" % count, "bench")]) for count in THREADS]

    def decide(case, name):
        return system(case, name, "decide", "p50_ns", required=True)

    single = decide(runs[0][1], "ai").mid + decide(runs[0][1], "market").mid
    lines = ["## Threads: the point with the economy", "",
             "`bench --threads`. Milliseconds, median of the runs (lowest-highest). `ai` and",
             "`market` are their Decide stage per run, p50; the last column is how many times",
             "shorter the sum of the two is than on one thread. With threads the time of a stage",
             "is from its start to its end on one of them, which includes other work that thread",
             "took up while it waited for its rows, so the ratio can be understated.", ""]
    rows = []
    for count, case in runs:
        ai, market = decide(case, "ai"), decide(case, "market")
        rows.append([count, tick(case, "p50_ns").ms(), tick(case, "p99_ns").ms(), ai.ms(),
                     market.ms(), "%.2f" % (single / (ai.mid + market.mid))])
    lines += table(["threads", "tick p50", "tick p99", "ai Decide", "market Decide",
                    "ai + market, times shorter"], rows)

    one = cases[("sandbox-%dt" % SANDBOX_THREADS[0], "sandbox")]
    lines += ["## Threads: the sandbox, %d years" % SANDBOX_YEARS, "",
              "`sandbox bench --threads`, the game without its client. Microseconds, median of",
              "the runs (lowest-highest); the differences are from one thread.", ""]
    rows = []
    for count in SANDBOX_THREADS:
        case = cases[("sandbox-%dt" % count, "sandbox")]
        row = [count]
        for key in ("p50_ns", "p99_ns"):
            value = tick(case, key)
            row += ["%.1f (%.1f-%.1f)" % (value.mid / 1e3, value.low / 1e3, value.high / 1e3),
                    "%+.1f" % ((value.mid - tick(one, key).mid) / 1e3)]
        total = stat(case, lambda run: run["result"]["total_ns"])
        base = stat(one, lambda run: run["result"]["total_ns"])
        row += ["%.0f" % (total.mid / 1e6), "%+.0f %%" % ((total.mid / base.mid - 1) * 100)]
        rows.append(row)
    return lines + table(["threads", "tick p50", "difference", "tick p99", "difference",
                          "all ticks ms", "difference"], rows)


def main_section(cases):
    main = cases[("main", "bench")]
    p50, p99, worst = tick(main, "p50_ns"), tick(main, "p99_ns"), tick(main, "max_ns")
    first = main.runs[0]["result"]
    lines = ["## Main point: s30k, %d year(s), %d runs" % (main.years, main.reps), "",
             "Milliseconds, median of the runs (lowest-highest).", ""]
    lines += table(["tick", "measured", "budget", "verdict"], [
        ["p50", p50.ms(), "%.0f" % (BUDGET_P50_NS / 1e6),
         "within" if p50.mid <= BUDGET_P50_NS else "OVER"],
        ["p99", p99.ms(), "%.0f" % (BUDGET_P99_NS / 1e6),
         "within" if p99.mid <= BUDGET_P99_NS else "OVER"],
        ["max", worst.ms(), "-", "-"],
    ])
    reference = cases[("main", "plain")]
    lines += ["Spread over the runs, p50 and p99: main point %.0f %% and %.0f %%, the %d runs the"
              % (p50.spread() * 100, p99.spread() * 100, reference.reps),
              "differences are taken from %.0f %% and %.0f %% (above %.0f %% is a warning)." % (
                  tick(reference, "p50_ns").spread() * 100,
                  tick(reference, "p99_ns").spread() * 100, SPREAD_LIMIT * 100), "",
              "No warm-up: the first ticks (cold caches, empty path cache) are in the samples. `max`,",
              "and the p99 of a stage that runs %d times (`monthly`), are single samples."
              % (12 * main.years), ""]
    lines += ["### Phases", ""]
    lines += table(["phase", "p50", "p99", "max"], [
        [entry["phase"]] + [phase(main, entry["phase"], key).ms()
                            for key in ("p50_ns", "p99_ns", "max_ns")]
        for entry in first["phases"]])
    lines += ["### Systems (per run of the stage, not per tick)", ""]
    lines += table(["system", "stage", "runs", "p50", "p99", "max"], [
        [entry["name"], entry["stage"], entry["runs"]]
        + [system(main, entry["name"], entry["stage"], key).ms()
           for key in ("p50_ns", "p99_ns", "max_ns")]
        for entry in first["systems"]])
    effects, chunks = first["effects"], first["chunks"]
    lines += ["### Effects and changed chunks per tick", ""]
    lines += table(["", "p50", "p99", "max", "in all"], [
        ["effects", effects["p50"], effects["p99"], effects["max"], effects["total"]],
        ["chunks changed (of %d)" % chunks["total"], chunks["p50"], chunks["p99"], chunks["max"],
         chunks["changed_total"]],
    ])
    memory = first["memory"]
    lines += ["### Memory after the run", "",
              "Counted by the engine (data only), then the peak of the whole process.", ""]
    rows = []
    for entry in memory["tables"]:
        index = sum(item["bytes"] for item in entry["indexes"])
        rows.append(["table " + entry["name"], entry["rows"], mib(entry["column_bytes"]),
                     mib(index)])
    logs = memory["logs"]
    rows.append(["event queue", memory["queue"]["events"], mib(memory["queue"]["bytes"]), "-"])
    rows.append(["command log", logs["command_records"], mib(logs["command_bytes"]), "-"])
    rows.append(["tick hash log", logs["tick_hashes"], mib(logs["tick_hash_bytes"]), "-"])
    rows.append(["counted total", "-", mib(memory["total_bytes"]), "-"])
    rows.append(["process peak RSS", "-", mib(rss(main).mid), "-"])
    lines += table(["item", "rows", "MiB", "index MiB"], rows)
    lines += ["Final hash: `%s` (the same in every run of this world)." % first["final_hash"], ""]
    return lines


def loaded_section(cases):
    loaded = cases[("loaded", "bench")]
    p50, p99, worst = (tick(loaded, key) for key in ("p50_ns", "p99_ns", "max_ns"))
    ai = ai_decide(loaded)
    strategy = system(loaded, "ai.strategy", "decide", "p50_ns", required=True)
    lines = ["## Main point with the ai and knowledge loads, %d year(s), %d runs"
             % (loaded.years, loaded.reps), "",
             "`--with ai,knowledge`: every actor gives five orders a month and reads the world as",
             "old news; six columns are sampled. Milliseconds, median of the runs",
             "(lowest-highest). `AI Decide` is the `ai` system's Decide stage, per run. The other",
             "system of the load, `ai.strategy` (the quarterly goals), is listed below it and is",
             "in no verdict.", ""]

    def row(label, value, budget):
        return [label, value.ms(), "%g" % (budget / 1e6),
                "within" if value.mid <= budget else "OVER"]

    lines += table(["tick", "measured", "budget", "verdict"], [
        row("p50", p50, BUDGET_P50_NS), row("p99", p99, BUDGET_P99_NS),
        row("AI Decide p50", ai, BUDGET_AI_P50_NS),
        ["ai.strategy Decide p50", strategy.ms(), "-", "-"],
        ["max", worst.ms(), "-", "-"],
    ])
    first = loaded.runs[0]["result"]
    lines += ["### Phases", ""]
    lines += table(["phase", "p50", "p99", "max"], [
        [entry["phase"]] + [phase(loaded, entry["phase"], key).ms()
                            for key in ("p50_ns", "p99_ns", "max_ns")]
        for entry in first["phases"]])
    lines += ["### Systems (per run of the stage, not per tick)", "",
              "A `knowledge:` system runs every day and writes a frame every fourth one.", ""]
    lines += table(["system", "stage", "runs", "p50", "p99", "max"], [
        [entry["name"], entry["stage"], entry["runs"]]
        + [system(loaded, entry["name"], entry["stage"], key).ms()
           for key in ("p50_ns", "p99_ns", "max_ns")]
        for entry in first["systems"]])
    memory = first["memory"]
    lines += ["### Memory after the run", ""]
    rows = []
    for entry in memory["tables"]:
        index = sum(item["bytes"] for item in entry["indexes"])
        rows.append(["table " + entry["name"], entry["rows"], mib(entry["column_bytes"]),
                     mib(index)])
    rows.append(["counted total", "-", mib(memory["total_bytes"]), "-"])
    rows.append(["process peak RSS", "-", mib(rss(loaded).mid), "-"])
    lines += table(["item", "rows", "MiB", "index MiB"], rows)
    lines += ["Final hash: `%s` (the same in every run of this world)." % first["final_hash"], ""]
    return lines


def economy_section(cases):
    economy, base = cases[("economy", "bench")], cases[("economy-base", "bench")]
    p50, p99, worst = (tick(economy, key) for key in ("p50_ns", "p99_ns", "max_ns"))
    total = minus(cost(p50), cost(tick(base, "p50_ns")))
    lines = ["## Point with the economy load, %d year(s), %d runs" % (economy.years, economy.reps),
             "",
             "`--with ai,knowledge,economy --without monthly --cohorts 0`. `economy total` is the",
             "p50 tick of this point minus that of the same world without `economy`. Milliseconds,",
             "median of the runs (lowest-highest).", ""]

    def row(label, mid, shown, budget):
        return [label, shown, "%g" % (budget / 1e6), "within" if mid <= budget else "OVER"]

    lines += table(["tick", "measured", "budget", "verdict"], [
        row("p50", p50.mid, p50.ms(), BUDGET_P50_NS),
        row("p99", p99.mid, p99.ms(), BUDGET_P99_NS),
        row("economy total p50", total[0],
            "%.2f (%.2f-%.2f)" % tuple(part / 1e6 for part in total), BUDGET_ECONOMY_P50_NS),
        ["max", worst.ms(), "-", "-"],
    ])
    first = economy.runs[0]["result"]
    failed = first.get("row_failures") or []
    if failed:
        fail("rows failed in the economy run: %s" % failed)
    lines += ["### Phases, without and with the economy", ""]
    rows = []
    for entry in first["phases"]:
        name = entry["phase"]
        a, b = phase(base, name, "p50_ns"), phase(economy, name, "p50_ns")
        rows.append([name, a.ms(), b.ms(), "%+.2f" % ((b.mid - a.mid) / 1e6),
                     phase(base, name, "p99_ns").ms(), phase(economy, name, "p99_ns").ms()])
    lines += table(["phase", "p50 without", "p50 with", "difference", "p99 without", "p99 with"],
                   rows)
    lines += ["### Systems of the economy (per run of the stage, not per tick)", ""]
    lines += table(["system", "stage", "runs", "p50", "p99", "max"], [
        [entry["name"], entry["stage"], entry["runs"]]
        + [system(economy, entry["name"], entry["stage"], key).ms()
           for key in ("p50_ns", "p99_ns", "max_ns")]
        for entry in first["systems"]
        if entry["name"] in ("market", "knowledge:census", "knowledge:market_good")])
    lines += ["### Snapshot not held and held", "",
              "`run --measure` alone, and inside the host, which holds the snapshot of the last",
              "tick while the next one runs.", ""]
    rows = []
    for key, label in (("p50_ns", "tick p50"), ("p99_ns", "tick p99"), ("max_ns", "tick max")):
        for kind, how in (("plain", "not held"), ("held", "held")):
            a = tick(cases[("economy-base", kind)], key)
            b = tick(cases[("economy", kind)], key)
            rows.append([label, how, a.ms(), b.ms(), "%+.2f" % ((b.mid - a.mid) / 1e6)])
    lines += table(["", "snapshot", "without economy", "with economy", "economy total"], rows)
    lines += ["### Memory after the run", ""]
    rows = []
    for entry in first["memory"]["tables"]:
        if entry["name"].split("_")[0] in ("market", "pop", "workplace", "census", "treasury",
                                           "ledger"):
            rows.append(["table " + entry["name"], entry["rows"], mib(entry["column_bytes"]),
                         mib(sum(item["bytes"] for item in entry["indexes"]))])
    for case, label in ((base, "without economy"), (economy, "with economy")):
        memory = case.runs[0]["result"]["memory"]
        rows.append(["counted total " + label, "-", mib(memory["total_bytes"]), "-"])
        rows.append(["process peak RSS " + label, "-", mib(rss(case).mid), "-"])
    lines += table(["item", "rows", "MiB", "index MiB"], rows)
    lines += ["Final hash: `%s` (the same in every run of this world)." % first["final_hash"], ""]
    return lines


def optional_section(cases):
    main = cases[("main", "plain")]
    lines = ["## The ai and knowledge loads one by one", "",
             "What each adds to a tick of the main point (`run --measure`). Milliseconds, peak RSS",
             "in MiB. Without `knowledge` the actors read the world as it is. `held` is the run",
             "with both loads and a held snapshot.", ""]
    rows = []
    for label, name, kind in (("neither", "main", "plain"), ("ai", "with-ai", "plain"),
                              ("knowledge", "with-knowledge", "plain"),
                              ("ai, knowledge", "loaded", "plain"),
                              ("ai, knowledge, held", "loaded", "held")):
        case = cases[(name, kind)]
        rows.append([
            label, tick(case, "p50_ns").ms(), tick(case, "p99_ns").ms(),
            "%+.2f" % ((tick(case, "p50_ns").mid - tick(main, "p50_ns").mid) / 1e6),
            "%+.2f" % ((tick(case, "p99_ns").mid - tick(main, "p99_ns").mid) / 1e6),
            "%+.1f" % ((rss(case).mid - rss(main).mid) / 1048576)])
    return lines + table(["loads on", "tick p50", "tick p99", "p50 change", "p99 change",
                          "peak RSS change"], rows)


def loaded_save_section(save):
    lines = ["## Save and load with the ai and knowledge loads", "",
             "As in `Save and load`. The load also builds the news matrix of the map, which a",
             "process does once; the write does not.", ""]
    return lines + table(["item", "value"], [
        ["save size after a year (MiB)", mib(save["bytes"])],
        ["load", "%.0f (%.0f-%.0f)" % save["load_ms"]],
        ["encode and write", "%.0f (%.0f-%.0f)" % save["write_ms"]],
        ["peak RSS of a load (MiB)", mib(save["load_rss"])],
    ])


# What the release tests print that the summary keeps.
TEST_LINES = re.compile(r"per column|^relation:|^full hash|^turns of|^candidates ")
RELEASE_TESTS = [
    ("Sampling a frame of 30,000 rows (`parva_sim`, the columns on their own)",
     ["-p", "parva_sim", "--test", "knowledge"]),
    ("Full hash, turns and candidates of a year (`stress`)",
     ["-p", "stress", "--test", "loaded"]),
]


def release_tests():
    """What no command reports. A test that cannot run is noted, not fatal."""
    lines = []
    for title, which in RELEASE_TESTS:
        command = (["cargo", "test", "--release", "--locked", "--offline"] + which
                   + ["--", "--ignored", "--nocapture"])
        note("running " + " ".join(command))
        done = subprocess.run(command, cwd=REPO, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        found = [line for line in done.stdout.decode("utf-8", "replace").splitlines()
                 if TEST_LINES.search(line)]
        lines += ["## " + title, ""]
        if done.returncode != 0 or not found:
            note(done.stderr.decode("utf-8", "replace")[-2000:])
            lines += ["**Not measured:** `%s` failed. If a crate is missing from the cargo cache,"
                      % " ".join(command),
                      "run `cargo fetch --locked` once (it uses the network) and run it again.", ""]
        else:
            lines += ["```"] + found + ["```", ""]
    return lines


def held_section(cases):
    plain, held = cases[("main", "plain")], cases[("main", "held")]
    lines = ["## Snapshot not held and held", "",
             "`run --measure` alone, and the same run inside the host, which holds the snapshot of",
             "the last tick while the next one runs (copy on write). Milliseconds.", ""]
    rows = []
    for key, label in (("p50_ns", "tick p50"), ("p99_ns", "tick p99"), ("max_ns", "tick max")):
        a, b = tick(plain, key), tick(held, key)
        rows.append([label, a.ms(), b.ms(), "%+.2f" % ((b.mid - a.mid) / 1e6)])
    for entry in plain.runs[0]["result"]["metrics"]["systems"]:
        a = system(plain, entry["name"], entry["stage"], "p99_ns")
        b = system(held, entry["name"], entry["stage"], "p99_ns")
        rows.append(["%s %s p99" % (entry["name"], entry["stage"]), a.ms(), b.ms(),
                     "%+.2f" % ((b.mid - a.mid) / 1e6)])
    rows.append(["peak RSS (MiB)", mib(rss(plain).mid), mib(rss(held).mid),
                 "%+.1f" % ((rss(held).mid - rss(plain).mid) / 1048576)])
    return lines + table(["", "not held", "held", "difference"], rows)


def held_cost(cases, name, key):
    return (tick(cases[(name, "held")], key).mid - tick(cases[(name, "plain")], key).mid)


def queue_section(cases, names):
    lines = ["## Queue length", "",
             "Milliseconds. Tick times are of `run --measure`; `events` and `hash` are phases of the",
             "`bench` run; `held - not held` is what a held snapshot adds to a tick (`-`: not run).",
             ""]
    rows = []
    for queued, name in names:
        bench, plain = cases[(name, "bench")], cases[(name, "plain")]
        held = ["-", "-"]
        if (name, "held") in cases:
            held = ["%+.2f" % (held_cost(cases, name, key) / 1e6) for key in ("p50_ns", "p99_ns")]
        rows.append([
            queued, tick(plain, "p50_ns").ms(), tick(plain, "p99_ns").ms(),
            phase(bench, "events", "p50_ns").ms(), phase(bench, "hash", "p50_ns").ms()]
            + held
            + [mib(bench.runs[0]["result"]["memory"]["queue"]["bytes"]), mib(rss(plain).mid)])
    return lines + table(["queued", "tick p50", "tick p99", "events p50", "hash p50",
                          "held - not held p50", "held - not held p99", "queue MiB",
                          "peak RSS MiB"], rows)


def loads_section(cases, names):
    main = cases[("main", "plain")]
    lines = ["## One load switched off", "",
             "What the tick loses with each load off (`run --measure`; negative is cheaper than the",
             "main point). Milliseconds, peak RSS in MiB. `scatter` is not switched off: its two",
             "stages cost about 0.01 ms, far below the difference between two runs.", ""]
    rows = []
    for load, name in names:
        off = cases[(name, "plain")]
        rows.append([
            load, tick(off, "p50_ns").ms(), tick(off, "p99_ns").ms(),
            "%+.2f" % ((tick(off, "p50_ns").mid - tick(main, "p50_ns").mid) / 1e6),
            "%+.2f" % ((tick(off, "p99_ns").mid - tick(main, "p99_ns").mid) / 1e6),
            "%+.1f" % ((rss(off).mid - rss(main).mid) / 1048576)])
    return lines + table(["without", "tick p50", "tick p99", "p50 change", "p99 change",
                          "peak RSS change"], rows)


def save_section(save, cases):
    held, autosave = cases[("main", "held")], cases[("main", "autosave")]
    lines = ["## Save and load", "",
             "Times are of whole processes, so write and load are differences: load = `run",
             "--from-save --ticks 0` minus `validate`; write = the same with `--save-out` minus",
             "without. Median of %d runs (lowest-highest), milliseconds." % SAVE_REPS, ""]
    lines += table(["item", "value"], [
        ["save size after a year (MiB)", mib(save["bytes"])],
        ["load", "%.0f (%.0f-%.0f)" % save["load_ms"]],
        ["encode and write", "%.0f (%.0f-%.0f)" % save["write_ms"]],
        ["peak RSS of a load (MiB)", mib(save["load_rss"])],
    ])
    saves = autosave.runs[0]["result"]["autosave"]
    rows = []
    for key, label in (("p50_ns", "tick p50"), ("p99_ns", "tick p99"), ("max_ns", "tick max")):
        a, b = tick(held, key), tick(autosave, key)
        rows.append([label, a.ms(), b.ms(), "%+.2f" % ((b.mid - a.mid) / 1e6)])
    # Old autosaves are rotated away, so the newest number says how many were written.
    numbers = [int(found) for entry in saves["saves"]
               for found in re.findall(r"(\d+)", os.path.basename(entry["path"]))]
    lines += ["An autosave every %d ticks (%d written, %d failed in the first run), against the"
              % (AUTOSAVE_INTERVAL, max(numbers, default=0), len(saves["failures"])),
              "host run without it:", ""]
    return lines + table(["", "no autosave", "autosave", "difference"], rows)


# A cost is (median, lowest, highest) in nanoseconds.

def cost(stat_):
    return (stat_.mid,) + stat_.usual()


def plus(a, b):
    return tuple(x + y for x, y in zip(a, b))


def minus(a, b):
    """The difference of two measurements, as wide as their repetitions allow."""
    return (a[0] - b[0], a[1] - b[2], a[2] - b[1])


def share_band(value, p99):
    """The share of the p99 tick, with the lowest and highest it may be."""
    mid, low, high = (part / p99 for part in value)
    return mid, min(low, mid - SHARE_MARGIN), max(high, mid + SHARE_MARGIN)


def verdict(values, p99):
    """`candidate` when one measure reaches the threshold beyond its uncertainty,
    `borderline` when the threshold lies within the uncertainty of one, else `no`."""
    bands = [share_band(value, p99) for value in values]
    if any(low >= THRESHOLD for _, low, _ in bands):
        return "**candidate**"
    if any(high >= THRESHOLD for _, _, high in bands):
        return "**borderline**"
    return "no"


def candidate_section(cases):
    main = cases[("main", "bench")]
    p99 = tick(main, "p99_ns").mid
    plain, held = cases[("main", "plain")], cases[("main", "held")]

    def held_diff(name, key):
        return minus(cost(tick(cases[(name, "held")], key)), cost(tick(cases[(name, "plain")], key)))

    def saved(name):
        return minus(cost(tick(plain, "p99_ns")), cost(tick(cases[(name, "plain")], "p99_ns")))

    def stage(name, which, key="p50_ns"):
        return cost(system(main, name, which, key))

    def a_phase(name):
        return cost(phase(main, name, "p99_ns"))

    monthly = saved("without-monthly")
    queue_copy = minus(held_diff("main", "p50_ns"), held_diff("queue-0", "p50_ns"))
    march_index = minus(held_diff("main", "p50_ns"), held_diff("without-march", "p50_ns"))
    column_copies = minus(cost(system(held, "monthly", "effects", "p50_ns")),
                          cost(system(plain, "monthly", "effects", "p50_ns")))
    # (item, how it is measured, cost, load off, p99 saved, whether that decides). A part of a
    # load shows what the whole load saves, but only its own cost decides.
    items = [
        ("monthly column writes (the whole load)", "monthly decide + effects p50",
         plus(stage("monthly", "decide"), stage("monthly", "effects")), "monthly", monthly, True),
        ("- apply the effects (one per chunk of cohorts)", "monthly effects p50",
         stage("monthly", "effects"), "monthly", monthly, False),
        ("- build the effects (the cohort ids of each chunk)", "monthly decide p50",
         stage("monthly", "decide"), "monthly", monthly, False),
        ("- apply phase in all", "apply phase p99", a_phase("apply"), "monthly", monthly, False),
        ("- world hash", "hash phase p99", a_phase("hash"), "monthly", monthly, False),
        ("route search (path cache misses)", "routes decide p50",
         stage("routes", "decide"), "paths", saved("without-paths"), True),
        ("commands: world clone per command, index copy", "commands phase p99",
         a_phase("commands"), "commands", saved("without-commands"), True),
        ("events: handlers and rescheduling", "events phase p99",
         a_phase("events"), "events (0 queued)", saved("queue-0"), True),
        ("march: moves and location index", "march decide + effects p50",
         plus(stage("march", "decide"), stage("march", "effects")),
         "march", saved("without-march"), True),
        ("held snapshot: all copy on write", "held - not held, tick p99",
         held_diff("main", "p99_ns"), None, None, False),
        ("held snapshot: column copies in the monthly apply", "held - not held, stage p50",
         column_copies, None, None, False),
        ("held snapshot: event queue copy", "(held - not held) minus with no queue, p50",
         queue_copy, None, None, False),
        ("held snapshot: location index copy", "(held - not held) minus without march, p50",
         march_index, None, None, False),
    ]
    lines = ["## Candidates against the %d %% threshold" % (THRESHOLD * 100), "",
             "Two measures per item, both as a share of the main point's p99 tick (%.2f ms): what"
             % (p99 / 1e6),
             "the stage or phase takes, and what the p99 tick loses with its load switched off. An",
             "item is a candidate when either reaches the threshold, and borderline when the",
             "threshold lies within the uncertainty of one (the spread of the runs, the fastest and",
             "slowest of five left out, and at least %d points either way). For a part of a load"
             % (SHARE_MARGIN * 100),
             "(`-`), the load-off number is that of the",
             "whole load and only its own cost decides. Items overlap; the shares do not add up.", ""]
    rows = []
    for item, how, value, load, off, decides in items:
        deciding = [value] + ([off] if decides else [])
        row = [item, how, "%.2f" % (value[0] / 1e6), "%.0f %%" % (value[0] / p99 * 100)]
        if load is None:
            row += ["-", "-", "-"]
        else:
            row += [load + ("" if decides else " (whole load)"), "%.2f" % (off[0] / 1e6),
                    "%.0f %%" % (off[0] / p99 * 100)]
        rows.append(row + [verdict(deciding, p99)])
    lines += table(["item", "measured as", "ms", "share", "load off", "p99 saved ms", "share",
                    "verdict"], rows)
    lines += ["The typical tick (p50, %.2f ms of a %.0f ms budget) is mostly: route search %.2f ms, "
              "commands %.2f ms, world hash %.2f ms." % (
                  tick(main, "p50_ns").mid / 1e6, BUDGET_P50_NS / 1e6,
                  system(main, "routes", "decide", "p50_ns").mid / 1e6,
                  phase(main, "commands", "p50_ns").mid / 1e6,
                  phase(main, "hash", "p50_ns").mid / 1e6), ""]
    return lines


NOT_MEASURED = [
    "## What the engine cannot report today", "",
    "- Time and bytes of one search tree: no counter; the `routes` system time (nearly every",
    "  query misses) and the RSS change without `paths` stand in.",
    "- Distance field time and memory: no command calls it.",
    "- Path cache and news matrix bytes: resources are not in the memory report.",
    "- Keyframe memory: the command line never switches the timeline on.",
    "- The copy of the relation index by itself: only as a difference between runs.",
    "- Per tick breakdown of the slowest ticks: `bench` reports percentiles per phase.",
    "- What an autosave does on the tick thread outside the tick (taking the snapshot).", "",
]


def axis_section(title, label, cases, names):
    lines = ["## " + title, "", "Milliseconds, median (lowest-highest).", ""]
    rows = []
    for value, name in names:
        bench = cases[(name, "bench")]
        rows.append([
            value, tick(bench, "p50_ns").ms(), tick(bench, "p99_ns").ms(),
            phase(bench, "apply", "p99_ns").ms(), phase(bench, "hash", "p99_ns").ms(),
            "%+.2f" % (held_cost(cases, name, "p50_ns") / 1e6),
            "%+.2f" % (held_cost(cases, name, "p99_ns") / 1e6),
            mib(bench.runs[0]["result"]["memory"]["total_bytes"]), mib(rss(bench).mid)])
    return lines + table([label, "tick p50", "tick p99", "apply p99", "hash p99",
                          "held - not held p50", "held - not held p99", "counted MiB",
                          "peak RSS MiB"], rows)


def busy_lines(env, loads, disagreeing):
    reasons = []
    cores = env["cores"] or 1
    if loads[0]["load1"] > cores / 2:
        reasons.append("load average %.2f before the start on %d cores" % (loads[0]["load1"], cores))
    seen = [sample for sample in loads if sample["other_cpu_percent"] is not None]
    if seen:
        busiest = max(seen, key=lambda sample: sample["other_cpu_percent"])
        if busiest["other_cpu_percent"] > BUSY_CPU_PERCENT:
            reasons.append("other processes used %.0f %% of a core at %s (%s)" % (
                busiest["other_cpu_percent"], busiest["at"], ", ".join(busiest["top"])))
    if env["power"] and env["power"] != "AC":
        reasons.append("power: " + env["power"])
    if env["low_power"]:
        reasons.append("Low Power Mode (%s)" % power_settings(env))
    reasons += disagreeing
    unknown = []
    if len(seen) < len(loads):
        unknown = ["Whether other processes were busy is unknown in %d of %d samples: `ps` could "
                   "not be read." % (len(loads) - len(seen), len(loads)), ""]
    if reasons:
        return ["**WARNING: do not decide on these numbers, run again on a quiet machine.** "
                + "; ".join(reasons) + ".", ""] + unknown
    if unknown:
        return unknown
    return ["No sign of a busy machine: in the samples taken at the start of each round, other "
            "processes used at most %.0f %% of a core together." % BUSY_CPU_PERCENT, ""]


def power_settings(env):
    return ", ".join("%s %s" % entry for entry in sorted(env["power_settings"].items()))


def build():
    note("building release binaries (the first build takes a few minutes)")
    # The sandbox is built on its own, without its client: what `bench` measures needs none.
    for which in (["-p", "stress", "-p", "parva_cli"],
                  ["-p", "sandbox", "--no-default-features", "--features", "economy"]):
        command = ["cargo", "build", "--release", "--locked", "--offline"] + which
        if subprocess.run(command, cwd=REPO).returncode != 0:
            fail("the build failed. If a crate is missing from the cargo cache, run "
                 "`cargo fetch --locked` once (it uses the network) and start again.")
    metadata = capture(["cargo", "metadata", "--offline", "--locked", "--no-deps",
                        "--format-version", "1"])
    if metadata is None:
        fail("`cargo metadata` failed")
    return json.loads(metadata)["target_directory"]


def check_output(asked):
    """Refused before the build: nothing that is already there is written over."""
    out = os.path.abspath(asked)
    if os.path.exists(out) and (not os.path.isdir(out) or os.listdir(out)):
        fail("--out must be a new or empty directory: " + out)


def output_directory(asked, target):
    if asked is None:
        stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
        asked = os.path.join(target, "measure", "%s-%d" % (stamp, os.getpid()))
    check_output(asked)
    out = os.path.abspath(asked)
    os.makedirs(out, exist_ok=True)
    return out


def save_times(runner, world, name):
    save = runner.path(name + ".prvs")
    written = runner.path(name + "-again.prvs")
    # Nothing of a run may land in the user's own data directory.
    apart = ["--data-dir", runner.path("data-" + name), "--set", "recovery.enabled=false"]
    runner.game(name + ".source", world, ["run", "--years", "1", "--save-out", save] + apart)
    base = ["run", "--ticks", "0", "--from-save", save] + apart
    loads, writes, peaks = [], [], []
    for rep in range(1, SAVE_REPS + 1):
        note("[%s %d/%d]" % (name, rep, SAVE_REPS))
        empty = runner.game("%s.validate.%d" % (name, rep), world, ["validate"])
        read = runner.game("%s.load.%d" % (name, rep), world, base)
        write = runner.game("%s.write.%d" % (name, rep), world,
                            base + ["--save-out", written, "--force"])
        loads.append((read["wall_s"] - empty["wall_s"]) * 1000)
        writes.append((write["wall_s"] - read["wall_s"]) * 1000)
        peaks.append(read["rss_bytes"])
    return {
        "bytes": os.path.getsize(save),
        "load_ms": (median(loads), min(loads), max(loads)),
        "write_ms": (median(writes), min(writes), max(writes)),
        "load_rss": median(peaks),
    }


def main():
    parser = argparse.ArgumentParser(
        prog="measure.sh", description="Measure the engine on the stress world.")
    parser.add_argument("--matrix", action="store_true",
                        help="also change actors, cohorts and provinces one at a time")
    parser.add_argument("--out", metavar="DIR", help="a new or empty directory for the results")
    args = parser.parse_args(sys.argv[2:])
    if args.out is not None:
        check_output(args.out)

    env = environment()
    loads = [load_sample("before the build")]
    target = build()
    out = output_directory(args.out, target)
    binaries = os.path.join(target, "release")
    runner = Runner(*(os.path.join(binaries, name) for name in ("stress", "parva", "sandbox")),
                    out)
    started = time.perf_counter()

    cases = {}

    def add(name, kind, world, years=AXIS_YEARS, reps=AXIS_REPS):
        cases[(name, kind)] = Case(name, kind, world, years, reps)

    add("main", "bench", {}, MAIN_YEARS, MAIN_REPS)
    # The `run` the differences are taken from: a held snapshot and each load off.
    add("main", "plain", {}, reps=MAIN_REPS)
    for kind in ("held", "autosave"):
        add("main", kind, {})
    add("loaded", "bench", LOADED, MAIN_YEARS, MAIN_REPS)
    for kind in ("plain", "held"):
        add("loaded", kind, LOADED)
    for load in ("ai", "knowledge"):
        add("with-" + load, "plain", {"with": load})
    for name, world in (("economy", ECONOMY), ("economy-base", ECONOMY_BASE)):
        add(name, "bench", world, MAIN_YEARS, MAIN_REPS)
        for kind in ("plain", "held"):
            add(name, kind, world)
    for count in THREADS:
        name = "economy-%dt" % count
        cases[(name, "bench")] = Case(name, "bench", ECONOMY, MAIN_YEARS, MAIN_REPS, count)
    for count in SANDBOX_THREADS:
        name = "sandbox-%dt" % count
        cases[(name, "sandbox")] = Case(name, "sandbox", {}, SANDBOX_YEARS, MAIN_REPS, count)
    queue_names = []
    for queued in (0, 1000, MAIN_QUEUE, 100000):
        name = "main" if queued == MAIN_QUEUE else "queue-%d" % queued
        queue_names.append((queued, name))
        if name != "main":
            add(name, "bench", {"queue": queued})
            add(name, "plain", {"queue": queued})
            # 1,000 queued events cost too little for a held snapshot to show.
            if queued != 1000:
                add(name, "held", {"queue": queued})
    load_names = []
    for load in ("monthly", "paths", "march", "commands"):
        name = "without-" + load
        load_names.append((load, name))
        add(name, "plain", {"without": load})
    load_names.append(("events (0 queued)", "queue-0"))
    add("without-march", "held", {"without": "march"})

    axes = []
    if args.matrix:
        # The axes compare `bench` runs of one length, the main point's included.
        add("main-1y", "bench", {}, reps=MAIN_REPS)
        for kind in ("plain", "held"):
            cases[("main-1y", kind)] = cases[("main", kind)]

        def axis(title, label, key, values, fixed, main_value):
            names = []
            for value in values:
                if value == main_value:
                    names.append((value, "main-1y"))
                    continue
                name = "%s-%s" % (key, value)
                world = dict(fixed)
                if key == "provinces":
                    world["provinces"] = value
                    world["profile"] = "s%dk" % (value // 1000)
                else:
                    world[key] = value
                for kind in ("bench", "plain", "held"):
                    if (name, kind) not in cases:
                        add(name, kind, world)
                names.append((value, name))
            axes.append((title, label, names))

        axis("Actors", "actors", "actors", (50, 200, 1000), {}, 1000)
        axis("Cohorts", "cohorts", "cohorts", (0, 10000, 100000, 200000), {}, 100000)
        # 1,000 actors do not fit on the 1,000 province map, so this axis has 200 throughout.
        axis("Provinces (200 actors, 100,000 cohorts, 10,000 queued)", "provinces",
             "provinces", (1000, 5000, 10000, 30000),
             {"actors": 200, "cohorts": 100000, "queue": MAIN_QUEUE}, None)

    ordered = list({id(case): case for case in cases.values()}.values())
    run_cases(runner, ordered, loads, "run")
    save = save_times(runner, {}, "save")
    loaded_save = save_times(runner, LOADED, "loaded-save")
    loads.append(load_sample("after the last run"))
    check_hashes(ordered)
    tests = release_tests()

    env["seconds_measuring"] = round(time.perf_counter() - started)
    env["matrix"] = args.matrix
    env["load"] = loads
    with open(os.path.join(out, "environment.json"), "w") as handle:
        json.dump(env, handle, indent=2)

    lines = ["# Stress world measurement", ""]
    lines += busy_lines(env, loads, disagreements(cases))
    lines += table(["", ""], [
        ["date", env["date"]], ["CPU", "%s, %s cores" % (env["cpu"], env["cores"])],
        ["OS", env["os"]],
        ["power", ", ".join(part for part in (env["power"], power_settings(env)) if part)
         or "unknown"],
        ["rustc", env["rustc"]],
        ["commit", "%s, %s uncommitted file(s)" % (
            env["commit"] or "unknown",
            "?" if env["uncommitted_files"] is None else env["uncommitted_files"])],
        ["load average", "%.2f before, %.2f after" % (loads[0]["load1"], loads[-1]["load1"])],
        ["measuring took", "%d s" % env["seconds_measuring"]],
    ])
    lines += economy_section(cases)
    lines += threads_section(cases)
    lines += main_section(cases)
    lines += loaded_section(cases)
    lines += optional_section(cases)
    lines += candidate_section(cases)
    lines += held_section(cases)
    lines += queue_section(cases, queue_names)
    lines += loads_section(cases, load_names)
    lines += save_section(save, cases)
    lines += loaded_save_section(loaded_save)
    lines += tests
    for title, label, names in axes:
        lines += axis_section(title, label, cases, names)
    lines += NOT_MEASURED
    summary = os.path.join(out, "summary.md")
    with open(summary, "w") as handle:
        handle.write("\n".join(lines))

    # Only the directory this script made: maps, saves and scratch data.
    shutil.rmtree(runner.work)

    print("\n".join(lines))
    print("Results: " + out)


main()
PYTHON
