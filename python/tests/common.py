import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))


class Case(unittest.TestCase):
    def tearDown(self):
        # Whatever happened, no copy may be left behind.
        with self.assertRaises(ChildProcessError):
            os.waitpid(-1, os.WNOHANG)
