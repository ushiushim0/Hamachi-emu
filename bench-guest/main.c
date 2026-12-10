// hbench: freestanding AArch64 Linux CPU benchmark suite (no libc).
// Syscalls used: write(64), exit_group(94), clock_gettime(113).
#include <arm_neon.h>
#include <stddef.h>
#include <stdint.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int64_t i64;
typedef int32_t i32;

// ---------------------------------------------------------------- sizes
#define INTLOOP_ITERS 100000000u
#define FIB_N 38
#define SIEVE_N (16u * 1024 * 1024)
#define SIEVE_REPS 3
#define QSORT_N (1u << 20)
#define QSORT_ROUNDS 4
#define MEMCPY_BYTES (4u * 1024 * 1024)
#define MEMCPY_ROUNDS 300 /* per variant; one round = copy a->b then b->a */
#define PTR_BYTES (16u * 1024 * 1024)
#define PTR_NODES (PTR_BYTES / sizeof(struct node))
#define PTR_STEPS 8000000u
#define INTERP_INNER 1000
#define INTERP_RUNS 14000
#define MATMUL_N 128
#define MATMUL_REPS 100
#define CRC_BYTES (4u * 1024 * 1024)
#define CRC_PASSES 40
#define STR_COUNT 65536u
#define STR_STRIDE 16u
#define STR_PASSES 300

// ---------------------------------------------------------------- syscalls
static inline i64 sys3(i64 n, i64 a, i64 b, i64 c) {
    register i64 x8 __asm__("x8") = n;
    register i64 x0 __asm__("x0") = a;
    register i64 x1 __asm__("x1") = b;
    register i64 x2 __asm__("x2") = c;
    __asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2) : "memory", "cc");
    return x0;
}
static void sys_write(const char *p, u64 n) { sys3(64, 1, (i64)p, (i64)n); }
struct ts { i64 sec, nsec; };
static u64 now_ns(void) {
    struct ts t;
    sys3(113, 1, (i64)&t, 0);
    return (u64)t.sec * 1000000000ull + (u64)t.nsec;
}

// ---------------------------------------------------------------- libc bits
void *memcpy(void *d, const void *s, size_t n) {
    u8 *dd = d;
    const u8 *ss = s;
    while (n--) *dd++ = *ss++;
    return d;
}
void *memmove(void *d, const void *s, size_t n) {
    u8 *dd = d;
    const u8 *ss = s;
    if (dd < ss) {
        while (n--) *dd++ = *ss++;
    } else {
        dd += n;
        ss += n;
        while (n--) *--dd = *--ss;
    }
    return d;
}
void *memset(void *d, int c, size_t n) {
    u8 *dd = d;
    while (n--) *dd++ = (u8)c;
    return d;
}
int memcmp(const void *a, const void *b, size_t n) {
    const u8 *x = a, *y = b;
    for (; n; n--, x++, y++)
        if (*x != *y) return *x - *y;
    return 0;
}

// Local helpers (distinct names so the compiler can't fold them into the above).
static size_t h_strlen(const char *s) {
    const char *p = s;
    while (*p) p++;
    return (size_t)(p - s);
}
static int h_strcmp(const char *a, const char *b) {
    while (*a && *a == *b) { a++; b++; }
    return (u8)*a - (u8)*b;
}
static int h_streq(const char *a, const char *b) {
    for (; *a == *b; a++, b++)
        if (!*a) return 1;
    return 0;
}

// ---------------------------------------------------------------- output
static void put(const char *s) { sys_write(s, h_strlen(s)); }
static char *fmt_dec(char *o, u64 v) {
    char t[24];
    int n = 0;
    do { t[n++] = (char)('0' + v % 10); v /= 10; } while (v);
    while (n) *o++ = t[--n];
    return o;
}
static char *fmt_hex(char *o, u64 v) {
    static const char d[] = "0123456789abcdef";
    for (int s = 60; s >= 0; s -= 4) *o++ = d[(v >> s) & 15];
    return o;
}
static void report(const char *name, u64 ns, u64 sum) {
    char buf[96], *o = buf;
    while (*name) *o++ = *name++;
    *o++ = '\t';
    o = fmt_dec(o, ns);
    *o++ = '\t';
    o = fmt_hex(o, sum);
    *o++ = '\n';
    sys_write(buf, (u64)(o - buf));
}

static inline u64 mix(u64 h, u64 v) { return (h ^ v) * 0x100000001b3ull + (h >> 29); }
static inline u32 xs32(u32 *s) {
    u32 x = *s;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    return *s = x;
}

#define TIMED(NAMESTR, EXPR)            \
    do {                                \
        u64 t0_ = now_ns();             \
        u64 r_ = (EXPR);                \
        u64 t1_ = now_ns();             \
        report(NAMESTR, t1_ - t0_, r_); \
    } while (0)

