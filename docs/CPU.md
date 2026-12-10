# hayate-cpu: the translator's conventions

## Host registers while translated code runs

| Host | Holds |
|---|---|
| x0–x15, x19–x26, x29, x30 | the same guest registers |
| x27 | the current address space's segment table (fastmem); a space switch reloads it |
| x28 | `*mut Cpu`, the vCPU's state |
| x16, x17 | scratch (IP0/IP1): address computation, the fastmem sequence, rewrites |
| x18 | untouched (Android's platform register) |
| SP | guest SP of the current EL and SPSel |
| NZCV | guest NZCV |
| v0–v31, FPCR, FPSR | the guest's |

Guest x16, x17, x18, x27 and x28 live in `Cpu`. An instruction naming one of them is rewritten: its
value is loaded into a scratch register and stored back after (an instruction naming more than two
of them, or one of them plus a fastmem access, also uses `Cpu.spill`).

Signals never use the guest stack: every vCPU thread has an alternate signal stack and every
handler is `SA_ONSTACK`.

## `Cpu` (repr(C), fixed offsets that translated code uses)

`x[31]` (guest registers that are not in host registers are authoritative here; the others are
written back on every exit), `sp_el0`, `sp_el1`, `pc`, `nzcv`, `exit_request` (a word the backward-branch checks read), `spill[4]`,
then everything the dispatcher and system registers need, not read by translated code.

## A guest load or store

Address computation into x17 (`add x17, xn, #imm` / register-offset forms); a zero offset from a
register the host holds uses that register itself as the VA register (the site records which).
Then three instructions:

```text
ubfx x16, x17, #SEG, #BITS      ; segment table index
ldr  x16, [x27, x16, lsl #3]    ; its bias (a guard bias when the segment has no window)
<op> xt,  [x16, x17]            ; the access, register-offset form: host = bias + guest VA
```

Henge's soft TLB spends about ten instructions on the same access, with a tag compare and a branch.

Pre/post-index writeback updates xn from x17 after the access. Pairs and SIMD multi-register forms
compute the host address into x16 (`add x16, x16, x17`) and use their base-register form.
Exclusives and LSE atomics use the host address the same way, so atomicity is the host's.
Unprivileged loads/stores (LDTR family) and EL1 accesses with PAN in force take the slow path.

### Cached bases

Most accesses go through a base register that the next few accesses use again (stack frames,
struct fields, copy loops). The translator keeps, per trace and at translation time, up to two
**cache slots**: x16 (slot 0) and x17 (slot 1), each holding `bias(seg(b)) + b` for a guest base
register `B` (a host-held register or SP) whose value was `b` when the slot was filled:

```text
ubfx x16, xB, #SEG, #BITS      ; fill (SP: mov x16, sp first, add x16, sp, x16 last)
ldr  x16, [x27, x16, lsl #3]
add  x16, x16, xB
<op> xt, [x16, #d]              ; every later access through B: the native immediate form
```

`B` may move afterwards by immediates (`add/sub xB, xB, #imm`, pre/post-index writeback): the
translator tracks the **drift** (B's value now minus `b`) and addresses `[x16, #drift + offset]`,
folding the drift into the slot (`add x16, x16, #drift`) only when that offset is not encodable.
Any other write to `B`, or a use of x16/x17 as scratch (guest x16/x17 rewrites, uncached forms,
system instructions), forgets the slot; slots start empty at a trace's entry and at every label
(the only label inside a trace is its main entry). A drift beyond 1 MiB forgets the slot too.

So an access can land up to `|drift| + |offset|` (under 1.1 MiB) outside the segment it was cached
in. Every window, and the guard, has `SLACK` (4 MiB) of never-mapped reservation on each side: such
an access faults there, and the handler maps the guest page **at that address** (an alias of the
same RAM page, `Windows::fill_via`), so it then runs at native speed like any other. TLBI unmaps the
aliases with the page; evicting a window drops the aliases in its slack.

A zero-offset access (plain or post-indexed) from a base not cached, when none of the next four
instructions goes through the same base in an immediate form before writing it or branching
(pointer chasing, `ldrb w0, [x1], #1` loops, `[x1]` then `[x1, x2]`), does not fill a slot: it uses the plain sequence on the least
recently used slot's register (`ubfx; ldr; <op> xt, [x16, xB]`). Register-offset, literal,
exclusive/atomic and SIMD-structure forms and bases living in `Cpu` use the plain sequences above.
`Config::cache_bases` (`HAYATE_NOCACHE=1` in `hayate-run`) turns caching off for comparisons.

## Faults in translated code

The translator records, for each fastmem access, a **site**: the host address of the access, the
host address of its sequence's first instruction (for a cached access: the access itself), the
guest PC, how to form the guest VA (`Addr::Reg`: the register holding it, x17 or the base itself;
`Addr::Cached`: base register + offset, and the drift), the cache slots live at the access, the
access kind and size. The SIGSEGV/SIGBUS handler:

1. finds the site by the faulting host PC (sorted per-trace site tables);
2. forms the guest VA from the saved registers, walks the guest's tables for the current EL;
3. on success maps **every page the access touches** (an `ldp` at a page's last 8 bytes touches two,
   possibly in two segments: the second goes in the first's window slack), recomputes every live
   cache slot from the segment table (the fill may have assigned or evicted windows), sets the saved
   PC back to the restart point and returns;
4. on a guest fault, copies the saved host registers into `Cpu.x`, sets `Cpu.pc` to the site's guest
   PC, records the abort (FAR, ESR) and resumes at the exit routine, which delivers it;
5. on device memory, patches the site's access into a branch to a slow-path stub (so it never
   faults again) and resumes there.

Guest registers that live in `Cpu` and are the data of an access: a load into one goes to x16 and
is stored back; a store of one, a pair or an atomic **borrows** a host register not used by the
instruction (saved in `Cpu.spill[i]`, the site lists it so a fault that leaves translated code puts
the guest's own value back).

## Trace layout and branches

```text
literal     the trace's guest VA (8 bytes of data)
indirect:   ldr x16, literal; eor x16, x16, x17; cbnz x16, miss     x17 = branch target
main:       ldr w16, [x28, #exit_request]; cbnz w16, requested
fast:       body ...
            stubs: direct exits, exception/system exits
```

- Direct exits are stubs `mov x16, #target; adr x17, stub; b lookup(_fwd)`. The dispatcher chains
  them by patching the stub's first word to `b <trace>`, and the conditional branch that reaches
  the stub straight to the trace when it is in range. Forward edges (target above the branch)
  chain to `fast`, backward ones to `main`: every loop has a backward edge, so `exit_request` is
  still checked once per iteration.
- Indirect branches (BR/BLR/RET and the PAC forms, after AUT*): `ubfx x16, x17, #2, #12;
  add x16, x28, x16, lsl #3; ldr x16, [x16, #OFF_LUT]; br x16`. The table is inside `Cpu`; empty
  entries point at the miss exit, which stores x17 as the PC.
- The code cache is one memfd mapped twice (RX for execution, RW for writing): no mprotect.

## Units of translation

A trace starts at a guest PC and follows: fall-through, unconditional direct branches (inlined, up
to a budget), and conditional branches by their static direction (backward taken, forward not).
It ends at an indirect branch, an exception-generating or system instruction that needs the
dispatcher, a page boundary of the guest's code it may not assume, or the budget (64 guest
instructions). Every exit is a patchable branch: direct targets chain once translated; indirect ones
go through a per-vCPU lookup of (VA, regime) → host code.

`exit_request` is checked at trace entry only when the trace has a backward edge or is entered
indirectly.

## Code-page coherence

Guest pages that hold translated code are mapped read-only in every window that maps them (a reverse
map from guest PA to window slots); a write faults, invalidates the translations of that page and
remaps it writable. IC IVAU/IALLU and the SMC detection both drop translations of the page.
