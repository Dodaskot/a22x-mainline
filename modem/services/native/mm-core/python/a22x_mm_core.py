"""C ABI v1 adapter. Caller owns the verified library, source bytes and cursor."""
from binascii import unhexlify
from ctypes import POINTER, c_char_p, c_int32, c_size_t, c_uint32
from struct import Struct


_ABI = 0x00010000
_MAX = 64
_Buffer = c_uint32 * (_MAX * 4)
_row = Struct("=4I").unpack_from


class EventSelector:
    """Bind once to the library from the already selected immutable package."""

    __slots__ = ("_call",)

    def __init__(self, library):
        version = library.a22x_mm_abi_v1
        version.argtypes = ()
        version.restype = c_uint32
        if version() != _ABI:
            raise OSError("incompatible event selector ABI")
        operation = library.a22x_mm_events_v1
        operation.argtypes = (c_char_p, c_size_t, c_uint32, c_uint32, POINTER(c_uint32), c_size_t)
        operation.restype = c_int32
        self._call = operation

    def select(self, data, seen, *, calls=False, boundary=False):
        if (type(data) is not bytes or type(seen) is not int or not 0 <= seen <= 0xffffffff
                or type(calls) is not bool or type(boundary) is not bool):
            raise OSError("invalid event selection")
        if not data:
            return []
        rows = _Buffer()
        count = self._call(data, len(data), seen, calls | (boundary << 1), rows, _MAX)
        if count == -3:
            raise OSError("incomplete SEC boundary")
        if not 0 <= count <= _MAX:
            raise OSError("event selection failed")
        result = []
        # The C ABI validates the hex and bounds. Materialize only rows the
        # original Python handler needs. No bytes are kept on this object.
        for i in range(count):
            sequence, _, start, size = _row(rows, i * 16)
            if sequence <= seen or start + size >= len(data) or data[start + size] != 10:
                raise OSError("invalid event span")
            row = data[start:start + size].decode("ascii", "replace").split()
            try:
                payload = unhexlify(row[2]) if calls else (unhexlify(row[4]) if len(row) == 5 else b"")
            except (ValueError, IndexError):
                raise OSError("inconsistent event selector") from None
            result.append((sequence, row, payload))
            seen = sequence
        return result
