"""A program that is frozen at every moment at which virtax could freeze it.

Here the copies are processes, and a stand-in plays `braidd`: it says "wait" until the freeze, and
after that tells each machine who it is. What a copy had under way when it was frozen gets no answer.
"""

import os
import signal
import socket
import socketserver
import tempfile
import threading
import time
import unittest
import warnings
from unittest import mock

from common import Case

import braid
from braid import machines
from braid.machines import Machines


class Service(socketserver.ThreadingTCPServer):
    daemon_threads = allow_reuse_address = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), None)
        self.id, self.frozen, self.said, self.refuses = None, False, [], None
        threading.Thread(target=self.serve_forever, args=(0.01,), daemon=True).start()

    def finish_request(self, request, _):
        # The real one learns from the worker which machine calls.
        machine, what, id, *more = request.makefile().readline().split()
        self.said.append((machine, what))
        answer = "no there is no such fork"
        if what == "fork":
            if machine != "0":
                answer = "no this ID is taken"
            else:
                self.id, answer = id, "ok"
        elif id == self.id and what != self.refuses:
            who = "0 10.0.0.10" if machine == str(HEIR) else f"{machine} 10.0.0.1"
            answer = f"you {who} 0" if self.frozen else "wait"
        request.sendall(f"{answer}\n".encode())


class Frozen(Machines):
    """Is frozen `after` as many steps as it says, counted from when it was asked to fork."""

    def __init__(self, service, after):
        super().__init__()
        self.service, self.after, self.machine = service, after, 0
        #: Whether the program is the first of its group, as when nothing else was started with it.
        self.leads = self.group = None
        #: For how long a copy can't reach the service. In the middle of that its group is ended.
        self.away = 0
        #: Which machines are made: the copies, or 0 for one in which the program goes on.
        self.numbers = [1, 2, 3]
        self.pipe = os.pipe()

    def _step(self):
        if self.service.id is None or self.machine or self.service.frozen:
            return
        if self.after:
            self.after -= 1
            return
        for number in self.numbers:
            if os.fork() == 0:
                self.machine = number or HEIR
                self.after = -1
                if self.leads:
                    os.setsid()
                self.group = os.getpgrp()
                raise TimeoutError("this machine has another address now")
        self.service.frozen = True

    def _be_away(self):
        now = time.monotonic()
        self.since = getattr(self, "since", now)
        if now - self.since < self.away / 2:
            raise ConnectionRefusedError("connection refused")
        if self.group:
            group, self.group = self.group, None
            os.killpg(group, signal.SIGKILL)
        if now - self.since < self.away:
            raise ConnectionRefusedError("connection refused")

    def _talk(self, line, seconds):
        if not self.machine:
            self._step()
        elif self.away:
            self._be_away()
        with socket.create_connection(self.service.server_address, timeout=seconds) as it:
            it.sendall(f"{self.machine} {line}".encode())
            while what_was_asked(line) == "fork" and not self.machine and self.service.id is None:
                pass
            if not self.machine:
                self._step()
            answer = it.makefile().readline()
        if not self.machine:
            self._step()
        return answer


#: The machine in which the program is started again.
HEIR = 9


def wait_for(service, what, times):
    until = time.monotonic() + 5
    while [it for _, it in service.said].count(what) < times and time.monotonic() < until:
        time.sleep(0.02)
    return service.said


def what_was_asked(line):
    return line.split()[0]