// ---------------------------------------------------------------- 1 intloop
static u64 bench_intloop(void) {
    u64 x = 1, a = 0;
    for (u64 i = 0; i < INTLOOP_ITERS; i++) {
        x = x * 6364136223846793005ull + 1442695040888963407ull;
        a += x >> 33;
        a ^= x << 7;
        if (((x >> 40) & 7) == 0) a += i * 3;
        else a = (a >> 1) ^ x;
    }
    return a ^ x;
}

// ---------------------------------------------------------------- 2 fib
static __attribute__((noinline)) u32 fib(u32 n) {
    if (n < 2) return n;
    u32 a = fib(n - 1);
    __asm__ volatile("" ::: "memory");
    return a + fib(n - 2);
}
static u64 bench_fib(void) { return fib(FIB_N); }

// ---------------------------------------------------------------- 3 sieve
static u8 sieve_buf[SIEVE_N];
static u64 bench_sieve(void) {
    u64 h = 0;
    for (int r = 0; r < SIEVE_REPS; r++) {
        memset(sieve_buf, 0, SIEVE_N);
        u32 n = SIEVE_N - (u32)r * 1000;
        for (u64 i = 2; i * i < n; i++)
            if (!sieve_buf[i])
                for (u64 j = i * i; j < n; j += i) sieve_buf[j] = 1;
        u64 cnt = 0;
        for (u32 i = 2; i < n; i++) cnt += !sieve_buf[i];
        h = mix(h, cnt);
    }
    return h;
}

// ---------------------------------------------------------------- 4 qsort
static i32 q_src[QSORT_N], q_arr[QSORT_N];
static void isort(i32 *a, i64 n) {
    for (i64 i = 1; i < n; i++) {
        i32 v = a[i];
        i64 j = i - 1;
        while (j >= 0 && a[j] > v) { a[j + 1] = a[j]; j--; }
        a[j + 1] = v;
    }
}
static void qs(i32 *a, i64 n) {
    while (n > 16) {
        i32 x = a[0], y = a[n / 2], z = a[n - 1];
        i32 p = x < y ? (y < z ? y : (x < z ? z : x)) : (x < z ? x : (y < z ? z : y));
        i64 i = 0, j = n - 1;
        for (;;) {
            while (a[i] < p) i++;
            while (a[j] > p) j--;
            if (i >= j) break;
            i32 t = a[i]; a[i] = a[j]; a[j] = t;
            i++; j--;
        }
        i64 ln = j + 1;
        if (ln < n - ln) { qs(a, ln); a += ln; n -= ln; }
        else { qs(a + ln, n - ln); n = ln; }
    }
    isort(a, n);
}
static void setup_qsort(void) {
    u32 s = 2463534242u;
    for (u32 i = 0; i < QSORT_N; i++) q_src[i] = (i32)xs32(&s);
}
static u64 bench_qsort(void) {
    u64 h = 0;
    for (u32 r = 0; r < QSORT_ROUNDS; r++) {
        for (u32 i = 0; i < QSORT_N; i++) q_arr[i] = q_src[i] + (i32)(r * 0x9e3779b9u);
        qs(q_arr, QSORT_N);
        for (u32 i = 1; i < QSORT_N; i++)
            if (q_arr[i - 1] > q_arr[i]) h = mix(h, 0xdeadull); // sortedness violation
        for (u32 i = 0; i < QSORT_N; i += 97) h = mix(h, (u32)q_arr[i]);
    }
    return h;
}

// ---------------------------------------------------------------- 5 memcpy
static u64 mc_a[MEMCPY_BYTES / 8] __attribute__((aligned(64)));
static u64 mc_b[MEMCPY_BYTES / 8] __attribute__((aligned(64)));
static void copy64(u64 *d, const u64 *s, size_t words) {
    for (size_t i = 0; i < words; i += 8) {
        u64 a0 = s[i], a1 = s[i + 1], a2 = s[i + 2], a3 = s[i + 3];
        u64 a4 = s[i + 4], a5 = s[i + 5], a6 = s[i + 6], a7 = s[i + 7];
        d[i] = a0; d[i + 1] = a1; d[i + 2] = a2; d[i + 3] = a3;
        d[i + 4] = a4; d[i + 5] = a5; d[i + 6] = a6; d[i + 7] = a7;
    }
}
static void copy128(u64 *d, const u64 *s, size_t words) {
    const uint8x16_t *ps = (const uint8x16_t *)s;
    uint8x16_t *pd = (uint8x16_t *)d;
    for (size_t i = 0; i < words / 2; i++) pd[i] = vld1q_u8((const u8 *)&ps[i]);
}
static void setup_memcpy(void) {
    u32 s = 12345;
    for (u32 i = 0; i < MEMCPY_BYTES / 8; i++) mc_a[i] = ((u64)xs32(&s) << 32) | xs32(&s);
}
static u64 bench_memcpy(void) {
    for (int r = 0; r < MEMCPY_ROUNDS; r++) {
        copy64(mc_b, mc_a, MEMCPY_BYTES / 8);
        copy64(mc_a, mc_b, MEMCPY_BYTES / 8);
        mc_a[r] += 1; // keep rounds distinct
    }
    for (int r = 0; r < MEMCPY_ROUNDS; r++) {
        copy128(mc_b, mc_a, MEMCPY_BYTES / 8);
        copy128(mc_a, mc_b, MEMCPY_BYTES / 8);
        mc_a[r + 1000] += 1;
    }
    u64 h = 0;
    for (u32 i = 0; i < MEMCPY_BYTES / 8; i += 61) h = mix(h, mc_a[i] ^ mc_b[i]);
    return h;
}

