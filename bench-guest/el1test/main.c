// main.c: bare-metal EL1 test kernel for Hayate's vmapple system mode.
// Runs 12 numbered tests covering UART, vectors, 16 KB MMU (TTBR0/TTBR1),
// data aborts, permissions, EL0/ERET, exclusives & LSE atomics, cross-page
// LDP/STP memcpy + addressing patterns, TLBI, sysregs, and GICv3 timer IRQs
// at EL1 and EL0.

#include <stddef.h>
#include <stdint.h>

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int64_t i64;

// =========================================================================
// vmapple physical memory map & architectural constants
// =========================================================================
#define RAM_BASE         0x70000000ULL
#define RAM_SIZE         (64ULL * 1024 * 1024)
#define HIGH_BASE        0xffffff8000000000ULL
#define HIGH_VA(pa)      (HIGH_BASE + ((u64)(pa) - RAM_BASE))

#define GICD_BASE        0x10000000ULL
#define GICR_BASE        0x10010000ULL
#define GICR_SGI_BASE    (GICR_BASE + 0x10000ULL)
#define UART_BASE        0x20010000ULL

#define UART_DR          (UART_BASE + 0x00ULL)
#define UART_FR          (UART_BASE + 0x18ULL)
#define UART_FR_TXFF     (1u << 5)

#define GICD_CTLR        (GICD_BASE + 0x0000ULL)
#define GICR_WAKER       (GICR_BASE + 0x0014ULL)
#define GICR_IGROUPR0    (GICR_SGI_BASE + 0x0080ULL)
#define GICR_ISENABLER0  (GICR_SGI_BASE + 0x0100ULL)
#define GICR_IPRIORITYR  (GICR_SGI_BASE + 0x0400ULL)

#define INTID_VTIMER     27u
#define INTID_SPURIOUS   1023u

#define PSCI_VERSION     0x84000000ULL
#define PSCI_SYSTEM_OFF  0x84000008ULL

// 16 KB translation granule (T0SZ = T1SZ = 25 -> 39-bit VAs, 3 levels: L1..L3)
#define PAGE_SHIFT       14
#define PAGE_SIZE        (1ULL << PAGE_SHIFT)
#define PAGE_MASK        (~(PAGE_SIZE - 1ULL))
#define BLOCK_L2_SHIFT   25
#define BLOCK_L2_SIZE    (1ULL << BLOCK_L2_SHIFT) // 32 MB

// VMSAv8-64 descriptor fields
#define PTE_VALID        (1ULL << 0)
#define PTE_BLOCK        (1ULL << 0)  // L2 block
#define PTE_TABLE        (3ULL << 0)  // L1/L2 table
#define PTE_PAGE         (3ULL << 0)  // L3 page
#define PTE_ATTR_DEV     (0ULL << 2)  // MAIR attr0: Device nGnRnE
#define PTE_ATTR_NORM    (1ULL << 2)  // MAIR attr1: Normal WB
#define PTE_AP_EL1_RW    (0ULL << 6)  // EL1 RW, EL0 none
#define PTE_AP_ALL_RW    (1ULL << 6)  // EL1 RW, EL0 RW
#define PTE_AP_EL1_RO    (2ULL << 6)  // EL1 RO, EL0 none
#define PTE_AP_ALL_RO    (3ULL << 6)  // EL1 RO, EL0 RO
#define PTE_SH_NONE      (0ULL << 8)
#define PTE_SH_IS        (3ULL << 8)
#define PTE_AF           (1ULL << 10)
#define PTE_PXN          (1ULL << 53)
#define PTE_UXN          (1ULL << 54)

// ESR_EL1 exception classes
#define EC_SVC64         0x15u
#define EC_DABT_LOWER    0x24u
#define EC_DABT_SAME     0x25u

// Vector IDs from start.S
#define VEC_EL1_SYNC     4ULL
#define VEC_EL1_IRQ      5ULL
#define VEC_EL0_SYNC     8ULL
#define VEC_EL0_IRQ      9ULL

// =========================================================================
// Assembly interfaces (start.S)
// =========================================================================
struct trap_frame {
    u64 x[31];
    u64 sp_el0;
    u64 elr;
    u64 spsr;
    u64 esr;
    u64 far;
};

struct kernel_ctx {
    u64 x19, x20, x21, x22, x23, x24, x25, x26, x27, x28, x29, x30;
    u64 sp;
    u64 daif;
};

extern char vectors[];
extern char el0_blob_start[];
extern char el0_blob_end[];
extern char el0_test6_entry[];
extern char el0_test12_entry[];

extern u64  call_at_high_alias(u64 high_fn, u64 arg0);
extern u64  do_el1_svc_42(u64 *expected_elr_out);
extern u64  probe_read64(u64 va);
extern void probe_write64(u64 va, u64 val);
extern u64  enter_el0(struct kernel_ctx *ctx, u64 entry, u64 user_sp,
                      u64 spsr, u64 arg0, u64 arg1);
extern void return_to_el1(struct kernel_ctx *ctx, u64 retval) __attribute__((noreturn));
extern void atomic_ldxr_stxr_inc(volatile u64 *ptr, u64 count);
extern u64  atomic_ldadd(volatile u64 *ptr, u64 addend);
extern u64  atomic_ldaddal(volatile u64 *ptr, u64 addend);
extern u64  atomic_cas(volatile u64 *ptr, u64 expected, u64 desired);
extern u64  atomic_casal(volatile u64 *ptr, u64 expected, u64 desired);
extern void ldp_stp_copy(void *dst, const void *src, u64 nbytes);
extern void large_offset_probe(const void *base, u64 out[4]);
extern u64  post_index_byte_sum(const u8 *buf, u64 nbytes);
extern u64  psci_call(u64 fid);

// =========================================================================
// Freestanding libc primitives (in case compiler emits calls)
// =========================================================================
void *memcpy(void *dst, const void *src, size_t n) {
    u8 *d = (u8 *)dst;
    const u8 *s = (const u8 *)src;
    while (n--) *d++ = *s++;
    return dst;
}

void *memset(void *dst, int c, size_t n) {
    u8 *d = (u8 *)dst;
    while (n--) *d++ = (u8)c;
    return dst;
}

int memcmp(const void *a, const void *b, size_t n) {
    const u8 *x = (const u8 *)a;
    const u8 *y = (const u8 *)b;
    for (; n; n--, x++, y++) {
        if (*x != *y) return (int)*x - (int)*y;
    }
    return 0;
}

// =========================================================================
// MMIO, barriers, and system register accessors
// =========================================================================
static inline u32 mmio_read32(u64 addr) {
    return *(volatile u32 *)addr;
}

static inline void mmio_write32(u64 addr, u32 val) {
    *(volatile u32 *)addr = val;
}

static inline void isb(void) { __asm__ volatile("isb" ::: "memory"); }
static inline void dsb_ishst(void) { __asm__ volatile("dsb ishst" ::: "memory"); }

#define READ_SYSREG(reg) ({ \
    u64 _v; \
    __asm__ volatile("mrs %0, " #reg : "=r"(_v)); \
    _v; \
})

#define WRITE_SYSREG(reg, val) do { \
    u64 _v = (u64)(val); \
    __asm__ volatile("msr " #reg ", %0" :: "r"(_v) : "memory"); \
} while (0)

