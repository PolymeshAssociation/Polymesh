# Post-Quantum User Signing Keys — Research & Migration Plan (DRAFT)

Status: **draft for internal discussion**, 2026-12-08; updated 2026-12-09 after the proof of
concept (§11). Not reviewed. Not for publication.
Scope: keys that sign **Substrate extrinsics** and **EVM (pallet-revive) transactions**, plus user
off-chain signatures verified by the runtime. Consensus (BABE/GRANDPA/ImOnline/AuthorityDiscovery,
libp2p) and DART/Confidential Assets are out of scope except where they share types.

Labels used: **[code]** read from the repo at the stated commit; **[src]** external source (URL);
**[inference]** my reasoning, not a fact; **[decision]** needs an owner to decide.

Repos surveyed: `Polymesh` develop @5823de6d, `polkadot-sdk` polymesh-v8-stable2603-7 @e313b08b556 (the SHA develop's `Cargo.lock` pins),
`polymesh-api` main @44b98ad.

---

## 0. Summary

- **What we've published** **[src]**: <https://developers.polymesh.network/post-quantum/> ("Last
  updated 26 November 2026", "indicative and subject to change") commits to:
  - opt-in PQ keys on **Testnet by mid 2027** and on **Mainnet by end 2027**;
  - retiring classical keys **before 2035**;
  - "existing keys and signatures will keep working throughout the transition."
- **Why it's more urgent for us than for Bitcoin or Ethereum** **[code]/[inference]**: for
  sr25519 and ed25519 accounts, `AccountId32` *is* the public key. So every Polymesh account's
  public key is on-chain from the moment it first receives funds, whether or not it has ever
  transacted. There is no "unspent hashed address" protection.
- **Nothing PQ exists today** **[code]**: there is no PQ code in Polymesh, the polkadot-sdk fork, or
  polymesh-api, and no PQ host function or `MultiSignature` variant upstream.
- **What is ready to use** **[src]/[code]**:
  - ML-DSA (FIPS 204) and SLH-DSA (FIPS 205) are final standards.
  - The pure-Rust `ml-dsa` 0.1.2 crate builds `no_std` for `wasm32v1-none` with our pinned
    toolchain. I verified this locally: an ML-DSA-65 verifier is about 35 KB of wasm.
  - The fork already ships `pallet-verify-signature` and v5 `General` extrinsics. Together they let
    us add a new signature type **without** replacing `MultiSignature`.
- **Recommended first step** (§5): opt-in ML-DSA-65 accounts for **transaction signing**.
  - The AccountId is a hash of the PQ public key (32 bytes, so it fits `AccountId32`).
  - **[decision, 2026-12-09]** Verification goes through a new `MultiSignature::MlDsa65` variant at
    codec index 200 in our polkadot-sdk fork (Option B in §4.2), checked in the runtime wasm.
    Existing classical encodings are unchanged.
  - The DID stays the same through existing identity key rotation.
  - **[decision, 2026-12-09]** On-chain signatures (off-chain authorizations, receipts, ...) are
    not in the first step. When added, they must be non-breaking: new extrinsics and types next to
    the old ones. The v9.0 major release can then replace the old ones (§4.4).
  - Ship SDK/CLI and KMS/HSM signing first; browser wallets will lag.
  - **[decision, 2026-12-09]** Migration is the user's choice. No fee discount for PQ bytes, no
    PQ-only identity policy, and no classical sunset switch for now. Classical keys will most likely
    stay supported for a long time.
  - A working proof of concept exists on local branches (§11).
- **Acceleration** (§8): the runtime work is weeks of engineering, not quarters. The long poles are:
  - an independent audit of the verifier crate;
  - client and wallet support;
  - fee and size tuning.

  A testnet ahead of mid 2027 looks feasible **[inference]**. Any new public date goes through
  the Disclosure Policy owners.
- **Hard limit to state plainly**: until consensus is PQ, someone with a working quantum computer
  could still attack block production and finality. PQ user keys stop **individual account
  takeover**, which is the most likely and most valuable target. They do not make the chain PQ.

---

## 1. Current state — inventory **[code]**

### 1.1 Transaction signing

| Item | Value | Ref |
|---|---|---|
| `Signature` | `sp_runtime::MultiSignature` | `primitives/src/lib.rs:47` |
| Variants | `Ed25519`, `Sr25519`, `Ecdsa`, `Eth` | `polkadot-sdk/substrate/primitives/runtime/src/lib.rs:283-292` |
| `AccountId` | `AccountId32`. ed/sr25519 use the raw pubkey; Ecdsa uses blake2_256(compressed pk); Eth uses H160 plus 0xEE padding | `primitives/src/account.rs:7`; sp-runtime `lib.rs:396-410` |
| `UncheckedExtrinsic` | `pallet_revive::evm::runtime::UncheckedExtrinsic<Address, Signature, EthExtraImpl>` | `pallets/runtime/common/src/runtime.rs:1120` |
| `TxExtension` | AuthorizeCall … ConfidentialAssetsTxExtension, revive SetOrigin, WeightReclaim (no `VerifySignature`) | `runtime/common/src/runtime.rs:921-938` |
| Host verify functions | ed25519, sr25519, ecdsa, secp256k1 recover; BLS/bandersnatch are experimental only | `polkadot-sdk/substrate/primitives/io/src/lib.rs:927-1336` |

### 1.2 Off-chain signatures that users make and the runtime verifies

| Site | Type | PQ-ready? |
|---|---|---|
| Identity `add_secondary_keys_with_authorization` | `SecondaryKeyWithAuth.auth_signature: H512`, verified by `verify_any_signature`, which treats the AccountId as an sr25519 pubkey and tries sr25519 then ed25519 | **No, hard-coded** (`primitives/src/identity.rs:66`, `primitives/src/crypto.rs:177-190`). Ecdsa accounts can't use it either. |
| Relayer `relay_tx` | `T::OffChainSignature` = `MultiSignature` | Follows the runtime type |
| Settlement receipts | `ReceiptDetails<…, OffChainSignature, …>` | Follows the runtime type |
| STO off-chain funding receipts | `FundraiserReceiptDetails` | Follows the runtime type |
| Benchmarks | `native_schnorrkel` / sr25519 keyring | Weights assume sr25519 verify cost |

Signatures are never stored. `ReceiptsUsed` is keyed by `(AccountId, u64)`.

### 1.3 Account and key model features that help a migration

- **Identity (DID)**: the DID survives a primary-key rotation (`rotate_primary_key_to_secondary`,
  `accept_primary_key`). Secondary keys join via `join_identity_as_key`. The AccountId changes, so
  balances held by the old key have to move (`docs/spec/01-identity-keys.md`).
- **Multisig**: the AccountId is `hash("MULTI_SIG", nonce, caller)`, which does not depend on any
  key. Signers can be swapped and the account stays the same (`pallets/multisig/src/lib.rs:1316-1322`).
  **[inference]** This is a zero-transfer migration path for treasury-style accounts today.

### 1.4 EVM

- **Ethereum transactions**: authenticated by secp256k1 recovery (`EthExtraImpl`,
  `runtime.rs:993-1046`). The signer maps to `H160‖0xEE×12`.
- **Native accounts calling EVM**: they get an H160 as `keccak(AccountId32)[12..]`.
  **[inference]** That mapping works for a hash-derived PQ AccountId too, so a PQ account can call
  contracts through Substrate `revive.call` / `instantiate`.
- **Ethereum-format transactions**: there is no PQ path while Ethereum itself has none.

### 1.5 Size and fee limits

- **Block length**: 10 MiB, of which 75% is for Normal transactions.
- **`TransactionByteFee`**: 0.0001 POLYX/byte. The base fee is 0.03 POLYX
  (`runtime/common/src/lib.rs:76-84`).
- **[inference]** An ML-DSA-65 signature that also carries its public key is about 5.3 KB. That
  adds about 0.53 POLYX of length fee, roughly 18× the base fee, and caps a block at about 1,480
  such transactions by length.

### 1.6 Clients

- **polymesh-api**:
  - `Signer::sign → MultiSignature`.
  - It uses **crates.io** sp-runtime 46 and subxt-signer 0.44, not our fork.
  - Codegen hard-maps `sp_runtime::MultiSignature`, and the ink crate has its own 3-variant enum.
- **Node CLI**: key/sign/verify are the sc_cli subkey commands. Chain-spec keys are sr25519.

---

## 2. External landscape (summary; sources in §10)

- **Standards**:
  - FIPS 204 (ML-DSA) and FIPS 205 (SLH-DSA) are final.
  - **No FN-DSA (FIPS 206) draft has been published** as of the trackers' Oct 2026 check.
  - NIST IR 8547 is final (Oct 2026). It deprecates ECDSA/EdDSA after 2030 and disallows them after
    2035. I have this from a secondary source only; verify on csrc.nist.gov.
  - IETF composite ML-DSA is RFC 10073, but it defines no sr25519 or secp256k1 combinations.
- **Hybrid expectations**:
  - BSI and ANSSI (and reportedly EU ECCG) expect lattice signatures to be used **in hybrid**.
  - SLH-DSA (hash-based) is allowed standalone.
  - All of this comes from secondary sources; verify against the primary documents before quoting.
- **Polkadot**:
  - W3F forum roadmap (2025-06):
    - Falcon for accounts, ML-DSA for validators.
    - A one-time ZK proof of seed knowledge to bind existing EC accounts to PQ keys.
    - Kusama first; no dates.
  - Fellowship **RFC #165** "Hash-based and hybrid PQ accounts" is open and still a draft (last
    activity 2026-12-04):
    - hybrid Falcon-512 AND ed/sr25519;
    - SLH-DSA-128s usable now;
    - existing accounts can add a PQ key without a transfer;
    - hardened-only derivation.
  - Nothing has shipped upstream.
