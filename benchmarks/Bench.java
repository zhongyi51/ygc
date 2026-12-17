import java.lang.management.GarbageCollectorMXBean;
import java.lang.management.ManagementFactory;
import java.util.List;

// Java int arithmetic has the same low 32 bits as wrapping u32 operations.
public final class Bench {
    static final int N = 16384, MASK = N - 1, INITIAL = 0x243f6a88;
    static final class Frame {
        int binding;
        Frame parent, closure;
        Frame(int binding, Frame parent) { this.binding = binding; this.parent = parent; }
    }
    static final class Node {
        final int id;
        Node[] edges;
        Node(int id, Node[] edges) { this.id = id; this.edges = edges; }
    }

    static int execute(byte[] code, Frame env, int arg, int[] stack) {
        int top = 0;
        for (byte op : code) {
            int v;
            switch (op) {
                case 0 -> v = env.binding;
                case 1 -> v = env.parent.binding;
                case 2 -> v = arg;
                case 3, 4, 5 -> {
                    top -= 2;
                    int a = stack[top], b = stack[top + 1];
                    v = op == 3 ? a + b : op == 4 ? a * b : a ^ b;
                }
                case 6 -> { return stack[top - 1]; }
                default -> throw new AssertionError("bad opcode");
            }
            stack[top++] = v;
        }
        throw new AssertionError("no return");
    }

    static int vm(int count, int batch, long[] times) {
        byte[] code = {0, 1, 3, 2, 4, 1, 2, 5, 3, 6};
        Frame[] slots = new Frame[256];
        int[] stack = new int[8];
        int r = 0x12345678, sum = INITIAL;
        for (int base = 0; base < count; base += batch) {
            long start = System.nanoTime();
            for (int i = base; i < base + batch; i++) {
                r = r * 1664525 + 1013904223;
                Frame parent = new Frame(r, null);
                parent.closure = new Frame(r ^ i, parent);
                if ((i & 15) == 0) slots[(r >>> 8) & 255] = parent.closure;
                sum = Integer.rotateLeft(sum + execute(code, parent.closure, sum + i, stack), 7);
                if ((i & 31) == 0) {
                    Frame env = slots[(r >>> 16) & 255];
                    if (env != null) sum ^= execute(code, env, i, stack);
                }
            }
            times[base / batch] = System.nanoTime() - start;
        }
        for (Frame env : slots) if (env != null) sum ^= env.binding;
        return sum;
    }

    static int walk(Node node, int state, int hops) {
        int value = Integer.rotateLeft(state, 5) + node.id;
        return hops == 0 ? value : walk(node.edges[value >>> 30], value, hops - 1);
    }

    static int graph(int count, int batch, long[] times, int writeMask) {
        Node[] table = new Node[N];
        for (int i = 0; i < N; i++) table[i] = new Node(i, null);
        for (int i = 0; i < N; i++) {
            table[i].edges = new Node[]{table[(i + 1) & MASK], table[(i * 37 + 11) & MASK],
                                       table[i ^ 1234], table[(i + MASK) & MASK]};
        }
        int r = 0x12345678, sum = INITIAL;
        for (int base = 0; base < count; base += batch) {
            long start = System.nanoTime();
            for (int i = base; i < base + batch; i++) {
                r = r * 1664525 + 1013904223;
                Node a = table[(r >>> 8) & MASK], b = table[(r >>> 17) & MASK];
                int id = N + i * 2;
                Node left = new Node(id, new Node[]{a, b, a, b});
                Node right = new Node(id + 1, new Node[]{left, b, a, b});
                left.edges[2] = right;
                if ((i & writeMask) == 0) a.edges[3] = left;
                if ((i & 63) == 0) b.edges[1] = a;
                sum = Integer.rotateLeft(sum + walk(right, r, 6), 3);
            }
            times[base / batch] = System.nanoTime() - start;
        }
        for (Node v : table) sum ^= v.edges[3].id;
        return sum;
    }

    static int run(String name, int count, int batch, long[] times) {
        return switch (name) {
            case "vm" -> vm(count, batch, times);
            case "graph" -> graph(count, batch, times, 7);
            case "graph-hot" -> graph(count, batch, times, 0);
            case "graph-cold" -> graph(count, batch, times, -1);
            default -> throw new IllegalArgumentException(name);
        };
    }

    static long collections(List<GarbageCollectorMXBean> beans) {
        long total = 0;
        for (GarbageCollectorMXBean b : beans) total += b.getCollectionCount();
        return total;
    }
    static volatile int sink;
    public static void main(String[] args) {
        String name = args[0];
        int count = Integer.parseInt(args[1]), batch = Integer.parseInt(args[2]);
        int warm = Integer.parseInt(args[3]);
        var beans = ManagementFactory.getGarbageCollectorMXBeans();
        boolean probes = System.getenv("PROBES") != null;
        for (int j = 0; warm > 0 && j < 3; j++) {
            sink = run(name, warm, batch, new long[warm / batch]);
            System.gc();
        }
        long[] times = new long[count / batch];
        long before = collections(beans);
        if (probes) System.out.println("BEGIN");
        long start = System.nanoTime();
        int result = run(name, count, batch, times);
        long time = System.nanoTime() - start;
        if (probes) System.out.println("END");
        long cycles = collections(beans) - before;
        long used = Runtime.getRuntime().totalMemory() - Runtime.getRuntime().freeMemory();
        start = System.nanoTime();
        System.gc();
        long drain = System.nanoTime() - start;
        System.out.printf("RESULT %d %d %d %d %d%n", Integer.toUnsignedLong(result), time, drain, cycles, used);
        StringBuilder out = new StringBuilder("BATCH");
        for (long value : times) out.append(' ').append(value);
        System.out.println(out);
    }
}
