// Same bytecode, graph mutations and unsigned 32-bit checksum as src/main.rs.
package main

import (
	"fmt"
	"math/bits"
	"os"
	"runtime"
	"strconv"
	"time"
)

const n = 16384
const mask = n - 1
const initial uint32 = 0x243f6a88

type frame struct {
	binding         uint32
	parent, closure *frame
}
type node struct {
	id    uint32
	edges *[4]*node
}

func execute(code []byte, env *frame, arg uint32) uint32 {
	var stack [8]uint32
	top := 0
	for _, op := range code {
		var v uint32
		switch op {
		case 0:
			v = env.binding
		case 1:
			v = env.parent.binding
		case 2:
			v = arg
		case 3, 4, 5:
			top -= 2
			a, b := stack[top], stack[top+1]
			if op == 3 {
				v = a + b
			} else if op == 4 {
				v = a * b
			} else {
				v = a ^ b
			}
		case 6:
			return stack[top-1]
		default:
			panic("bad opcode")
		}
		stack[top] = v
		top++
	}
	panic("no return")
}

func vm(count, batch int, times []int64) uint32 {
	code := []byte{0, 1, 3, 2, 4, 1, 2, 5, 3, 6}
	var slots [256]*frame
	r, sum := uint32(0x12345678), initial
	for base := 0; base < count; base += batch {
		start := time.Now()
		for j := base; j < base+batch; j++ {
			i := uint32(j)
			r = r*1664525 + 1013904223
			parent := &frame{binding: r}
			parent.closure = &frame{binding: r ^ i, parent: parent}
			if i&15 == 0 {
				slots[(r>>8)&255] = parent.closure
			}
			sum = bits.RotateLeft32(sum+execute(code, parent.closure, sum+i), 7)
			if i&31 == 0 {
				if env := slots[(r>>16)&255]; env != nil {
					sum ^= execute(code, env, i)
				}
			}
		}
		times[base/batch] = time.Since(start).Nanoseconds()
	}
	for _, env := range slots {
		if env != nil {
			sum ^= env.binding
		}
	}
	return sum
}

func walk(v *node, state uint32, hops int) uint32 {
	value := bits.RotateLeft32(state, 5) + v.id
	if hops == 0 {
		return value
	}
	return walk(v.edges[value>>30], value, hops-1)
}

func graph(count, batch int, times []int64, writeMask uint32) uint32 {
	table := make([]*node, n)
	for i := range table {
		table[i] = &node{id: uint32(i)}
	}
	for i, v := range table {
		v.edges = &[4]*node{table[(i+1)&mask], table[(i*37+11)&mask], table[i^1234], table[(i+mask)&mask]}
	}
	r, sum := uint32(0x12345678), initial
	for base := 0; base < count; base += batch {
		start := time.Now()
		for j := base; j < base+batch; j++ {
			i := uint32(j)
			r = r*1664525 + 1013904223
			a, b := table[(r>>8)&mask], table[(r>>17)&mask]
			id := n + i*2
			left := &node{id, &[4]*node{a, b, a, b}}
			right := &node{id + 1, &[4]*node{left, b, a, b}}
			left.edges[2] = right
			if i&writeMask == 0 {
				a.edges[3] = left
			}
			if i&63 == 0 {
				b.edges[1] = a
			}
			sum = bits.RotateLeft32(sum+walk(right, r, 6), 3)
		}
		times[base/batch] = time.Since(start).Nanoseconds()
	}
	for _, v := range table {
		sum ^= v.edges[3].id
	}
	return sum
}

func run(name string, count, batch int, times []int64) uint32 {
	switch name {
	case "vm":
		return vm(count, batch, times)
	case "graph":
		return graph(count, batch, times, 7)
	case "graph-hot":
		return graph(count, batch, times, 0)
	case "graph-cold":
		return graph(count, batch, times, ^uint32(0))
	default:
		panic("unknown workload")
	}
}

func arg(i int) int {
	v, e := strconv.Atoi(os.Args[i])
	if e != nil {
		panic(e)
	}
	return v
}

func main() {
	name, count, batch, warm := os.Args[1], arg(2), arg(3), arg(4)
	for j := 0; warm > 0 && j < 3; j++ {
		run(name, warm, batch, make([]int64, warm/batch))
		runtime.GC()
	}
	times := make([]int64, count/batch)
	var before, after runtime.MemStats
	runtime.ReadMemStats(&before)
	start := time.Now()
	sum := run(name, count, batch, times)
	elapsed := time.Since(start).Nanoseconds()
	runtime.ReadMemStats(&after)
	start = time.Now()
	runtime.GC()
	drain := time.Since(start).Nanoseconds()
	fmt.Println("RESULT", sum, elapsed, drain, after.NumGC-before.NumGC, after.HeapAlloc)
	fmt.Print("BATCH")
	for _, t := range times {
		fmt.Print(" ", t)
	}
	fmt.Println()
	fmt.Println("GO", after.PauseTotalNs-before.PauseTotalNs, after.Mallocs-before.Mallocs, after.TotalAlloc-before.TotalAlloc)
	fmt.Print("PROBE")
	// Runtime exposes only the most recent 256 pause totals.
	for j := before.NumGC; j < after.NumGC; j++ {
		if after.NumGC-j <= 256 {
			fmt.Print(" ", after.PauseNs[j%256])
		}
	}
	fmt.Println()
}