- **Substrate precedent**: Quantus mainnet (Sep 2026) uses ML-DSA-65 as its default. Its address is
  a hash of the ML-DSA public key, and a transfer is about 5.4 KB. Its runtime integration isn't
  documented publicly; read its source.
- **Other L1s**: the common pattern is **opt-in new key type + rotate-in-place + optional hybrid**.
  - Sui: ML-DSA-65; address aliases let an existing address rotate to a PQ key; Ed25519+ML-DSA
    multisig for hybrid; mainnet target Q1 2027.
  - Aptos: SLH-DSA-128s, addresses unchanged (AIP-137, devnet).
  - Algorand: Falcon accounts live.
  - No chain has adopted a "freeze legacy keys" deadline yet.
- **Ethereum**:
  - EIP-8141 (frame transactions) and the precompile EIPs 8051/8355 (ML-DSA) and 8052 (Falcon) are
    all drafts.
  - EF target: "before end of 2027", explicitly not a fork date.
  - ML-DSA verified inside the EVM costs about 1.2M gas (Fireblocks, unaudited).
- **Rust crates**:

  | Crate | Status |
  |---|---|
  | RustCrypto `ml-dsa` 0.1.2 | Unaudited. Past timing and **malleability** fixes (RUSTSEC-2025-0144, CVE-2026-24850) |
  | `libcrux-ml-dsa` 0.0.12 | Partly formally verified; pre-1.0 |
  | RustCrypto `slh-dsa` 0.2.0 | — |
  | `fn-dsa` 0.4 | Pre-standard |
  | `pqcrypto-mldsa` | Unmaintained |