// GICv3 ICC_*_EL1 via explicit S3_0 encodings
static inline u64 read_icc_iar1(void) { return READ_SYSREG(S3_0_C12_C12_0); }
static inline void write_icc_eoir1(u64 v) { WRITE_SYSREG(S3_0_C12_C12_1, v); }
static inline void write_icc_sre(u64 v) { WRITE_SYSREG(S3_0_C12_C12_5, v); }
static inline void write_icc_pmr(u64 v) { WRITE_SYSREG(S3_0_C4_C6_0, v); }
static inline void write_icc_igrpen1(u64 v) { WRITE_SYSREG(S3_0_C12_C12_7, v); }

static inline void irq_unmask(void) { __asm__ volatile("msr daifclr, #2" ::: "memory"); }
static inline void irq_mask(void) { __asm__ volatile("msr daifset, #2" ::: "memory"); }

static inline void tlbi_vae1is(u64 va) {
    u64 operand = (va >> 12) & 0x00000fffffffffffULL;
    __asm__ volatile(
        "dsb ishst\n"
        "tlbi vae1is, %0\n"
        "dsb ish\n"
        "isb\n"
        :: "r"(operand) : "memory");
}

static inline void tlbi_vmalle1(void) {
    __asm__ volatile(
        "dsb ishst\n"
        "tlbi vmalle1\n"
        "dsb ish\n"
        "isb\n"
        ::: "memory");
}

static inline void ic_iallu(void) {
    __asm__ volatile(
        "dsb ish\n"
        "ic iallu\n"
        "dsb ish\n"
        "isb\n"
        ::: "memory");
}

// =========================================================================
// PL011 UART output
// =========================================================================
static void uart_putc(char c) {
    while (mmio_read32(UART_FR) & UART_FR_TXFF) {
        // spin until TX FIFO has space
    }
    mmio_write32(UART_DR, (u32)(u8)c);
}

static void uart_puts(const char *s) {
    while (*s) {
        uart_putc(*s++);
    }
}

static void uart_put_u64(u64 v) {
    char buf[24];
    int n = 0;
    do {
        buf[n++] = (char)('0' + (v % 10));
        v /= 10;
    } while (v);
    while (n > 0) {
        uart_putc(buf[--n]);
    }
}

static void uart_put_hex(u64 v) {
    static const char hex[] = "0123456789abcdef";
    uart_puts("0x");
    int started = 0;
    for (int shift = 60; shift >= 0; shift -= 4) {
        u32 nib = (u32)((v >> shift) & 0xf);
        if (nib != 0 || started || shift == 0) {
            started = 1;
            uart_putc(hex[nib]);
        }
    }
}

static char *buf_str(char *o, const char *s) {
    while (*s) *o++ = *s++;
    return o;
}

static char *buf_u64(char *o, u64 v) {
    char tmp[24];
    int n = 0;
    do {
        tmp[n++] = (char)('0' + (v % 10));
        v /= 10;
    } while (v);
    while (n > 0) *o++ = tmp[--n];
    return o;
}

static char *buf_hex(char *o, u64 v) {
    static const char hex[] = "0123456789abcdef";
    *o++ = '0';
    *o++ = 'x';
    int started = 0;
    for (int shift = 60; shift >= 0; shift -= 4) {
        u32 nib = (u32)((v >> shift) & 0xf);
        if (nib != 0 || started || shift == 0) {
            started = 1;
            *o++ = hex[nib];
        }
    }
    return o;
}

// =========================================================================
// Page tables and dedicated 16 KB-aligned test pages (.bss.page_aligned)
// =========================================================================
#define PAGE_ALIGNED __attribute__((section(".bss.page_aligned"), aligned(16384)))

static u64 ttbr0_l1[2048]      PAGE_ALIGNED;
static u64 ttbr0_l2[2048]      PAGE_ALIGNED;
static u64 ttbr0_l3_ram0[2048] PAGE_ALIGNED; // 0x7000_0000 .. 0x7200_0000 (32 MB)
static u64 ttbr0_l3_ram1[2048] PAGE_ALIGNED; // 0x7200_0000 .. 0x7400_0000 (32 MB)
static u64 ttbr0_l3_tlbi[2048] PAGE_ALIGNED; // 0x8000_0000 .. 0x8200_0000 (Test 9)
static u64 ttbr1_l1[2048]      PAGE_ALIGNED;
static u64 ttbr1_l2[2048]      PAGE_ALIGNED;

static u8 ro_test_page[PAGE_SIZE]       PAGE_ALIGNED; // Test 5
static u8 user_code_page[PAGE_SIZE]     PAGE_ALIGNED; // Tests 6 & 12
static u8 user_stack_page[PAGE_SIZE]    PAGE_ALIGNED; // Tests 6 & 12
static u8 kernel_secret_page[PAGE_SIZE] PAGE_ALIGNED; // Test 6
static u8 tlbi_page_a[PAGE_SIZE]        PAGE_ALIGNED; // Test 9
static u8 tlbi_page_b[PAGE_SIZE]        PAGE_ALIGNED; // Test 9
static u8 memcpy_buf_src[6 * PAGE_SIZE] PAGE_ALIGNED; // Test 8 (96 KB)
static u8 memcpy_buf_dst[6 * PAGE_SIZE] PAGE_ALIGNED; // Test 8 (96 KB)

// Separate non-zero magic in .data for TTBR1 alias verification in Test 3
static volatile u64 high_alias_magic = 0xfeedfacecafebeefULL;

// Return pointer to the L3 PTE in TTBR0 covering RAM physical address `pa`.
static u64 *ram_pte_ptr(u64 pa) {
    u64 off = pa - RAM_BASE;
    u64 page_idx = off >> PAGE_SHIFT;
    if (page_idx < 2048) {
        return &ttbr0_l3_ram0[page_idx];
    }
    return &ttbr0_l3_ram1[page_idx - 2048];
}

// =========================================================================
// Shared exception / interrupt state
// =========================================================================
static struct kernel_ctx el0_ctx;
static volatile int el0_active = 0;

// Test 2 (EL1 SVC)
static volatile u32 g_svc_count = 0;
static volatile u64 g_svc_vec = 0;
static volatile u32 g_svc_ec = 0;
static volatile u32 g_svc_iss = 0;
static volatile u64 g_svc_elr = 0;
static volatile u64 g_svc_in_x0 = 0;

// Tests 4 & 5 (EL1 Data Abort)
static volatile int g_dabt_expect_skip = 0;
static volatile u32 g_dabt_count = 0;
static volatile u64 g_dabt_vec = 0;
static volatile u32 g_dabt_ec = 0;
static volatile u32 g_dabt_iss = 0;
static volatile u32 g_dabt_dfsc = 0;
static volatile u32 g_dabt_wnr = 0;
static volatile u64 g_dabt_far = 0;
static volatile u64 g_dabt_elr = 0;

// Test 6 (EL0 SVC & Data Abort)
static volatile u32 g_el0_svc_count = 0;
static volatile u64 g_el0_svc_vec = 0;
static volatile u32 g_el0_svc_ec = 0;
static volatile u32 g_el0_svc_iss = 0;
static volatile u64 g_el0_svc_x0 = 0;

