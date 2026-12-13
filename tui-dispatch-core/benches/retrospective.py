#!/usr/bin/env python3
"""Reproduce roadmap 01–03 benchmarks at each implementation and its parent.

Builds isolated git archives first, then runs their release executables sequentially.
Never changes a checkout, index, or production source. Requires cached dependencies
unless --online is supplied. Run from any directory; see retrospective.md for scope.
"""
import argparse
from collections import defaultdict
from datetime import datetime, timezone
import difflib
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[2]
BENCHES = ROOT / "tui-dispatch-core" / "benches"
ITEMS = {
    "01": ("ad80284fa3b916e49c5e3b4d7c1339523b862e31", "roadmap_lifecycle", [
        ("minimal", "tasks,subscriptions"), ("debug", "debug,tasks,subscriptions")]),
    "02": ("cd036d1196b9ee4964266c7a0a5de2d3cfb091e9", "roadmap_keybindings", [
        ("minimal", ""), ("serde", "serde")]),
    "03": ("61a1a8725ff6c3088ff3871d164955cb7214baf7", "roadmap_runtime", [
        ("minimal", ""), ("production", "tasks,subscriptions"),
        ("tracking", "tasks,subscriptions,testing-time"),
        ("debug", "debug,tasks,subscriptions"),
        ("debug-tracking", "debug,tasks,subscriptions,testing-time")]),
}
BRIDGE = '''//! Benchmark-only input seam for the pre-item-03 archive.
use std::sync::{Mutex, OnceLock};
use tokio::sync::{mpsc::UnboundedSender, oneshot};
use tokio_util::sync::CancellationToken;
use crate::RawEvent;
type Probe = oneshot::Sender<UnboundedSender<RawEvent>>;
static PROBE: OnceLock<Mutex<Option<Probe>>> = OnceLock::new();
pub fn set(probe: Probe) { *PROBE.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(probe); }
pub fn spawn(tx: UnboundedSender<RawEvent>, cancel: CancellationToken) -> tokio::task::JoinHandle<()> {
    PROBE.get().unwrap().lock().unwrap().take().unwrap().send(tx).unwrap();
    tokio::spawn(async move { cancel.cancelled().await; })
}
'''


def command(args, cwd=ROOT):
    return subprocess.check_output(args, cwd=cwd, text=True).strip()


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def environment():
    info = {"measured_at_utc": datetime.now(timezone.utc).isoformat(),
            "host": platform.platform(), "machine": platform.machine(),
            "rustc": command(["rustc", "-Vv"]), "cargo": command(["cargo", "-V"]),
            "checkout_head": command(["git", "rev-parse", "HEAD"]),
            "root_lock_sha256": digest(ROOT / "Cargo.lock"),
            "benchmark_sha256": {str(p.relative_to(ROOT)): digest(p) for p in [
                Path(__file__).resolve(), *sorted(BENCHES.glob("roadmap_*.rs")),
                *sorted((BENCHES / "retrospective_support").glob("*.rs"))]}}
    for key in ["hw.model", "hw.memsize", "hw.ncpu", "machdep.cpu.brand_string"]:
        result = subprocess.run(["sysctl", "-n", key], text=True, capture_output=True)
        info[key] = result.stdout.strip() if result.returncode == 0 else result.stderr.strip()
    return info


