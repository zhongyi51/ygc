"""Independent unsigned arithmetic and flat integer graphs. No managed pointers."""

from array import array
from functools import lru_cache

MASK = (1 << 32) - 1


def rot(x, k):
    x &= MASK
    return (x << k & MASK) | (x >> (32 - k))


def vm(total, init, checksum):
    state = init
    saved = [None] * 256

    def formula(local, parent, arg):
        return ((local + parent) * arg + (parent ^ arg)) & MASK

    for i in range(total):
        state = (1664525 * state + 1013904223) & MASK
        frame = state ^ i, state
        if i % 16 == 0:
            saved[(state >> 8) % 256] = frame
        checksum = rot(checksum + formula(*frame, (checksum + i) & MASK), 7)
        if i % 32 == 0:
            previous = saved[(state >> 16) % 256]
            if previous is not None:
                checksum ^= formula(*previous, i)
    for item in saved:
        if item is not None:
            checksum ^= item[0]
    return checksum


@lru_cache(None)
def topology(size):
    links = array("I")
    for i in range(size):
        links.extend(((i + 1) % size, (i * 37 + 11) % size, (i ^ 1234) % size, (i - 1) % size))
    return links


def graph(total, init, checksum, size, period):
    """period None means immutable shared table plus a separate exchange bank."""
    state = init
    links = topology(size)[:]
    for i in range(total):
        state = (1664525 * state + 1013904223) & MASK
        a, b = (state >> 8) % size, (state >> 17) % size
        idx = size + i * 2
        links.extend((a, b, idx + 1, b, idx, b, a, b))
        if period is not None:
            if i % period == 0:
                links[4 * a + 3] = idx
            if i % 64 == 0:
                links[4 * b + 1] = a
        cursor, value = idx + 1, state
        for _ in range(6):
            value = (rot(value, 5) + cursor) & MASK
            cursor = links[4 * cursor + (value >> 30)]
        checksum = rot(checksum + rot(value, 5) + cursor, 3)
    if period is not None:
        for i in range(size):
            checksum ^= links[4 * i + 3]
    return checksum


def family(name):
    if name.startswith("vm"):
        return "vm"
    if name.startswith("graph"):
        return name.removesuffix("-inline")
    if name.startswith("hub"):
        return "hub"
    return name


@lru_cache(None)
def expected(case, count, tasks, synchronous):
    assert count % tasks == 0
    aggregate = 0
    for lane in range(tasks):
        init = 0x12345678 ^ (lane * 0x9E3779B9 & MASK)
        checksum = 0x243F6A88 ^ lane
        n = count // tasks
        if case == "vm":
            checksum = vm(n, init, checksum)
        elif case == "timer":
            assert not synchronous and n == 1
        elif case == "ast":
            assert synchronous
            for i in range(n):
                state = (1664525 * i + 1013904223) & MASK
                node = 1
                for _ in range(15):
                    node = 2 * node + (state >> (node % 16)) % 2
                checksum = rot(checksum, 7) ^ ((state + node) & MASK)
        else:
            size = 16384 if synchronous or case == "hub" else 1024
            period = {"graph": 8, "graph-hot": 1, "graph-cold": 2**32, "hub": None}[case]
            checksum = graph(n, init, checksum, size, period)
        aggregate = rot(aggregate, 5) ^ checksum
    return aggregate


def allocations(case, count, tasks, synchronous):
    if case == "timer":
        return 0
    if family(case) == "vm":
        if case in ("vm-send", "vm-borrow", "vm-borrow-once"):
            return 2 * ((count // tasks + 15) // 16) * tasks
        return 2 * count
    if case == "ast":
        return 65535 + 2 * count
    if family(case) == "hub":
        return 16386 + 2 * count
    return (16384 if synchronous else 1024 * tasks) + 2 * count
