#!/usr/bin/env python3
"""Start the release build, watch it live and restart failed jobs (stdlib and the gh CLI only).

A build that is already running is followed instead of starting another one.

    python3 startbuild.py                 follow the running build, or start one from main
    python3 startbuild.py --ref BRANCH    build another branch
    python3 startbuild.py --new           start from scratch, even if the last run failed on this commit
    python3 startbuild.py --no-start      only follow a running build
    python3 startbuild.py --retries 0     never restart failed jobs

Restarts of jobs for which GitHub found no free machine are not counted against --retries.
"""
import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote

ROOT = Path(__file__).resolve().parent
WORKFLOW = "build.yaml"
JOBS = ("linux", "windows", "macos", "release")
POLL = 5  # seconds
SPINNER = "|/-\\"
FAILED = ("failure", "timed_out", "startup_failure", "action_required")
COLOURS = {"red": 31, "green": 32, "yellow": 33, "cyan": 36, "dim": 2, "bold": 1}
following = False  # a run exists that goes on at GitHub when the script stops


class GhError(Exception):
    pass


def run_cmd(args):
    return subprocess.run(args, cwd=ROOT, capture_output=True, stdin=subprocess.DEVNULL,
                          encoding="utf-8", errors="replace", timeout=60)


def gh(*args, both=False):
    """Run gh and return its stdout (with stderr appended if both is set)."""
    try:
        done = run_cmd(["gh", *args])
    except subprocess.TimeoutExpired:
        raise GhError(f"gh {args[0]} {args[1]}: no answer within 60 s") from None
    except OSError as e:
        raise GhError(f"cannot run gh: {e}") from None
    if done.returncode:
        raise GhError(done.stderr.strip() or f"gh {args[0]} {args[1]} failed")
    return done.stdout + done.stderr if both else done.stdout


def gh_json(*args):
    try:
        return json.loads(gh(*args))
    except ValueError:
        raise GhError(f"gh {args[0]} {args[1]}: unreadable answer") from None


def list_runs():
    runs = gh_json("run", "list", "--workflow", WORKFLOW, "--limit", "20", "--json",
                   "databaseId,status,conclusion,headSha,headBranch,event,createdAt,startedAt,url,attempt")
    return sorted(runs, key=lambda r: r["createdAt"], reverse=True)


def view_run(run_id):
    return gh_json("run", "view", str(run_id), "--json",
                   "status,conclusion,attempt,headSha,url,displayTitle,createdAt,startedAt,jobs")


def version_at(ref):
    text = gh("api", f"repos/{{owner}}/{{repo}}/contents/Cargo.toml?ref={quote(ref)}",
              "-H", "Accept: application/vnd.github.raw")
    found = re.search(r'^version\s*=\s*"([^"]+)"', text, re.M)
    if not found:
        raise GhError(f"no version in Cargo.toml at {ref}")
    return found[1]


def when(text):
    if not text or text.startswith("0001"):
        return None
    return datetime.fromisoformat(text.replace("Z", "+00:00"))


def clock(start, end=None):
    if not start:
        return ""
    secs = max(0, int(((end or datetime.now(timezone.utc)) - start).total_seconds()))
    h, rem = divmod(secs, 3600)
    m, s = divmod(rem, 60)
    return f"{h}:{m:02}:{s:02}" if h else f"{m}:{s:02}"


def look(item):
    """Symbol, colour and state word of a job or a step."""
    if item["status"] == "completed":
        result = item["conclusion"]
        if result == "success":
            return "✓", "green", "done"
        if result in FAILED:
            return "✗", "red", "failed"
        return "–", "dim", result or "finished"
    if item["status"] == "in_progress":
        return "●", "yellow", "running"
    return "○", "dim", "queued"


def unstarted(job):
    """A job that was cancelled before it ran a single step."""
    return job["status"] == "completed" and job["conclusion"] == "cancelled" and not job.get("steps")


