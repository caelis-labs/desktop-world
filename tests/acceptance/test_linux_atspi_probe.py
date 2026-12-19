"""Exercise the GTK launch protocol without a desktop or PyGObject."""
import os
from pathlib import Path
import sys
import tempfile
import unittest

import linux_atspi_probe as probe


@unittest.skipUnless(sys.platform.startswith("linux"), "Linux fixture process groups")
class FixtureStartup(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.log = (self.root / "fixture.log").open("w")
        self.addCleanup(self.log.close)
        self.owned = probe.x11.Children()
        self.addCleanup(self.owned.close)

    def launch(self, body, timeout=probe.STARTUP_SECONDS):
        command = [sys.executable, "-c", "import os, signal, sys\n" + body]
        return probe.start_fixture(self.owned, command, os.environ, self.log, timeout)

    def test_exit_closes_the_channel_and_preserves_stderr(self):
        with self.assertRaisesRegex(RuntimeError, "readiness channel closed"):
            self.launch("sys.exit('GTK initialization failed')")
        self.assertEqual(self.owned.owned[0].wait(timeout=2), 1)
        log = (self.root / "fixture.log").read_text()
        self.assertIn("GTK initialization failed", log)
        self.assertIn("pid=", log)

    def test_stale_snapshot_cannot_mask_a_live_stall(self):
        (self.root / "fixture.json").write_text("{}")
        with self.assertRaisesRegex(RuntimeError, "alive: startup timeout"):
            self.launch("signal.pause()", timeout=0.2)
        self.assertIn("startup timeout", (self.root / "fixture.log").read_text())

    def test_one_launch_cannot_signal_for_another(self):
        first = self.launch("os.write(int(sys.argv[-1]), b'RR'); signal.pause()")
        with self.assertRaisesRegex(RuntimeError, "readiness channel closed"):
            self.launch("os.write(int(sys.argv[-1]), b'X'); signal.pause()")
        self.assertIsNone(first.poll())


if __name__ == "__main__":
    unittest.main()