def prepare(directory, revision, bench, item, phase, results):
    directory.mkdir(parents=True)
    archive = subprocess.Popen(["git", "archive", revision], cwd=ROOT, stdout=subprocess.PIPE)
    unpack = subprocess.run(["tar", "-x", "-C", str(directory)], stdin=archive.stdout)
    archive.stdout.close()
    if archive.wait() or unpack.returncode:
        raise RuntimeError(f"archive failed: {revision}")
    shutil.copy2(ROOT / "Cargo.lock", directory / "Cargo.lock")
    core = directory / "tui-dispatch-core"
    (core / "benches").mkdir(exist_ok=True)
    shutil.copy2(BENCHES / f"{bench}.rs", core / "benches" / f"{bench}.rs")
    shutil.copytree(BENCHES / "retrospective_support", core / "benches" / "retrospective_support")
    with (core / "Cargo.toml").open("a") as stream:
        stream.write(f'\n[[bench]]\nname = "{bench}"\nharness = false\n')
    if item == "03" and phase == "before":
        path = core / "src/runtime/core.rs"
        original = path.read_text()
        old = '''let _handle = spawn_event_poller(
            event_tx,
            self.poller_config.poll_timeout,
            self.poller_config.loop_sleep,
            cancel_token.clone(),
        );'''
        if original.count(old) != 1:
            raise RuntimeError("historical event-source patch no longer matches exactly")
        changed = original.replace(old, "let _handle = crate::__retrospective::spawn(event_tx, cancel_token.clone());")
        changed = changed.replace("process_raw_event, spawn_event_poller,", "process_raw_event,")
        path.write_text(changed)
        library = core / "src/lib.rs"
        lib_original = library.read_text()
        lib_changed = lib_original + "\n#[doc(hidden)]\npub mod __retrospective;\n"
        library.write_text(lib_changed)
        (core / "src/__retrospective.rs").write_text(BRIDGE)
        patch = "".join(difflib.unified_diff(original.splitlines(True), changed.splitlines(True),
                                           fromfile="a/tui-dispatch-core/src/runtime/core.rs", tofile="b/tui-dispatch-core/src/runtime/core.rs"))
        patch += "".join(difflib.unified_diff(lib_original.splitlines(True), lib_changed.splitlines(True),
                                            fromfile="a/tui-dispatch-core/src/lib.rs", tofile="b/tui-dispatch-core/src/lib.rs"))
        patch += "".join(difflib.unified_diff([], BRIDGE.splitlines(True), fromfile="/dev/null", tofile="b/tui-dispatch-core/src/__retrospective.rs"))
        (results / "legacy-source.patch").write_text(patch)


def build(directory, target, output, bench, features, cfg, online, log):
    # Cargo can reuse a same-name/version local crate across archives when their
    # preserved commit mtimes predate the shared fingerprint. Keep dependencies
    # cached, but force this crate to rebuild so a baseline cannot link stale code.
    subprocess.run(["cargo", "clean", "-p", "tui-dispatch-core", "--release",
                    "--target-dir", str(target), "--offline"], cwd=directory,
                   check=True, capture_output=True, text=True)
    args = ["cargo", "rustc", "-p", "tui-dispatch-core", "--profile", "bench", "--bench", bench,
            "--target-dir", str(target), "--no-default-features", "--message-format=json"]
    if features:
        args += ["--features", features]
    if not online:
        args.append("--offline")
    if cfg:
        args += ["--", "--cfg", cfg]
    env = os.environ.copy()
    # Respect the user's environment, but don't let a shared target-dir override
    # isolation or add encoded flags behind the recorded command's back.
    process = subprocess.run(args, cwd=directory, text=True, capture_output=True, env=env)
    artifacts = [json.loads(line) for line in process.stdout.splitlines() if line.startswith("{")]
    log.write_text(process.stderr + "".join(entry["message"].get("rendered", "")
                   for entry in artifacts if entry.get("reason") == "compiler-message"))
    if process.returncode:
        raise RuntimeError(f"build failed; inspect {log}")
    executable = next(entry["executable"] for entry in artifacts
                      if entry.get("reason") == "compiler-artifact" and entry["target"]["name"] == bench and entry.get("executable"))
    shutil.copy2(executable, output)
    return args, digest(directory / "Cargo.lock")


