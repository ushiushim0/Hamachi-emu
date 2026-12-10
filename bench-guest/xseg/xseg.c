// Accesses that cross the 128 MiB fastmem segment boundaries at 0x8000000 and 0x10000000 through
// one base register (Hayate's cached bases reach the next segment through a window's slack).
// Prints one checksum per test; run natively and under hayate-run, the output must match.
// Syscalls: write(64), exit_group(94).
typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned char u8;

#define BUF (300ul << 20)
static u8 buf[BUF] __attribute__((aligned(4096)));

static long sys3(long n, long a, long b, long c) {
    register long x8 __asm__("x8") = n;
    register long x0 __asm__("x0") = a;
    register long x1 __asm__("x1") = b;
    register long x2 __asm__("x2") = c;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory", "cc");
    return x0;
}
static void put(const char *s) {
    long n = 0;
    while (s[n]) n++;
    sys3(64, 1, (long)s, n);
}
static void hex(const char *name, u64 v) {
    char b[40];
    int i = 0;
    while (name[i]) { b[i] = name[i]; i++; }
    b[i++] = '\t';
    for (int k = 15; k >= 0; k--) b[i++] = "0123456789abcdef"[(v >> (k * 4)) & 15];
    b[i++] = '\n';
    b[i] = 0;
    put(b);
}
static u64 mix(u64 h, u64 v) { return (h ^ v) * 0x100000001b3ul + (h >> 29); }
static u8 *at(u64 va) { return (u8 *)va; }

__attribute__((noinline)) static u64 fill(u64 lo, u64 hi) {
    for (u64 a = lo; a < hi; a += 8) *(u64 *)at(a) = a * 0x9e3779b97f4a7c15ul;
    return 0;
}
// Struct-like reads at large positive offsets from a base just below a boundary.
__attribute__((noinline)) static u64 big_pos(u64 *p) {
    return p[0] ^ p[1] ^ p[100] ^ p[1000] ^ p[4000] ^ p[4095];
}
// Negative offsets from a base just above a boundary.
__attribute__((noinline)) static u64 neg(u64 *p) {
    return p[-1] + p[-2] + p[-17] + p[-31] + p[-32] + p[0];
}
// A pointer walking across the boundary, several accesses per step (drift within one trace).
__attribute__((noinline)) static u64 walk(u64 *p, long n) {
    u64 h = 0;
    for (long i = 0; i < n; i += 4) {
        h = mix(h, p[0] + p[1]);
        h = mix(h, p[2] ^ p[3]);
        p += 4;
    }
    return h;
}
// Writes through a base on one side, reads through a base on the other side.
__attribute__((noinline)) static u64 write_across(u64 *p, u64 seed) {
    p[0] = seed;
    p[3] = seed + 3;
    p[600] = seed + 600;
    p[2047] = seed + 2047;
    return 0;
}
__attribute__((noinline)) static u64 read_back(volatile u64 *q) {
    return q[0] ^ (q[3] << 1) ^ (q[600] << 2) ^ (q[2047] << 3);
}
// Pre/post-indexed pair loads walking across.
__attribute__((noinline)) static u64 pairs(u64 *p, long n) {
    u64 h = 0;
    while (n--) {
        u64 a, b;
        __asm__ volatile("ldp %0, %1, [%2], #16" : "=r"(a), "=r"(b), "+r"(p) : : "memory");
        h = mix(h, a - b);
    }
    return h;
}

static void run(u64 edge, const char *tag) {
    char name[16];
    int i = 0;
    while (tag[i]) { name[i] = tag[i]; i++; }
    name[i + 1] = 0;
    fill(edge - (1 << 20), edge + (1 << 20));
    name[i] = 'a'; hex(name, big_pos((u64 *)at(edge - 8)));
    name[i] = 'b'; hex(name, big_pos((u64 *)at(edge - 32760)));
    name[i] = 'c'; hex(name, neg((u64 *)at(edge + 8)));
    name[i] = 'd'; hex(name, neg((u64 *)at(edge + 128)));
    name[i] = 'e'; hex(name, walk((u64 *)at(edge - 4096), 4096 / 8 * 2));
    write_across((u64 *)at(edge - 24), edge);
    name[i] = 'f'; hex(name, read_back((volatile u64 *)at(edge - 24)));
    write_across((u64 *)at(edge - 4800), edge ^ 0x55);
    name[i] = 'g'; hex(name, read_back((volatile u64 *)at(edge - 4800)) ^ *(volatile u64 *)at(edge));
    name[i] = 'h'; hex(name, pairs((u64 *)at(edge - 1024), 128));
    name[i] = 'i'; hex(name, walk((u64 *)at(edge - 3 * 8), 64));
}

int main(void) {
    u64 lo = (u64)buf, hi = lo + BUF;
    if (lo + (1 << 20) < 0x8000000ul && hi - (1 << 20) > 0x8000000ul) run(0x8000000ul, "x1");
    if (lo + (1 << 20) < 0x10000000ul && hi - (1 << 20) > 0x10000000ul) run(0x10000000ul, "x2");
    hex("buf", lo);
    return 0;
}

__asm__(
    ".text\n"
    ".globl _start\n"
    "_start:\n"
    "    bl main\n"
    "    mov x8, #94\n"
    "    svc #0\n");
