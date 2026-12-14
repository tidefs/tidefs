# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""One checked FUSE request and its optional reply share a private DDR bank."""

from litex.gen import LiteXModule
from migen import C, Cat, If, Mux, Signal

from payload import PayloadStore
from virtqueue import FileSpan


class FileHeader(LiteXModule):
    """Check the packed first beat, independent of guest descriptor splits."""

    def __init__(self):
        self.first, self.request_id = Signal(128), Signal(64)
        self.length, self.capacity, self.reply_length = Signal(18), Signal(18), Signal(18)
        self.priority_lane, self.status = Signal(), Signal(8)
        self.request_ok, self.reply_ok, self.result_ok = Signal(), Signal(), Signal()
        size, code, identity = self.first[:32], self.first[32:64], self.first[64:]
        forget = ((code == 2) & (size == 48)) | ((code == 42) & (size >= 48) & (size[:4] == 0))
        ordinary = (code != 2) & (code != 42) & (code != 36) & (identity != 0)
        # Match Linux fuse_dev_do_write: -511 through -1 and no error body.
        error = (code >= 0xfffffe01) & (size == 16)
        self.comb += [
            self.request_ok.eq((size == self.length) & (size >= 40) & (size <= FileSpan.MAX_FRAME) &
                               Mux(self.priority_lane, forget, ordinary)),
            self.result_ok.eq((self.status == 0) & Mux(self.priority_lane, self.reply_length == 0,
                              (self.reply_length >= 16) & (self.reply_length <= self.capacity) &
                              (self.reply_length <= FileSpan.MAX_FRAME))),
            self.reply_ok.eq((size == self.reply_length) & (identity == self.request_id) &
                             ((code == 0) | error)),
        ]


class FileError(LiteXModule):
    """The unwritten suffix of a local 16-byte FUSE I/O error."""

    def __init__(self):
        self.request_id = Signal(64)
        self.remaining = Signal(5)
        self.data = Signal(128)
        # struct fuse_out_header, with Linux -EIO and no body.
        reply = Cat(C(16, 32), C(0xfffffffb, 32), self.request_id)
        skip = Signal(5)
        self.comb += [skip.eq(16 - self.remaining),
                      self.data.eq(Mux(self.remaining <= 16, reply >> Cat(C(0, 3), skip), 0))]


class FileControl(LiteXModule):
    """Only a verified request may reach the peer. Recheck before guest DMA."""

    def __init__(self):
        self.cancel, self.priority_lane, self.present, self.free_bank, self.offline = (Signal() for _ in range(5))
        self.end_input, self.padded, self.checked_ok, self.damaged = (Signal() for _ in range(4))
        self.first_valid, self.header_ok, self.sent = Signal(), Signal(), Signal()
        self.result, self.result_ok, self.admit_reply, self.delivered = (Signal() for _ in range(4))
        self.idle, self.start, self.fill, self.pad, self.inspect = (Signal() for _ in range(5))
        self.transmit, self.receive, self.publish, self.deliver = (Signal() for _ in range(4))
        self.release_bank, self.failed, self.returning = Signal(), Signal(), Signal()
        self.error_reply, self.error_data, self.discard = Signal(), Signal(), Signal()
        self.phase = phase = Signal(4)
        (idle, request, pad_in, check_in, send, wait, response, pad_out, check_out,
         report, data, refuse, forgot, error, error_data) = range(15)
        live = ~self.cancel
        valid = self.checked_ok & ~self.damaged
        checking = (phase == check_in) | (phase == check_out)
        accept = self.receive & self.result
        unavailable = self.offline & (phase >= send) & (phase <= report)
        local_result = Mux(self.priority_lane, forgot, error)
        checked_request = Mux(self.offline, local_result, send)
        admitted = Mux(self.error_reply, error_data, Mux(self.returning, data, idle))
        self.comb += [
            self.idle.eq(phase == idle), self.failed.eq(phase == refuse),
            self.error_reply.eq(phase == error), self.error_data.eq(live & (phase == error_data)),
            self.discard.eq((phase == error) | (phase == error_data) | ((phase == forgot) & self.offline)),
            self.returning.eq((phase >= response) & (phase <= data)),
            self.start.eq(live & ((self.idle & self.present & self.free_bank) |
                                  (accept & self.result_ok & ~self.priority_lane))),
            self.fill.eq(live & ((phase == request) | ((phase == response) & ~unavailable))),
            self.pad.eq(live & ~unavailable & ((phase == pad_in) | (phase == pad_out))),
            self.inspect.eq(live & ~unavailable & checking & valid & self.first_valid),
            self.transmit.eq(live & ~unavailable & (phase == send) & valid),
            self.receive.eq(live & ~unavailable & (phase == wait) & self.free_bank),
            self.publish.eq(live & (((phase == report) & valid & ~unavailable) |
                                   (phase == forgot) | self.failed | self.error_reply)),
            self.deliver.eq(live & (phase == data) & valid),
            self.release_bank.eq((self.transmit & self.sent) | (self.deliver & self.delivered)),
        ]
        self.sync += If(self.cancel, phase.eq(idle))\
            .Elif(unavailable, phase.eq(local_result))\
            .Elif(self.idle & self.start, phase.eq(request))\
            .Elif(self.fill & self.end_input, phase.eq(Mux(self.returning, pad_out, pad_in)))\
            .Elif(self.pad & self.padded, phase.eq(Mux(self.returning, check_out, check_in)))\
            .Elif(checking & self.damaged, phase.eq(refuse))\
            .Elif(self.inspect, phase.eq(Mux(self.header_ok, Mux(self.returning, report, checked_request), refuse)))\
            .Elif(self.transmit & self.sent, phase.eq(wait))\
            .Elif(accept, phase.eq(Mux(self.result_ok, Mux(self.priority_lane, forgot, response), refuse)))\
            .Elif(self.publish & self.admit_reply & ~self.failed, phase.eq(admitted))\
            .Elif((self.deliver | self.error_data) & self.delivered, phase.eq(idle))


