"""The Rust library, as Python functions that raise what goes wrong."""

import ctypes
import os
import sys
from ctypes import POINTER, Structure, c_char_p, c_int32, c_int64, c_uint8, c_uint16, c_uint32, c_uint64, c_void_p

_NAME = "libbraid.dylib" if sys.platform == "darwin" else "libbraid.so"
_lib = ctypes.CDLL(os.environ.get("BRAID_LIBRARY") or os.path.join(os.path.dirname(__file__), _NAME))


class Joined(Structure):
    _fields_ = [("changed", c_uint64), ("at", c_uint64), ("copies", c_uint32)]


def _function(name, result, *arguments):
    function = getattr(_lib, name)
    function.restype, function.argtypes = result, arguments
    return function


error = _function("braid_error", c_char_p)


def _checked(name, result, *arguments):
    function = _function(name, result, *arguments)

    def call(*given):
        got = function(*given)
        if got is None or (result is not c_void_p and got < 0):
            raise OSError(error().decode())
        return got

    return call


arena = _checked("braid_arena", c_void_p, c_uint64)
memory = _function("braid_memory", c_void_p, c_void_p)
allocate = _checked("braid_allocate", c_int64, c_void_p, c_uint64, c_uint32, c_uint32)
settle = _checked("braid_settle", c_int32, c_void_p)
undo = _checked("braid_undo", c_int32, c_void_p)
gate = _checked("braid_gate", c_void_p, c_char_p)
gate_port = _checked("braid_gate_port", c_int32, c_void_p, POINTER(c_uint8))
gate_close = _function("braid_gate_close", None, c_void_p)
receive = _checked("braid_receive", c_void_p, c_void_p, c_void_p, c_uint32)
wait = _checked("braid_wait", c_int32, c_void_p, c_uint32, POINTER(c_uint32), c_uint32)
failed = _checked("braid_failed", c_int32, c_void_p)
again = _checked("braid_again", c_int32, c_void_p, c_uint32)
give_up = _function("braid_give_up", None, c_void_p)
join = _checked("braid_join", c_int32, c_void_p, c_void_p, POINTER(Joined), POINTER(c_uint32))
send = _checked("braid_send", c_int32, c_void_p, c_char_p, c_uint16, POINTER(c_uint8), c_uint32, c_uint32, c_uint32)
send_failure = _checked(
    "braid_send_failure", c_int32, c_char_p, c_uint16, POINTER(c_uint8), c_uint32, c_uint32, c_char_p, c_uint64,
    c_uint32,
)
