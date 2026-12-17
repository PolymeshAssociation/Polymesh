# k-of-n Threshold Signatures for PQ and Hybrid Accounts — Design (DRAFT)

> **Superseded (2026-12-17).** k-of-n threshold keys were dropped after the 2026-12-15 review:
> the POC supports only a 2-of-2 hybrid (one classical + one post-quantum key, RFC 10073
> message construction), and shared control stays with `pallet-multisig`. See
> [pqc-poc-review-plan.md](pqc-poc-review-plan.md) (decision D1). Kept for the record.

Status: design only, not implemented. Part of the PQ user signing keys plan
([pqc-user-signing-keys.md](pqc-user-signing-keys.md), §4.3). The types live in the
`polymesh-signatures` crate (polymesh-api repo, branch `pqc-multisignature-poc`).

Sources: Polkadot details are quoted from
`adoption/technical/PQ_SIGNATURES_RESEARCH.md` §4 ("Polkadot detail relevant to Polymesh"), which
cites [RFC 165](https://github.com/polkadot-fellows/RFCs/pull/165). Sizes and timings are from that
document's §5.1 benchmark table (Apple M3 Max) and have not been re-measured on validator
hardware.

## 1. Goal

One account whose transactions need signatures from `k` of `n` fixed keys, each key possibly of a
different scheme, carried in **one** extrinsic signature. It covers:
- **EC + PQ hybrids**, starting with what Polkadot proposed: sr25519 (or ed25519) + FN-DSA-512 as one
  account (RFC 165).
- **PQ + PQ across foundations**: ML-DSA (lattice) + SLH-DSA (hash-only), CIRG's recommended hedge.
- **Plain k-of-n** institutional policies (e.g. 2-of-3 with a recovery key) without the multisig
  pallet's proposal/approval round trips.

Non-goals:
- Not a replacement for `pallet-multisig`. That pallet is for asynchronous approvals by different
  people, with changeable signers. A threshold account has a fixed key set and its signers sign
  together, off chain.
- Not wire-compatible with Polkadot. Polkadot's hybrid `AccountId` is
  `blake2b("hpq_account", fn_dsa_pk, sr25519_pk)`, reached through an alias named by the EC key so an
  existing account upgrades in place. Polymesh does not need the alias: assets belong to the DID,
  so a holder rotates the DID's primary key to the new account.

## 2. Leaf schemes in scope

| Leaf scheme | Why included | pk B | sig B | Verify (WASM / native µs) | Codec index |
|---|---|---|---|---|---|
| sr25519 | EC half of Polkadot's hybrid; existing Polymesh key type | 32 | 64 | 85.7 / 30.5 (runtime uses host fn) | 1 (existing) |
| ed25519 | Alternative EC half in RFC 165 | 32 | 64 | 83.2 / 26.8 (host fn) | 0 (existing) |
| ML-DSA-65 | Most-offered PQ set (10 of 21 networks); broad HSM/KMS support | 1,952 | 3,309 | 88.0 / 36.7 (libcrux) | 200 (POC) |
| ML-DSA-87 | NIST category 5 (CNSA 2.0 level) | 2,592 | 4,627 | 144.6 / — (libcrux) | 201 (POC) |
| FN-DSA-512 | PQ half of Polkadot's hybrid; smallest PQ signature | 897 | 666 | 20.8 / 16.2 | 202 (POC) |
| SLH-DSA-SHA2-128s | Hash-only hedge; most-offered SLH-DSA set (8 of 10) | 32 | 7,856 | 722.6 / 68.4 | 203 (reserved) |

**[decision, 2026-12-10]** FN-DSA-512 ships alongside the ML-DSA variants (indices reassigned:
ML-DSA-87 201, FN-DSA-512 202, SLH-DSA-SHA2-128s 203). SLH-DSA waits for the worker "crypto"
protocol (§6). Further leaves (SLH-DSA-SHA2-192s, ECDSA P-384, ...) are added the same way: a
codec index in both the top-level and leaf enums.

**FN-DSA caveat.** FIPS 206 is unpublished and no HSM or KMS supports FN-DSA (research doc §1.2,
§5.4). Its key and signature encodings could change before FIPS 206 is final, so the `FnDsa512`
variant is **provisional**: if the final encoding differs, it gets a new codec index and 202 keeps
its meaning. Whether to enable it on mainnet before FIPS 206 is published is open (§10). The POC
enables it. RFC 165 itself waits on NIST key-format standardization.

## 3. Types

```rust
// polymesh-signatures (sketch; names provisional)

/// Leaf schemes: same codec indices as the top-level enums, but no `Threshold`,
/// so threshold keys cannot nest and the types are not recursive.
pub enum LeafPublicKey {
    #[codec(index = 0)]   Ed25519(ed25519::Public),
    #[codec(index = 1)]   Sr25519(sr25519::Public),
    #[codec(index = 2)]   Ecdsa(ecdsa::Public),
    #[codec(index = 200)] MlDsa65(Box<ml_dsa65::Public>),
    #[codec(index = 201)] MlDsa87(Box<ml_dsa87::Public>),
    #[codec(index = 202)] FnDsa512(Box<fn_dsa512::Public>),
    // later: #[codec(index = 203)] SlhDsaSha2_128s(slh_dsa_sha2_128s::Public),
}

/// Leaf signatures carry no key: keys come from the `ThresholdKey`.
pub enum LeafSignature {
    #[codec(index = 0)]   Ed25519(ed25519::Signature),
    #[codec(index = 1)]   Sr25519(sr25519::Signature),
    #[codec(index = 2)]   Ecdsa(ecdsa::Signature),
    #[codec(index = 200)] MlDsa65(Box<ml_dsa65::Signature>),
    #[codec(index = 201)] MlDsa87(Box<ml_dsa87::Signature>),
    #[codec(index = 202)] FnDsa512(Box<fn_dsa512::Signature>),
    // later: #[codec(index = 203)] SlhDsaSha2_128s(Box<slh_dsa_sha2_128s::Signature>),
}

pub struct ThresholdKey {
    pub threshold: u8,
    pub members: BoundedVec<LeafPublicKey, ConstU32<MAX_MEMBERS>>,
}

pub struct ThresholdSignature {
    /// Inline key set, or `None` to read it from the registry (same rule as other PQ variants).
    pub key: Option<ThresholdKey>,
    /// Exactly `threshold` entries, member indices strictly increasing.
    pub signatures: BoundedVec<(u8, LeafSignature), ConstU32<MAX_MEMBERS>>,
}

pub enum MultiSignature {
    /* 0..=3 classical, 200.. single PQ schemes (each with an optional inline key) */
    #[codec(index = 250)] Threshold(Box<ThresholdSignature>),
}

pub enum MultiPublicKey {
    /* ... */
    #[codec(index = 250)] Threshold(Box<ThresholdKey>),
}
```

- `PqScheme` gains `Threshold = 250` so the account-ID scheme tag and codec index agree.
- `MAX_MEMBERS`: proposed 4. It bounds `MaxEncodedLen` (4 × SLH-DSA-SHA2-128s signatures is about
  31 KB) and verification weight.
- The single-scheme variants are unchanged. A threshold account is only needed when more than one
  key must sign.

## 4. Account ID

```
account_id = blake2_256("polymesh:pq-account" ‖ 250 ‖ SCALE(ThresholdKey))
```

This is the existing `pq_account_id(scheme, bytes)` with scheme tag 250. It commits to the
threshold, the member order and every member's scheme and key bytes, so:
- Any change to the key set or threshold is a different account. The key set is immutable;
  replacing it means rotating the DID's key to a new account.
- The same keys in a different order are a different account. Clients must keep the order the
  account was created with.
- The domain tag and scheme tag keep it distinct from any single-key or classical account ID.

## 5. What each leaf signs

Each leaf signs a domain-separated message, not the raw signing payload:

```
leaf_message = "polymesh:threshold-sig" ‖ account_id ‖ payload
```

where `payload` is what the single-key variants sign (the SCALE signing payload, blake2-hashed by
Substrate when over 256 bytes).

Why **[inference, to confirm]**:
- Substrate's signed payload is `(call, extra, additional_signed)` and does not include the signer.
  If leaves signed the raw payload, the sr25519 half of a threshold transaction would also be a valid
  signature for the sr25519 key's own account whenever that account's nonce matched.
- Binding `account_id` (which commits to the full key set and threshold) stops a leaf signature
  being moved into another threshold account that shares the key. This is the stripping/splicing
  risk the IETF composite-signature work addresses with a label.

The prefix is under 60 bytes, so HSM and KMS signers that accept arbitrary messages can sign it.

## 6. Verification

`ThresholdSignature::verify_with(msg, signer, lookup, verifier)`:
1. Get the `ThresholdKey`: inline, else `lookup(signer)` must return `MultiPublicKey::Threshold`.
2. Check the key set is well formed:
   - `2 ≤ n ≤ MAX_MEMBERS` and `1 ≤ threshold ≤ n`;
   - no duplicate member keys, so one key cannot count twice;
   - no degenerate PQ member keys (e.g. ML-DSA-65 with all-zero `t1`, as today).
3. Check `pq_account_id(Threshold, SCALE(key)) == signer`.
4. Check `signatures.len() == threshold`, indices strictly increasing and `< n`, and each
   signature's scheme matches its member's scheme.
5. Build `leaf_message` once; every leaf must verify against its member key. Fail fast on the first
   failure.

Notes:
- **Exactly `threshold` signatures**, in index order, gives one encoding per signer subset. Extra
  signatures would add bytes and weight with no benefit. A different subset still yields a different
  valid extrinsic for the same nonce; only one can be included.
- **Weight**: `extra_verify_weight` of a threshold signature is a fixed overhead plus the sum of
  its leaves' verify costs, minus sr25519's (which `ExtrinsicBaseWeight` covers). It is added by the runtime's
  extrinsic wrapper like the single-scheme variants
  ([pqc-crypto-host-interface.md](pqc-crypto-host-interface.md) §6).
- **Verifier backends** come through the existing `PqVerifier` trait, extended per scheme:
  - sr25519/ed25519/ecdsa: existing host functions.
  - ML-DSA-65 and FN-DSA-512: WASM is fast enough (88.0 and 20.8 µs).
  - SLH-DSA-SHA2-128s: 722.6 µs in WASM. It needs the worker crypto protocol now, and native host
    functions in a later node release, which bring it to about 68.4 µs.
  - Host functions follow [pqc-crypto-host-interface.md](pqc-crypto-host-interface.md): one fixed
    ABI, per-algorithm native support, WASM fallback when a node lacks an algorithm.

## 7. Example key sets

Sizes count only key and signature bytes; SCALE tags and lengths add a few bytes per member.
Times are the sum of leaves, using host functions for EC leaves and WASM for PQ leaves.

| Account | Threshold | Keys B | Sigs B | Verify µs (WASM PQ) | Notes |
|---|---|---|---|---|---|
| sr25519 + FN-DSA-512 | 2-of-2 | 929 | 730 | ~51 | Polkadot's RFC 165 hybrid; FN-DSA provisional (§2) |
| sr25519 + ML-DSA-65 | 2-of-2 | 1,984 | 3,373 | ~119 | Same hybrid with HSM-available PQ half |
| ML-DSA-65 + SLH-DSA-SHA2-128s | 2-of-2 | 1,984 | 11,165 | ~811 (~156 with SLH host fn) | Cross-foundation hedge |
| FN-DSA-512 + SLH-DSA-SHA2-128s | 2-of-2 | 929 | 8,522 | ~743 | Smallest cross-foundation pair |
| 3 × ML-DSA-65 | 2-of-3 | 5,856 | 6,618 | ~176 | Institutional policy with recovery key |

With the key set in the registry, transactions carry only the signatures column plus indices.

## 8. Signing flow (clients)

1. Client builds the signing payload as today.
2. Computes `account_id` from the agreed `ThresholdKey` and `leaf_message`.
3. Each key holder signs `leaf_message` with their device, HSM or KMS. Signers can be in different
   places; nothing goes on chain until all `threshold` signatures are collected.
4. Client assembles `ThresholdSignature { key: Some(..) | None, signatures }`.

polymesh-api-client gets a `ThresholdSigner` that holds the `ThresholdKey` and `threshold` local
`Signer`s for the in-process case, plus helpers to export `leaf_message` and import leaf signatures
for the distributed case.

## 9. Fit with Polymesh accounts

- A threshold account is an ordinary `AccountId`. It can be a DID's primary or secondary key, pays
  fees and holds a nonce like any other account.
- Key-set changes are identity key rotations, which the identity pallet already authorizes. There
  is no `*_via_admin` path that changes signers without them, unlike `pallet-multisig` (research
  doc §5.5).
- Off-chain signatures (relayer, settlement, STO) take `MultiSignature`, so they would accept
  threshold signatures when that work happens (deferred, plan §4.4).
- Registry: the `AccountId → MultiPublicKey` map stores `MultiPublicKey::Threshold`. It is written on
  first use like other PQ keys, with the inline key's hash checked against the account (§6 step 3),
  which is the proof of possession.

## 10. Open questions

- `MAX_MEMBERS` (proposed 4) and whether k < n ships in the first release or only 2-of-2.
- Codec indices 201-203 and 250 are used by the POC; confirm the reserved ranges before release.
- FN-DSA-512 encoding and crate choice once FIPS 206 is published; whether to ship it disabled.
- SLH-DSA verifier crate and the worker protocol message format for SLH-DSA (and later P-384).
- Whether regulators that require hybrids (ANSSI, BSI) accept a threshold account of independent
  signatures as a hybrid. Not established.
- Weight model per leaf, and how fee estimation in clients sizes threshold signatures.

## 11. Tests

Implemented in the POC (polymesh-api `crates/polymesh-signatures/src/threshold.rs`, Polymesh
`pallets/runtime/tests/src/pq_signing_test.rs`): all items below except the registry case (there
is no registry yet) and a `leaf_message` vector (the account-id vector is pinned).


- 2-of-2 sr25519 + FN-DSA-512 and sr25519 + ML-DSA-65: valid, and with one leaf missing.
- Duplicate member keys; duplicate or unsorted indices; index out of range; scheme mismatch.
- A leaf signature replayed as a single-key signature for the member's own account (must fail).
- A leaf signature moved into another threshold account sharing the key (must fail).
- Member order changed (different account); threshold changed (different account).
- Key omitted with and without a registry entry.
- Known-answer vectors for `account_id` and `leaf_message`.