- **Wallets and custody**:
  - AWS KMS supports ML-DSA-44/65/87 in FIPS 140-3 L3 HSMs.
  - Thales Luna has FIPS 140-3 certified ML-DSA.
  - Ledger ML-DSA is experimental and software-only; hardened support is planned for 2027.
  - Trezor uses PQ only for firmware and attestation.
  - **No Substrate or MetaMask browser wallet PQ support was found.**
  - Seed derivation has **no standard**. Competing schemes: Sui m/94', Quantus 189189', ERC-8499,
    and others.

---

## 3. Threat model for this phase **[inference]**

| Attack after a quantum computer exists | Do PQ user keys prevent it? |
|---|---|
| Forge an extrinsic from an exposed sr25519/ed25519/ecdsa account (theft, governance votes, identity changes, asset admin actions) | **Yes**, once the account has migrated *and* its classical key no longer authorizes |
| Forge an off-chain receipt or relayer authorization | Yes, if those paths accept PQ signatures |
| Forge BABE/GRANDPA votes or validator keys | No. Consensus track |
| Decrypt DART ciphertexts (harvest now, decrypt later) | No. DART track |
| Harvest now, forge later against user keys | Not applicable. Signatures have no harvest-now risk, so user-key migration only has to finish **before** a quantum computer exists, unlike encryption |

Consequences:
- A migrated account must be able to **disable its classical key**. Otherwise the attacker still
  holds a way in. Hash-derived PQ AccountIds solve this by construction: the new account has no
  classical key.
- Accounts that never migrate stay exposed. That is the long-tail problem behind the
  "retire classical keys before 2035" item.

---

## 4. Design options

### 4.1 Scheme

| Option | Pk / Sig (bytes) | For | Against |
|---|---|---|---|
| **ML-DSA-65** | 1952 / 3309 | Final FIPS; NIST level 3; Sui, Quantus, AWS KMS, Thales; RustCrypto + libcrux; builds in our wasm | Largest of the practical lattice options |
| ML-DSA-44 | 1312 / 2420 | Smaller; level 2; EIP-8051 targets it | Lower margin; NIST IR 8547 accepts it, but finance guidance tends to cite level 3+ (**verify**) |
| SLH-DSA-SHAKE-128s | 32 / 7856 | Hash-only assumption; BSI allows it standalone; tiny pk | Large signature; ~0.2 s signing; best for cold / rare-signing keys |
| FN-DSA-512 (Falcon) | 897 / 666 | Smallest; Polkadot RFC #165 favours it | **No FIPS 206 draft yet**; floating-point and side-channel concerns; crate breaks compatibility |
| Hybrid ed25519 + ML-DSA-65 (AND) | 32+1952 / 64+3309 | Hedge if ML-DSA breaks; matches BSI/ANSSI and RFC #165 | More client complexity; about 64 B extra |