def summarize(rows, results):
    samples = defaultdict(list)
    for row in rows:
        key = (row["item"], row["phase"], row["config"], row["workload"], row["size"], row["run"])
        samples[key].append(row)
    runs = defaultdict(list)
    for (*key, run), values in samples.items():
        extra = {}
        for field in set().union(*(value["extra"] for value in values)):
            numbers = [value["extra"][field] for value in values if isinstance(value["extra"].get(field), (int, float))]
            if numbers:
                extra[field] = statistics.median(numbers)
        runs[tuple(key)].append({"run":run, "median_ns":statistics.median(value["ns_per_op"] for value in values),
                                 "min_ns":min(value["ns_per_op"] for value in values),
                                 "max_ns":max(value["ns_per_op"] for value in values), "extra_medians":extra})
    summary = []
    for key, values in sorted(runs.items()):
        item, phase, config, workload, size = key
        summary.append(dict(item=item, phase=phase, config=config, workload=workload, size=size, runs=values))
    (results / "summary.json").write_text(json.dumps(summary, indent=2) + "\n")
    table = ["# Full retrospective timing summary", "", "Ranges are min–max per-run medians, ns/operation. See summary.json for sample extrema and extra metrics.", "",
             "| Item | Phase | Features | Workload | Size | Median range (ns) |", "| --- | --- | --- | --- | ---: | ---: |"]
    for row in summary:
        numbers = [run["median_ns"] for run in row["runs"]]
        table.append(f'| {row["item"]} | {row["phase"]} | {row["config"]} | {row["workload"]} | {row["size"]} | {min(numbers):.2f}–{max(numbers):.2f} |')
    (results / "summary.md").write_text("\n".join(table) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("items", nargs="*", choices=list(ITEMS), default=[])
    parser.add_argument("--runs", type=int, default=3)
    parser.add_argument("--online", action="store_true")
    parser.add_argument("--work-dir", type=Path, default=ROOT / "target/retrospective-01-03")
    parser.add_argument("--results", type=Path, default=BENCHES / "results/retrospective-01-03")
    parser.add_argument("--build-only", action="store_true")
    parser.add_argument("--measure-only", action="store_true")
    args = parser.parse_args()
    if args.runs < 1 or (args.build_only and args.measure_only):
        parser.error("require positive runs and at most one of --build-only/--measure-only")
    work, results = args.work_dir.resolve(), args.results.resolve()
    work.mkdir(parents=True, exist_ok=True)
    results.mkdir(parents=True, exist_ok=True)
    jobs_path = work / "jobs.json"
    if not args.measure_only:
        metadata = environment()
        metadata["invocation"] = sys.argv
        metadata["external_flags"] = {key:os.environ.get(key) for key in ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "RUSTC_WRAPPER", "CARGO_BUILD_RUSTFLAGS"]}
        jobs = []
        (work / "bin").mkdir(exist_ok=True)
        for item in args.items or ITEMS:
            revision, bench, configs = ITEMS[item]
            for phase, rev in [("before", command(["git", "rev-parse", revision+"^"])), ("after", revision)]:
                source = work / "sources" / f"{item}-{phase}"
                # Only this runner's generated archive is replaced, preserving build caches.
                if source.exists():
                    shutil.rmtree(source)
                prepare(source, rev, bench, item, phase, results)
                cfg = {"01":"retrospective_legacy_cleanup", "02":"retrospective_legacy_keybindings", "03":"retrospective_legacy_source"}.get(item) if phase == "before" else None
                for config, features in configs:
                    name = f"{item}-{phase}-{config}"
                    print(f"Building {name} ({rev[:8]})", flush=True)
                    executable = work / "bin" / name
                    build_args, lock = build(source, work / "target", executable, bench, features, cfg, args.online, results / f"{name}-build.log")
                    jobs.append(dict(item=item,phase=phase,revision=rev,config=config,features=features,
                                     executable=str(executable),executable_sha256=digest(executable),command=build_args,lock_sha256=lock))
        jobs_path.write_text(json.dumps(jobs, indent=2) + "\n")
        metadata["jobs"] = jobs
        (results / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n")
    else:
        jobs = json.loads(jobs_path.read_text())
        # A changed benchmark must be rebuilt before it can be measured again.
        metadata = json.loads((results / "metadata.json").read_text())
        if metadata["benchmark_sha256"] != environment()["benchmark_sha256"]:
            raise RuntimeError("benchmark sources changed; rebuild before measuring")
    if args.build_only:
        return
    rows = []
    run_metadata = []
    for run in range(1, args.runs+1):
        # Alternate before/after ordering to expose drift without concurrent jobs.
        ordered = sorted(jobs, key=lambda j:(j["item"],j["config"], j["phase"] if run%2 else j["phase"] == "after"))
        for job in ordered:
            name = f'{job["item"]}-{job["phase"]}-{job["config"]}-run{run}'
            if digest(Path(job["executable"])) != job["executable_sha256"]:
                raise RuntimeError(f"executable changed: {name}")
            print(f"Measuring {name}", flush=True)
            started = datetime.now(timezone.utc).isoformat()
            elapsed = time.monotonic()
            process = subprocess.run([job["executable"]], capture_output=True, text=True, timeout=180)
            run_metadata.append(dict(name=name, started_at_utc=started, elapsed_seconds=time.monotonic()-elapsed,
                                     executable_sha256=job["executable_sha256"], returncode=process.returncode))
            (results / f"{name}.jsonl").write_text(process.stdout)
            if process.returncode:
                (results / f"{name}.stderr").write_text(process.stderr)
                raise RuntimeError(f"benchmark failed: {name}; {process.stderr}")
            (results / f"{name}.stderr").unlink(missing_ok=True)
            for line in process.stdout.splitlines():
                row = json.loads(line)
                row.update({key:job[key] for key in ["item","phase","revision","config","features"]})
                row["run"] = run
                rows.append(row)
    (results / "runs.json").write_text(json.dumps(run_metadata, indent=2) + "\n")
    summarize(rows, results)
    print(f"Recorded {len(rows)} samples in {results}")


if __name__ == "__main__":
    main()