static volatile u32 g_el0_dabt_count = 0;
static volatile u64 g_el0_dabt_vec = 0;
static volatile u32 g_el0_dabt_ec = 0;
static volatile u32 g_el0_dabt_dfsc = 0;
static volatile u64 g_el0_dabt_far = 0;
static volatile u64 g_el0_dabt_elr = 0;

// Tests 11 & 12 (GICv3 virtual timer IRQ)
enum {
    TIMER_MODE_NONE = 0,
    TIMER_MODE_EL1  = 1,
    TIMER_MODE_EL0  = 2,
};

static volatile int g_timer_mode = TIMER_MODE_NONE;
static volatile u64 g_timer_period = 0;
static volatile u32 g_timer_el1_ticks = 0;
static volatile u64 g_timer_el1_bad_vec = 0;
static volatile u64 g_timer_el1_ts[16];
static volatile u32 g_timer_el0_ticks = 0;
static volatile u64 g_timer_el0_bad_vec = 0;

static volatile u32 g_unexpected_exc = 0;

static void report_unexpected(const char *kind, struct trap_frame *tf, u64 vec_id) {
    g_unexpected_exc++;
    uart_puts("  [unexpected ");
    uart_puts(kind);
    uart_puts(" vec=");
    uart_put_u64(vec_id);
    uart_puts(" ec=");
    uart_put_hex((tf->esr >> 26) & 0x3f);
    uart_puts(" esr=");
    uart_put_hex(tf->esr);
    uart_puts(" far=");
    uart_put_hex(tf->far);
    uart_puts(" elr=");
    uart_put_hex(tf->elr);
    uart_puts("]\n");
    if (el0_active) {
        el0_active = 0;
        return_to_el1(&el0_ctx, 0xbadULL);
    }
    if (g_unexpected_exc >= 8) {
        uart_puts("el1test: aborting after repeated unexpected exceptions\n");
        psci_call(PSCI_SYSTEM_OFF);
        for (;;) __asm__ volatile("wfi");
    }
}

void c_handle_sync(struct trap_frame *tf, u64 vec_id) {
    u32 ec = (u32)((tf->esr >> 26) & 0x3f);
    u32 iss = (u32)(tf->esr & 0x1ffffff);

    if (vec_id == VEC_EL1_SYNC) {
        if (ec == EC_SVC64) {
            g_svc_count++;
            g_svc_vec = vec_id;
            g_svc_ec = ec;
            g_svc_iss = iss;
            g_svc_elr = tf->elr;
            g_svc_in_x0 = tf->x[0];
            if (iss == 0x42u) {
                tf->x[0] = 0x5678ULL;
            }
            return;
        }
        if (ec == EC_DABT_SAME && g_dabt_expect_skip) {
            g_dabt_expect_skip = 0;
            g_dabt_count++;
            g_dabt_vec = vec_id;
            g_dabt_ec = ec;
            g_dabt_iss = iss;
            g_dabt_dfsc = iss & 0x3fu;
            g_dabt_wnr = (iss >> 6) & 1u;
            g_dabt_far = tf->far;
            g_dabt_elr = tf->elr;
            tf->elr += 4;
            return;
        }
    } else if (vec_id == VEC_EL0_SYNC) {
        if (ec == EC_SVC64) {
            if (iss == 1u) {
                g_el0_svc_count++;
                g_el0_svc_vec = vec_id;
                g_el0_svc_ec = ec;
                g_el0_svc_iss = iss;
                g_el0_svc_x0 = tf->x[0];
                tf->x[0] = 0x900dULL;
                return;
            }
            if (iss == 2u) {
                // Test 6 fallback: kernel-page load did not fault
                el0_active = 0;
                return_to_el1(&el0_ctx, 0);
            }
            if (iss == 3u) {
                // Test 12 timeout
                WRITE_SYSREG(cntv_ctl_el0, 0);
                isb();
                el0_active = 0;
                return_to_el1(&el0_ctx, 2);
            }
            if (iss == 4u) {
                // Test 12 clean exit after 3 timer ticks
                el0_active = 0;
                return_to_el1(&el0_ctx, 1);
            }
        }
        if (ec == EC_DABT_LOWER && el0_active) {
            g_el0_dabt_count++;
            g_el0_dabt_vec = vec_id;
            g_el0_dabt_ec = ec;
            g_el0_dabt_dfsc = iss & 0x3fu;
            g_el0_dabt_far = tf->far;
            g_el0_dabt_elr = tf->elr;
            el0_active = 0;
            return_to_el1(&el0_ctx, 1);
        }
    }

    report_unexpected("sync", tf, vec_id);
    tf->elr += 4;
}

void c_handle_irq(struct trap_frame *tf, u64 vec_id) {
    u64 iar = read_icc_iar1();
    u32 intid = (u32)(iar & 0xffffffu);

    if (intid == INTID_SPURIOUS) {
        return;
    }

    if (intid == INTID_VTIMER) {
        if (g_timer_mode == TIMER_MODE_EL1) {
            u64 now = READ_SYSREG(cntvct_el0);
            u32 idx = g_timer_el1_ticks;
            if (idx < 16) {
                g_timer_el1_ts[idx] = now;
            }
            g_timer_el1_ticks = idx + 1;
            if (vec_id != VEC_EL1_IRQ) {
                g_timer_el1_bad_vec = vec_id;
            }
            // Re-arm TVAL before EOI so the level-sensitive PPI drops immediately.
            WRITE_SYSREG(cntv_tval_el0, g_timer_period);
            isb();
        } else if (g_timer_mode == TIMER_MODE_EL0) {
            u32 n = g_timer_el0_ticks + 1;
            g_timer_el0_ticks = n;
            if (vec_id != VEC_EL0_IRQ) {
                g_timer_el0_bad_vec = vec_id;
            }
            if (n < 3) {
                WRITE_SYSREG(cntv_tval_el0, g_timer_period);
                isb();
            } else {
                // Disarm timer and signal the EL0 busy loop to terminate cleanly.
                WRITE_SYSREG(cntv_ctl_el0, 0);
                isb();
                tf->x[4] = 1;
            }
        } else {
            // Unexpected timer IRQ while idle: mask it so it does not storm.
            WRITE_SYSREG(cntv_ctl_el0, 0);
            isb();
        }
    }

    write_icc_eoir1(iar);
    isb();
}

void c_handle_fiq(struct trap_frame *tf, u64 vec_id) {
    report_unexpected("fiq", tf, vec_id);
}

void c_handle_serror(struct trap_frame *tf, u64 vec_id) {
    report_unexpected("serror", tf, vec_id);
}

// =========================================================================
// Test harness
// =========================================================================
static int g_passed = 0;
static int g_total = 0;

static void record_result(int num, const char *name, const char *fail_detail) {
    g_total++;
    if (!fail_detail) {
        g_passed++;
        uart_puts("ok ");
        uart_put_u64((u64)num);
        uart_putc(' ');
        uart_puts(name);
        uart_putc('\n');
    } else {
        uart_puts("FAIL ");
        uart_put_u64((u64)num);
        uart_putc(' ');
        uart_puts(name);
        uart_puts(": ");
        uart_puts(fail_detail);
        uart_putc('\n');
    }
}

