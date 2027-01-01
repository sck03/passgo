import unittest
from unittest.mock import Mock

from ssh_capture import CaptureError, capture, execute


class Clock:
    def __init__(self):
        self.now = 0

    def read(self):
        return self.now

    def sleep(self, delay):
        self.now += delay


class Channel:
    def __init__(self, clock, stdout=(), stderr=(), status_at=0.01, eof_at=0.06, closed_at=1):
        self.clock = clock
        self.stdout = list(stdout)
        self.stderr = list(stderr)
        self.status_at = status_at
        self.eof_at = eof_at
        self.closed_at = closed_at

    def recv_ready(self):
        return bool(self.stdout and self.stdout[0][0] <= self.clock.now)

    def recv_stderr_ready(self):
        return bool(self.stderr and self.stderr[0][0] <= self.clock.now)

    def _recv(self, stream, limit):
        at, data = stream.pop(0)
        if len(data) > limit:
            stream.insert(0, (at, data[limit:]))
        return data[:limit]

    def recv(self, limit):
        return self._recv(self.stdout, limit)

    def recv_stderr(self, limit):
        return self._recv(self.stderr, limit)

    def exit_status_ready(self):
        return self.clock.now >= self.status_at

    def recv_exit_status(self):
        return 0

    @property
    def eof_received(self):
        return self.clock.now >= self.eof_at

    @property
    def closed(self):
        return self.clock.now >= self.closed_at


class CaptureTests(unittest.TestCase):
    def test_command_streams_and_channel_cleanup(self):
        for code in (0, 7, -1):
            channel = Channel(Clock(), [(0, b"out")], [(0, b"err")], status_at=0, eof_at=0)
            channel.recv_exit_status = Mock(return_value=code)
            channel.exec_command = Mock()
            channel.shutdown_write = Mock()
            channel.settimeout = Mock()
            channel.close = Mock()
            transport = Mock()
            transport.open_session.return_value = channel
            if code < 0:
                with self.assertRaisesRegex(CaptureError, "without exit status") as raised:
                    execute(transport, "status")
                self.assertEqual((raised.exception.stdout, raised.exception.stderr), (b"out", b"err"))
            else:
                self.assertEqual(execute(transport, "status"), (code, b"out", b"err"))
            channel.exec_command.assert_called_once_with("status")
            channel.shutdown_write.assert_called_once_with()
            channel.close.assert_called_once_with()

    def test_command_setup_failure_closes_channel_without_retry(self):
        transport = Mock()
        channel = transport.open_session.return_value
        channel.exec_command.side_effect = EOFError("command not confirmed")
        with self.assertRaises(EOFError):
            execute(transport, "status")
        channel.exec_command.assert_called_once_with("status")
        channel.close.assert_called_once_with()

    def test_data_arriving_between_empty_check_and_eof_is_drained(self):
        clock = Clock()

        class Completing(Channel):
            completed = False

            def exit_status_ready(self):
                if not self.completed:
                    self.stdout.append((0, b"last output"))
                    self.stderr.append((0, b"last diagnostic"))
                    self.completed = True
                return True

            @property
            def eof_received(self):
                return self.completed

        channel = Completing(clock)
        self.assertEqual(capture(channel, 1, clock=clock.read, pause=clock.sleep),
                         (0, b"last output", b"last diagnostic"))

    def test_exit_status_before_late_stdout_and_stderr_does_not_truncate(self):
        clock = Clock()
        channel = Channel(clock, [(0, b"first"), (0.04, b"last")], [(0.03, b"diagnostic")])
        self.assertEqual(capture(channel, 1, clock=clock.read, pause=clock.sleep),
                         (0, b"firstlast", b"diagnostic"))
        self.assertGreaterEqual(clock.now, 0.06)

    def test_eof_does_not_discard_already_buffered_output(self):
        clock = Clock()
        channel = Channel(clock, [(0, b"a"), (0, b"b")], [(0, b"c")], status_at=0, eof_at=0)
        self.assertEqual(capture(channel, 1, clock=clock.read, pause=clock.sleep), (0, b"ab", b"c"))

    def test_missing_eof_preserves_partial_output_and_original_deadline(self):
        clock = Clock()
        channel = Channel(clock, [(0, b"prefix")], eof_at=2)
        with self.assertRaises(CaptureError) as raised:
            capture(channel, 0.1, clock=clock.read, pause=clock.sleep)
        self.assertEqual(raised.exception.stdout, b"prefix")
        self.assertLessEqual(clock.now, 0.1)

    def test_close_without_eof_is_incomplete(self):
        clock = Clock()
        channel = Channel(clock, [(0, b"prefix")], eof_at=2, closed_at=0.04)
        with self.assertRaisesRegex(CaptureError, "without output EOF"):
            capture(channel, 1, clock=clock.read, pause=clock.sleep)

    def test_output_bound_keeps_failure_evidence(self):
        clock = Clock()
        channel = Channel(clock, [(0, b"abcdef")], status_at=0, eof_at=0)
        with self.assertRaisesRegex(CaptureError, "safety bound") as raised:
            capture(channel, 1, max_bytes=4, clock=clock.read, pause=clock.sleep)
        self.assertEqual(raised.exception.stdout, b"abcde")


if __name__ == "__main__":
    unittest.main()