def lost_jobs(data):
    """The jobs of a failed run for which GitHub says that it found no machine."""
    if data["status"] != "completed" or data["conclusion"] in ("success", "cancelled"):
        return []
    lost = []
    for job in filter(unstarted, data.get("jobs", [])):
        try:
            notes = gh_json("api", f"repos/{{owner}}/{{repo}}/check-runs/{job['databaseId']}/annotations")
        except GhError:
            continue
        if any("not acquired by runner" in (n.get("message") or "").lower() for n in notes):
            lost.append(job)
    return lost


class View:
    def __init__(self, retries):
        self.tty = sys.stdout.isatty()
        self.colour = self.tty and not os.environ.get("NO_COLOR")
        self.retries, self.used, self.frame = retries, 0, 0
        self.free = 0  # restarts for a missing machine
        self.drawn = []  # widths of the lines of the live view on screen
        self.seen = {}  # what was last printed, without a terminal

    def __enter__(self):
        if self.tty:
            print("\x1b[?25l", end="", flush=True)
        return self

    def __exit__(self, *exc):
        if self.tty:
            print("\x1b[?25h", end="", flush=True)

    def rewind(self):
        """Escape that moves to the top of the live view, also after the terminal got narrower."""
        width = shutil.get_terminal_size().columns
        rows = sum(max(1, -(-n // width)) for n in self.drawn)
        self.drawn = []
        return f"\x1b[{rows}F" if rows else ""

    def say(self, *lines):
        """Print lines that stay in the scrollback, above the live view."""
        if self.tty:
            print(self.rewind() + "\x1b[J", end="")
        stamp = "" if self.tty else time.strftime("%H:%M:%S ")
        for line in lines:
            print(stamp + line)
        sys.stdout.flush()

    def draw(self, run, data, version, silent):
        if self.tty:
            self.redraw(run, data, version, silent)
        else:
            self.changes(data, silent)

    def changes(self, data, silent):
        now = {"github": "No answer from GitHub, trying again" if silent else "GitHub answers again"}
        for job in (data or {}).get("jobs", []):
            lost = unstarted(job) and data["conclusion"] != "cancelled"
            now[job["name"]] = f"{job['name']}: {'no machine' if lost else look(job)[2]}"
            for step in job.get("steps") or []:
                if step["status"] != "queued" and step["status"] != "pending":
                    now[job["name"], step["number"]] = f"{job['name']} / {step['name']}: {look(step)[2]}"
        for key, text in now.items():
            if self.seen.get(key) != text and (key != "github" or silent or key in self.seen):
                self.say(text)
                self.seen[key] = text

    def lines(self, run, data, version, silent):
        """The live view as (drop order, [(text, colour), ...]); higher orders are dropped first."""
        data = data or {}
        jobs = {j["name"]: j for j in data.get("jobs", [])}
        over = data.get("status") == "completed"
        ends = [when(j["completedAt"]) for j in jobs.values()]
        end = max([e for e in ends if e], default=None) if over else None
        title = "  ".join(filter(None, [
            "hdsync build", version, data.get("headSha", run["headSha"])[:7],
            f"attempt {data.get('attempt', run['attempt'])}",
            clock(when(data.get("startedAt")), end)]))
        out = [(0, [(title, "bold")]), (0, [(run["url"], "dim")])]
        names = [*JOBS, *(n for n in jobs if n not in JOBS)]
        width = max(len(n) for n in names)
        broken = any(j["conclusion"] in FAILED for j in jobs.values())
        for name in names:
            job = jobs.get(name)
            if not job:
                text = "not run" if over else "waits for the other jobs" if name == "release" else "queued"
                out.append((0, [("○ ", "dim"), (f"{name:<{width}}  {text}", "dim")]))
                continue
            symbol, colour, state = look(job)
            start, stop = when(job["startedAt"]), when(job["completedAt"])
            if unstarted(job) and data["conclusion"] != "cancelled":
                symbol, colour, state = "✗", "yellow", f"no machine found after {clock(start, stop)}"
                if not over and self.retries and (not broken or self.used < self.retries):
                    state += ", restarts when the run has finished"
            elif state == "queued":
                state = f"waiting for a machine {clock(start)}"
            elif state == "running":
                state = f"running {clock(start)} {SPINNER[self.frame % 4]}"
            elif state == "done":
                state = f"done in {clock(start, stop)}"
            elif state == "failed":
                state = f"failed after {clock(start, stop)}"
                if not over and self.used < self.retries:
                    state += ", restarts when the run has finished"
            out.append((0, [(symbol + " ", colour), (f"{name:<{width}}  {state}", "")]))
            if job["status"] != "in_progress" and job["conclusion"] not in FAILED:
                continue
            for step in job.get("steps") or []:
                symbol, colour, state = look(step)
                took = clock(when(step["startedAt"]), when(step["completedAt"])) if state != "queued" else ""
                order = 0 if state in ("running", "failed") else 1 if state == "queued" else 2
                out.append((order, [("    " + symbol + " ", colour), (f"{step['name']}  {took}", "dim")]))
        if silent:
            out.append((0, [(f"No answer from GitHub, trying again (last good answer {silent} ago)", "red")]))
        free = f"  ·  no machine {self.free}" if self.free else ""
        out.append((0, [(f"restarts {self.used}/{self.retries}{free}  ·  "
                         "Ctrl+C stops watching, the build goes on", "cyan")]))
        return out

    def redraw(self, run, data, version, silent):
        self.frame += 1
        size = shutil.get_terminal_size()
        lines = self.lines(run, data, version, silent)
        height = max(1, size.lines - 1)
        for order in (2, 1):
            for i in range(len(lines) - 1, -1, -1):
                if len(lines) > height and lines[i][0] == order:
                    del lines[i]
        if len(lines) > height:
            lines = lines[:height - 1] + lines[-1:]
        out, widths = [self.rewind()], []
        for _, parts in lines:
            room, text = max(1, size.columns - 1), ""
            for part, colour in parts:
                part = part[:room]
                room -= len(part)
                if part and colour and self.colour:
                    part = f"\x1b[{COLOURS[colour]}m{part}\x1b[0m"
                text += part
            widths.append(max(1, size.columns - 1) - room)
            out.append(text + "\x1b[K\n")
        self.drawn = widths
        print("".join(out) + "\x1b[J", end="", flush=True)


class Poller(threading.Thread):
    """Polls one run; a single thread, so results can never arrive out of order."""

    def __init__(self, run_id):
        super().__init__(daemon=True)
        self.run_id, self.data, self.failing = run_id, None, False
        self.good = datetime.now(timezone.utc)

    def run(self):
        while True:
            try:
                self.data = view_run(self.run_id)
                self.good, self.failing = datetime.now(timezone.utc), False
            except GhError:
                self.failing = True
            time.sleep(POLL)


def report(view, data, lost, note=""):
    """Keep the failed step and log end of every failed job, and the jobs without a machine."""
    for job in data.get("jobs", []):
        if job["conclusion"] not in FAILED:
            continue
        step = next((s["name"] for s in job.get("steps") or [] if s["conclusion"] in FAILED), "unknown")
        try:
            log = gh("api", f"repos/{{owner}}/{{repo}}/actions/jobs/{job['databaseId']}/logs")
            log = re.sub(r"(?m)^\ufeff?\d{4}-\d\d-\d\dT[\d:.]+Z ?", "", log)
            log = re.sub(r"\x1b(\[[0-?]*[ -/]*[@-~]|.)", "", log).replace("\t", "    ")
            rows = re.sub(r"[\x00-\x09\x0b-\x1f\x7f-\x9f\ufeff]", "", log).rstrip().split("\n")
            end = max((i for i, row in enumerate(rows) if "##[error]" in row), default=len(rows) - 1)
            excerpt = rows[max(0, end - 14):end + 1]
        except GhError:
            excerpt = [f"Could not fetch the log, see {job['url']}"]
        view.say("", f"--- {job['name']} failed at step: {step} ---", *excerpt, "")
    for job in lost:
        took = clock(when(job["startedAt"]), when(job["completedAt"]))
        view.say(f"{job['name']}: GitHub found no free machine in {took}{note}")


def restart(run_id, attempt, wait=time.sleep):
    """Rerun the failed jobs; returns the attempt number whose poll results are now stale."""
    error, unchanged = None, True
    for tries in range(4):
        if unchanged:
            try:
                gh("run", "rerun", str(run_id), "--failed")
                return attempt
            except GhError as e:
                error = e
        for _ in range(10):
            wait(1)
        try:
            now = view_run(run_id)
        except GhError:
            unchanged = False  # never rerun without having looked at the run
            continue
        if now["attempt"] > attempt:
            return attempt
        if now["status"] != "completed":
            return attempt - 1
        unchanged = True
    raise GhError(f"could not restart the failed jobs: {error}")


def follow(run, retries, version=None, stale=0):
    global following
    following = True
    if not version:
        try:
            version = version_at(run["headSha"])
        except GhError:
            pass
    poller = Poller(run["databaseId"])
    poller.start()
    data = None
    with View(retries) as view:
        if not view.tty:
            view.say(f"Following {run['url']}")

        def tick(seconds=1):
            silent = clock(poller.good) if poller.failing else ""
            view.draw(run, data, version, silent)
            time.sleep(seconds)

        while True:
            new = poller.data
            if new and new["attempt"] > stale:
                data = new
                if data["status"] == "completed" and data["conclusion"]:
                    result = data["conclusion"]
                    if result in ("success", "cancelled"):
                        break
                    view.draw(run, data, version, "")
                    lost = lost_jobs(data)
                    free = retries and lost and not any(j["conclusion"] in FAILED for j in data["jobs"])
                    report(view, data, lost, f", restarting (time {view.free + 1})" if free else "")
                    if free:
                        view.free += 1
                    elif view.used >= retries:
                        break
                    else:
                        view.used += 1
                        view.say(f"Restarting the failed jobs ({view.used}/{retries})")
                    try:
                        stale = restart(run["databaseId"], data["attempt"], tick)
                    except GhError as e:
                        view.say(str(e))
                        break
            tick()
        view.draw(run, data, version, "")
        finish(view, data, run)


def finish(view, data, run):
    bell = "\a" if view.tty else ""
    ends = [when(j["completedAt"]) for j in data.get("jobs", [])]
    took = clock(when(data["startedAt"]), max([e for e in ends if e], default=None))
    view.drawn = []  # the final view stays on screen
    if data["conclusion"] == "success":
        view.say(f"Build finished in {took}{bell}")
        try:
            version = version_at(data["headSha"])
            view.say(gh_json("release", "view", version, "--json", "url")["url"])
        except GhError:
            pass
        sys.exit(0)
    if data["conclusion"] == "cancelled":
        view.say(f"The run was cancelled, not restarting it.{bell}",
                 "Running the script again restarts what was not finished.", run["url"])
    else:
        failed = ", ".join(j["name"] for j in data.get("jobs", [])
                           if j["conclusion"] in FAILED or unstarted(j))
        view.say(f"Build failed after {took}: {failed or data['conclusion']}{bell}", run["url"])
    sys.exit(1)


def warn_local(sha):
    try:
        dirty = run_cmd(["git", "status", "--porcelain", "--untracked-files=no"])
        head = run_cmd(["git", "rev-parse", "HEAD"])
    except (OSError, subprocess.TimeoutExpired):
        return
    if dirty.returncode == 0 and dirty.stdout.strip():
        print("Warning: there are uncommitted changes, GitHub builds what is pushed")
    if head.returncode == 0 and head.stdout.strip() != sha:
        print("Warning: the local HEAD differs from the remote branch, GitHub builds what is pushed")


def confirm_release(version):
    try:
        gh("release", "view", version, "--json", "tagName")
    except GhError as e:
        if "release not found" in str(e).lower():
            return
        raise
    question = f"Version {version} is already released, building again replaces its files. Continue? [y/N] "
    answer = ""
    if sys.stdin and sys.stdin.isatty():
        try:
            answer = input(question)
        except EOFError:
            print()
    else:
        print(question + "no (not interactive)")
    if answer.strip().lower() not in ("y", "yes"):
        sys.exit(1)


def dispatch(ref, known):
    """Start one new run and return it; it is never started a second time."""
    global following
    output = gh("workflow", "run", WORKFLOW, "--ref", ref, both=True)
    following = True
    found = re.search(r"/actions/runs/(\d+)", output)
    deadline = time.monotonic() + 60
    while time.monotonic() < deadline:
        try:
            if found:
                run_id = int(found[1])
                return {"databaseId": run_id, **view_run(run_id)}
            for run in list_runs():
                if run["event"] == "workflow_dispatch" and run["databaseId"] not in known:
                    return run
        except GhError:
            pass
        time.sleep(2)
    raise GhError("the build was started but its run could not be found, "
                  "run the script again to follow it")


def follow_active(retries):
    """Follow the running build if there is one (and never return), else return the known runs."""
    runs = list_runs()
    active = [r for r in runs if r["status"] != "completed"]
    if active:
        print(f"A build is already running, following it: {active[0]['url']}")
        for other in active[1:]:
            print(f"Also running: {other['url']}")
        follow(active[0], retries)
    return runs


def start(args):
    runs = follow_active(args.retries)
    if args.no_start:
        print("No build is running.")
        return
    sha = gh("api", f"repos/{{owner}}/{{repo}}/commits/{quote(args.ref)}", "--jq", ".sha").strip()
    last = runs[0] if runs else None
    if last and last["headSha"] == sha and last["conclusion"] != "success" and not args.new:
        print(f"The last run of this commit did not succeed, restarting its failed jobs: {last['url']}\n"
              "Finished builds are kept; --new starts from scratch.")
        try:
            data = view_run(last["databaseId"])
            report(View(args.retries), data, lost_jobs(data))
        except GhError:
            pass
        follow(last, args.retries, stale=restart(last["databaseId"], last["attempt"]))
    version = version_at(sha)
    print(f"Version {version}, branch {args.ref}, commit {sha[:7]}")
    warn_local(sha)
    confirm_release(version)
    runs = follow_active(args.retries)  # the question above can wait for a long time
    print("Starting the build")
    follow(dispatch(args.ref, {r["databaseId"] for r in runs}), args.retries, version)


def main():
    p = argparse.ArgumentParser(description="Start the release build, watch it and restart failed jobs.")
    p.add_argument("--ref", default="main", metavar="BRANCH", help="branch to build (default: main)")
    p.add_argument("--new", action="store_true",
                   help="start a fresh run even if the last one failed on the same commit")
    p.add_argument("--no-start", action="store_true", help="only follow a build that is already running")
    p.add_argument("--retries", type=int, default=3, metavar="N",
                   help="how many times failed jobs are restarted (default: 3, 0 = never); "
                        "restarts for a missing machine are not counted")
    args = p.parse_args()
    if os.name == "nt":
        os.system("")  # enables ANSI escapes
    for stream in (sys.stdout, sys.stderr):
        stream.reconfigure(encoding="utf-8", errors="replace")
    try:
        if not shutil.which("gh"):
            print("The GitHub CLI (gh) is not installed: https://cli.github.com")
            sys.exit(2)
        try:
            gh("auth", "token")
        except GhError:
            print("gh is not logged in, run: gh auth login")
            sys.exit(2)
        start(args)
    except GhError as e:
        sys.exit(f"Error: {e}")
    except KeyboardInterrupt:
        print("\nStopped watching.")
        if following:
            print("The build goes on at GitHub; run the script again to follow it.")
        sys.exit(130)


if __name__ == "__main__":
    main()