class Freezes(Case):
    def setUp(self):
        super().setUp()
        folder = self.enterContext(tempfile.TemporaryDirectory())
        self.printed = os.path.join(folder, "printed")
        self.enterContext(mock.patch.object(machines, "PRINTED", self.printed))

    def test_every_copy_finds_out_who_it_is_whenever_it_was_frozen(self):
        # The stand-in's threads stay behind in the program, and the copies don't use them.
        warnings.simplefilter("ignore", DeprecationWarning)
        for after in range(12):
            with self.subTest(after=after), Service() as service:
                home = Frozen(service, after)
                try:
                    number = home.fork(4)
                except BaseException:
                    if home.machine:
                        os._exit(1)
                    raise
                if home.machine:
                    os._exit(0 if (number, home.host) == (home.machine, "10.0.0.1") else 2)
                self.assertEqual((number, home.host), (0, "10.0.0.1"))
                for _ in range(3):
                    self.assertEqual(os.waitstatus_to_exitcode(os.wait()[1]), 0)
                self.assertEqual({machine for machine, what in service.said if what == "who"}, {"0", "1", "2", "3"})
                service.shutdown()

    def test_a_copy_outlives_the_group_that_the_program_was_started_in(self):
        warnings.simplefilter("ignore", DeprecationWarning)
        for leads in False, True:
            with self.subTest(leads=leads), Service() as service:
                home = Frozen(service, 3)
                home.leads = leads
                number = home.fork(4)
                if number:
                    group = home.group
                    print(f"copy {number}", flush=True)
                    # What virtax's init does in a copy.
                    if leads:
                        os.killpg(group, signal.SIGKILL)
                    time.sleep(0.3)
                    home._talk("done x\n", 5)
                    os._exit(0 if os.getsid(0) == os.getpid() != group else 4)
                ends = [os.waitstatus_to_exitcode(os.wait()[1]) for _ in range(3)]
                self.assertEqual(ends, 3 * [-signal.SIGKILL if leads else 0])
                until = time.monotonic() + 5
                while [what for _, what in service.said].count("done") < 3 and time.monotonic() < until:
                    time.sleep(0.02)
                self.assertEqual({machine for machine, what in service.said if what == "done"}, {"1", "2", "3"})
                with open(self.printed) as file:
                    self.assertEqual(sorted(file), ["copy 1\n", "copy 2\n", "copy 3\n"])
                os.remove(self.printed)
                service.shutdown()

    def test_a_copy_outlives_the_group_also_before_it_knows_who_it_is(self):
        warnings.simplefilter("ignore", DeprecationWarning)
        with Service() as service:
            home = Frozen(service, 3)
            home.leads, home.away = True, 0.6
            with mock.patch.object(machines, "_address", lambda: f"10.0.0.{home.machine}"):
                number = home.fork(4)
            if number:
                home._talk("done x\n", 5)
                os._exit(0)
            ends = [os.waitstatus_to_exitcode(os.wait()[1]) for _ in range(3)]
            self.assertEqual(ends, 3 * [-signal.SIGKILL])
            until = time.monotonic() + 5
            while [what for _, what in service.said].count("done") < 3 and time.monotonic() < until:
                time.sleep(0.02)
            self.assertEqual({machine for machine, what in service.said if what == "done"}, {"1", "2", "3"})
            service.shutdown()

    def test_the_program_goes_on_in_another_machine_when_its_own_is_lost(self):
        # The service on another server starts it once more from the point of its fork, and says it is number 0.
        warnings.simplefilter("ignore", DeprecationWarning)
        for leads in False, True:
            with self.subTest(leads=leads), Service() as service:
                home = Frozen(service, 3)
                home.leads, home.numbers, home.port = leads, [0], socket.create_server(("127.0.0.1", 0))
                with mock.patch.object(machines, "_address", lambda: f"10.0.0.{home.machine + 1}"):
                    number = home.fork(4, again=2)
                self.assertEqual((number, home.moved), (0, home.machine == HEIR))
                if home.moved:
                    group = home.group
                    print("the program", flush=True)
                    if leads:
                        os.killpg(group, signal.SIGKILL)
                    time.sleep(0.3)
                    home._talk("done x\n", 5)
                    # Only this process may still have what the program had open, or its next fork is refused.
                    home.port.close()
                    os._exit(0 if home.host == "10.0.0.10" else 4)
                port = home.port.getsockname()
                home.port.close()
                self.assertEqual(os.waitstatus_to_exitcode(os.wait()[1]), -signal.SIGKILL if leads else 0)
                self.assertIn((str(HEIR), "done"), wait_for(service, "done", 1))
                with self.assertRaises(OSError):
                    socket.create_connection(port, timeout=1)
                with open(self.printed) as file:
                    self.assertEqual(file.read(), "the program\n")
                os.remove(self.printed)
                service.shutdown()

    def test_the_service_hears_how_often_the_program_may_be_started_again(self):
        class Hears(Machines):
            said = []

            def _talk(self, line, seconds):
                self.said.append(line.split()[2:])
                return "ok\n" if line.startswith("fork") else "you 0 10.0.0.1 0\n"

        home = Hears()
        home.fork(4, again=2)
        self.assertEqual(home.said[0], ["4", "2"])
        self.assertFalse(home.moved)

    def test_a_copy_that_can_not_find_out_who_it_is_says_so(self):
        # Without a word nobody would know that it is no more: its machine goes on.
        warnings.simplefilter("ignore", DeprecationWarning)
        with Service() as service:
            service.refuses = "who"
            home = Frozen(service, 0)
            with mock.patch.object(machines, "_address", lambda: f"10.0.0.{home.machine}"):
                try:
                    home.fork(4)
                except braid.Error:
                    pass
            if home.machine:
                os._exit(3)
            for _ in range(3):
                self.assertEqual(os.waitstatus_to_exitcode(os.wait()[1]), 1)
            self.assertEqual({machine for machine, what in service.said if what == "lost"}, {"1", "2", "3"})
            service.shutdown()

    def test_it_says_so_when_there_is_no_service(self):
        with socket.socket() as taken:
            taken.bind(("127.0.0.1", 0))

            class Nobody(Machines):
                def _talk(self, line, seconds):
                    socket.create_connection(taken.getsockname(), timeout=seconds)

            home, start = Nobody(), time.monotonic()
            with mock.patch.object(machines, "AT_FIRST", 1):
                with self.assertRaisesRegex(braid.Error, "does not answer"):
                    home.fork(2)
                with self.assertWarnsRegex(RuntimeWarning, "does not answer"):
                    home.stop(False)
            self.assertLess(time.monotonic() - start, 8)

    def test_what_the_service_refuses_is_said(self):
        class Refuses(Machines):
            def _talk(self, line, seconds):
                return "no a copy can't fork\n" if line.startswith("fork") else "no there is no such fork\n"

        with self.assertRaisesRegex(braid.Error, "a copy can't fork"):
            Refuses()._fork(2)

    def test_why_a_fork_failed_is_said(self):
        class Full(Machines):
            def _talk(self, line, seconds):
                return "ok\n" if line.startswith("fork") else "no virtax's pool has no room for this fork\n"

        with self.assertRaisesRegex(braid.Error, "no room for this fork"):
            Full()._fork(2)

    def test_a_service_that_is_away_for_a_while_is_waited_for(self):
        class Restarts(Machines):
            away, said = False, []

            def _talk(self, line, seconds):
                if self.away:
                    raise ConnectionRefusedError("connection refused")
                self.said.append(line.split()[0])
                return {"fork": "ok\n", "who": "you 0 10.0.0.1 0\n", "ended": "ended 2\n"}.get(line.split()[0], "ok\n")

        home = Restarts()
        self.assertEqual(home.fork(3), 0)
        self.assertEqual([home.ended()(number) for number in (1, 2)], [False, True])
        home.away = True
        with mock.patch.object(machines, "PATIENCE", 0.6):
            # The copies work on, so what was known last is good enough for some time.
            for _ in range(3):
                home._looked = 0
                self.assertEqual([home.ended()(number) for number in (1, 2)], [False, True])
            time.sleep(0.7)
            home._looked = 0
            with self.assertRaisesRegex(braid.Error, "does not answer"):
                home.ended()
        home.here()
        threading.Timer(0.5, setattr, (home, "away", False)).start()
        start = time.monotonic()
        home.stop(True)
        self.assertGreater(time.monotonic() - start, 0.4)
        self.assertEqual(home.said, ["fork", "who", "ended", "end"])

    def test_a_lost_copy_is_asked_for_until_the_service_hears_it(self):
        class Service(Machines):
            away, said, gone = False, [], {2}

            def _talk(self, line, seconds):
                what, _, *more = line.split()
                if self.away:
                    raise ConnectionRefusedError("connection refused")
                self.said.append(" ".join([what, *more]))
                if what == "again":
                    self.gone.discard(int(more[0]))
                gone = " ".join(map(str, sorted(self.gone)))
                return {"who": "you 0 10.0.0.1 0\n", "ended": f"ended {gone}\n"}.get(what, "ok\n")

        home = Service()
        home.fork(4, 2)
        self.assertTrue(home.ended()(2))
        home.away = True
        home.again(2, 1)
        for _ in range(3):
            home._looked = 0
            self.assertFalse(home.ended()(2), "it was asked for, so it is not known to be lost again")
        home.away = False
        home._looked = 0
        self.assertFalse(home.ended()(2))
        home._looked = 0
        home.ended()
        self.assertEqual(home.said, ["fork 4 2", "who", "ended"] + 2 * ["again 2 1", "ended"])
        home.stop(True)


if __name__ == "__main__":
    unittest.main()
