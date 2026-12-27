import os
from pathlib import Path
import sys
import tempfile
import unittest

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
        self.assertEqual(totals, {"direct-await": 28, "start-join": 161, "bounded-channel": 140})

    def test_sample_checks_output_and_collects_child_resources(self):
        stats = self.sample("print('7 28')")
        self.assertGreater(stats["wall_ns"], 0)
        self.assertGreater(stats["peak_rss_kib"], 0)
        self.assertGreater(stats["user_cpu_ns"] + stats["system_cpu_ns"], 0)
        for program in ("print('6 28')", "print('7 27')", "print('7 28\\nextra')", "pass"):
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
                [{"wall_ns": n, "peak_rss_kib": n} for n in range(1, count + 1)], 7
            )

        self.assertEqual(report(7)["wall_p50_ns"], 4)
        self.assertEqual(report(7)["peak_rss_kib"], 7)
        self.assertEqual(report(7)["units_per_second_at_p50"], 7e9 / 4)
        self.assertIsNone(report(99)["wall_p99_ns"])
        self.assertEqual(report(100)["wall_p99_ns"], 99)
        self.assertIsNone(report(999)["wall_p999_ns"])
        self.assertEqual(report(1000)["wall_p999_ns"], 999)

    def sample(self, program, seconds=2):
        return compare.measure(self.observer, [sys.executable, "-I", "-S", "-c", program], os.environ, b"7 28\n", seconds)


if __name__ == "__main__":
    unittest.main()