// =========================================================================
// Test 1: uart (MMU off banner)
// =========================================================================
static void test_uart(void) {
    u64 sctlr = READ_SYSREG(sctlr_el1);
    uart_puts("el1test: Hayate vmapple bare-metal EL1 test kernel (SCTLR=");
    uart_put_hex(sctlr);
    uart_puts(")\n");
    if ((sctlr & 1ULL) != 0) {
        record_result(1, "uart", "expected MMU off at entry (SCTLR_EL1.M != 0)");
        return;
    }
    record_result(1, "uart", NULL);
}

// =========================================================================
// Test 2: vectors (VBAR_EL1 + EL1 SVC #0x42)
// =========================================================================
static void test_vectors(void) {
    char msg[128];
    u64 vbar = (u64)vectors;
    if ((vbar & 0x7ffULL) != 0) {
        record_result(2, "vectors", "vector table not 2 KB aligned");
        return;
    }

    WRITE_SYSREG(vbar_el1, vbar);
    isb();

    u64 readback = READ_SYSREG(vbar_el1);
    if (readback != vbar) {
        char *o = buf_str(msg, "VBAR_EL1 mismatch got=");
        o = buf_hex(o, readback);
        *o = 0;
        record_result(2, "vectors", msg);
        return;
    }

    g_svc_count = 0;
    u64 expected_elr = 0;
    u64 ret_x0 = do_el1_svc_42(&expected_elr);

    if (g_svc_count != 1 || g_svc_vec != VEC_EL1_SYNC ||
        g_svc_ec != EC_SVC64 || g_svc_iss != 0x42u ||
        g_svc_elr != expected_elr || g_svc_in_x0 != 0x1234ULL ||
        ret_x0 != 0x5678ULL) {
        char *o = buf_str(msg, "cnt=");
        o = buf_u64(o, g_svc_count);
        o = buf_str(o, " vec=");
        o = buf_u64(o, g_svc_vec);
        o = buf_str(o, " ec=");
        o = buf_hex(o, g_svc_ec);
        o = buf_str(o, " iss=");
        o = buf_hex(o, g_svc_iss);
        o = buf_str(o, " elr=");
        o = buf_hex(o, g_svc_elr);
        o = buf_str(o, " exp=");
        o = buf_hex(o, expected_elr);
        o = buf_str(o, " x0=");
        o = buf_hex(o, ret_x0);
        *o = 0;
        record_result(2, "vectors", msg);
        return;
    }

    record_result(2, "vectors", NULL);
}

// =========================================================================
// Test 3: mmu (16 KB granule, T0SZ=T1SZ=25, IPS=40b, TTBR0 + TTBR1)
// =========================================================================
static __attribute__((noinline)) u64 mmu_high_probe(u64 expected_magic) {
    u64 pc = 0;
    __asm__ volatile("adr %0, ." : "=r"(pc));

    // PC-relative load of high_alias_magic exercises TTBR1 data translation.
    u64 magic = high_alias_magic;
    uart_puts("  mmu: running from TTBR1 high alias (PC=");
    uart_put_hex(pc);
    uart_puts(")\n");

    if (magic != expected_magic) {
        return 0;
    }
    return pc;
}

static void build_page_tables(void) {
    // 1. TTBR0 L1 -> L2 (covers 0..64 GB)
    ttbr0_l1[0] = (u64)ttbr0_l2 | PTE_TABLE;

    // 2. TTBR0 L2: Device MMIO 0x1000_0000 .. 0x3000_0000 (16 x 32 MB blocks, XN)
    const u64 dev_flags = PTE_BLOCK | PTE_ATTR_DEV | PTE_AP_EL1_RW |
                          PTE_SH_NONE | PTE_AF | PTE_PXN | PTE_UXN;
    for (u64 pa = 0x10000000ULL; pa < 0x30000000ULL; pa += BLOCK_L2_SIZE) {
        u64 l2_idx = pa >> BLOCK_L2_SHIFT;
        ttbr0_l2[l2_idx] = pa | dev_flags;
    }

    // 3. TTBR0 L2 -> L3 for 64 MB RAM 0x7000_0000 .. 0x7400_0000
    //    Normal WB, EL1 RWX, EL0 none (PXN=0, UXN=1, AP=00)
    ttbr0_l2[0x70000000ULL >> BLOCK_L2_SHIFT] = (u64)ttbr0_l3_ram0 | PTE_TABLE;
    ttbr0_l2[0x72000000ULL >> BLOCK_L2_SHIFT] = (u64)ttbr0_l3_ram1 | PTE_TABLE;
    // Also wire L3 table for Test 9 TLBI scratch VA 0x8000_0000 (initially empty)
    ttbr0_l2[0x80000000ULL >> BLOCK_L2_SHIFT] = (u64)ttbr0_l3_tlbi | PTE_TABLE;

    const u64 ram_flags = PTE_PAGE | PTE_ATTR_NORM | PTE_AP_EL1_RW |
                          PTE_SH_IS | PTE_AF | PTE_UXN;
    for (u64 i = 0; i < 2048; i++) {
        ttbr0_l3_ram0[i] = (RAM_BASE + (i << PAGE_SHIFT)) | ram_flags;
        ttbr0_l3_ram1[i] = (RAM_BASE + BLOCK_L2_SIZE + (i << PAGE_SHIFT)) | ram_flags;
    }

    // 4. TTBR1: map 64 MB RAM at 0xffff_ff80_0000_0000 + (pa - 0x7000_0000)
    //    Using two 32 MB L2 blocks (exercises L2 block translation in TTBR1).
    ttbr1_l1[0] = (u64)ttbr1_l2 | PTE_TABLE;
    const u64 high_block_flags = PTE_BLOCK | PTE_ATTR_NORM | PTE_AP_EL1_RW |
                                 PTE_SH_IS | PTE_AF | PTE_UXN;
    ttbr1_l2[0] = (RAM_BASE) | high_block_flags;
    ttbr1_l2[1] = (RAM_BASE + BLOCK_L2_SIZE) | high_block_flags;

    dsb_ishst();
}