**Recommendation [decision]**:
- **ML-DSA-65** for hot and user keys, with a hybrid **ed25519 + ML-DSA-65** variant defined from
  day one (same code path, one extra check). Whether hybrid is *required* is a policy flag decided
  per jurisdiction or customer.
- **SLH-DSA-SHAKE-128s** for cold, high-value keys (multisig signers for treasury, governance, issuer
  root). This matches what the DART PQ design already picked (`adoption/technical/PQ_DART_DESIGN.md`
  §5.6).
- FN-DSA is deferred until FIPS 206 is final.
  **Update 2026-12-10 [decision]**: FN-DSA-512 is included alongside ML-DSA-65 and ML-DSA-87 in
  the POC (codec index 202, provisional encoding; see
  [pqc-k-of-n-signatures.md](pqc-k-of-n-signatures.md) §2).

### 4.2 How the chain verifies

| Option | Description | For | Against |
|---|---|---|---|
| A. Extension + General transactions | Add `pallet-verify-signature`'s `VerifySignature<T>` (or a Polymesh copy) to `TxExtension`, with a Polymesh `PqSignature` enum. PQ users submit v5 `General` extrinsics; the extension verifies and sets the signed origin | No change to `MultiSignature` or the `Signed` preamble; existing transactions and clients are untouched; upstream-supported pattern | Clients must build v5 General extrinsics (polymesh-api support **unknown**); new extension changes metadata |
| **B. New `MultiSignature` variant in the fork** (chosen for the POC) | Add `MlDsa65(Box<..>)` to sp-runtime's enum at explicit codec index 200 | One code path for all signatures; clients keep building v4 signed extrinsics; small fork patch (~100 lines + one module) | Forks sp-runtime further; `MaxEncodedLen` grows from 66 to 5262 B (`Box` keeps the in-memory size small); polymesh-api needs its own `MultiSignature` copy (done in the POC); third-party decoders with compiled-in upstream types can't decode PQ transactions |
| C. Polymesh `Signature` enum replacing `MultiSignature` | Own enum, wrapping existing variants plus PQ | Full control | Same blast radius as B plus every client type change |

**Where verification runs**:
- **Recommended: runtime wasm**, with a pure-Rust verifier, benchmarked. Upgrades go through
  governance only, with no node release. It is the same way of running as `native-crypto` today.
- **Host function later**, only if benchmarks show wasm verification hurts throughput. That needs
  a node release first.
  **Update 2026-12-10**: design for one extensible crypto host interface (new algorithms added in
  node releases without new host functions; WASM fallback when a node lacks an algorithm) in
  [pqc-crypto-host-interface.md](pqc-crypto-host-interface.md) (draft).

**[inference]** For B and C, the risk of diverging from upstream RFC #165 is high. Option A keeps
the PQ type local and replaceable.

**Update 2026-12-09 [decision]**: the POC uses **Option B**. To limit the upstream-conflict risk:
- the variant uses an explicit high index (`#[codec(index = 200)]`), so upstream can append
  variants at 4, 5, ... without changing our encoding;
- on each fork rebase, keep upstream variants before ours and check that existing indices did not
  move (the POC has a test that pins the classical encodings);
- if upstream later adds its own PQ variant, support both rather than migrate.

**Update 2026-12-10 [decision]**: move to a Polymesh-owned `MultiSignature` (in effect Option C),
in a new crate `polymesh-signatures` in the **polymesh-api** repo, shared by the runtime and
off-chain clients. The polkadot-sdk fork goes back to its stock branch, with no PQ changes.
- Indices 0-3 keep `sp_runtime::MultiSignature`'s encoding; one variant per PQ scheme from index
  200 (`MlDsa65` first).
- Each PQ variant carries `{ public: Option<Public>, signature }`: the public key may be left out
  (see §4.3).
- `verify(msg, signer, keys)` takes a `PublicKeyLookup`: `()`, an `Option<MultiPublicKey>`, or a
  closure (e.g. a storage read). It is only called when the signature has no key. The key must
  still hash to the signer's account id, and degenerate keys (`t1 = 0`) are rejected.
- `verify_with(.., verifier)` takes a `PqVerifier`: pure Rust by default; the runtime can supply
  one that uses the worker module (§8), with the pure-Rust code as the fallback.
- The `sp_runtime::traits::Verify` impl has no lookup, so it only accepts signatures that include
  their key. A runtime newtype implementing `Verify` with the registry lookup comes with the
  registry.

