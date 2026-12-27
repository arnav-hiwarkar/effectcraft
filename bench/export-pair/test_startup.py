import subprocess
import tempfile
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

from startup import sample


class StartupTests(unittest.TestCase):
    def test_parallel_failure_joins_peer_and_prevents_delivery(self):
        for failed in ("driver", "helper"):
            with self.subTest(failed=failed), tempfile.TemporaryDirectory() as root:
                started = threading.Barrier(2, timeout=10)
                finished = threading.Event()
                calls = []

                def launch(command, env):
                    calls.append(command[0])
                    started.wait()
                    if command[0] == failed:
                        raise subprocess.CalledProcessError(1, command)
                    finished.set()

                with patch("startup.launch", launch), self.assertRaises(subprocess.CalledProcessError):
                    sample("driver", "helper", "moving", (640, 360), "parallel", root)
                self.assertTrue(finished.is_set())
                self.assertCountEqual(calls, ["driver", "helper"])
                self.assertEqual(list(Path(root).iterdir()), [])