class FileService(LiteXModule):
    """Repack guest fragments and serve both directions from the frozen copy."""

    def __init__(self, q, priority):
        self.control = ctrl = FileControl()
        self.header = header = FileHeader()
        self.io_error = error = FileError()
        self.store = store = PayloadStore(file_frame=True)
        self.service_flush, self.service_idle, self.offline = q.service_flush, Signal(), Signal()
        self.input_bytes, self.capacity = q.input_bytes, q.capacity
        self.request_valid, self.request_ready, self.request_last = Signal(), Signal(), Signal()
        self.request_data, self.request_size = Signal(128), Signal(5)
        self.reply_valid, self.reply_ready = Signal(), ctrl.receive
        self.reply_length, self.reply_status = Signal(18), Signal(8)
        self.output_valid, self.output_ready = Signal(), Signal()
        self.output_data, self.output_size = Signal(128), Signal(5)

        # All sizes count bytes. Neither DDR tail padding nor unused guest
        # grant space is part of the packet. One last word may need two beats.
        left, response, padding = Signal(18), Signal(18), Signal(5)
        size = Mux(ctrl.idle, q.input_bytes, self.reply_length)
        amount = Mux(left > 16, 16, left[:5])
        incoming = Mux(ctrl.returning, amount, q.request_size)
        # A local EIO has no peer payload. Its unique is from the checked
        # guest header, and q.output_size can split the 16 bytes over spans.
        error_taken = ctrl.error_data & q.output_ready
        taken = store.sink_ready & store.sink_valid
        consumed = store.source_ready & store.source_valid
        self.sync += If(ctrl.start,
            left.eq(size), padding.eq(-size[:5])
        ).Elif(ctrl.error_reply & ctrl.publish & q.reply_ready, left.eq(16))\
         .Elif(error_taken, left.eq(left - q.output_size))\
         .Elif(ctrl.pad & taken, padding.eq(padding - store.sink_size))\
         .Elif(ctrl.fill & taken, left.eq(left - incoming))\
         .Elif(ctrl.inspect, left.eq(Mux(ctrl.returning, response, q.input_bytes)))\
         .Elif(consumed, left.eq(left - store.source_size))
        self.sync += If(ctrl.receive & self.reply_valid, response.eq(self.reply_length))
        self.sync += If(ctrl.inspect & ~ctrl.returning, header.request_id.eq(store.source_data[64:]))
        self.comb += [
            ctrl.priority_lane.eq(int(priority)), ctrl.cancel.eq(q.service_flush),
            ctrl.offline.eq(self.offline), error.request_id.eq(header.request_id), error.remaining.eq(left[:5]),
            ctrl.present.eq(q.request_valid), ctrl.free_bank.eq(store.idle),
            q.service_idle.eq(self.service_idle & store.idle & ctrl.idle),
            store.cold_reset.eq(q.cold_reset),
            store.cancel.eq(ctrl.cancel | ctrl.discard),
            store.start.eq(ctrl.start), store.words.eq(size[5:] + (size[:5] != 0)),
            store.release_bank.eq(ctrl.release_bank),
            ctrl.checked_ok.eq(store.verified), ctrl.damaged.eq(store.damaged),
            ctrl.first_valid.eq(store.source_valid), header.first.eq(store.source_data),
            header.priority_lane.eq(ctrl.priority_lane), header.status.eq(self.reply_status),
            header.length.eq(q.input_bytes), header.capacity.eq(q.capacity),
            header.reply_length.eq(Mux(ctrl.receive, self.reply_length, response)),
            ctrl.header_ok.eq(Mux(ctrl.returning, header.reply_ok, header.request_ok)),
            ctrl.result.eq(self.reply_valid), ctrl.result_ok.eq(header.result_ok),
            ctrl.admit_reply.eq(q.reply_ready), ctrl.padded.eq(padding == 0),
            ctrl.end_input.eq(taken & (left == incoming)),
            store.sink_valid.eq((ctrl.fill & Mux(ctrl.returning, self.output_valid, q.request_valid)) |
                                (ctrl.pad & ~ctrl.padded)),
            store.sink_size.eq(Mux(ctrl.pad, Mux(padding > 16, 16, padding), incoming)),
            store.sink_data.eq(Mux(ctrl.pad, 0, Mux(ctrl.returning, self.output_data, q.request_data))),
            q.request_ready.eq(ctrl.fill & ~ctrl.returning & store.sink_ready),
            self.output_ready.eq(ctrl.fill & ctrl.returning & store.sink_ready),
            self.output_size.eq(amount),
            store.source_ready.eq((ctrl.transmit & self.request_ready) | (ctrl.deliver & q.output_ready)),
            store.source_size.eq(Mux(ctrl.deliver, q.output_size, amount)),
            self.request_data.eq(store.source_data), self.request_size.eq(amount),
            self.request_valid.eq(ctrl.transmit & store.source_valid), self.request_last.eq(left <= 16),
            ctrl.sent.eq(consumed & self.request_last),
            ctrl.delivered.eq((consumed | error_taken) & (left == q.output_size)),
            q.reply_valid.eq(ctrl.publish), q.reply_status.eq(ctrl.failed),
            q.reply_length.eq(Mux(ctrl.error_reply, 16, Mux(ctrl.priority_lane, 0, response))),
            q.output_valid.eq(ctrl.error_data | (ctrl.deliver & store.source_valid)),
            q.output_data.eq(Mux(ctrl.error_data, error.data, store.source_data)),
        ]
