"""Phase 0: ns per call PyPy -> Rust via cffi ABI mode."""
import sys, time
from cffi import FFI
ffi = FFI()
ffi.cdef("""
unsigned int k0n_noop(void);
unsigned int k0n_sum(const unsigned char *buf, size_t len);
unsigned long long k0n_run(unsigned char *mem, unsigned int pc, unsigned long long steps);
""")
lib = ffi.dlopen(sys.argv[1])
N = int(sys.argv[2]) if len(sys.argv) > 2 else 10_000_000

def bench(name, fn, n=N):
    fn(n // 100)                         # warm up the JIT
    t0 = time.perf_counter(); c0 = time.process_time()
    fn(n)
    t1 = time.perf_counter(); c1 = time.process_time()
    print("%-34s %7.1f ns/call wall  %7.1f ns/call cpu" % (name, (t1 - t0) * 1e9 / n, (c1 - c0) * 1e9 / n))

def empty(n):
    x = 0
    for i in range(n):
        x += i & 1
    return x

def noop(n):
    f = lib.k0n_noop
    x = 0
    for i in range(n):
        x += f()
    return x

buf = bytearray(range(256)) * 4          # 1 KiB
def sum_from_buffer_each(n):
    f = lib.k0n_sum
    x = 0
    for i in range(n):
        x += f(ffi.from_buffer(buf), 16)
    return x

cbuf = ffi.from_buffer(buf)
def sum_cached_cdata(n):
    f = lib.k0n_sum
    x = 0
    for i in range(n):
        x += f(cbuf, 16)
    return x

mem = bytearray(0x10000)
cmem = ffi.from_buffer(mem)
def run_loop(n, steps=1):
    f = lib.k0n_run
    done = 0
    pc = 0
    for i in range(n):
        done += f(cmem, pc, steps)
        pc = (pc + 7) & 0xFFFF
    return done

bench("empty python loop", empty)
bench("noop()", noop)
bench("sum(from_buffer each call, 16 B)", sum_from_buffer_each)
bench("sum(cached cdata, 16 B)", sum_cached_cdata)
bench("run(mem, pc, 1) in a python loop", run_loop)
bench("run(mem, pc, 100) in a python loop", lambda n: run_loop(n, 100), N // 10)
# the shared buffer is the same memory on both sides
mem[5] = 41
before = mem[5]
lib.k0n_run(cmem, 5, 1)
print("shared buffer: python sees native write:", before, "->", mem[5])