### 4.3 Account identity and public-key handling

- **AccountId** = `blake2_256(domain_tag ‖ scheme_id ‖ pk)`. The domain tag makes it impossible for
  this AccountId to equal any sr25519 pubkey or ecdsa hash. POC (2026-12-10): tag
  `"polymesh:pq-account"`, scheme id = the scheme's codec index (200 for ML-DSA-65).
- **Public-key delivery**:
  - **(i) Inline**: pk travels in every transaction. Stateless and simple, about 5.3 KB per
    transaction.
  - **(ii) Registry**: a `PqKeys: AccountId → (scheme, pk)` map, stored on first use. Later
    transactions carry only the signature, about 3.3 KB. That saves ~1.9 KB per transaction but
    needs a storage read in the extension and a deposit.

  **[decision, 2026-12-10]**: support both. The key is an `Option` inside each PQ signature
  variant; when it is left out, the verifier gets it from a `PublicKeyLookup` (the registry
  on-chain). A node-local cache can't replace the registry: every node must be able to verify a
  block from chain state alone.
- **k-of-n threshold accounts** (EC + PQ hybrids such as Polkadot's sr25519 + FN-DSA-512, and
  ML-DSA + SLH-DSA): one `MultiSignature::Threshold` variant. Design in
  [pqc-k-of-n-signatures.md](pqc-k-of-n-signatures.md) (draft, not implemented).
- **Fees** **[decision, 2026-12-09]**: no fee discount. PQ transactions pay the full
  `TransactionByteFee` for their signature and public-key bytes (about 0.53 POLYX extra per
  transaction at current parameters). Users decide for themselves when to migrate; the protocol
  does not subsidise it. Verification weight is still benchmarked and charged per scheme.
  **[decision, 2026-12-10]**: transaction signatures are verified in block execution as well as
  the pool, so each scheme's verify cost above sr25519 is added to the extrinsic's weight by a
  runtime extrinsic wrapper (`polymesh_runtime_common::extrinsic`), not by per-call weight
  functions. Only on-chain (non-transaction) signatures need per-scheme call weights. Details in
  [pqc-crypto-host-interface.md](pqc-crypto-host-interface.md) §6.

### 4.4 Off-chain signatures

**[decision, 2026-12-09]** Not a priority for the first step. When done, it must be non-breaking:
- Add new extrinsics and types that take `MultiSignature` (and so accept PQ signatures), next to
  the existing ones. Example: a new `add_secondary_keys_with_authorization_v2` whose
  `SecondaryKeyWithAuth` carries a `MultiSignature`, verified with `T::OffChainSignature::verify`
  instead of `verify_any_signature`. Existing call 16 (`auth_signature: H512`) keeps its encoding.
- Relayer, settlement and STO already take `T::OffChainSignature` (= `MultiSignature`), so with
  Option B they accept PQ signatures with no type change. Re-benchmark with PQ verification (the
  weights are sr25519-based today). Consider `Box`ing the signature in `relay_tx` to keep
  `RuntimeCall` small.
- In the v9.0 major release, replace the old extrinsics and types with the new ones.

A first POC changed call 16 in place; that was reverted because it changes the call encoding.

### 4.5 Getting existing users onto PQ

| Holder | Path | Transfer needed? |
|---|---|---|
| DID with sr25519 primary key | Create PQ account → `join_identity_as_key` (secondary) → `rotate_primary_key_to_secondary` → move balances → remove the old key | Yes (balances) |
| Multisig | Swap signers to PQ accounts | **No** |
| Plain account, no DID | Transfer to the PQ account | Yes |
| Asset issuers, agents, CDD providers, governance members | DID rotation as above; permissions follow the DID | Balances only |
| EVM (eth-derived 0xEE accounts) | Move assets to a PQ Substrate account; use the EVM via `revive.call` | Yes |

- **Later (not phase 1)**: add a "bind a PQ key to an existing AccountId" path (as in RFC #165 and
  Sui aliases). That avoids transfers but needs per-account signature-scheme state checked in the
  extension.
- **Not planned [decision, 2026-12-09]**: a "disable classical key" flag, a PQ-only identity policy,
  or a classical sunset switch. Users decide when to migrate, and classical keys will most likely
  stay supported for a long time.
- **Long-tail recovery** for accounts that never move: a ZK proof of knowledge of the sr25519 seed
  or HDKD path (W3F roadmap) is the only route that doesn't trust a quantum attacker. Track it as
  research.

### 4.6 EVM

- Ethereum-format transactions stay secp256k1. We can't change Ethereum wallets or the external
  eth-rpc.
