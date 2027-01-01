"""Capture both SSH output streams through EOF within the caller's deadline."""
import time


class CaptureError(RuntimeError):
    def __init__(self, reason, stdout, stderr):
        super().__init__(reason)
        self.stdout = stdout
        self.stderr = stderr


def capture(channel, deadline, max_bytes=2 << 20, clock=time.monotonic, pause=time.sleep):
    output, errors, total = [], [], 0

    def failed(reason):
        raise CaptureError(reason, b"".join(output), b"".join(errors))

    while True:
        if clock() >= deadline:
            failed("SSH output incomplete at the command deadline; do not replay")
        for ready, receive, sink in ((channel.recv_ready, channel.recv, output),
                                     (channel.recv_stderr_ready, channel.recv_stderr, errors)):
            while ready():
                if clock() >= deadline:
                    failed("SSH output incomplete at the command deadline; do not replay")
                block = receive(min(65536, max_bytes - total + 1))
                if not block:
                    break
                total += len(block)
                sink.append(block)
                if total > max_bytes:
                    failed("SSH output exceeded the capture safety bound")
        drained = not channel.recv_ready() and not channel.recv_stderr_ready()
        if channel.exit_status_ready() and channel.eof_received and drained:
            return channel.recv_exit_status(), b"".join(output), b"".join(errors)
        if channel.closed and not channel.eof_received and drained:
            failed("SSH channel closed without output EOF; do not replay")
        pause(min(0.02, max(0, deadline - clock())))
