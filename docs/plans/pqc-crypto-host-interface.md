# Extensible Crypto Host Interface with WASM Fallback — Design (DRAFT)

Status: design only, not implemented. Part of the PQ user signing keys plan
([pqc-user-signing-keys.md](pqc-user-signing-keys.md), §4.2) and used by
[pqc-k-of-n-signatures.md](pqc-k-of-n-signatures.md) §6.

## 1. Goal

- **One fixed set of host (ABI) functions** that every later node release keeps. Accelerating a new
  algorithm means adding native code behind those functions in a node release, with no new host
  function and no new runtime import.
- **Fallback to WASM**: if the node running the runtime does not have an algorithm natively, the
  runtime verifies it with its own WASM code and gets the same answer.
- Cover the signature schemes in the PQ plan (ML-DSA-44/65/87, FN-DSA-512, SLH-DSA-SHA2-128s/192s,
  ECDSA P-256/P-384) and leave room for other crypto, such as EVM precompiles.

## 2. Constraint: the ABI itself needs one node upgrade **[code]**

`sc_executor::WasmExecutor` refuses to instantiate a runtime that imports a host function the node
does not provide: `allow_missing_host_functions` defaults to `false`
(`polkadot-sdk/substrate/client/executor/src/executor.rs`), and Polymesh's `RuntimeExecutor`
(`src/service.rs`) does not change it. So:
- The interface below must ship in a node release, and enough nodes (validators, and any full or
  RPC node that must execute blocks) must run it, **before** a runtime imports it. Old nodes
  cannot execute that runtime. This is the same one-time cost as any new host function.
- After that, the fallback in this design is per **algorithm**, not per function: the function
  always exists and answers "unsupported" for algorithms the node lacks.

**[decision, 2026-12-10]** Polymesh makes breaking changes only in major releases, so the runtime
first imports `PolymeshCrypto` in **v9.0**, which requires nodes that have it. Until then
signature verification uses **worker modules** through the existing `native_polymesh_worker` host
interface (already on all current nodes), with its built-in fallback to runtime execution
(`worker/common/src/module.rs`). The host functions still ship in node releases **as early as
possible** (the next v8.x node release), so that by v9.0 most nodes already have them. See §7–§8.

## 3. Interface

```rust
// New crate, e.g. `polymesh-crypto-host` (name provisional), linked into the node's HostFunctions.
#[runtime_interface]
pub trait PolymeshCrypto {
    /// ABI version of this interface (not of any algorithm). Starts at 1.
    fn abi_version() -> u32;

    /// Is `alg` implemented natively by this node? For logging and metrics only: the answer
    /// differs between nodes, so it must never affect state, weight or control flow beyond
    /// choosing the native or WASM path.
    fn is_supported(alg: u32) -> bool;

    /// Verify one signature made with FIPS 204/206 context `ctx` (at most 255 bytes).
    /// Returns a `VerifyStatus` as u32:
    ///   0 = Invalid, 1 = Valid, 2 = Unsupported (node lacks `alg`).
    /// No allocation on the return path.
    fn verify(
        alg: u32,
        public: PassFatPointerAndRead<&[u8]>,
        msg: PassFatPointerAndRead<&[u8]>,
        ctx: PassFatPointerAndRead<&[u8]>,
        sig: PassFatPointerAndRead<&[u8]>,
    ) -> u32;

    /// Verify many signatures of one algorithm, e.g. a block's worth.
    /// `items` is SCALE `Vec<BatchItem { public, message, ctx, signature }>`. Returns
    /// `None` if `alg` is unsupported, else one bit per item (1 = valid).
    fn verify_batch(
        alg: u32,
        items: PassFatPointerAndRead<&[u8]>,
    ) -> AllocateAndReturnByCodec<Option<Vec<u8>>>;

    /// Generic operation for non-signature crypto (hashes, EC arithmetic, EVM precompiles).
    /// `None` = unsupported. Output format is defined per `op`.
    fn call(
        op: u32,
        input: PassFatPointerAndRead<&[u8]>,
    ) -> AllocateAndReturnByCodec<Option<Vec<u8>>>;
}
```

