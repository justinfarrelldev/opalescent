#!/usr/bin/env python3
"""Compare ordinary Go and Opalescent async executables on one Linux CPU."""

import argparse
from contextlib import suppress
from functools import partial
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from typing import Callable, NamedTuple


ROOT = Path(__file__).resolve().parents[1]
PROJECT = ROOT / "test-projects" / "async-benchmark"
GO_DIR = ROOT / "benchmarks" / "structured-async"
MEASURE_SOURCE = Path(__file__).with_name("async_compare_measure.c").resolve()
WARMUPS = 2
SAMPLE_SECONDS = 10
SUITE_SECONDS = 120
BUILD_SECONDS = 90
MAX_OUTPUT_BYTES = 1024
MIXED_PROBES = 8


class BenchmarkError(Exception):
    pass


class Workload(NamedTuple):
    unit: str
    checksum: Callable[[int], int]
    max_iterations: int = 1_000_000
    go_latency: str | None = None
    probe_count: int = 0


def sum_of_squares(n):
    return n * (n + 1) * (2 * n + 1) // 6


WORKLOADS = {
    "direct-await": Workload("child", lambda n: n * (n + 1) // 2),
    "start-join": Workload("pair", lambda n: n * (3 * n + 2)),
    "bounded-channel": Workload("message", sum_of_squares),
    "parked-timers": Workload("timer", lambda n: n, max_iterations=100_000, go_latency="probe_wait_ns"),
    "cancel-tree": Workload("spine_level", lambda n: (2 * n + 1) * (n + 1), max_iterations=128,
                            go_latency="cancel_to_join_ns"),
    "mixed-fairness": Workload("hot_message", lambda n: sum_of_squares(n) + MIXED_PROBES * (MIXED_PROBES + 1) // 2,
                               go_latency="probe_delivery_ns", probe_count=MIXED_PROBES),
}


def offline_environment():
    env = os.environ.copy()
    for name in ("GOGC", "GOMEMLIMIT", "GOARCH", "GOOS", "GOAMD64", "GOARM64", "GOEXPERIMENT"):
        env.pop(name, None)
    env.update(
        GOENV="off", GOTOOLCHAIN="local", GOPROXY="off", GOSUMDB="off", GO111MODULE="off",
        GOFLAGS="", GODEBUG="", CGO_ENABLED="0", GOMAXPROCS="1",
    )
    return env


def command(args, env, cwd):
    result = subprocess.run(
        ["timeout", "--kill-after=5", str(BUILD_SECONDS), *args],
        cwd=cwd, env=env, text=True, capture_output=True, check=False,
    )
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        raise BenchmarkError(f"{args[0]} {args[1]}: exit {result.returncode}: {detail}")
    return result.stdout.strip()


def build_observer(scratch, env):
    observer = scratch / "async-compare-measure"
    command(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", MEASURE_SOURCE, "-o", observer], env, scratch)
    return observer


def build_workloads(compiler, scratch, env):
    project = scratch / "opal"
    shutil.copytree(PROJECT / "src", project / "src")
    shutil.copyfile(PROJECT / "opal.toml", project / "opal.toml")
    opal_binary = project / command([compiler, "build"], env, project)
    go_binary = scratch / "go-benchmark"
    go_version = command(["go", "version"], env, scratch)
    command(["go", "build", "-p=1", "-trimpath", "-o", go_binary, GO_DIR / "main.go", GO_DIR / "pressure.go"],
            env, scratch)
    with compiler.open("rb") as binary:
        compiler_digest = hashlib.file_digest(binary, "sha256").hexdigest()
    return {"opal": opal_binary, "go": go_binary}, {
        "go_version": go_version,
        "opalescent_compiler_sha256": compiler_digest,
        "opalescent_project_profile": "ordinary opal build",
    }


def metric_fields(line, label, count):
    tag, *fields = line.split(b" ")
    if tag != label or len(fields) != count or not all(field.isdigit() for field in fields):
        raise BenchmarkError(f"invalid output for {label.decode()}: {line!r}")
    return list(map(int, fields))


def decode_output(case, language, iterations, actual):
    expected = f"{iterations} {case.checksum(iterations)}".encode("ascii")
    go_metrics = case.go_latency is not None and language == "go"
    lines = actual.split(b"\n")
    if len(lines) != 2 + bool(case.probe_count) + 2 * go_metrics or lines[0] != expected or lines[-1]:
        raise BenchmarkError(f"incorrect output: expected result line {expected!r}, got {actual!r}")
    decoded = {}
    if case.probe_count:
        positions = metric_fields(lines[1], b"probes", case.probe_count)
        if positions != sorted(positions) or positions[-1] > iterations:
            raise BenchmarkError(f"invalid output for probe positions: {positions}")
        decoded["probe_positions"] = positions
    if go_metrics:
        elapsed, allocations, allocated = metric_fields(lines[-3], b"runtime", 3)
        latency = metric_fields(lines[-2], b"latency", case.probe_count or 1)
        if elapsed == 0 or any(not 0 < wait <= elapsed for wait in latency):
            raise BenchmarkError("invalid output for in-process latency")
        decoded["in_process"] = {
            "workload_ns": elapsed, "heap_allocations": allocations, "heap_allocated_bytes": allocated,
            case.go_latency: latency,
        }
    elif case.go_latency:
        decoded["in_process"] = None
    return decoded


def measure(observer, args, env, validate_output, seconds):
    with tempfile.TemporaryFile() as stdout, tempfile.TemporaryFile() as stderr, tempfile.TemporaryFile() as stats:
        fd = stats.fileno()
        with subprocess.Popen(
            [observer, str(fd), *args], env=env, stdout=stdout, stderr=stderr,
            pass_fds=(fd,), start_new_session=True,
        ) as process:
            try:
                observer_exit = process.wait(timeout=seconds)
            except subprocess.TimeoutExpired as error:
                raise BenchmarkError("process timed out") from error
            finally:
                if process.returncode is None:
                    with suppress(ProcessLookupError):
                        os.killpg(process.pid, signal.SIGKILL)
        stderr.seek(0)
        diagnostics = stderr.read(256)
        if observer_exit:
            raise BenchmarkError(f"measurement observer exit {observer_exit}: stderr {diagnostics!r}")
        stats.seek(0)
        try:
            exit_code, wall_ns, user_ns, system_ns, peak_rss_kib = map(int, stats.read(256).split())
        except ValueError as error:
            raise BenchmarkError("invalid process metrics from measurement observer") from error
        if exit_code:
            raise BenchmarkError(f"process exit {exit_code}: stderr {diagnostics!r}")
        if diagnostics:
            raise BenchmarkError(f"unexpected stderr: {diagnostics!r}")
        stdout.seek(0)
        actual = stdout.read(MAX_OUTPUT_BYTES + 1)
        if len(actual) > MAX_OUTPUT_BYTES:
            raise BenchmarkError("process output exceeds the measurement limit")
        return {
            "wall_ns": wall_ns,
            "user_cpu_ns": user_ns,
            "system_cpu_ns": system_ns,
            "peak_rss_kib": peak_rss_kib,
            **validate_output(actual),
        }


def nearest_rank(ordered, per_mille=500):
    return ordered[(per_mille * len(ordered) + 999) // 1000 - 1]


def latency_summary(values):
    ordered = sorted(values)
    count = len(ordered)
    return {
        "observations": count,
        "p50_ns": nearest_rank(ordered),
        "p99_ns": nearest_rank(ordered, 990) if count >= 100 else None,
        "p999_ns": nearest_rank(ordered, 999) if count >= 1000 else None,
    }


def summarize(samples, iterations, case):
    wall = latency_summary(sample["wall_ns"] for sample in samples)
    summary = {
        "wall_p50_ns": wall["p50_ns"],
        "wall_p99_ns": wall["p99_ns"],
        "wall_p999_ns": wall["p999_ns"],
        "units_per_second_at_p50": iterations * 1e9 / wall["p50_ns"],
        "peak_rss_kib": max(sample["peak_rss_kib"] for sample in samples),
    }
    if case.probe_count:
        summary["probes_before_hot_drain_p50"] = nearest_rank(sorted(
            sum(position < iterations for position in sample["probe_positions"]) for sample in samples
        ))
    if case.go_latency:
        runs = [sample["in_process"] for sample in samples]
        summary["in_process"] = None if runs[0] is None else {
            "workload_ns": latency_summary(run["workload_ns"] for run in runs),
            "heap_allocations_p50": nearest_rank(sorted(run["heap_allocations"] for run in runs)),
            "heap_allocated_bytes_p50": nearest_rank(sorted(run["heap_allocated_bytes"] for run in runs)),
            case.go_latency: latency_summary(wait for run in runs for wait in run[case.go_latency]),
        }
    return summary


def compare(observer, binaries, env, iterations, count):
    results = {}
    deadline = time.monotonic() + SUITE_SECONDS
    for index, (name, case) in enumerate(WORKLOADS.items()):
        units = min(iterations, case.max_iterations)
        samples = {language: [] for language in binaries}
        order = tuple(binaries)
        for repetition in range(WARMUPS + count):
            for language in order if (index + repetition) % 2 == 0 else order[::-1]:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise BenchmarkError("measurement budget exhausted")
                args = [str(binaries[language]), name, str(units)]
                decode = partial(decode_output, case, language, units)
                try:
                    sample = measure(observer, args, env, decode, min(remaining, SAMPLE_SECONDS))
                except BenchmarkError as error:
                    raise BenchmarkError(f"{name} / {language}: {error}") from error
                if repetition >= WARMUPS:
                    samples[language].append(sample)
        results[name] = {
            "unit": case.unit,
            "iterations": units,
            "expected_checksum": case.checksum(units),
            "languages": {
                language: {"summary": summarize(runs, units, case), "samples": runs}
                for language, runs in samples.items()
            },
        }
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--opal", type=Path, required=True, help="path to the native opalescent compiler")
    parser.add_argument("--iterations", type=int, default=100_000)
    parser.add_argument("--samples", type=int, default=7)
    args = parser.parse_args()
    if not 1 <= args.iterations <= 1_000_000:
        parser.error("--iterations must be between 1 and 1,000,000")
    if not 1 <= args.samples <= 1_000:
        parser.error("--samples must be between 1 and 1,000")
    if sys.platform != "linux":
        parser.error("requires Linux CPU affinity and Linux wait4 RSS units")

    try:
        env = offline_environment()
        with tempfile.TemporaryDirectory(prefix="async-compare-") as temporary:
            scratch = Path(temporary)
            observer = build_observer(scratch, env)
            binaries, toolchains = build_workloads(args.opal.resolve(strict=True), scratch, env)
            allowed = os.sched_getaffinity(0)
            cpu = min(allowed)
            os.sched_setaffinity(0, {cpu})
            try:
                workloads = compare(observer, binaries, env, args.iterations, args.samples)
            finally:
                os.sched_setaffinity(0, allowed)
        host = os.uname()
        print(json.dumps({
            "host": {"kernel": host.release, "architecture": host.machine, "logical_cpu": cpu},
            "toolchains": toolchains,
            "iterations": args.iterations,
            "samples_per_workload_and_language": args.samples,
            "warmups_per_workload_and_language": WARMUPS,
            "gomaxprocs": 1,
            "workloads": workloads,
        }, indent=2))
    except (BenchmarkError, OSError) as error:
        print(f"async comparison: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
