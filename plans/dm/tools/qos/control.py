"""Observe only the DMG2 control preface, READY and heartbeat frames."""


class ControlFault:
    def __init__(self, events):
        self.events = events
        self.cut_session = None
        self.recovered = False

    def observe(self, flow):
        return Control(self, flow)


class Control:
    def __init__(self, fault, flow):
        self.fault = fault
        self.flow = flow
        self.prefix = bytearray()
        self.reply = bytearray()
        self.session = None
        self.skip = 0
        self.heartbeat = False

    def forwarded(self, direction, data):
        if direction == "up" and len(self.prefix) < 5:
            self.prefix.extend(data[:5 - len(self.prefix)])
            return False
        if self.prefix not in (b"DMG2\x01", b"DMG2\x03"):
            return False
        if direction == "down" and len(self.reply) < 19:
            self.reply.extend(data[:19 - len(self.reply)])
            if len(self.reply) == 19 and self.reply[0] == 1:
                self.session = self.reply[1:17]
                self.fault.events.record(self.flow, "down", "control-ready", size=19)
            return False
        if direction != "up" or self.session is None or self.heartbeat:
            return False
        # FAILED carries an eight-byte connection number. Skip it even across chunks.
        for byte in data:
            if self.skip:
                self.skip -= 1
            elif byte == 5:
                self.skip = 8
            elif byte == 7:
                self.heartbeat = True
                self.fault.events.record(self.flow, "up", "control-pong")
                if self.fault.cut_session is None:
                    self.fault.cut_session = self.session
                    self.fault.events.record(self.flow, "up", "control-cut")
                    return True
                if self.session != self.fault.cut_session and not self.fault.recovered:
                    self.fault.recovered = True
                    self.fault.events.record(self.flow, "up", "control-recovered")
                break
        return False
