"""Bounded metadata shared by the shaping loop and the local TLS frontend."""
from collections import deque
from threading import Lock
import time


class Events:
    def __init__(self, limit=4096):
        self.lock = Lock()
        self.items = deque(maxlen=limit)
        self.connections = self.dropped = 0

    def connect(self, role, path, service):
        with self.lock:
            self.connections += 1
            return dict(role=role, path=path, service=service, connection=self.connections)

    def record(self, flow, direction, phase, *, size=None, total=None, sequence=None, error=None):
        # Only fixed labels and numeric counters enter the trace.
        with self.lock:
            event = dict(flow, time_ns=time.time_ns(), monotonic_ns=time.monotonic_ns(),
                         direction=direction, phase=phase)
            if error is not None:
                # TaskGroup wraps socket failures. Keep only the class, never messages or arguments.
                while isinstance(error, BaseExceptionGroup):
                    error = error.exceptions[0]
                event["error_type"] = type(error).__name__
            for name, value in (("bytes", size), ("total_bytes", total), ("sequence", sequence)):
                if value is not None:
                    event[name] = value
            if len(self.items) == self.items.maxlen:
                self.dropped += 1
            self.items.append(event)

    def snapshot(self):
        with self.lock:
            return {"events": list(self.items), "events_dropped": self.dropped}