static void test_mmu(void) {
    char msg[128];

    build_page_tables();

    // MAIR: attr0 = 0x00 (Device nGnRnE), attr1 = 0xff (Normal WB RWA)
    u64 mair = 0x000000000000ff00ULL;
    // TCR: T0SZ=25, TG0=16K (0b10), T1SZ=25, TG1=16K (0b01), IPS=40-bit (0b010)
    u64 tcr = (25ULL << 0)   // T0SZ = 25 (39-bit)
            | (1ULL  << 8)   // IRGN0 = WB WA
            | (1ULL  << 10)  // ORGN0 = WB WA
            | (3ULL  << 12)  // SH0 = IS
            | (2ULL  << 14)  // TG0 = 16 KB
            | (25ULL << 16)  // T1SZ = 25 (39-bit)
            | (1ULL  << 24)  // IRGN1 = WB WA
            | (1ULL  << 26)  // ORGN1 = WB WA
            | (3ULL  << 28)  // SH1 = IS
            | (1ULL  << 30)  // TG1 = 16 KB
            | (2ULL  << 32); // IPS = 40-bit

    WRITE_SYSREG(mair_el1, mair);
    WRITE_SYSREG(tcr_el1, tcr);
    WRITE_SYSREG(ttbr0_el1, (u64)ttbr0_l1);
    WRITE_SYSREG(ttbr1_el1, (u64)ttbr1_l1);
    isb();
    tlbi_vmalle1();

    // Enable M (bit 0), C (bit 2), I (bit 12), preserving reset bits (incl. SPAN)
    u64 sctlr = READ_SYSREG(sctlr_el1);
    sctlr |= (1ULL << 0) | (1ULL << 2) | (1ULL << 12);
    WRITE_SYSREG(sctlr_el1, sctlr);
    isb();

    uart_puts("  mmu: enabled (16K granule, TTBR0 identity)\n");

    // Jump to the TTBR1 high alias of mmu_high_probe and return to TTBR0.
    u64 high_fn = HIGH_VA((u64)&mmu_high_probe);
    u64 observed_pc = call_at_high_alias(high_fn, 0xfeedfacecafebeefULL);

    if (observed_pc < HIGH_BASE || observed_pc >= HIGH_BASE + RAM_SIZE) {
        char *o = buf_str(msg, "high alias PC invalid: ");
        o = buf_hex(o, observed_pc);
        *o = 0;
        record_result(3, "mmu", msg);
        return;
    }

    // Also verify data access via explicit TTBR1 pointer matches TTBR0.
    volatile u64 *hi_magic = (volatile u64 *)HIGH_VA((u64)&high_alias_magic);
    if (*hi_magic != 0xfeedfacecafebeefULL) {
        record_result(3, "mmu", "TTBR1 data read mismatch");
        return;
    }

    record_result(3, "mmu", NULL);
}

// =========================================================================
// Test 4: data abort (unmapped VA in TTBR0 range)
// =========================================================================
static void test_data_abort(void) {
    char msg[128];
    const u64 unmapped_va = 0x0000004000000000ULL - PAGE_SIZE; // 0x3f_ffff_c000

    g_dabt_count = 0;
    g_dabt_expect_skip = 1;
    (void)probe_read64(unmapped_va);
    g_dabt_expect_skip = 0;

    // DFSC translation fault at any level: 0x04..0x07 ((dfsc & 0x3c) == 0x04)
    if (g_dabt_count != 1 || g_dabt_ec != EC_DABT_SAME ||
        (g_dabt_dfsc & 0x3cu) != 0x04u || g_dabt_far != unmapped_va ||
        g_dabt_elr != (u64)&probe_read64) {
        char *o = buf_str(msg, "cnt=");
        o = buf_u64(o, g_dabt_count);
        o = buf_str(o, " ec=");
        o = buf_hex(o, g_dabt_ec);
        o = buf_str(o, " dfsc=");
        o = buf_hex(o, g_dabt_dfsc);
        o = buf_str(o, " far=");
        o = buf_hex(o, g_dabt_far);
        o = buf_str(o, " elr=");
        o = buf_hex(o, g_dabt_elr);
        *o = 0;
        record_result(4, "data_abort", msg);
        return;
    }

    record_result(4, "data_abort", NULL);
}

// =========================================================================
// Test 5: permission (EL1 read-only page write -> permission fault)
// =========================================================================
static void test_permission(void) {
    char msg[128];
    const u64 va = (u64)ro_test_page;
    const u64 sentinel = 0x1122334455667788ULL;

    // Initialize sentinel while still RW
    *(volatile u64 *)va = sentinel;

    // Remap page EL1 RO, EL0 none, PXN, UXN
    u64 *pte = ram_pte_ptr(va);
    *pte = (va & PAGE_MASK) | PTE_PAGE | PTE_ATTR_NORM | PTE_AP_EL1_RO |
           PTE_SH_IS | PTE_AF | PTE_PXN | PTE_UXN;
    tlbi_vae1is(va);

    // Read must still succeed
    u64 before = *(volatile u64 *)va;
    if (before != sentinel) {
        record_result(5, "permission", "read from RO page returned wrong value");
        return;
    }

    // Write must fault with EC=0x25, DFSC=permission fault (0x0c..0x0f)
    g_dabt_count = 0;
    g_dabt_expect_skip = 1;
    probe_write64(va, 0xdeadbeefcafebabeULL);
    g_dabt_expect_skip = 0;

    u64 after = *(volatile u64 *)va;
    if (g_dabt_count != 1 || g_dabt_ec != EC_DABT_SAME ||
        (g_dabt_dfsc & 0x3cu) != 0x0cu || g_dabt_far != va ||
        g_dabt_wnr != 1u || after != sentinel) {
        char *o = buf_str(msg, "cnt=");
        o = buf_u64(o, g_dabt_count);
        o = buf_str(o, " ec=");
        o = buf_hex(o, g_dabt_ec);
        o = buf_str(o, " dfsc=");
        o = buf_hex(o, g_dabt_dfsc);
        o = buf_str(o, " wnr=");
        o = buf_u64(o, g_dabt_wnr);
        o = buf_str(o, " far=");
        o = buf_hex(o, g_dabt_far);
        *o = 0;
        record_result(5, "permission", msg);
        return;
    }

    record_result(5, "permission", NULL);
}

// =========================================================================
// Test 6: el0 (ERET to EL0, stack sum 1..100, SVC #1, kernel-page DABT)
// =========================================================================
static int g_user_pages_ready = 0;

static void setup_user_pages(void) {
    if (g_user_pages_ready) {
        return;
    }
    const u64 code_va = (u64)user_code_page;
    const u64 stack_va = (u64)user_stack_page;
    const size_t blob_sz = (size_t)(el0_blob_end - el0_blob_start);

    // Copy EL0 routines into user_code_page while still EL1 RW.
    memcpy(user_code_page, el0_blob_start, blob_sz);
    memset(user_stack_page, 0, PAGE_SIZE);

    // Put a known sentinel in the kernel-only page (already AP=00, EL0 none).
    *(volatile u64 *)kernel_secret_page = 0x5ec2e75ec2e7ULL;

    // Map user_code_page: EL0 RX (AP=11, UXN=0), EL1 PXN (PXN=1).
    *ram_pte_ptr(code_va) = (code_va & PAGE_MASK) | PTE_PAGE | PTE_ATTR_NORM |
                            PTE_AP_ALL_RO | PTE_SH_IS | PTE_AF | PTE_PXN;

    // Map user_stack_page: EL0 RW (AP=01), non-executable (PXN=1, UXN=1).
    *ram_pte_ptr(stack_va) = (stack_va & PAGE_MASK) | PTE_PAGE | PTE_ATTR_NORM |
                             PTE_AP_ALL_RW | PTE_SH_IS | PTE_AF | PTE_PXN | PTE_UXN;

    tlbi_vmalle1();
    ic_iallu();
    g_user_pages_ready = 1;
}

