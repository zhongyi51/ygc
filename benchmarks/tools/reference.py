"""Independent checksums for each workload. No GC, closures or bytecode dispatch."""
from functools import lru_cache

WORD = (1 << 32) - 1
SIZE = 16384


def rotate(x, by):
    x &= WORD
    return ((x << by) | (x >> (32 - by))) & WORD


def vm(n):
    state, checksum = 0x12345678, 0x243F6A88
    saved = [None] * 256

    def formula(local, parent, arg):
        return ((local + parent) * arg + (parent ^ arg)) & WORD

    for i in range(n):
        state = (1664525 * state + 1013904223) & WORD
        pair = (state ^ i, state)
        if i % 16 == 0:
            saved[(state >> 8) % 256] = pair
        checksum = rotate(checksum + formula(*pair, (checksum + i) & WORD), 7)
        if i % 32 == 0:
            recall = saved[(state >> 16) % 256]
            if recall:
                checksum ^= formula(*recall, i)
    for pair in saved:
        if pair:
            checksum ^= pair[0]
    return checksum


def graph(n, period):
    state, checksum = 0x12345678, 0x243F6A88
    links = [[(i+1) % SIZE, (i*37+11) % SIZE, i ^ 1234, (i-1) % SIZE]
             for i in range(SIZE)]
    for i in range(n):
        state = (1664525 * state + 1013904223) & WORD
        a, b = (state >> 8) % SIZE, (state >> 17) % SIZE
        index = len(links)
        links.append([a, b, index+1, b])
        links.append([index, b, a, b])
        if (i % period == 0 if period else i % 65536 < 32768):
            links[a][3] = index
        if i % 64 == 0:
            links[b][1] = a
        cursor, value = index+1, state
        for _ in range(6):
            value = (rotate(value, 5) + cursor) & WORD
            cursor = links[cursor][value >> 30]
        checksum = rotate(checksum + rotate(value, 5) + cursor, 3)
    for neighbors in links[:SIZE]:
        checksum ^= neighbors[3]
    return checksum


@lru_cache(None)
def expected(case, count):
    if case.startswith("vm"):
        return vm(count)
    if case == "graph-shift":
        return graph(count, 0)
    if case == "ast":
        total = 0x243F6A88
        for i in range(count):
            state = (i * 1664525 + 1013904223) & WORD
            node = 1
            for _ in range(15):
                node = 2 * node + (state >> (node % 16)) % 2
            total = rotate(total, 7) ^ ((state + node) & WORD)
        return total
    if case == "cache":
        total = 0x243F6A88
        for i in range(count):
            val = (1664525 * i + 1013904223) & WORD
            if i + 512 < count:
                total = rotate(total, 7) ^ val
            else:
                total = (total + val) & WORD
        return total
    if case == "old-edges":
        total = 0x243F6A88
        edges = [[i] * 2048 for i in range(64)]
        for i in range(count):
            row = edges[i % 64]
            index = (i // 64) % 2048
            total = rotate(total, 3) ^ row[index]
            row[index] = ((1664525 * i + 1013904223) >> 16) % 256
        return (total + sum(row[199] for row in edges)) & WORD
    if case.startswith("graph"):
        return graph(count, {"graph": 8, "graph-hot": 1, "graph-cold": 1 << 32}[case])
    if case == "retain":
        return (count * (count - 1) // 2) & WORD
    if case == "leaf":
        return (count-1, 1, count, 0)[(count-1) % 4]
    if case == "swap":
        values, total = list(range(4096)), 0
        for i in range(count):
            j = i % 4096
            values[j], values[0] = values[0], values[j]
        for v in values:
            total = rotate(total, 5) ^ v
        return total
    raise ValueError(case)