Rules:
- **Algorithm IDs are versioned and frozen.** Each `alg` value is `(algorithm << 8) | version`
  and names one exact algorithm, parameter set, encoding and verification rule, forever:
  ML-DSA-65 v1 `0x0101`, ML-DSA-87 v1 `0x0201`, FN-DSA-512 v1 `0x0301` (`HostAlg` in
  `polymesh-crypto-host`). A breaking change to verification (e.g. FN-DSA's final FIPS 206
  encoding differing from the draft) is a version bump, a new ID; the old one keeps its meaning.
- **Host IDs are not the `MultiSignature` codec indices** (review decision D15/D18). The codec
  index (`SchemeId`: 200 ML-DSA-65, ...) names a signature variant on the wire; the runtime maps
  it to the current host ID (`HostAlg::for_scheme`). So a verification change needs no codec
  change, and the codec can't accidentally select a host algorithm.
- **Op IDs** for `call` live in a separate range (proposed `0x1_0000` and up), each defined by a
  spec line in the crate (input layout, output layout, failure behaviour).
- **Mode is part of the ID; the context is an argument.** ML-DSA and FN-DSA IDs are FIPS "pure"
  mode. The FIPS context string is passed in (`ctx`); the POC's signatures all use an empty
  context (domain separation is in the signed message, which every HSM and KMS can sign). A
  pre-hash variant is a new ID.
- **Status values other than 0 and 1 mean "use WASM".** A newer node that adds statuses can never
  make an older runtime accept or reject something it should not.
- **Native code must never panic or trap.** Malformed lengths and encodings return `Invalid` (as
  the WASM code would). The host wrapper also catches unwinding, like `native-crypto` does today.
- **Input limits:** the host checks key and signature lengths against the algorithm's fixed
  sizes and the context length (at most 255) before doing any work. **No message-length cap on
  the host:** the runtime decides what it passes (transaction payloads over 256 bytes are
  hashed before signing). Review decision D14.

## 4. Runtime side: dispatch with fallback

`polymesh-signatures` already routes PQ verification through the `PqVerifier` trait. The runtime
supplies a verifier that tries the host first:

```rust
pub struct HostOrWasmVerifier;

impl PqVerifier for HostOrWasmVerifier {
    fn verify(&self, scheme: SchemeId, public: &[u8], msg: &[u8], ctx: &[u8], sig: &[u8]) -> bool {
        let Some(alg) = HostAlg::for_scheme(scheme) else { return false };
        match polymesh_crypto::verify(alg.id(), public, msg, ctx, sig) {
            0 => false,
            1 => true,
            _ => wasm::verify(scheme, public, msg, ctx, sig), // same code as off-chain clients
        }
    }
}
```

- The runtime keeps a WASM implementation of **every** algorithm it accepts. The host is only an
  accelerator; the runtime remains the definition of validity.
- Off-chain clients (`std`) call the pure-Rust code directly; the host interface is behind a
  runtime-only cargo feature of `polymesh-signatures` (e.g. `host-crypto`).
- `verify_batch` is used where several signatures of one scheme are checked together (k-of-n
  leaves of the same scheme, and later block-level batching). Fallback is per batch.

## 5. Consensus safety

The host result is consensus-critical: a node whose native code disagrees with WASM would fork.
- **Equivalence is a release gate.** For every algorithm, native and WASM must agree on: official
  known-answer vectors (NIST ACVP), Wycheproof-style edge cases where they exist, malformed and
  wrong-length inputs, and differential fuzzing between the two code paths.
- Prefer the **same Rust crate** compiled native and to WASM (e.g. `libcrux-ml-dsa`), so the
  paths differ only in compiler target. A different native library (e.g. `aws-lc-rs` for P-384)
  needs a longer fuzzing campaign.
- **No nondeterminism**: no randomness, threads or time in verification; any SIMD dispatch must
  give identical results.
- An implementation found to disagree is fixed by a node release that returns `Unsupported` for
  that algorithm (forcing WASM), not by changing the algorithm's meaning.

## 6. Weights and fees

Weight must be the same on every node, so it cannot depend on whether a node has native support.
- Each algorithm's verify weight is benchmarked on the **WASM fallback path** (host returning
  `Unsupported`) and charged at that cost while nodes without native support may still be
  producing or importing blocks. This keeps slow nodes within block time.
- Once the network's minimum supported node release has the algorithm natively, a runtime upgrade
  may lower its weight to the native benchmark. That is a governance decision with a documented
  minimum node version; nothing in the runtime can check it.