// ---------------------------------------------------------------- 6 ptrchase
struct node { struct node *next; u64 val; };
static struct node nodes[PTR_BYTES / 16];
static u32 perm[PTR_BYTES / 16];
static void setup_ptrchase(void) {
    u32 n = PTR_NODES, s = 88172645u;
    for (u32 i = 0; i < n; i++) perm[i] = i;
    for (u32 i = n - 1; i > 0; i--) { // Fisher-Yates shuffle
        u32 j = xs32(&s) % (i + 1);
        u32 t = perm[i]; perm[i] = perm[j]; perm[j] = t;
    }
    for (u32 i = 0; i < n; i++) { // one cycle through all nodes in perm order
        struct node *a = &nodes[perm[i]];
        a->next = &nodes[perm[(i + 1) % n]];
        a->val = i * 2654435761u;
    }
}
static u64 bench_ptrchase(void) {
    struct node *p = &nodes[perm[0]];
    u64 sum = 0;
    for (u32 i = 0; i < PTR_STEPS; i++) {
        sum += p->val;
        p = p->next;
    }
    return mix(sum, (u64)(p - nodes));
}

// ---------------------------------------------------------------- 7 interp
enum { OP_HALT, OP_LDI, OP_ADD, OP_SUB, OP_MUL, OP_XOR, OP_SHR, OP_ADDI, OP_JNZ };
#define INS(op, a, b, c) ((u32)(op) | ((u32)(a) << 8) | ((u32)(b) << 16) | ((u32)(c) << 24))
#define INSI(op, a, imm) ((u32)(op) | ((u32)(a) << 8) | ((u32)(u16)(imm) << 16))
static const u32 prog[] = {
    INSI(OP_LDI, 1, INTERP_INNER), // r1 = counter
    INSI(OP_LDI, 2, 7),
    INS(OP_ADD, 0, 0, 1),          // 2: loop: r0 += r1
    INS(OP_MUL, 0, 0, 2),          //    r0 *= r2
    INS(OP_XOR, 3, 0, 1),          //    r3 = r0 ^ r1
    INSI(OP_SHR, 3, 3),            //    r3 >>= 3
    INS(OP_ADD, 0, 0, 3),          //    r0 += r3
    INSI(OP_ADDI, 1, -1),          //    r1 -= 1
    INSI(OP_JNZ, 1, 2),            //    if r1 goto 2
    INS(OP_HALT, 0, 0, 0),
};
static u64 interp_run(u64 seed) {
    u64 r[8] = {seed, 0, 0, 0, 0, 0, 0, 0};
    u32 pc = 0;
    for (;;) {
        u32 i = prog[pc++];
        u32 a = (i >> 8) & 7, b = (i >> 16) & 7, c = (i >> 24) & 7;
        switch (i & 0xff) {
        case OP_LDI: r[a] = (u16)(i >> 16); break;
        case OP_ADD: r[a] = r[b] + r[c]; break;
        case OP_SUB: r[a] = r[b] - r[c]; break;
        case OP_MUL: r[a] = r[b] * r[c]; break;
        case OP_XOR: r[a] = r[b] ^ r[c]; break;
        case OP_SHR: r[a] = r[a] >> (i >> 16); break;
        case OP_ADDI: r[a] += (i64)(int16_t)(i >> 16); break;
        case OP_JNZ: if (r[a]) pc = i >> 16; break;
        case OP_HALT: return r[0];
        default: __builtin_unreachable();
        }
    }
}
static u64 bench_interp(void) {
    u64 h = 0;
    for (u64 k = 0; k < INTERP_RUNS; k++) h = mix(h, interp_run(k));
    return h;
}