static void test_el0(void) {
    char msg[128];
    setup_user_pages();

    const u64 entry = (u64)user_code_page + (u64)(el0_test6_entry - el0_blob_start);
    const u64 user_sp = (u64)user_stack_page + PAGE_SIZE;

    g_el0_svc_count = 0;
    g_el0_dabt_count = 0;
    el0_active = 1;

    // SPSR_EL1 = 0 -> EL0t, DAIF clear
    u64 rc = enter_el0(&el0_ctx, entry, user_sp, 0ULL, (u64)kernel_secret_page, 0ULL);
    el0_active = 0;

    if (rc != 1ULL || g_el0_svc_count != 1 || g_el0_svc_vec != VEC_EL0_SYNC ||
        g_el0_svc_ec != EC_SVC64 || g_el0_svc_iss != 1u || g_el0_svc_x0 != 5050ULL ||
        g_el0_dabt_count != 1 || g_el0_dabt_vec != VEC_EL0_SYNC ||
        g_el0_dabt_ec != EC_DABT_LOWER || g_el0_dabt_far != (u64)kernel_secret_page ||
        (g_el0_dabt_dfsc & 0x3cu) != 0x0cu) {
        char *o = buf_str(msg, "rc=");
        o = buf_hex(o, rc);
        o = buf_str(o, " svc(c=");
        o = buf_u64(o, g_el0_svc_count);
        o = buf_str(o, ",ec=");
        o = buf_hex(o, g_el0_svc_ec);
        o = buf_str(o, ",x0=");
        o = buf_u64(o, g_el0_svc_x0);
        o = buf_str(o, ") dabt(c=");
        o = buf_u64(o, g_el0_dabt_count);
        o = buf_str(o, ",ec=");
        o = buf_hex(o, g_el0_dabt_ec);
        o = buf_str(o, ",dfsc=");
        o = buf_hex(o, g_el0_dabt_dfsc);
        o = buf_str(o, ",far=");
        o = buf_hex(o, g_el0_dabt_far);
        o = buf_str(o, ")");
        *o = 0;
        record_result(6, "el0", msg);
        return;
    }

    record_result(6, "el0", NULL);
}

// =========================================================================
// Test 7: exclusives and atomics (LDXR/STXR 1000x + LSE LDADD/CAS)
// =========================================================================
static void test_atomics(void) {
    char msg[128];
    volatile u64 cell __attribute__((aligned(16))) = 0;

    // 1. LDXR/STXR increment 1000 times
    atomic_ldxr_stxr_inc(&cell, 1000ULL);
    if (cell != 1000ULL) {
        char *o = buf_str(msg, "LDXR/STXR got ");
        o = buf_u64(o, cell);
        *o = 0;
        record_result(7, "atomics", msg);
        return;
    }

    // 2. LSE LDADD and LDADDAL
    u64 old1 = atomic_ldadd(&cell, 77ULL);
    u64 old2 = atomic_ldaddal(&cell, 23ULL);
    if (old1 != 1000ULL || old2 != 1077ULL || cell != 1100ULL) {
        char *o = buf_str(msg, "LDADD old1=");
        o = buf_u64(o, old1);
        o = buf_str(o, " old2=");
        o = buf_u64(o, old2);
        o = buf_str(o, " cell=");
        o = buf_u64(o, cell);
        *o = 0;
        record_result(7, "atomics", msg);
        return;
    }

    // 3. LSE CAS (success, failure, CASAL)
    const u64 pat = 0x123456789abcdef0ULL;
    u64 c1 = atomic_cas(&cell, 1100ULL, pat);         // succeeds -> returns 1100
    u64 c2 = atomic_cas(&cell, 1100ULL, 0xdeadULL);   // fails    -> returns pat
    u64 c3 = atomic_casal(&cell, pat, 42ULL);         // succeeds -> returns pat
    if (c1 != 1100ULL || c2 != pat || c3 != pat || cell != 42ULL) {
        char *o = buf_str(msg, "CAS c1=");
        o = buf_hex(o, c1);
        o = buf_str(o, " c2=");
        o = buf_hex(o, c2);
        o = buf_str(o, " c3=");
        o = buf_hex(o, c3);
        o = buf_str(o, " cell=");
        o = buf_u64(o, cell);
        *o = 0;
        record_result(7, "atomics", msg);
        return;
    }

    record_result(7, "atomics", NULL);
}

// =========================================================================
// Test 8: memcpy across pages (64 KB LDP/STP, unaligned starts, large
//         immediate offsets, post-indexed walks, SP-relative stack frame)
// =========================================================================
static __attribute__((noinline)) u64 stack_frame_mix(u64 seed) {
    // Deliberately exercises SP-relative stack frame loads/stores under -O2.
    volatile u64 frame[32];
    u64 x = seed;
    for (int i = 0; i < 32; i++) {
        x = x * 6364136223846793005ULL + 1442695040888963407ULL;
        frame[i] = x;
    }
    u64 acc = 0;
    for (int i = 31; i >= 0; i--) {
        acc ^= frame[i] + (u64)i;
    }
    return acc;
}

static void test_memcpy(void) {
    char msg[128];
    const u64 copy_len = 65536ULL; // 64 KB = 4 x 16 KB pages

    // Unaligned starts near 16 KB page boundaries (different mod-16 alignments).
    const u64 src_off = 0x3f83ULL; // 125 bytes before 1st 16 KB boundary, mod 16 = 3
    const u64 dst_off = 0x3fc5ULL; //  59 bytes before 1st 16 KB boundary, mod 16 = 5
    u8 *src = memcpy_buf_src + src_off;
    u8 *dst = memcpy_buf_dst + dst_off;

    // Fill destination buffer with sentinel guard bytes.
    memset(memcpy_buf_dst, 0xa5, sizeof(memcpy_buf_dst));

    // Fill source with deterministic non-trivial byte pattern.
    u64 expected_sum = 0;
    for (u64 i = 0; i < copy_len; i++) {
        u8 b = (u8)(((i * 131ULL) ^ (i >> 5) ^ 0x5aULL) & 0xffu);
        src[i] = b;
        expected_sum += b;
    }

    // Copy 64 KB with post-indexed LDP/STP across 16 KB page boundaries.
    ldp_stp_copy(dst, src, copy_len);

    // 1. Verify byte-for-byte equality.
    for (u64 i = 0; i < copy_len; i++) {
        if (dst[i] != src[i]) {
            char *o = buf_str(msg, "mismatch at offset ");
            o = buf_u64(o, i);
            o = buf_str(o, " got=");
            o = buf_hex(o, dst[i]);
            o = buf_str(o, " exp=");
            o = buf_hex(o, src[i]);
            *o = 0;
            record_result(8, "memcpy", msg);
            return;
        }
    }

    // 2. Verify guard bytes before/after dst were untouched.
    if (dst[-1] != 0xa5u || dst[copy_len] != 0xa5u) {
        record_result(8, "memcpy", "guard byte corrupted");
        return;
    }

    // 3. Verify post-indexed byte walk checksum matches.
    u64 got_sum = post_index_byte_sum(dst, copy_len);
    if (got_sum != expected_sum) {
        char *o = buf_str(msg, "post-index sum got=");
        o = buf_u64(o, got_sum);
        o = buf_str(o, " exp=");
        o = buf_u64(o, expected_sum);
        *o = 0;
        record_result(8, "memcpy", msg);
        return;
    }

    // 4. Verify large immediate offset loads crossing 16 KB page boundaries.
    u64 src_probes[4], dst_probes[4];
    large_offset_probe(src, src_probes);
    large_offset_probe(dst, dst_probes);
    for (int i = 0; i < 4; i++) {
        if (src_probes[i] != dst_probes[i]) {
            record_result(8, "memcpy", "large-offset probe mismatch");
            return;
        }
    }

    // 5. Sanity-check SP-relative stack frame pattern produces deterministic value.
    u64 m1 = stack_frame_mix(0x12345ULL);
    u64 m2 = stack_frame_mix(0x12345ULL);
    if (m1 != m2 || m1 == 0) {
        record_result(8, "memcpy", "SP-relative stack frame mismatch");
        return;
    }

    record_result(8, "memcpy", NULL);
}