- **Where the weight is charged [decision, 2026-12-10].** A transaction signature is verified in
  the pool (`validate_transaction`) *and* again in block production and on every importing node
  (`Executive::apply_extrinsic` → `Checkable::check`), so it does use block time. The flat
  `ExtrinsicBaseWeight` (650 µs, `pallets/runtime/common/src/lib.rs`) covers an sr25519 check.
  A transaction extension cannot see the signature, so the extra cost of other schemes is added by
  the runtime's extrinsic wrapper instead
  (`polymesh_runtime_common::extrinsic::UncheckedExtrinsic`, implemented in the POC):
  - `check` reads the signature's scheme before verifying it and returns a
    `WeightedCheckedExtrinsic` whose `GetDispatchInfo` adds `extra_verify_weight` (scheme cost
    minus sr25519) to `extension_weight`. The executive takes the weight from the checked
    extrinsic in both the pool and block execution.
  - The unchecked wrapper's `GetDispatchInfo` adds the same weight, so `payment_queryInfo`
    reports it.
  - `CheckWeight` counts it in the block weight, `transaction-payment` charges it as weight fee,
    and it is not refunded (`PostDispatchInfo::set_extension_weight` adds the full
    `extension_weight` to the actual weight).
  - Encoding, metadata and signed payload are unchanged; classical signatures get zero extra.
  - The extra per scheme comes from benchmarking the verify function alone (per scheme, on this
    section's fallback path), not a weight function per call. The POC's `verify_weight(scheme)`
    holds placeholders taken from the research doc's M3 Max figures, rounded up (sr25519 35 µs,
    ML-DSA-65 90, ML-DSA-87 150, FN-DSA-512 25; a hybrid signature: both halves).
    The benchmarks that will replace them are `pallet_signatures` in the develop runtime
    (`pallets/runtime/common/src/signature_benchmarking.rs`).
- **On-chain (non-transaction) signatures** (add key with authorization, relayer, settlement and
  STO receipts) are verified during dispatch, so those calls' weight functions must be benchmarked
  per scheme. Today they assume sr25519.

## 7. Rollout

**Phase 1: v8.x (now until v9.0) — worker modules, host functions shipped but unused.**
1. **Next v8.x node release (R1)**, as early as possible:
   - adds `PolymeshCrypto` v1 to `HostFunctions` (all three chain variants) with native
     ML-DSA-65/87 and SLH-DSA-SHA2-128s/192s, plus ECDSA P-256/P-384 if their crates are ready.
     The v8.x runtimes never import it, so older nodes keep working;
   - registers the same native code as the **Native backend of the worker "crypto" protocol**
     (§8), so R1 nodes get native speed in v8.x through the worker.
2. **v8.x runtime upgrade** adds the worker "crypto" protocol: the runtime's `PqVerifier` sends
   requests to `native_polymesh_worker::execute_request`, using the Native backend where the node
   has it, else the PolkaVM/Wasm module from `WorkerModules` storage, else the runtime's own WASM.
   Weights stay at the runtime-WASM cost (§6).
3. Later v8.x node releases add native code for more algorithms to both the host interface and the
   worker Native backend, with no ABI change. v8.x runtime upgrades can add algorithms (WASM code
   + module + ID) at any time.

**Phase 2: v9.0 (major, breaking) — host functions.**
4. **v9.0 node release** is required to run the v9.0 runtime. Every v9.0 node has `PolymeshCrypto`,
   because it has shipped since R1. Node operators who skipped v8.x node upgrades must upgrade now,
   as with any major release.
5. **v9.0 runtime** imports `PolymeshCrypto` and switches `PqVerifier` to `HostOrWasmVerifier`
   (§4). The worker "crypto" protocol is no longer on the signature path. Weights stay at WASM cost
   until the minimum-node-version decision in §6 allows lowering them.

**After v9.0.** New algorithms: native code in node releases, WASM code and ID in runtime
upgrades, independently (§1). No new host function until a v10.0-style major release needs one.

New ABI versions (`polymesh_crypto_version_2`) are only for changing a function's signature,
which this design aims to avoid; `#[runtime_interface]` versioning supports it if needed.

## 8. Relation to the worker

