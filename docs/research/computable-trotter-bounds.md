# Trotter bounds computable from Pauli terms

Research for [issue 111](https://github.com/eessmann/quest-rs/issues/111). It asks which rigorous error bounds for product formulas of orders 1, 2 and 4 can be computed from a Pauli Hamiltonian with a fixed term order, using exact Pauli arithmetic only.

## Answer

All three orders have a usable bound. Each one bounds the full spectral-norm distance, including global phase, for any number of terms.

| Order | Recommended bound | Source | Bound / exact error, median (max) | Steps needed / steps really needed, median (max) |
|---|---|---|---|---|
| 1 | Sum over anticommuting pairs | [Childs et al.][childs], Proposition 15 | 5.3 (9.4) | 5.3 (9.6) |
| 2 | Two sums of double commutators | [Childs et al.][childs], Proposition 16 | 7.5 (12.5) | 2.8 (3.5) |
| 4 | Grouped commutator recurrence with cut-off `q = 6` | [Casas and Murua][casas], Proposition 4.4 | 11.7 (31.8) | 1.8 (2.2) |

The ratios come from 15 small Hamiltonians (3 to 6 qubits). The first is at `t = 1`, `r = 16`; the second is for a target error of `1e-5` at `t = 1`. All 3,990 comparisons held, with no phase alignment.

- **When the commutator budget runs out at order 4**, use the smallest of `q = 4`, two closed forms that need no nested commutators, and the trivial bound 2. All are sound, but the closed forms are loose: they ask for 15 to 35 times too many steps at the median.
- **The irrational coefficient never enters the arithmetic.** Replace it by a dyadic rational. The recurrence bounds the product that is actually built, so the small order defect is included.
- **The general theorem in [Xia, Xu and Wang][lean]** is quoted correctly in the ticket and is sound, but at order 4 it is about `1e9` to `1e10` times too large. Do not use it to choose step counts.

## Conventions

- `H = Σ_j c_j P_j` has `Γ` distinct Pauli strings with real `c_j`, in a fixed order. `h = t/r` and `t ≥ 0`. For `t < 0`, negate every `c_j`.
- `λ = Σ_j |c_j|`, and `g = max_j Σ_{i : P_i anticommutes with P_j} |c_i|`.
- `S(h)` is one step. `‖·‖` is the spectral norm.
- A factor `exp(-i w P)` is the rotation `exp(-i θ P / 2)` with `θ = 2w`.
- Every bound below is for one step. For `r` equal steps multiply by `r`: both operators are unitary, so `‖S(h)^r - e^{-itH}‖ ≤ r ‖S(h) - e^{-ihH}‖`.
- The controlled operators have the same distance as the uncontrolled ones, because the difference is zero on the other half of the space.
- An identity term in `H` adds nothing to any commutator, but it must be emitted as an explicit global phase. In a test with coefficient 0.3, dropping it gave a true error of 0.30 against a bound of `2.8e-5`.

## Statements by order

### Order 1

[Childs et al.][childs], Proposition 15, for any number of summands and `t ≥ 0`, where `H_1` acts first:

```text
‖S_1(h) - e^{-ihH}‖ ≤ (h²/2) Σ_j ‖[ Σ_{k>j} H_k , H_j ]‖
```

With one Pauli string per summand and the triangle inequality this becomes

```text
h² Σ_{j<k, P_j and P_k anticommute} |c_j c_k|
```

There are no other hypotheses. The value does not depend on the term order, which is a loss: the true error does.

### Order 2

[Childs et al.][childs], Proposition 16, for any number of summands and `t ≥ 0`. `H_1` is the outermost factor, `H_Γ` is in the middle, and `U_j = Σ_{k>j} H_k`:

```text
‖S_2(h) - e^{-ihH}‖ ≤ (h³/12) Σ_j ‖[U_j,[U_j,H_j]]‖ + (h³/24) Σ_j ‖[H_j,[H_j,U_j]]‖
```

The two constants belong to that orientation. If the compiler puts the first term in the middle, the list must be reversed before evaluation.

### Order 4

**Recommended.** [Casas and Murua][casas], Proposition 4.4, holds for arbitrary skew-adjoint `C_1, …, C_m`, any `m` and any `q ≥ 1`. It assumes nothing about the order of the formula:

```text
‖e^{hC_m} … e^{hC_1} - e^{h(C_1+…+C_m)}‖
   ≤ Σ_{n=1}^{q-1} h^{n+1}/(n+1) ‖Z_{m,n}‖
   + h^{q+1}/(q+1) Σ_{k=2}^{m} ∫_0^1 ‖ Σ_{n=1}^{q} σ^{n-1}/(n-1)! ad_{C_k}^n Z_{k-1,q-n} ‖ dσ

Z_{1,0} = C_1,   Z_{1,n} = 0 for n ≥ 1
Z_{k,0} = C_1 + … + C_k
Z_{k,n} = Σ_{j=0}^{n} ad_{C_k}^j Z_{k-1,n-j} / j!
```

Take the `C_k` to be the factors of the whole step, `-i w_k P_k`. If they do not add up to `-iH` exactly, add `h ‖Σ_k C_k + iH‖`.

The cut-off matters. With `q = 4` only the integral term remains, up to the order defect discussed below. With `q = 6` the leading `h⁵` term is a norm of one signed sum, so cancellation between stages is kept, and the integral moves to `h⁷`. On the test set this lowers the median ratio from 93 to 11.7. For large `h` the `h⁷` term wins and `q = 4` is smaller, so take the minimum.

**Optional tighter form.** For a palindromic step with half product `e^{hC_m} … e^{hC_2}`, set `C_1 = iH/2`. Then for even `q`

```text
‖S(h) - e^{-ihH}‖ ≤ Σ_{n even, 0≤n<q} 2h^{n+1}/(n+1) ‖Z_{m,n}‖ + 2h^{q+1}/(q+1) Σ_k ∫_0^1 ‖…‖ dσ
```

This halves the number of stages, and gave a median ratio of 10.7 instead of 11.7. The paper states it (Proposition 4.7) only for two operators and `q` equal to the order. The version here is **derived for this note**: it combines the paper's Lemma 2.6 (`‖S(h) - e^{hA}‖ ≤ ‖Θ(h)-Θ(-h)‖`), Lemma 4.6 (`≤ ∫‖M(t)+M(-t)‖ dt`) and Lemma 4.3 (the remainder of `M(t)`). All three are stated for general unitary families or any number of factors. Odd powers cancel in `M(t)+M(-t)`. The paper itself uses this route for order 2 with any number of operators.

**Other order 4 candidates.**

| Candidate | Status |
|---|---|
| [Childs et al.][childs], Appendix J, two summands | Eight constants, from 0.0046 to 0.0284. Applies only if the order is two runs of mutually commuting terms. [Xia, Xu and Wang][lean] report a Lean certificate for these constants. |
| [Childs et al.][childs], Appendix J, three summands | 81 constants, four decimals, no stated rounding direction. Recomputing the paper's derivation reproduces all 81 to within `5e-5`, but 36 printed values lie below the recomputed ones. Not rigorous as printed unless rounded up. |
| [Schubert and Mendl][schubert], Theorem 1 | Any order and any number of factors. Sound, but it takes norms before cancellation: median ratio about 3,000. |
| [Xia, Xu and Wang][lean], general theorem | See below. |
| [Liu et al.][liu] | Tighter in the authors' tests, but written for nearest-neighbour chains, and it evaluates dense matrices on windows whose size grows with the order. It breaks the rule against dense matrices. |
| [2606.30738][estimate] | Reduces the number of commutators in the leading error term, but it estimates the error in the small-step limit. Going by its abstract and introduction, it is not a finite-step upper bound. |

**The general theorem, checked.** [Version 1][lean1] of 2611.27359, Theorem 2.1, has skew-adjoint summands and `Υ` stages, each a permutation of all summands with real coefficients of size at most 1, and assumes order `p ≥ 1`:

```text
‖S(t/r)^r - e^{tG}‖ ≤ 2 Υ^{p+1}/(p+1) · α_p · t^{p+1}/r^p
```

`α_p` is the sum of `‖[X_{j_p},[…,[X_{j_1},X_{j_0}]…]]‖` over all `(p+1)`-tuples. The reported constant is right. Version 2 has a new title and gives the same bound in section 3.1 without that theorem number, so cite version 1. For the order 4 Suzuki formula `Υ = 10`, so the constant is `40000 α_4`.

## Evaluating the bounds with Pauli arithmetic

Store a skew-adjoint operator as `-i Σ_Q z_Q Q`, a map from Pauli string to real `z_Q`. For anticommuting `P` and `Q`, write `P Q = s i R` with `s = ±1`. Then

```text
[-i c P, -i z Q] = -i (2 s c z) R
```

and the commutator is zero if they commute. Merge equal strings by adding signed coefficients. Bound a norm by `‖Σ z_Q Q‖ ≤ Σ |z_Q|`.

For the recurrence, keep `q` such maps, `Z_{k,0} … Z_{k,q-1}`, and process one factor at a time. Only strings that anticommute with the factor change. The integrand has a polynomial in `σ` for each string, so the integral is at most `Σ_Q ∫_0^1 |p_Q(σ)| dσ`. Bound each one in exact rationals: write `p_Q` in Bernstein form with coefficients `b_i` and degree `d`; then `∫|p_Q| ≤ Σ|b_i|/(d+1)`, with equality when the `b_i` share a sign. Two rounds of halving the interval left at most 0.04% slack.

### Cost

Order 1 is `Γ(Γ-1)/2` commutation checks. Order 2 needs at most `Γ` strings in `U_j` for each `j`, so `O(Γ³)` updates at worst. An order 4 step has about `10Γ` factors after merging neighbours, or `5Γ` in the symmetric form. The table counts Pauli pair updates for the symmetric form; the full product costs 2.1 times as many.

| Hamiltonian | Terms | Anticommuting pairs | Non-zero 5-fold commutators | Updates, `q = 4` | Updates, `q = 6` | Live strings, `q = 4` / `q = 6` |
|---|---|---|---|---|---|---|
| Heisenberg chain, 4 qubits | 13 | 24 | 15,840 | 6,513 | 18,572 | 124 / 248 |
| Heisenberg chain, 8 qubits | 29 | 64 | 82,400 | 33,385 | 228,872 | 520 / 2,756 |
| Heisenberg chain, 16 qubits | 61 | 144 | 217,056 | 88,321 | 748,264 | 1,312 / 8,636 |
| Heisenberg chain, 24 qubits | 93 | 224 | 351,712 | 143,257 | 1,267,656 | 2,104 / 14,516 |
| All-to-all XX and ZZ, 6 qubits | 36 | 150 | 1,623,060 | 174,982 | 636,133 | 1,437 / 3,475 |
| All-to-all XX and ZZ, 8 qubits | 64 | 392 | 15,444,912 | 1,276,660 | not run | 7,296 / – |
| All-to-all XX and ZZ, 10 qubits | 100 | 810 | 80,520,300 | 5,933,366 | not run | 25,685 / – |
| Random strings, 20 qubits | 8 | 13 | 2,120 | 2,332 | 6,506 | 75 / 161 |
| Random strings, 20 qubits | 16 | 50 | 59,228 | 36,599 | not run | 766 / – |

Geometrically local chains grow linearly in `Γ`. The all-to-all family grows roughly as `Γ^3.4` at `q = 4`. Merging is what makes this affordable: the last two all-to-all rows have 12 to 14 times as many non-zero 5-tuples as `q = 4` updates, and enumerating tuples would also lose the signs.

### When the budget runs out

Work up this ladder and keep the smallest value found. Every rung is sound on its own, so stopping early never makes the result wrong.

1. **Trivial.** `2`.
2. **Coefficients only.** [Casas and Murua][casas], Corollary 2.8, for palindromic compositions of the Strang step: `2^{-p}/(p+1)! · (1+Σ|γ_i|)^{p+1} (λh)^{p+1}`. That is `λ³h³/3` at order 2 and `(256/15) u⁵ λ⁵h⁵ ≈ 0.209 λ⁵h⁵` at order 4. At order 1, `λ²h²` holds. Cost `O(Γ)`.
3. **Locality only.** `λg h²/2`, `λg² h³` and `(400/3) u (4u-½)⁴ λg⁴h⁵ ≈ 99.4 λg⁴h⁵`. Cost `O(Γ²)`. **Derived for this note**, see below. It is linear in system size for local Hamiltonians, and beats the previous rung at order 4 once `λ/g > 4.68`.
4. **Recurrence with `q = 4`**, then **`q = 6`**.

Charge each pair update and each live string to the budget before allocating it, and abandon a rung when the next stage does not fit. Rungs 2 and 3 assume the exact coefficient `u` and exact angles, so with a rational `ũ` add `8 |ũ-u| λt` to the total, plus the angle rounding sum below.

*Why rung 3 holds.* Apply the triangle inequality to the symmetric form with `q = p`. The result is at most `2h^{q+1}/((q+1) q!)` times a sum of norms of `q`-fold commutators of single strings. Each is `0` or `2^q Π|c|`, and it can be non-zero only if the anticommutation graph on its `q+1` entries is connected. By Cayley's formula there are `(q+1)^{q-1}` labelled spanning trees, and each contributes at most `(gs)^q` per innermost entry, where `s = Σ|γ_i|/2`. The innermost entries sum to `λ(½+s)`.

**Older coefficient-only bounds.** Both are sound, and neither is worth implementing, because rung 2 is always smaller.

- [Childs et al. 2018][childs2018], Appendix F, gives `(10LΛt)⁵/(3r⁴) · exp(10LΛt/r)` at order 4, with `L` terms and `Λ = max|c_j|`. The paper omits the proof of the higher-order case.
- [Berry et al. 2007][berry], Lemma 1, gives `5(10mτ)⁵/r⁴` at order 4, with `m` terms and `τ = ‖H‖t`, and only under two smallness conditions on `mτ/r`.

One caution: Table 1 of [Casas and Murua][casas] is consistent with `1 + (Σ|γ_i|)^{p+1}`, not with the `(1 + Σ|γ_i|)^{p+1}` that its corollary proves. For the five-stage formula that is 2.17 in the table against 3.38 from the corollary. Implement the corollary.

## The order 4 coefficient and angle rounding

The Suzuki step uses `γ = (u, u, 1-4u, u, u)` with `u = 1/(4 - 4^{1/3}) ≈ 0.41449`.

1. **Choose a dyadic `ũ`** near `u` and use `γ̃ = (ũ, ũ, 1-4ũ, ũ, ũ)`. The coefficients still sum to exactly 1.
2. **Evaluate the recurrence on `ũ` in `RBig`.** Proposition 4.4 does not assume order 4. Because `4ũ³ + (1-4ũ)³` is not quite zero, `Z_{m,2}` is not quite zero, and its `h³` term is the price of the approximation. With a 53-bit `ũ` it was at most about `2e-15 h³` on chains of 3 to 6 qubits; with 12 bits it was the largest term at `r = 32`.
3. **No cube root is needed.** `u` is the only real root of `60x³ - 48x² + 12x - 1`, and that cubic is negative below it and positive above it. Two exact sign tests therefore certify a rational bracket, which rungs 2 and 3 need for `|ũ-u|` and an upper value of `u`. The existing enclosures in `quest-numerics` and `quest-math` have square roots but no cube root, and none has to be added.

**Angle rounding.** Since `‖e^{-iθP/2} - e^{-iθ̃P/2}‖ ≤ |θ̃-θ|/2`, rounding the angles adds at most

```text
r Σ_k |θ̃_k - θ_k| / 2
```

`dyadic_from_bits` gives each binary64 angle as an exact `RBig`, so this sum is exact when `t` and the `c_j` are rational. It is about `2^-53 · 2.32 λt` at order 4. If neighbouring steps share a merged rotation, count that rotation once, with its own rounding error. Alternatively, evaluate Proposition 4.4 on the rounded angles directly, with `h = 1`, `C_k = -i θ̃_k P_k / 2` and `h ‖Σ_k C_k + i(t/r)H‖` for the mismatch. Both held in 24 tests with factor weights rounded to between 12 and 40 fractional bits. The direct form was up to 36% smaller.

If `t` contains π, keep the coefficients `e_n` of `h^n` rational and use an upper enclosure of `t` only in the final sum. If the `c_j` themselves are irrational, the recurrence needs interval coefficients.

This covers the circuit with its stored angles. **Numerical rounding** in the kernels is separate and is not covered.

**Exact arithmetic cost.** For the symmetric form with binary64 fields and a 53-bit `ũ`, the exact and binary64 recurrences agreed to about 15 digits, and the resulting coefficients had at most 705 bits. That is well under the 16,384-bit limit in `quest-mathcore`. The Python version took 5 seconds for 6 qubits at `q = 6` (101,516 updates).

## Measured looseness

Bound divided by exact error at `t = 1`, `r = 16`, and steps required by the bound divided by steps really required for error `1e-5` at `t = 1`.

| Order | Bound | Error ratio: min | median | max | Step ratio: median | max |
|---|---|---|---|---|---|---|
| 1 | **Proposition 15, pair sum** | 3.11 | 5.27 | 9.39 | 5.34 | 9.64 |
| 1 | Locality only | 4.79 | 8.16 | 13.5 | 8.18 | 13.9 |
| 1 | General theorem | 12.4 | 21.1 | 37.6 | 21.4 | 38.6 |
| 1 | Coefficients only | 17.2 | 34.5 | 87.7 | 34.5 | 90 |
| 2 | **Proposition 16** | 4.08 | 7.54 | 12.5 | 2.75 | 3.54 |
| 2 | Recurrence, full product, `q = 4` | 3.81 | 5.49 | 10.6 | 2.24 | 2.94 |
| 2 | Recurrence, symmetric, `q = 4` | 3.61 | 5.04 | 8.81 | 2.23 | 2.94 |
| 2 | Locality only | 26.4 | 87.6 | 245 | 9.36 | 15.6 |
| 2 | Coefficients only | 45.2 | 124 | 384 | 11.1 | 19.6 |
| 2 | General theorem | 729 | 1,440 | 2,150 | 37.9 | 46.4 |
| 4 | **Recurrence, full product, `q = 6`** | 4.68 | 11.7 | 31.8 | 1.78 | 2.18 |
| 4 | Recurrence, symmetric, `q = 6` | 4.36 | 10.7 | 27.1 | 1.73 | 2.14 |
| 4 | Recurrence, full product, `q = 4` | 42.9 | 93.1 | 216 | 3.06 | 3.77 |
| 4 | Coefficients only | 5,910 | 51,400 | 551,000 | 15.1 | 27.3 |
| 4 | Locality only | 101,000 | 1,760,000 | 8,970,000 | 35.1 | 54.2 |
| 4 | General theorem | 2.1e9 | 9.2e9 | 2.5e10 | 303 | 395 |

The looseness of the recommended order 4 bound has two sources, neither of them in the theorem. In four one-step tests with dense norms in place of Pauli sums, the `q = 6` symmetric bound was only 1.05 to 1.28 times the exact error. The Pauli triangle inequality then cost a factor of 2.5 to 3.4, and adding step errors linearly over 16 steps cost a factor of 1.6 to 5.1.

Two sound refinements are available if tighter counts are wanted. Splitting a Pauli sum into sets of pairwise anticommuting strings, where `‖Σ a_i P_i‖ = (Σ a_i²)^{1/2}` exactly, recovered a factor of 1.7 to 2.0 at order 4. Treating a run of commuting neighbours as one factor reduced the integral term by 5% to 44%.

## Recommendation, and what would make it wrong

**Order 1: Proposition 15 as a pair sum.** It costs `Γ(Γ-1)/2` checks and needs no fallback in practice. It would be wrong if the emitted circuit is not one pass over the terms, or if an identity term is dropped.

**Order 2: Proposition 16.** Take the minimum with the recurrence at `q = 4` if the budget allows. It would be wrong if the summation direction does not match the circuit, since the constants 1/12 and 1/24 would then sit on the wrong commutators.

**Order 4: Proposition 4.4 on the full product, minimum of `q = 6` and `q = 4`, then the ladder.** Prefer it to the symmetric form at first, because it is used exactly as published and does not need the emitted step to stay palindromic after rounding. It would be wrong if:

- the factor list given to the recurrence is not the emitted one, including merged neighbours and rounded angles;
- `h ‖Σ_k C_k + iH‖` or the low-order `Z_{m,n}` are dropped because they "should" be zero;
- Proposition 4.4 itself has an error. It is a recent preprint. Its proof was read for this note and is short (variation of constants, then Taylor's theorem with integral remainder), and `q = 1` gives the Proposition 15 bound, but it has no machine-checked proof that this search found.

**Limits of this evidence.** The numerical checks cover at most 6 qubits and 21 terms. They can expose a wrong constant but do not prove a bound. A short web search found no tighter published bound for any number of terms, but no systematic citation search was done, so one may exist.

## Consequences for the design

- A sparse exact Pauli sum is needed. None was found in the workspace: `quest-qsvt`'s Pauli encoding is a dense binary64 decomposition.
- An independent verifier ([ADR 0002](../adr/0002-independent-verifiers-are-deliberate-duplication.md)) can recompute the bound from the emitted factor list alone. It does not need to know which formula produced it.
- `e_n` does not depend on `r`, so one evaluation serves every step count.

## Appendix: validation script

The script needs Python 3.10 or later and numpy. It ran in about 60 seconds and printed `3990 checks, 0 failures`. It covers Heisenberg chains with a random field in three term orders, transverse-field Ising chains and random Pauli sums, with `t` in `{1, 4}` and `r` in `{1, 2, 4, …, 64}`. It skips exact errors below `1e-10`, where the dense reference is dominated by its own rounding. The Schubert–Mendl value, the dense-norm, angle-rounding and exact-rational tests, and the larger rows of the cost table, came from longer companion runs of the same recurrence.

```python
"""Check Pauli-only Trotter bounds against dense matrices. Needs numpy, Python 3.10+."""
from collections import defaultdict
from fractions import Fraction
from math import comb, factorial
import numpy as np

updates = 0                                  # Pauli pair updates, the unit of work

# Pauli string: (x mask, z mask).  Pauli sum: dict string -> a, meaning -i * sum a_Q Q.
def anti(p, q): return ((p[0] & q[1]).bit_count() + (p[1] & q[0]).bit_count()) & 1
def mul(p, q):                               # anticommuting p, q: p q = s i r
    r = (p[0] ^ q[0], p[1] ^ q[1])
    e = (p[0] & p[1]).bit_count() + (q[0] & q[1]).bit_count() - (r[0] & r[1]).bit_count()
    return r, 1 if (e + 2 * (p[1] & q[0]).bit_count()) % 4 == 1 else -1
def ad(c, z):                                # [C, Z], equal strings merged
    global updates
    out = {}
    for p, a in c.items():
        for q, b in z.items():
            if anti(p, q):
                r, s = mul(p, q); out[r] = out.get(r, 0) + 2 * s * a * b; updates += 1
    return out
def l1(z): return sum(abs(a) for a in z.values())

def integral_abs(a, splits=2):               # upper bound on int_0^1 |sum a_m s^m| ds
    d = len(a) - 1
    b = [sum(Fraction(comb(i, m), comb(d, m)) * a[m] for m in range(i + 1)) for i in range(d + 1)]
    def rec(b, k):
        if k == 0 or min(b) >= 0 or max(b) <= 0: return sum(map(abs, b)) / (d + 1)
        left, right = [], []
        while b:
            left.append(b[0]); right.append(b[-1])
            b = [(x + y) / 2 for x, y in zip(b, b[1:])]
        return (rec(left, k - 1) + rec(right[::-1], k - 1)) / 2
    return rec(b, splits)

# ---- product formulas; factors are listed rightmost (first applied) first
U4 = 1 / (4 - 4 ** (1 / 3))
def gammas(order, u=U4): return [1] if order == 2 else [u, u, 1 - 4 * u, u, u]
def half_product(terms, g):
    out = []
    def push(p, c):
        if out and out[-1][0] == p: c += out.pop()[1]
        out.append((p, c))
    for x in g[:len(g) // 2]:
        for p, c in terms + terms[::-1]: push(p, x * c / 2)
    for p, c in terms: push(p, g[len(g) // 2] * c / 2)
    return out
def factors(order, terms, u=U4):
    if order == 1: return terms
    h = half_product(terms, gammas(order, u)); return h + h[::-1]

# ---- the grouped recurrence.  A bound is {n: e_n}: one-step error <= sum_n e_n h^n
def recurrence(first, stages, q):            # Z_{r,n} for n < q, and the sum of integrals
    Z, tail = [dict(first)] + [{} for _ in range(q - 1)], 0
    for p, c in stages:
        new, poly = [{} for _ in range(q)], {}
        for n in range(q):
            cur = Z[n]
            for j in range(1, q - n + 1):
                cur = ad({p: c}, cur)
                for k, a in cur.items():
                    if n + j < q: new[n + j][k] = new[n + j].get(k, 0) + a / factorial(j)
                    else: poly.setdefault(k, [0] * q)[j - 1] += a / factorial(j - 1)
        tail += sum(integral_abs(a) for a in poly.values())
        for z, d in zip(Z, new):
            for k, a in d.items(): z[k] = z.get(k, 0) + a
        Z[0][p] = Z[0].get(p, 0) + c
    return Z, tail
def one_sided(terms, order, q, u=U4):        # Proposition 4.4 of arXiv 2604.01026
    f = factors(order, terms, u)
    Z, tail = recurrence([f[0]], f[1:], q)
    for p, c in terms: Z[0][p] = Z[0].get(p, 0) - c
    return {**{n + 1: l1(Z[n]) / (n + 1) for n in range(q)}, q + 1: tail / (q + 1)}
def symmetric(terms, order, q, u=U4):        # palindromic products, q even
    Z, tail = recurrence([(p, -c / 2) for p, c in terms], half_product(terms, gammas(order, u)), q)
    return {**{n + 1: 2 * l1(Z[n]) / (n + 1) for n in range(0, q, 2)}, q + 1: 2 * tail / (q + 1)}

# ---- closed forms and the general theorem
def pair_sum(terms):
    return sum(abs(c * d) for i, (p, c) in enumerate(terms) for q, d in terms[:i] if anti(p, q))
def prop16(terms):
    e = 0
    for j, (p, c) in enumerate(terms):
        U, X = dict(terms[j + 1:]), {p: c}
        e += l1(ad(U, ad(U, X))) / 12 + l1(ad(X, ad(X, U))) / 24
    return e
def alpha(terms, p):                         # sum of norms of all (p+1)-fold nested commutators
    w = {q: abs(c) for q, c in terms}
    for _ in range(p):
        new = defaultdict(float)
        for s, c in terms:
            for q, a in w.items():
                if anti(s, q): new[s[0] ^ q[0], s[1] ^ q[1]] += 2 * abs(c) * a
        w = new
    return sum(w.values())
def coefficients_only(terms, p):
    lam = sum(abs(c) for _, c in terms)
    if p == 1: return lam ** 2
    return ((1 + sum(map(abs, gammas(p)))) * lam) ** (p + 1) / (2 ** p * factorial(p + 1))
def locality_only(terms, p):
    lam = sum(abs(c) for _, c in terms)
    g = max(sum(abs(d) for q, d in terms if anti(s, q)) for s, _ in terms)
    if p == 1: return lam * g / 2
    s = sum(map(abs, gammas(p))) / 2
    return 2 / (p + 1) * lam * (0.5 + s) * 2 ** p * (p + 1) ** (p - 1) / factorial(p) * (g * s) ** p
def candidates(order, terms):
    c = {'pair sum': {2: pair_sum(terms)}} if order == 1 else {
        f'{f.__name__} q={q}': f(terms, order, q) for f in (one_sided, symmetric) for q in (order, order + 2)}
    if order == 2: c['Prop. 16'] = {3: prop16(terms)}
    stages = {1: 1, 2: 2, 4: 10}[order]
    c['general theorem'] = {order + 1: 2 * stages ** (order + 1) / (order + 1) * alpha(terms, order)}
    c['coefficients only'] = {order + 1: coefficients_only(terms, order)}
    c['locality only'] = {order + 1: locality_only(terms, order)}
    return c
def bound(e, t, r): return r * sum(c * (t / r) ** n for n, c in e.items())

# ---- dense reference, no phase alignment
M = {(0, 0): np.eye(2), (1, 0): np.array([[0, 1], [1, 0]]), (1, 1): np.array([[0, -1j], [1j, 0]]), (0, 1): np.diag([1, -1])}
def dense(p, n):
    m = np.eye(1)
    for k in range(n): m = np.kron(m, M[p[0] >> k & 1, p[1] >> k & 1])
    return m
class Exact:
    def __init__(self, order, terms, n, u=U4):
        self.f, self.n = factors(order, terms, u), n
        self.m = {p: dense(p, n) for p, _ in terms}
        self.w, self.v = np.linalg.eigh(sum(c * self.m[p] for p, c in terms))
    def error(self, t, r):
        S = np.eye(2 ** self.n, dtype=complex)
        for p, c in self.f: S = np.cos(c * t / r) * S - 1j * np.sin(c * t / r) * (self.m[p] @ S)
        U = (self.v * np.exp(-1j * t * self.w)) @ self.v.conj().T
        return np.linalg.norm(np.linalg.matrix_power(S, r) - U, 2)
def steps_needed(f, eps):
    r = 1
    while f(r) > eps: r *= 2
    lo = r // 2
    while r - lo > 1:
        m = (lo + r) // 2
        lo, r = (m, r) if f(m) > eps else (lo, m)
    return r

# ---- instances
def P(n, at):
    x = z = 0
    for k, ch in at.items(): x |= (ch in 'XY') << k; z |= (ch in 'YZ') << k
    return x, z
def heisenberg(n, rng, order='bond'):
    field = [(P(n, {i: 'Z'}), float(h)) for i, h in enumerate(rng.uniform(-1, 1, n))]
    bond = lambda i, a: (P(n, {i: a, i + 1: a}), 1.0)
    if order == 'xyz': return [bond(i, a) for a in 'XYZ' for i in range(n - 1)] + field
    sites = range(n - 1) if order == 'bond' else [*range(0, n - 1, 2), *range(1, n - 1, 2)]
    return [bond(i, a) for i in sites for a in 'XYZ'] + field
def tfim(n): return [(P(n, {i: 'Z', i + 1: 'Z'}), 1.0) for i in range(n - 1)] + [(P(n, {i: 'X'}), 0.9) for i in range(n)]
def random_sum(n, m, rng):
    keys = rng.choice(np.arange(1, 4 ** n), size=m, replace=False)
    return [((int(k) & (2 ** n - 1), int(k) >> n), float(rng.uniform(-1, 1))) for k in keys]

if __name__ == '__main__':
    rng = np.random.default_rng(20261225)
    cases = [(f'bond {n}', heisenberg(n, rng), n) for n in (3, 4, 5, 6)]
    cases += [(f'xyz {n}', heisenberg(n, rng, 'xyz'), n) for n in (4, 6)]
    cases += [(f'even-odd {n}', heisenberg(n, rng, 'evenodd'), n) for n in (4, 6)]
    cases += [(f'tfim {n}', tfim(n), n) for n in (4, 6)]
    cases += [(f'random {n}/{m}', random_sum(n, m, rng), n) for n, m in ((3, 8), (3, 12), (4, 10), (4, 16), (5, 12))]
    checks = failures = 0
    ratio, over = defaultdict(list), defaultdict(list)
    for name, terms, n in cases:
        for order in (1, 2, 4):
            ex, cand = Exact(order, terms, n), candidates(order, terms)
            for t in (1.0, 4.0):
                for r in (1, 2, 4, 8, 16, 32, 64):
                    err = ex.error(t, r)
                    if err < 1e-10: continue             # rounding noise in the reference
                    for k, e in cand.items():
                        checks += 1; failures += bound(e, t, r) < err
                        if (t, r) == (1.0, 16): ratio[order, k].append(bound(e, t, r) / err)
            need = steps_needed(lambda r: ex.error(1.0, r), 1e-5)
            for k, e in cand.items(): over[order, k].append(steps_needed(lambda r: bound(e, 1.0, r), 1e-5) / need)
    print(f'{checks} checks, {failures} failures')
    for (order, k), v in ratio.items():
        o = over[order, k]
        print(f'order {order} {k:18s} error ratio min {min(v):.3g} median {np.median(v):.3g} max {max(v):.3g}',
              f'| step ratio median {np.median(o):.3g} max {max(o):.3g}')
    terms = heisenberg(4, rng); lam = sum(abs(c) for _, c in terms)
    for bits in (8, 12, 20):                              # rational outer coefficient
        u = round(U4 * 2 ** bits) / 2 ** bits; ex = Exact(4, terms, 4, u)
        for r in (4, 32):
            err, move = ex.error(1.0, r), 8 * abs(u - U4) * lam
            b = [bound(f(terms, 4, 6, u), 1.0, r) for f in (one_sided, symmetric)]
            b += [bound({5: f(terms, 4)}, 1.0, r) + move for f in (coefficients_only, locality_only)]
            assert min(b) >= err
            print(f'u to {bits} bits, r={r}: error {err:.3g}, one-sided {b[0]:.3g}, symmetric {b[1]:.3g}, closed forms {b[2]:.3g} {b[3]:.3g}')
    for n in (4, 6, 8):
        for f, q in ((one_sided, 4), (one_sided, 6), (symmetric, 4), (symmetric, 6)):
            updates = 0; f(heisenberg(n, rng), 4, q); print(f'Heisenberg n={n} terms={4*n-3} {f.__name__} q={q}: {updates} updates')
```

[childs]: https://arxiv.org/abs/1912.08854
[casas]: https://arxiv.org/abs/2604.01026
[schubert]: https://arxiv.org/abs/2306.10603
[lean]: https://arxiv.org/abs/2611.27359
[lean1]: https://arxiv.org/abs/2611.27359v1
[liu]: https://arxiv.org/abs/2610.03672
[estimate]: https://arxiv.org/abs/2606.30738
[childs2018]: https://arxiv.org/abs/1711.10980
[berry]: https://arxiv.org/abs/quant-ph/0508139