- **Phase 1**: PQ accounts use contracts via Substrate extrinsics. Document this. Make sure
  `msg.sender`/H160 mapping, `map_account`, and the Polymesh precompiles (identity lookups) behave
  for hash-derived AccountIds. **[verify]**
- **Later**: a native ML-DSA verify precompile, so PQ smart accounts can live in the EVM. Track
  EIP-8355 and EIP-8051; they currently conflict on address 0x12, so don't squat. Re-evaluate once
  Ethereum picks a path (EIP-8141 vs SchemedTransactions).

### 4.7 Keys and derivation

- **There is no standard seed→ML-DSA derivation.**
- Proposal **[decision]**: BIP-39 mnemonic → hardened-only path → 32-byte ξ → FIPS 204 `KeyGen_internal`.
  - Pick a path or purpose and publish it.
  - Prefer aligning with whatever RFC #165 or W3F settle on, if that lands in time.
- Signing must be **hedged** (FIPS 204 default) in wallets, while staying verifiable.
- Context string: use FIPS 204's `ctx` for domain separation, e.g. `b"polymesh/tx/v1"`.
  **[decision]**

---

## 5. Recommended phase-1 scope (MVP: "opt-in PQ keys")

1. Fork (`sp-core` / `sp-runtime`, Option B; done in the POC):
   - an `sp_core::ml_dsa65` module (`no_std`), pinned `ml-dsa` (or `libcrux-ml-dsa`) at a post-CVE
     version;
   - `MultiSignature::MlDsa65` / `MultiSigner::MlDsa65` at codec index 200, with `Verify` /
     `IdentifyAccount`.
2. Runtime: no new pallet or extension is needed; the runtime picks up the new variant through
   `MultiSignature`. Nonce and fees use the existing extensions.
3. On-chain signatures: deferred; non-breaking new extrinsics later (§4.4).
4. Benchmarks and weights (`pallets/weights/src`). No fee discount (decided 2026-12-09, §4.3).
5. `spec_version` and `storage_migration_ver!` bumps; `.metadata` snapshots regenerated.
6. polymesh-api:
   - its own `MultiSignature` with the index-200 variant (done in the POC);
   - an ML-DSA-65 signer (done in the POC), plus a KMS-backed signer (AWS KMS ML-DSA, `EXTERNAL_MU`
     mode).
7. CLI key generation and signing tool, with the derivation spec from §4.7.
8. Integration tests in `integration/`:
   - create a PQ account, transfer, join a DID (first three written in the POC); rotate the
     primary key, multisig signer swap;
   - relay_tx, settlement receipt, revive.call.
9. Independent audit of the verifier crate and the extension. Malleability and panic-freedom are
   in scope: a malformed signature must be `Err`, never a trap.
10. Docs: a user migration guide, plus updating spec 01, 15, 16 and 21.

Out of phase 1:
- binding a PQ key to an existing AccountId;
- an EVM PQ precompile;
- a host function;
- browser wallet integration (partner work);
- retiring classical keys.

---

## 6. Phase plan (relative; durations are my estimates, not commitments)

| Phase | Content | Est. duration **[inference]** | Exit gate |
|---|---|---|---|
| P0 Decide | §9 decisions; RFC #165 and Quantus source review; wasm benchmark of ML-DSA-65/44, SLH-DSA verify in our runtime | 2–4 wks | Decision record signed off |
| P1 Prototype | §5 items 1–4 on develop; local dev chain; polymesh-api signer | 4–6 wks | End-to-end PQ transfer on `--dev` |
| P2 Harden | Off-chain paths; integration tests; fee tuning; audit engagement starts | 4–8 wks (audit lead time dominates) | Audit scoped; CI green |
| P3 Testnet | Runtime upgrade on testnet; SDK release; KMS signer; partner and custodian pilots | — | Audit report with no open high/critical findings |
| P4 Mainnet opt-in | Governance runtime upgrade; migration guide | — | Testnet soak; Disclosure sign-off on comms |
| P5 Rotation | Bind-in-place, ZK recovery research. No classical sunset is planned (decision 2026-12-09) | Ongoing | Consensus and DART tracks aligned |

Dependencies that move these dates:
- audit availability;
- polymesh-api v5 extrinsic support;
- custodian/HSM integration;
- the governance cycle for runtime upgrades.

---

## 7. Risks

- **Upstream divergence**: Polkadot may standardise Falcon or hybrid, with different derivation.
  Mitigation: Option A plus scheme-tagged, versioned types; add an upstream variant later rather
  than migrate.
- **Crate immaturity**: unaudited, with a past malleability CVE. Mitigation: pin the version,
  commission an audit, fuzz the decode/verify paths, and consider libcrux as a second
  implementation for differential tests.
- **Throughput and fees**: transactions are 5–8 KB. Mitigation: benchmark early, use the registry
  option, give the signature portion its own fee weight.