// ---------------------------------------------------------------- 8 matmul
static double mA[MATMUL_N][MATMUL_N], mB[MATMUL_N][MATMUL_N], mC[MATMUL_N][MATMUL_N];
static void setup_matmul(void) {
    for (int i = 0; i < MATMUL_N; i++)
        for (int j = 0; j < MATMUL_N; j++) {
            mA[i][j] = (double)((i * 31 + j * 17) % 101) / 16.0;
            mB[i][j] = (double)((i * 13 + j * 29) % 97) / 8.0 - 3.0;
        }
}
static u64 bench_matmul(void) {
    u64 h = 0;
    for (int r = 0; r < MATMUL_REPS; r++) {
        mA[0][0] = (double)r;
        for (int i = 0; i < MATMUL_N; i++) {
            for (int j = 0; j < MATMUL_N; j++) mC[i][j] = 0.0;
            for (int k = 0; k < MATMUL_N; k++) {
                double a = mA[i][k];
                for (int j = 0; j < MATMUL_N; j++) mC[i][j] += a * mB[k][j];
            }
        }
        for (int i = 0; i < MATMUL_N; i++) {
            double t = mC[i][i] + mC[i][MATMUL_N - 1 - i];
            u64 bits;
            __builtin_memcpy(&bits, &t, 8); // pure builtin copy of 8 bytes, no call
            h = mix(h, bits);
        }
    }
    return h;
}

// ---------------------------------------------------------------- 9 crc32
static u32 crc_tab[256];
static u8 crc_buf[CRC_BYTES];
static void setup_crc32(void) {
    for (u32 i = 0; i < 256; i++) {
        u32 c = i;
        for (int k = 0; k < 8; k++) c = (c & 1) ? 0xEDB88320u ^ (c >> 1) : c >> 1;
        crc_tab[i] = c;
    }
    u32 s = 777;
    for (u32 i = 0; i < CRC_BYTES; i++) crc_buf[i] = (u8)(xs32(&s) >> 11);
}
static u64 bench_crc32(void) {
    u32 c = 0xffffffffu;
    for (int p = 0; p < CRC_PASSES; p++)
        for (u32 i = 0; i < CRC_BYTES; i++) c = crc_tab[(c ^ crc_buf[i]) & 0xff] ^ (c >> 8);
    return ~c;
}

// ---------------------------------------------------------------- 10 strops
static char strs[STR_COUNT][STR_STRIDE];
static void setup_strops(void) {
    u32 s = 4242;
    for (u32 i = 0; i < STR_COUNT; i++) {
        u32 len = 3 + xs32(&s) % 12;
        for (u32 k = 0; k < len; k++) strs[i][k] = (char)('a' + xs32(&s) % 3); // small alphabet: shared prefixes
        strs[i][len] = 0;
    }
}
static u64 bench_strops(void) {
    u64 h = 0;
    for (int p = 0; p < STR_PASSES; p++) {
        u64 len = 0, cmp = 0, eq = 0;
        for (u32 i = 0; i + 1 < STR_COUNT; i++) {
            len += h_strlen(strs[i]);
            cmp += (u64)(i64)h_strcmp(strs[i], strs[i + 1]);
            eq += (u64)h_streq(strs[i], strs[(i + 7) & (STR_COUNT - 1)]);
        }
        h = mix(mix(mix(h, len), cmp), eq);
    }
    return h;
}

// ---------------------------------------------------------------- driver
struct bench { const char *name; void (*setup)(void); u64 (*run)(void); };
static const struct bench benches[] = {
    {"intloop", 0, bench_intloop},
    {"fib", 0, bench_fib},
    {"sieve", 0, bench_sieve},
    {"qsort", setup_qsort, bench_qsort},
    {"memcpy", setup_memcpy, bench_memcpy},
    {"ptrchase", setup_ptrchase, bench_ptrchase},
    {"interp", 0, bench_interp},
    {"matmul", setup_matmul, bench_matmul},
    {"crc32", setup_crc32, bench_crc32},
    {"strops", setup_strops, bench_strops},
};

int main(int argc, char **argv) {
    int ran = 0;
    for (size_t k = 0; k < sizeof benches / sizeof benches[0]; k++) {
        const struct bench *b = &benches[k];
        if (argc > 1 && !h_streq(argv[1], b->name)) continue;
        if (b->setup) b->setup();
        TIMED(b->name, b->run());
        ran++;
    }
    if (!ran) {
        put("unknown benchmark\n");
        return 2;
    }
    return 0;
}

// ---------------------------------------------------------------- entry
__asm__(
    ".text\n"
    ".globl _start\n"
    ".type _start,%function\n"
    "_start:\n"
    "    mov x29, #0\n"
    "    mov x30, #0\n"
    "    ldr x0, [sp]\n"       // argc
    "    add x1, sp, #8\n"     // argv
    "    mov x2, sp\n"    "    and x2, x2, #-16\n"    "    mov sp, x2\n"
    "    bl main\n"
    "    mov w8, #94\n"        // exit_group(main's return)
    "    svc #0\n"
    "    b .\n");