// =========================================================================
// Test 9: tlbi (TLBI VAE1IS and TLBI VMALLE1)
// =========================================================================
static void test_tlbi(void) {
    char msg[128];
    const u64 scratch_va = 0x80000000ULL; // L1[0], L2[64], L3[0]
    const u64 magic_a = 0xaaaa111122223333ULL;
    const u64 magic_b = 0xbbbb444455556666ULL;
    const u64 flags = PTE_PAGE | PTE_ATTR_NORM | PTE_AP_EL1_RW |
                      PTE_SH_IS | PTE_AF | PTE_PXN | PTE_UXN;

    *(volatile u64 *)tlbi_page_a = magic_a;
    *(volatile u64 *)tlbi_page_b = magic_b;

    // Part 1: map X -> page A, read, remap X -> page B, TLBI VAE1IS, read.
    ttbr0_l3_tlbi[0] = ((u64)tlbi_page_a & PAGE_MASK) | flags;
    tlbi_vae1is(scratch_va);
    u64 v1 = *(volatile u64 *)scratch_va;

    ttbr0_l3_tlbi[0] = ((u64)tlbi_page_b & PAGE_MASK) | flags;
    tlbi_vae1is(scratch_va);
    u64 v2 = *(volatile u64 *)scratch_va;

    // Part 2: remap X -> page A, TLBI VMALLE1, read; then back to B, TLBI VMALLE1, read.
    ttbr0_l3_tlbi[0] = ((u64)tlbi_page_a & PAGE_MASK) | flags;
    tlbi_vmalle1();
    u64 v3 = *(volatile u64 *)scratch_va;

    ttbr0_l3_tlbi[0] = ((u64)tlbi_page_b & PAGE_MASK) | flags;
    tlbi_vmalle1();
    u64 v4 = *(volatile u64 *)scratch_va;

    // Clean up scratch mapping.
    ttbr0_l3_tlbi[0] = 0;
    tlbi_vmalle1();

    if (v1 != magic_a || v2 != magic_b || v3 != magic_a || v4 != magic_b) {
        char *o = buf_str(msg, "v1=");
        o = buf_hex(o, v1);
        o = buf_str(o, " v2=");
        o = buf_hex(o, v2);
        o = buf_str(o, " v3=");
        o = buf_hex(o, v3);
        o = buf_str(o, " v4=");
        o = buf_hex(o, v4);
        *o = 0;
        record_result(9, "tlbi", msg);
        return;
    }

    record_result(9, "tlbi", NULL);
}

// =========================================================================
// Test 10: sysregs (TPIDR_EL1/EL0, CONTEXTIDR, SP_EL0, MPIDR, CurrentEL,
//                   CNTFRQ_EL0, CNTVCT_EL0)
// =========================================================================
static void test_sysregs(void) {
    char msg[128];

    // TPIDR_EL1 round trip
    const u64 p1 = 0x1122334455667788ULL;
    WRITE_SYSREG(tpidr_el1, p1);
    u64 r1 = READ_SYSREG(tpidr_el1);
    if (r1 != p1) {
        record_result(10, "sysregs", "TPIDR_EL1 round trip failed");
        return;
    }

    // TPIDR_EL0 round trip
    const u64 p2 = 0xaabbccddeeff0011ULL;
    WRITE_SYSREG(tpidr_el0, p2);
    u64 r2 = READ_SYSREG(tpidr_el0);
    if (r2 != p2) {
        record_result(10, "sysregs", "TPIDR_EL0 round trip failed");
        return;
    }

    // CONTEXTIDR_EL1 round trip (32-bit architectural value)
    const u64 p3 = 0x12345678ULL;
    WRITE_SYSREG(contextidr_el1, p3);
    u64 r3 = READ_SYSREG(contextidr_el1);
    if (r3 != p3) {
        record_result(10, "sysregs", "CONTEXTIDR_EL1 round trip failed");
        return;
    }

    // SP_EL0 round trip (valid while SPSel=1 at EL1h)
    const u64 p4 = 0x0000000070ff0010ULL;
    WRITE_SYSREG(sp_el0, p4);
    u64 r4 = READ_SYSREG(sp_el0);
    WRITE_SYSREG(sp_el0, 0ULL);
    if (r4 != p4) {
        record_result(10, "sysregs", "SP_EL0 round trip failed");
        return;
    }

    // MPIDR_EL1 bit 31 must be set (RES1)
    u64 mpidr = READ_SYSREG(mpidr_el1);
    if ((mpidr & (1ULL << 31)) == 0) {
        char *o = buf_str(msg, "MPIDR_EL1 bit 31 clear: ");
        o = buf_hex(o, mpidr);
        *o = 0;
        record_result(10, "sysregs", msg);
        return;
    }

    // CurrentEL must be 1 << 2 (EL1)
    u64 cur_el = READ_SYSREG(CurrentEL);
    if (cur_el != (1ULL << 2)) {
        char *o = buf_str(msg, "CurrentEL=");
        o = buf_hex(o, cur_el);
        *o = 0;
        record_result(10, "sysregs", msg);
        return;
    }

    // CNTFRQ_EL0 must be non-zero
    u64 frq = READ_SYSREG(cntfrq_el0);
    if (frq == 0) {
        record_result(10, "sysregs", "CNTFRQ_EL0 is zero");
        return;
    }

    // CNTVCT_EL0 must increase (bounded spin in case host clock tick is ~42 ns)
    u64 t0 = READ_SYSREG(cntvct_el0);
    u64 t1 = t0;
    for (u32 i = 0; i < 10000000u; i++) {
        isb();
        t1 = READ_SYSREG(cntvct_el0);
        if (t1 > t0) break;
    }
    if (t1 <= t0) {
        record_result(10, "sysregs", "CNTVCT_EL0 did not increase");
        return;
    }

    record_result(10, "sysregs", NULL);
}

// =========================================================================
// GICv3 initialization (shared by Tests 11 and 12)
// =========================================================================
static int g_gic_initialized = 0;