- **Wallet gap**: without browser or hardware wallets, only institutional users (SDK + HSM/KMS)
  can adopt. **[inference]** That fits Polymesh's institutional base, so make it the phase-1
  target user.
- **False sense of security**: the comms must say consensus is not yet PQ. See the existing
  internal caution against marketing "PQ-ready" prematurely
  (`adoption/docs/P-DART-Primitive-Strategy.md` ~l.540).
- **Long tail**: never-migrated exposed accounts. This needs a policy decision long before 2035.

---

## 8. Acceleration options

**[inference]**. These are not commitments; any public date change goes through Nat Hirsch, Mark
Taylor and David Cash.

1. Start P0 decisions now and run the wasm benchmarks this sprint. The crate builds already.
2. Engage an auditor in P1, not P2. Audit lead time is the critical path.
3. Ship the SDK/KMS path first and don't wait on browser wallets.
4. Offer multisig signer-swap as the "PQ today" story for treasury and issuer accounts as soon as
   PQ accounts exist. Those accounts need no transfers.
5. Put the testnet runtime upgrade on the next scheduled testnet release after the P1 exit, rather
   than a dedicated release.

---

## 9. Open decisions

1. ML-DSA-65 vs -44 for the default user key.
2. Hybrid: optional vs required, and for which account classes.
3. ~~Verification: Option A (extension + General) vs B or C.~~ Option B for the POC
   (2026-12-09); confirm for production. Wasm vs host function.
4. Public key inline vs registry; deposit for a registry. (Fee discount: decided against, 2026-12-09.)
5. AccountId derivation tag; seed derivation path; FIPS 204 `ctx` string.
6. Primary crate: RustCrypto `ml-dsa` vs `libcrux-ml-dsa`. The POC switched to `libcrux-ml-dsa`
   0.0.13 (2026-12-10), with differential tests against `ml-dsa` 0.1.2.
7. Whether phase 1 includes binding a PQ key to an existing account (no transfer).
8. Whether to align with Polkadot RFC #165 now, or ship independently and adapt later.

---

## 10. Sources

Internal **[code]**:
- `primitives/src/lib.rs:47`
- `primitives/src/identity.rs:66`
- `primitives/src/crypto.rs:142-205`
- `pallets/runtime/common/src/runtime.rs:921-938, 993-1046, 1120`
- `pallets/runtime/common/src/lib.rs:76-84`
- `pallets/identity/src/keys.rs:445-501`
- `pallets/relayer/src/lib.rs:379-407`
- `pallets/settlement/src/lib.rs:3194-3250`
- `pallets/sto/src/lib.rs:1001-1015`
- `pallets/multisig/src/lib.rs:1316-1322`
- `polkadot-sdk/substrate/frame/verify-signature/`
- `polkadot-sdk/substrate/primitives/runtime/src/generic/unchecked_extrinsic.rs:85-99`
- `polymesh-api/crates/polymesh-api-client/src/signer.rs`

Internal docs:
- `adoption/technical/PQ_DART_DESIGN.md` §2, §4, §5.6
- `adoption/inputs/extracted/Polymesh_Plan_of_Attack_items.md` (CAM-07a)

Wasm build check: `ml-dsa` 0.1.2, `default-features=false`, `wasm32v1-none`, nightly-2026-09-01,
2026-12-08. Build only; no benchmark yet.

