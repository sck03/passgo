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
        # Paramiko can enqueue the last chunks and EOF between two polls.
        # Check both buffers *after* observing EOF, never reuse a prior sample.
        if channel.exit_status_ready() and channel.eof_received:
            if channel.recv_ready() or channel.recv_stderr_ready():
                continue
            code = channel.recv_exit_status()
            if code < 0:
                failed("SSH channel closed without exit status; do not replay")
            return code, b"".join(output), b"".join(errors)
        if channel.closed and not channel.eof_received:
            if channel.recv_ready() or channel.recv_stderr_ready():
                continue
            failed("SSH channel closed without output EOF; do not replay")
        pause(min(0.02, max(0, deadline - clock())))


def execute(transport, command, timeout=40, limit=262144):
    """Run one non-interactive command and preserve both streams through EOF."""
    deadline = time.monotonic() + timeout
    channel = transport.open_session(timeout=min(10, timeout))
    try:
        channel.settimeout(max(0, deadline - time.monotonic()))
        channel.exec_command(command)
        channel.shutdown_write()
        return capture(channel, deadline, max_bytes=limit)
    finally:
        channel.close()