static int gic_init(void) {
    if (g_gic_initialized) {
        return 0;
    }

    // 1. Distributor: ARE_NS (bit 4) | EnableGrp1NS (bit 1) (with DS=1)
    mmio_write32(GICD_CTLR, (1u << 4) | (1u << 1));

    // 2. Wake CPU 0 redistributor: clear ProcessorSleep (bit 1), wait ChildrenAsleep (bit 2) == 0
    u32 waker = mmio_read32(GICR_WAKER);
    waker &= ~(1u << 1);
    mmio_write32(GICR_WAKER, waker);

    int awake = 0;
    for (u32 i = 0; i < 1000000u; i++) {
        if ((mmio_read32(GICR_WAKER) & (1u << 2)) == 0) {
            awake = 1;
            break;
        }
    }
    if (!awake) {
        return -1;
    }

    // 3. SGI/PPI frame for CPU 0: configure PPI 27 (virtual timer)
    //    IGROUPR0 bit 27 = 1 (Group 1 -> IRQ)
    u32 grp0 = mmio_read32(GICR_IGROUPR0);
    mmio_write32(GICR_IGROUPR0, grp0 | (1u << INTID_VTIMER));

    //    IPRIORITYR for INTID 27 = 0x80 (32-bit aligned word at +0x418, byte 3)
    u64 prio_word_addr = GICR_IPRIORITYR + (u64)(INTID_VTIMER & ~3u);
    u32 prio_shift = (INTID_VTIMER & 3u) * 8u;
    u32 prio = mmio_read32(prio_word_addr);
    prio = (prio & ~(0xffu << prio_shift)) | (0x80u << prio_shift);
    mmio_write32(prio_word_addr, prio);

    //    ISENABLER0 bit 27 = 1
    mmio_write32(GICR_ISENABLER0, 1u << INTID_VTIMER);

    // 4. CPU interface system registers
    write_icc_sre(7ULL);
    isb();
    write_icc_pmr(0xffULL);
    write_icc_igrpen1(1ULL);
    isb();

    g_gic_initialized = 1;
    return 0;
}

// =========================================================================
// Test 11: timer irq (EL1 WFI until 5 virtual timer ticks, 2 s time-box)
// =========================================================================
static void test_timer_irq(void) {
    char msg[128];

    if (gic_init() != 0) {
        record_result(11, "timer_irq", "GICR_WAKER.ChildrenAsleep did not clear");
        return;
    }

    u64 frq = READ_SYSREG(cntfrq_el0);
    if (frq == 0) {
        record_result(11, "timer_irq", "CNTFRQ_EL0 is zero");
        return;
    }

    u64 period = frq / 100ULL;
    if (period == 0) period = 1;

    g_timer_period = period;
    g_timer_el1_ticks = 0;
    g_timer_el1_bad_vec = 0;
    g_timer_mode = TIMER_MODE_EL1;

    u64 deadline = READ_SYSREG(cntvct_el0) + frq * 2ULL;

    WRITE_SYSREG(cntv_tval_el0, period);
    WRITE_SYSREG(cntv_ctl_el0, 1ULL);
    isb();

    irq_unmask();

    // Note: handler keeps re-arming TVAL so WFI cannot miss tick 5 and hang.
    while (g_timer_el1_ticks < 5u && READ_SYSREG(cntvct_el0) < deadline) {
        __asm__ volatile("wfi" ::: "memory");
    }

    irq_mask();
    WRITE_SYSREG(cntv_ctl_el0, 0ULL);
    isb();
    g_timer_mode = TIMER_MODE_NONE;

    if (g_timer_el1_ticks < 5u) {
        char *o = buf_str(msg, "timeout: got ");
        o = buf_u64(o, g_timer_el1_ticks);
        o = buf_str(o, "/5 ticks");
        *o = 0;
        record_result(11, "timer_irq", msg);
        return;
    }

    if (g_timer_el1_bad_vec != 0) {
        char *o = buf_str(msg, "wrong vector id=");
        o = buf_u64(o, g_timer_el1_bad_vec);
        *o = 0;
        record_result(11, "timer_irq", msg);
        return;
    }

    u64 avg_ticks = (g_timer_el1_ts[4] - g_timer_el1_ts[0]) / 4ULL;
    u64 avg_us = (avg_ticks * 1000000ULL) / frq;
    uart_puts("  timer_irq: 5 ticks, avg interval=");
    uart_put_u64(avg_ticks);
    uart_puts(" ticks (~");
    uart_put_u64(avg_us);
    uart_puts(" us, target=");
    uart_put_u64(period);
    uart_puts(" ticks)\n");

    record_result(11, "timer_irq", NULL);
}

// =========================================================================
// Test 12: el0 timer preemption (EL0 busy loop preempted 3x at +0x480)
// =========================================================================
static void test_el0_timer(void) {
    char msg[128];

    if (gic_init() != 0) {
        record_result(12, "el0_timer", "GIC init failed");
        return;
    }

    setup_user_pages();

    u64 frq = READ_SYSREG(cntfrq_el0);
    if (frq == 0) {
        record_result(12, "el0_timer", "CNTFRQ_EL0 is zero");
        return;
    }

    // Allow EL0 to read CNTVCT_EL0 (CNTKCTL_EL1.EL0VCTEN = bit 1) for timeout safeguard.
    u64 cntkctl = READ_SYSREG(cntkctl_el1);
    WRITE_SYSREG(cntkctl_el1, cntkctl | (1ULL << 1));
    isb();

    u64 period = frq / 100ULL;
    if (period == 0) period = 1;

    // Place EL0 iteration counter at start of user_stack_page (far below SP_EL0 top).
    volatile u64 *user_counter = (volatile u64 *)user_stack_page;
    *user_counter = 0;

    g_timer_period = period;
    g_timer_el0_ticks = 0;
    g_timer_el0_bad_vec = 0;
    g_timer_mode = TIMER_MODE_EL0;

    const u64 entry = (u64)user_code_page + (u64)(el0_test12_entry - el0_blob_start);
    const u64 user_sp = (u64)user_stack_page + PAGE_SIZE;
    const u64 deadline = READ_SYSREG(cntvct_el0) + frq * 2ULL;

    // Keep IRQ masked in EL1 until ERET atomically enters EL0 with SPSR_EL1 = 0.
    irq_mask();
    WRITE_SYSREG(cntv_tval_el0, period);
    WRITE_SYSREG(cntv_ctl_el0, 1ULL);
    isb();

    el0_active = 1;
    u64 rc = enter_el0(&el0_ctx, entry, user_sp, 0ULL, deadline, (u64)user_counter);
    el0_active = 0;

    WRITE_SYSREG(cntv_ctl_el0, 0ULL);
    isb();
    g_timer_mode = TIMER_MODE_NONE;

    if (rc != 1ULL || g_timer_el0_ticks != 3u || g_timer_el0_bad_vec != 0 ||
        *user_counter == 0) {
        char *o = buf_str(msg, "rc=");
        o = buf_hex(o, rc);
        o = buf_str(o, " ticks=");
        o = buf_u64(o, g_timer_el0_ticks);
        o = buf_str(o, " bad_vec=");
        o = buf_u64(o, g_timer_el0_bad_vec);
        o = buf_str(o, " iters=");
        o = buf_u64(o, *user_counter);
        *o = 0;
        record_result(12, "el0_timer", msg);
        return;
    }

    uart_puts("  el0_timer: preempted 3 times at +0x480, EL0 iters=");
    uart_put_u64(*user_counter);
    uart_putc('\n');
    record_result(12, "el0_timer", NULL);
}

// =========================================================================
// Main entry from _start
// =========================================================================
void kmain(void) {
    test_uart();
    test_vectors();
    test_mmu();
    test_data_abort();
    test_permission();
    test_el0();
    test_atomics();
    test_memcpy();
    test_tlbi();
    test_sysregs();
    test_timer_irq();
    test_el0_timer();

    uart_puts("el1test: ");
    uart_put_u64((u64)g_passed);
    uart_putc('/');
    uart_put_u64((u64)g_total);
    uart_puts(" passed\n");

    (void)psci_call(PSCI_VERSION);
    psci_call(PSCI_SYSTEM_OFF);
    for (;;) {
        __asm__ volatile("wfi");
    }
}
