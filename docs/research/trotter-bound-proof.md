# Proof of the Trotter error bound

This is the bound used by [ADR 0035](../adr/0035-a-trotter-formula-is-a-routine-with-a-checked-error-bound.md). It is Proposition 4.4 of [Casas and Murua](https://arxiv.org/abs/2604.01026), written out here so that nothing rests on the paper.

## Statement

Let `C_1, …, C_m` be skew-adjoint matrices, `A = C_1 + … + C_m`, and `S(h) = e^{hC_m} … e^{hC_1}`. Write `ad_X Y = XY − YX`, and let `‖·‖` be the operator norm. Define

```text
Z_{1,0} = C_1        Z_{1,n} = 0 for n ≥ 1
Z_{k,n} = Σ_{j=0}^{n} ad_{C_k}^j Z_{k-1,n-j} / j!    plus C_k when n = 0
```

so that `Z_{k,0} = C_1 + … + C_k`. Then for every `h ≥ 0` and `q ≥ 1`

```text
‖S(h) − e^{hA}‖ ≤ Σ_{n=1}^{q-1} h^{n+1}/(n+1) ‖Z_{m,n}‖ + h^{q+1}/(q+1) ρ

ρ = Σ_{k=2}^{m} ∫_0^1 ‖ Σ_{p=1}^{q} σ^{p-1}/(p-1)! ad_{C_k}^p Z_{k-1,q-p} ‖ dσ
```

Nothing is assumed about the order of the formula.

## Proof

**1. A recursion.** Let `S_k(t) = e^{tC_k} … e^{tC_1}` and define `M_k` by `S_k' = M_k S_k`. Then `M_1 = C_1`. Since `S_k = e^{tC_k} S_{k-1}`,

```text
S_k' = C_k S_k + e^{tC_k} M_{k-1} S_{k-1} = (C_k + e^{tC_k} M_{k-1} e^{-tC_k}) S_k
```

so `M_k(t) = C_k + e^{t ad_{C_k}} M_{k-1}(t)`.

**2. Taylor's formula.** For any `p ≥ 1`

```text
e^{t ad_X} Y = Σ_{j<p} t^j/j! ad_X^j Y + t^p ∫_0^1 σ^{p-1}/(p-1)! e^{t(1-σ) ad_X} ad_X^p Y dσ
```

Suppose `M_{k-1}(t) = Σ_{n<q} t^n Z_{k-1,n} + t^q R_{k-1}(t)`. Apply the formula to each `Z_{k-1,n}` with `X = C_k` and `p = q − n`. The powers below `t^q` collect into the definition of `Z_{k,n}`, which leaves

```text
R_k(t) = e^{t ad_{C_k}} R_{k-1}(t) + ∫_0^1 e^{t(1-σ) ad_{C_k}} ( Σ_{p=1}^{q} σ^{p-1}/(p-1)! ad_{C_k}^p Z_{k-1,q-p} ) dσ
```

with `R_1 = 0`.

**3. Norms.** `e^{s ad_X} Y = e^{sX} Y e^{-sX}`, and `e^{sX}` is unitary because `X` is skew-adjoint. So `e^{s ad_X}` preserves the norm. Adding up over `k` gives `‖R_m(t)‖ ≤ ρ` for every `t`.

**4. The error.** The derivative of `e^{(h-t)A} S(t)` is `e^{(h-t)A} (M_m(t) − A) S(t)`. Integrating from 0 to `h` gives

```text
S(h) − e^{hA} = ∫_0^h e^{(h-t)A} (M_m(t) − A) S(t) dt
```

The outer factors are unitary, and `Z_{m,0} = A`, so

```text
‖S(h) − e^{hA}‖ ≤ ∫_0^h ( Σ_{n=1}^{q-1} t^n ‖Z_{m,n}‖ + t^q ρ ) dt
```

which is the bound. ∎

## Using it

- **Rotations.** The factor `e^{hC_k}` is the Pauli rotation with angle `θ = 2hw_k`, where `C_k = −i w_k P_k`. The `w_k` are those of the circuit actually built.
- **Mismatch.** If the factors do not add up to `−iH` exactly, add `h ‖A + iH‖`. The argument is step 4 again.
- **Repeating.** For `r` equal steps multiply by `r`, because both operators are unitary.
- **Norms.** Every `Z` is a real combination of Pauli strings times `−i`. Its norm is at most the sum of the absolute weights, after equal strings are merged.
- **The integral.** For each string the integrand is a polynomial `p` in `σ`. With Bernstein coefficients `b_0, …, b_d`, `∫_0^1 |p| ≤ Σ|b_i| / (d+1)`, because the Bernstein polynomials are non-negative and each integrates to `1/(d+1)`. This keeps the bound in exact fractions.
- **Rounded angles.** `‖e^{−iθP/2} − e^{−iθ'P/2}‖ ≤ |θ − θ'|/2`, so rounding adds at most half the sum of the changes.
- **Global phase** is included throughout, since no step discards it.

## Checks

Two separate implementations compared the bound with dense exponentials, without aligning phase. The bound held in all 3,990 cases of one and all 168 of the other, which used 14 Hamiltonians that the first had not seen.