External **[src]**. Fetched by a research agent via page summaries, so re-check exact figures:
- Polymesh PQ page: <https://developers.polymesh.network/post-quantum/>
- Polkadot RFC #165: <https://github.com/polkadot-fellows/RFCs/pull/165>
- W3F roadmap: <https://forum.polkadot.network/t/post-quantum-cryptography-roadmap-for-polkadot-and-jam/13232>
- Quantus whitepaper: <https://quantus-website.pages.dev/whitepaper>
- Sui: <https://www.sui.io/blog/suis-post-quantum-signature-schemes>
- Aptos AIP-137 (secondary): <https://cryptobriefing.com/aptos-aip-137-post-quantum-signatures/>
- EIP-8141: <https://eips.ethereum.org/EIPS/eip-8141>
- EIP-8355: <https://eips.ethereum.org/EIPS/eip-8355>
- EIP-8051: <https://eips.ethereum.org/EIPS/eip-8051>
- EF PQ: <https://pq.ethereum.org/>
- Fireblocks EVM ML-DSA: <https://www.fireblocks.com/blog/post-quantum-signatures-ethereum-cheaper-gas>
- NIST IR 8547 (secondary): <https://labs.cloudsecurityalliance.org/research/csa-research-note-nist-ir8547-pqc-transition-20261030-csa-st/>
  (primary: <https://csrc.nist.gov/pubs/ir/8547/final>)
- RFC 10073 / composite: <https://datatracker.ietf.org/doc/draft-ietf-lamps-pq-composite-sigs/>
- Hybrid compliance (secondary): <https://postquantum.com/pqc-migration-timelines/hybrid-vs-pure-pqc-compliance/>
- `ml-dsa` advisories:
  - <https://rustsec.org/advisories/RUSTSEC-2025-0144>
  - <https://nvd.nist.gov/vuln/detail/CVE-2026-24850>
- `fn-dsa` status: <https://github.com/pornin/rust-fn-dsa>
- AWS KMS ML-DSA: <https://docs.aws.amazon.com/kms/latest/developerguide/mldsa.html>
- Ledger: <https://www.ledger.com/blog-preparing-post-quantum-cryptography>
- ERC-8499 (SLH-DSA from BIP-39): <https://eips.ethereum.org/EIPS/eip-8499>

---

## 11. Proof of concept (updated 2026-12-10)

> **2026-12-17:** the POC was updated after the 2026-12-15 review. Threshold keys were replaced
> by 2-of-2 hybrid keys, PQ account ids carry a marker, and there is an on-chain key registry
> with in-place upgrade of classical accounts. The table below predates that. See
> [pqc-poc-review-plan.md](pqc-poc-review-plan.md) ("Implementation status") for the current
> state.

| Repo | Branch | Base | Content |
|---|---|---|---|
| `polymesh-api` | `pqc-multisignature-poc` | `main` | new crate `crates/polymesh-signatures`: `MultiSignature` / `MultiPublicKey` (classical 0-3, `MlDsa65` 200, `MlDsa87` 201, `FnDsa512` 202, each with optional key, and k-of-n `Threshold` 250), modules `ml_dsa65`/`ml_dsa87` (`libcrux-ml-dsa`, differential tests against RustCrypto `ml-dsa`), `fn_dsa512` (`fn-dsa` 0.4) and `threshold`, `PqScheme`, `SchemeId`, `pq_account_id`, `PublicKeyLookup`, byte-level `PqVerifier`; client `KeypairSigner`s for each scheme and `ThresholdPair`; client re-exports it (its own copy removed); codegen maps `polymesh_signatures::{MultiSignature, MultiPublicKey}` |
| `Polymesh` | `pqc-multisignature-poc` | `develop` @5823de6d | `Signature = polymesh_signatures::MultiSignature` (`primitives/src/lib.rs`); polkadot-sdk back on `polymesh-v8-stable2603-7`; `[patch.crates-io]` for `sp-core`/`sp-io`/`sp-runtime`; `polymesh-signatures` and integration's polymesh-api crates from polymesh-api branch `pqc-multisignature-poc` (**POC only**, revert before merging); DART from `sp-io-dep` with rebuilt v1 worker modules; signature-weighted extrinsic wrapper `pallets/runtime/common/src/extrinsic.rs` (per-scheme verify weights are placeholders); verify benchmarks `pallet_signatures` (develop runtime); `crypto-host/` (`PolymeshCrypto` host functions, registered by the node, not imported) and `worker/protocol/crypto` (skeleton); runtime tests (incl. sr25519 → ML-DSA-65 primary-key rotation, ML-DSA-87, FN-DSA-512, threshold) and integration tests |
| `polymesh-dart` | `sp-io-dep` | `main` | `sp-io` from crates.io, so the fork can be updated without touching DART |
| `polkadot-sdk` | `pqc-multisignature-poc` | `polymesh-v8-stable2603-7` @e313b08b556 | **superseded**: the PQ variant in the fork is no longer used |

Not yet done: setting the verify weights from benchmarks on reference hardware; the on-chain key
registry and the runtime `Verify` newtype that uses it; the worker "crypto" protocol's native
backend, module blobs and runtime verifier, and its benchmark; SLH-DSA; on-chain (non-transaction) signatures (deferred, non-breaking).

Breaking changes (by component):
- **Polymesh**: none in call encodings or classical signature bytes. The metadata type path of
  the transaction signature changes from `sp_runtime::MultiSignature` to
  `polymesh_signatures::MultiSignature`, and its `MaxEncodedLen` grows. Needs a `spec_version`
  bump and `.metadata` regeneration.
- **polymesh-api**: `polymesh_api_client::MultiSignature` is the shared crate's type, not
  `sp_runtime::MultiSignature` (`From`/`TryFrom` conversions are provided). Suggests a
  semver-major bump.
- **Third-party tools** that look up the signature type by path (`sp_runtime::MultiSignature`)
  or decode with compiled-in upstream types: **not checked**, needs testing (polkadot.js,
  Polymesh SDK, wallets).