- **The worker protocol is Polymesh-only** (review decision D17): upstream support uses new
  host functions instead (per-algorithm, `#[version(n)]`, with a "runtime verify only" build
  feature while nodes upgrade).
- **v8.x: the worker carries signature verification.** A new worker protocol, "crypto", whose
  request mirrors `PolymeshCrypto` exactly: `Verify { alg, public, msg, ctx, sig }`,
  `VerifyBatch { alg, items }` and `Call { op, input }`, with the same algorithm IDs and the same
  status values (Unsupported → fall back).
  - Backends: Native (compiled into the node, so only on upgraded nodes), PolkaVM, Wasmtime,
    Wasmer (module code from `WorkerModules` storage, updatable by governance without a node
    release), then runtime execution.
  - The Native backend and the `PolymeshCrypto` host functions call **one shared native
    implementation crate**, so an algorithm's native code is written, tested and audited once.
  - The module code and the runtime fallback use the same pure-Rust crates as off-chain clients.
- **v9.0 onwards:** signature verification goes through `PolymeshCrypto` directly. That avoids
  the worker's request encoding, sessions and module loading on a once-per-transaction path. The
  worker remains for heavier or batched jobs (e.g. DART proofs), and the "crypto" protocol can stay
  for `call` ops that benefit from batching.
- Because the request formats and IDs match, the v9.0 switch is a change of `PqVerifier`
  implementation only; signature types, account IDs and clients do not change.

Fallback order per algorithm:

| Release | Order |
|---|---|
| v8.x | worker Native (R1+ nodes) → worker module (PolkaVM/Wasmtime/Wasmer) → runtime WASM |
| v9.0+ | `PolymeshCrypto` native → runtime WASM |

Unmeasured: the worker's per-request overhead for a ~100 µs verification, and whether a PolkaVM
module beats the runtime's own WASM for these algorithms. Both need benchmarking before v8.x
weights are set.

## 8a. POC status (2026-12-17)

Changes after the 2026-12-15 review (`pqc-poc-review-plan.md`): versioned host IDs separate from
the codec index, a `ctx` argument (in `verify` and in each `BatchItem`), no native
message-length cap, and in the "crypto" protocol a request limit (`MAX_REQUEST_SIZE`, just under
the 4 MiB scratch area; larger requests are refused, not trapped) with a 32 MiB heap.  The
committed PolkaVM/WASM module blobs must be rebuilt for these changes.

- `crypto-host/` (`polymesh-crypto-host`): algorithm ids, `VerifyStatus`, the shared
  implementation (`verify`, `verify_batch`, `call`; no `call` ops yet) and the `PolymeshCrypto`
  runtime interface (behind the `host-interface` feature, which the worker modules leave off). The node registers its host functions (`src/service.rs`, `host_workers` and
  `host_curves` builds); no runtime imports them. Native code is the same pure-Rust crates as the
  WASM path (`libcrux-ml-dsa` portable, `fn-dsa`); SIMD builds are not enabled yet.
- `worker/protocol/crypto` (`polymesh-worker-protocol-crypto`, protocol id `0x43`): requests and
  responses mirroring the interface, executed by the shared implementation. The native backend
  runs it (`worker/native`, child-process `.so` or in-process), and the node embeds the PolkaVM and
  WASM modules (`worker/modules/crypto/v1/`, built with `./worker/rebuild.sh crypto` and checked by
  CI like the DART modules). `polymesh worker-self-test` also tests the native module. Not yet
  done: the runtime `PqVerifier` that sends requests to it (and registering the module config on
  chain through `pallet-worker-modules`).

## 9. Open questions

- Crate name and repository: `native-crypto` in Polymesh (node side) plus the dispatch in
  `polymesh-signatures` (polymesh-api), or one crate in polymesh-api used by both.
- Which v8.x node release is R1, and its date.
- Whether `verify_batch` is needed in v1, or added only when block-level batching is designed.
- The first set of `call` ops (EVM precompiles such as P-256 verify, BLS12-381) and their specs.
- The minimum-node-version policy that allows lowering weights (§6).
- Native library choice per algorithm: same crate as WASM vs a faster native library (`aws-lc-rs`
  for P-384 measured at 126 µs vs 512 µs for `p384` 0.14 native, per the research doc §5.6; not
  re-measured).
