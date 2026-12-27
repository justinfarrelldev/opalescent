from functools import partial
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "scripts"))
import async_compare as compare


@unittest.skipUnless(sys.platform == "linux", "requires Linux wait4 accounting")
class AsyncCompareTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        scratch = tempfile.TemporaryDirectory(prefix="async-compare-test-")
        cls.addClassCleanup(scratch.cleanup)
        cls.observer = compare.build_observer(Path(scratch.name), os.environ)

    def test_expected_checksum_for_each_workload(self):
        totals = {name: case.checksum(7) for name, case in compare.WORKLOADS.items()}
        self.assertEqual(totals, {
            "direct-await": 28, "start-join": 161, "bounded-channel": 140,
            "parked-timers": 7, "cancel-tree": 120, "mixed-fairness": 176,
        })
        self.assertEqual(compare.WORKLOADS["parked-timers"].max_iterations, 100_000)
        self.assertEqual(compare.WORKLOADS["cancel-tree"].max_iterations, 128)

    def test_mixed_output_checks_progress_and_go_runtime_measurements(self):
        case = compare.WORKLOADS["mixed-fairness"]
        common = b"7 176\nprobes 0 1 1 2 3 5 6 7\n"
        parsed = compare.decode_output(case, "opal", 7, common)
        self.assertEqual(parsed, {"probe_positions": [0, 1, 1, 2, 3, 5, 6, 7], "in_process": None})
        runtime = b"runtime 2000 10 100\nlatency 100 101 102 103 104 105 106 107\n"
        parsed = compare.decode_output(case, "go", 7, common + runtime)
        self.assertEqual(parsed["in_process"], {
            "workload_ns": 2000, "heap_allocations": 10, "heap_allocated_bytes": 100,
            "probe_delivery_ns": list(range(100, 108)),
        })
        for bad in (
            common.replace(b"6 7", b"5"), common.replace(b"6 7", b"4 7"), common.replace(b"6 7", b"6 8"),
            common, common + runtime + b"extra\n", common + runtime[:-1],
            common + runtime.replace(b"100 101", b"0 101"), common + runtime.replace(b"10 100", b"-1 100"),
            common.replace(b"7 176", b"7 177") + runtime,
        ):
            with self.subTest(bad=bad), self.assertRaisesRegex(compare.BenchmarkError, "output"):
                compare.decode_output(case, "go", 7, bad)
        with self.assertRaisesRegex(compare.BenchmarkError, "output"):
            compare.decode_output(case, "opal", 7, common + runtime)

    def test_pressure_summary_keeps_logical_progress_separate_from_time(self):
        sample = {"wall_ns": 5000, "peak_rss_kib": 4, "probe_positions": [1, 2, 7, 7], "in_process": None}
        case = compare.WORKLOADS["mixed-fairness"]
        summary = compare.summarize([sample], 7, case)
        self.assertEqual(summary["probes_before_hot_drain_p50"], 2)
        self.assertIsNone(summary["in_process"])
        sample["in_process"] = {
            "workload_ns": 4000, "heap_allocations": 10, "heap_allocated_bytes": 100,
            "probe_delivery_ns": [100, 200, 300, 400],
        }
        summary = compare.summarize([sample], 7, case)["in_process"]
        self.assertEqual(summary["workload_ns"]["p50_ns"], 4000)
        self.assertEqual(summary["heap_allocations_p50"], 10)
        self.assertEqual(summary["probe_delivery_ns"], {
            "observations": 4, "p50_ns": 200, "p99_ns": None, "p999_ns": None,
        })

    def test_comparison_runs_both_languages_with_the_same_capped_iterations(self):
        sample = {"wall_ns": 10, "peak_rss_kib": 2, "probe_positions": [], "in_process": None}
        with patch.object(compare, "measure", return_value=sample) as measure:
            report = compare.compare(None, {"opal": "opal", "go": "go"}, os.environ, 1_000_000, 1)
        for name, count in (("parked-timers", 100_000), ("cancel-tree", 128), ("mixed-fairness", 1_000_000)):
            commands = [call.args[1] for call in measure.call_args_list if call.args[1][1] == name]
            self.assertEqual(len(commands), 2 * (compare.WARMUPS + 1))
            self.assertEqual({tuple(cmd) for cmd in commands}, {(lang, name, str(count)) for lang in ("opal", "go")})
            self.assertEqual(report[name]["iterations"], count)
            self.assertEqual(report[name]["languages"]["go"]["summary"]["units_per_second_at_p50"], count * 1e8)

    def test_sample_checks_output_and_collects_child_resources(self):
        stats = self.sample("print('7 28')")
        self.assertGreater(stats["wall_ns"], 0)
        self.assertGreater(stats["peak_rss_kib"], 0)
        self.assertGreater(stats["user_cpu_ns"] + stats["system_cpu_ns"], 0)
        for program in ("print('6 28')", "print('7 27')", "print('7 28\\nextra')", "print('x' * 1025)", "pass"):
            with self.subTest(program=program), self.assertRaisesRegex(compare.BenchmarkError, "output"):
                self.sample(program)

    def test_sample_rss_excludes_large_measuring_parent(self):
        size = 48 * 1024 * 1024
        resident = bytearray(size)
        for page in range(0, size, 4096):
            resident[page] = 1
        small = self.sample("print('7 28')")
        large = self.sample(f"resident = bytearray({size}); resident[::4096] = b'x' * {size // 4096}; print('7 28')")
        self.assertLess(small["peak_rss_kib"], 32 * 1024)
        self.assertGreater(large["peak_rss_kib"], small["peak_rss_kib"] + 32 * 1024)
        self.assertEqual(resident[-4096], 1)

    def test_sample_rejects_failed_noisy_and_timed_out_processes(self):
        with self.assertRaisesRegex(compare.BenchmarkError, "exit 3"):
            self.sample("print('7 28'); raise SystemExit(3)")
        with self.assertRaisesRegex(compare.BenchmarkError, "stderr"):
            self.sample("import sys; print('7 28'); print('warning', file=sys.stderr)")
        with self.assertRaisesRegex(compare.BenchmarkError, "timed out"):
            self.sample("import time; time.sleep(10)", seconds=0.05)

    def test_summary_does_not_extrapolate_unsampled_percentiles(self):
        def report(count):
            return compare.summarize(
                [{"wall_ns": n, "peak_rss_kib": n} for n in range(1, count + 1)], 7, compare.WORKLOADS["direct-await"]
            )

        self.assertEqual(report(7)["wall_p50_ns"], 4)
        self.assertEqual(report(7)["peak_rss_kib"], 7)
        self.assertEqual(report(7)["units_per_second_at_p50"], 7e9 / 4)
        self.assertIsNone(report(99)["wall_p99_ns"])
        self.assertEqual(report(100)["wall_p99_ns"], 99)
        self.assertIsNone(report(999)["wall_p999_ns"])
        self.assertEqual(report(1000)["wall_p999_ns"], 999)

    def sample(self, program, seconds=2):
        decode = partial(compare.decode_output, compare.WORKLOADS["direct-await"], "opal", 7)
        return compare.measure(self.observer, [sys.executable, "-I", "-S", "-c", program], os.environ, decode, seconds)


if __name__ == "__main__":
    unittest.main()
