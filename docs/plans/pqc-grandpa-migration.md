# GRANDPA live migration to hybrid keys (DRAFT)

Checks option (a) of [§3.10](pqc-consensus-poc.md#310-grandpa-live-migration-design) against
polkadot-sdk `pqc-consensus-new`, then gives a corrected design, an implementation plan, tests and
open risks. §6 lists what the implementation does differently, §7 the rehearsals on kitchensink
and Polymesh local nets. SDK paths are relative to `polkadot-sdk/substrate/`; Polymesh paths start with
`Polymesh/`. Line numbers refer to the working trees.

Notation: $X$ is the block that includes the U2 `set_code`, $P$ the first block of the session in
which the hybrid set takes over, $s$ the hybrid set id, $F$ the last block the classical set
finalizes, $k$ the index of the session that starts at $P$, $n$ the current block number.

## 1. Check of option (a)

Legend: Yes = holds as written. No = does not hold. Caveat = holds with the change noted.

| # | Claim in §3.10 (a) | Verdict |
|---|---|---|
| 1 | Validators register the hybrid key under `grpq` and v2 votes with it | No: the hybrid `AuthorityId` uses `gran` (§1.1) |
| 2 | v2 skips classical GRANDPA data below $P$ | Yes, with no code change: strict decoding yields `None` (§1.3) |
| 3 | v2's genesis provider skips the classical list; the voter starts at $P$ | Caveat: needs a bootstrap set to apply the forced change to, and the set id from the runtime (§1.2) |
| 4 | Aux v4 drops `grandpa_voters` and `grandpa_completed_round` | Caveat: must write the bootstrap set instead, and keep hybrid-genesis data (§1.2) |
| 5 | U2 runs at the first block of a session | No: not schedulable with BABE sessions, and not needed (§1.6) |
| 6 | A v1 node after $P$ keeps the classical set | Yes: it ignores hybrid digests and its voters keep voting (§1.4) |
| 7 | `/grandpa/2` keeps classical and hybrid votes apart | Caveat: the legacy names must go too (§2.4) |
| 8 | An `AuthoritySetHardFork` checkpoint lets fresh nodes warp-sync from $P$ and pins history | No: a hard fork pins nothing, and warp sync stops at a forced change (§1.7) |
| 9 | v1 is the current classical node | No: U1 and U2 import hybrid host functions that node lacks (§1.7) |

### 1.1 Key type id

`sp-consensus-grandpa` builds the hybrid app crypto with the classical key type,
`app_crypto!(ed25519_ml_dsa65, GRANDPA)` (`primitives/consensus/grandpa/src/lib.rs:54-58`), so the
hybrid `AuthorityId::ID` is `gran` and `KEY_TYPE` stays `gran` (`:43`). The keystore names a key's
file after its key type (`client/keystore/src/local.rs:925-936`) and `has_keys` looks keys up by
key type (`:224`). The voter finds its key with `has_keys(&[(p.to_raw_vec(), AuthorityId::ID)])`
(`client/consensus/grandpa/src/lib.rs:1204`) and signs through `sign_with(AuthorityId::ID, ..)`
(`primitives/consensus/grandpa/src/lib.rs:563`). A key generated in U1 under `grpq` is not found
after U2: every v2 validator runs as a non-voter and finality never resumes.

Fix: one hybrid app crypto with key type `grpq`, the same Rust type in U1 and U2 (§2.2). With
`pq-hybrid`, `KEY_TYPE` becomes `grpq`. Key ownership proofs follow, since both runtimes prove
`(sp_consensus_grandpa::KEY_TYPE, id)` (`bin/node/runtime/src/lib.rs:3423`,
`Polymesh/pallets/runtime/common/src/runtime.rs:1331`) and session `KeyOwner` is keyed by
`(KeyTypeId, key)`.

### 1.2 Bootstrap of a v2 node

Before $P$ a v2 node has no `AuthoritySet` it can load:
- Upgraded node. Aux schema 3 holds the classical `AuthoritySet`; v2 decodes it with hybrid types
  in `load_decode` and fails with `GRANDPA DB is corrupted` (`client/consensus/grandpa/src/aux_schema.rs:145-156`,
  `:362-381`). The node does not start.
- Fresh node. `load_persistent` asks the genesis provider (`aux_schema.rs:400`), which calls
  `GrandpaApi_grandpa_authorities` at genesis and decodes the classical list with hybrid types
  (`lib.rs:477-504`, decode at `:496`). $n \ge 1$ classical entries are $40n$ bytes where
  $1{,}992n$ are needed, so the call fails with `CallResultDecode`, `block_import` returns it and
  the node does not start.

Dropping the aux keys, as §3.10 proposes, sends an upgraded node down the fresh-node path, which
fails the same way. `apply_forced_changes` works on a current set: it builds the new set with
`set_id: self.set_id + 1` and appends `(self.set_id, median)` to `authority_set_changes`
(`authorities.rs:448-534`, `:510`, `:516`). So v2 needs:
1. A bootstrap set: one authority with an unforgeable placeholder key and weight 1, since
   `AuthoritySet` rejects an empty list (`authorities.rs:179-196`). Its voter state is `Paused`,
   which makes the voter a pending future (`lib.rs:1063`).
2. The set id from the runtime. From a bootstrap set at id 0 the client would move to set 1 while
   the runtime is at $s$; votes, `SetIdSession` lookups for reports, and every later change would be
   off by $s - 1$. The node reads `current_set_id` at the parent of the forced-change block
   (`import.rs:438` reads it for state import already) and applies the change with that id plus
   one.

With both, block $P$ applies: `add_pending_change`, then `apply_forced_changes` at the same height
(delay 0), voter base $\min(\text{local finalized}, P - 1)$ (`import.rs:378`), and
`ChangeAuthorities` writes a live voter state (`lib.rs:1072-1090`). A node started fresh from
genesis takes the same path with base genesis.

The bootstrap key must be unforgeable on both halves. An ML-DSA public key is $\rho \,\|\, t_1$.
With $t_1 = 0$ the verifier's $w'_{Approx} = A z - c \cdot t_1 \cdot 2^d$ is $A z$, so anyone picks a
short $z$, a zero hint, and $\tilde c = H(\mu \,\|\, \mathrm{w1Encode}(\mathrm{HighBits}(A z)))$, and
holds a valid signature ([FIPS 204](https://csrc.nist.gov/pubs/fips/204/final), Algorithm 8,
ML-DSA.Verify_internal). The placeholder is 1,984 bytes of hash output, not a hash followed by
zeros (§1.7).

### 1.3 Classical data on v2

- Digests. `find_scheduled_change` and `find_forced_change` use `DigestItem::try_to`
  (`import.rs:200-228`), which decodes with `decode_all` and maps an error to `None`
  (`primitives/runtime/src/generic/digest.rs:371-373`). A classical list never decodes as a hybrid
  one ($40n < 1{,}992n$), so classical changes are skipped silently and nothing is added to the
  set. The one exception, an empty list, decodes and then fails `add_pending_change` with
  `InvalidAuthoritySet`; `pallet_grandpa` never emits one.
- Justifications. `decode_and_verify_finalizes` uses `decode_all` (`justification.rs:139`) and
  errors. `import_block` drops the error unless the block enacts a standard change
  (`import.rs:700-722`), and on v2 no classical block does, since no classical change is tracked.
  Silent drop.
- `OnDisabled`, `Pause` and `Resume` decode on both builds; the client ignores all three.
- No path misdecodes. §2.4 adds an explicit rejection of justifications while the bootstrap set is
  current.

### 1.4 v1 nodes after $P$

- Digests. The hybrid `ForcedChange` and every later `ScheduledChange` fail `decode_all` as
  classical: the classical decoder consumes $40n$ of the $1{,}992n$ list bytes and then hits
  trailing bytes (`digest.rs:371-373`). The result is `None`: no misdecode, no pending change, no
  `Pause` command (`import.rs:347`, `:654`). The claim in §3.10 holds, because decoding is strict.
- `GrandpaApi::grandpa_authorities`. sp-api decodes return values with `decode`, not `decode_all`
  (`primitives/api/proc-macro/src/decl_runtime_apis.rs:459`). A hybrid list read by v1 decodes
  silently into $n$ garbage classical entries from its first $40n$ bytes. The first key is the real
  ed25519 half of authority 0; every other key and every weight is ML-DSA key material. v1 calls
  this only at genesis and in state or warp sync (`import.rs:494`), so it affects only a v1 node
  that state-syncs to a block at or after $P$.
- Finality. v1's classical set is frozen, since U2 emits no classical change, and its voters keep
  voting on `/grandpa/1`. If more than 2/3 of the classical weight still runs v1, v1 nodes keep
  finalizing after $P$, with classical commits a CRQC can forge. Otherwise v1 finality stays at
  $F$. v1 cannot decode hybrid justifications, so it never follows hybrid finality, and a CRQC can
  feed it forged classical justifications for any fork.

### 1.5 Finality over the gap, and forks at $P$

- Gap. Classical finality stops at $F$ once more than 1/3 of the weight runs v2. The new voters
  start at base $\min(\text{local finalized}, P - 1)$: $F$ on upgraded validators, genesis on fresh
  nodes. The first hybrid commit, for a block $Y \ge P - 1$ that descends from the base, finalizes
  $F + 1$ to $Y$ by ancestry: 2/3 of set $s$ signed precommits for $Y$, and the gap blocks are its
  ancestors. Blocks below $P$ get no justification of their own. v2's `authority_set_changes`
  starts at set $s - 1$, so `iter_from` reports missing data below $P$
  (`authorities.rs:777-797`) and finality proofs for those blocks fail.
- Siblings at $P$. Two children of $P - 1$ both run the switch from the same parent state, with
  the same authorities and runtime set id $s$. Upstream applies a forced change on the import of
  every block that carries it (`authorities.rs:462-466`), so a node that imports both moves to set
  $s$, then to $s + 1$ (`:516`), restarting its voter twice; a node that saw one stays at $s$. The
  nodes split on set id and finality stalls; the runtime stays at $s$, so reports signed under
  $s + 1$ fail. With the runtime set id (§1.2) and a no-op when the incoming change equals the
  current `(set_id, authorities)`, both converge on $s$ with one restart.
- Forks with different parents. Both contain U2 and switch at their own session boundary. Their
  lists differ only if the queued keys differ between the forks; a node then takes the list of the
  fork it imported last, under the same set id. Residual risk (§5).
- A fork without $X$ has no switch. If the hybrid set finalized such a fork, the node would keep
  set $s$ on a classical runtime whose changes it cannot decode. Validators therefore switch builds
  only once $X$ is classically final (§2.1).

### 1.6 Scheduling the switch

- Session rotation runs in `pallet_session::on_initialize` when `ShouldEndSession` says so
  (`frame/session/src/lib.rs:671-673`). Both runtimes use BABE
  (`Polymesh/pallets/runtime/common/src/runtime.rs:372`), whose epoch change is slot-based
  (`frame/babe/src/lib.rs:576-588`): the first block of a session is the first block whose slot
  reaches the epoch boundary, which depends on empty slots. `set_code` takes effect in the next
  block, whose migrations run before `on_initialize` (`frame/executive/src/lib.rs:642-643`, `:663`).
  Neither sudo nor the scheduler can make that block a session start.
- A mid-session U2 cannot build the current hybrid set either: `QueuedKeys` holds the next
  session's keys, U1 has no handler that stores the current `grpq` keys, and `on_new_session`
  receives current keys only at a rotation (`frame/grandpa/src/lib.rs:614-650`).
- Fix: U2 runs at any block and arms the switch for session $k$ = (index at U2) + $D$. At the
  rotation into $k$, `pallet_grandpa::on_new_session` puts `Stalled = (0, n - 1)` and falls through
  to the upstream code, which schedules a forced change with delay 0 and median $n - 1$, increments
  `CurrentSetId` and records `SetIdSession` (`:623-649`); `on_finalize` emits `ForcedChange` and
  writes `Authorities` in the same block (`:131-158`). Same on Polymesh (sudo `set_code` through
  `pq_tx.rs set-code`) and the kitchensink (sudo). No scheduler.

### 1.7 Other gaps

- v1 lacks hybrid host functions. U1's `grpq` key pulls
  `ext_crypto_ed25519_ml_dsa65_{public_keys,generate,sign,verify}` into the wasm through its
  `RuntimePublic` impl (`primitives/application-crypto/src/ed25519_ml_dsa65.rs:37-56`). `sp-io`
  compiles them only under `hybrid-ed25519-ml-dsa-65` (`primitives/io/src/lib.rs:1269-1312`), which
  the default kitchensink node does not enable (`bin/node/cli/Cargo.toml:65`). As §6 found for
  `ml_dsa65_public_keys`, a node missing an import cannot instantiate the runtime. v1 is therefore a
  new build, N1: classical GRANDPA types with hybrid host functions and keystore. `pqc-consensus-new` adds
  `ed25519_ml_dsa65_verify` to `sp-io`; N1 must carry every hybrid host
  function U1 and U2 import.
- Existing PQ placeholders are forgeable. Both `pq_upgrade` modules build the ImOnline and seal
  placeholders as `blake2_256(..)` followed by zeros (`bin/node/runtime/src/lib.rs:3055`,
  `Polymesh/pallets/runtime/common/src/runtime.rs:325-331`). $\rho$ is the hash and $t_1 = 0$, so
  the ML-DSA key is universally forgeable (§1.2), without a CRQC. For a validator that has not
  rotated, anyone can forge heartbeats, and a CRQC, which also forges the sr25519 BABE seal, can
  forge sealed blocks. Outside this migration; the `grpq` placeholder must not reuse the helper.
- Checkpoint. `AuthoritySetHardFork` replaces the change announced at one block hash
  (`import.rs:241-246`) and, in warp verification, skips that fragment's justification
  (`warp_proof.rs:221`). It rejects nothing, so it pins nothing. `ForkBlocks` pins
  (`client/service/src/client/block_rules.rs:61-66`, chain spec `forkBlocks`); the kitchensink spec
  has the extension (`bin/node/cli/src/chain_spec.rs:54`), Polymesh's does not
  (`Polymesh/src/chain_spec/common.rs:53-56`). Warp sync from $P$ needs generator changes:
  `iter_from` returns `None` below the first recorded set (`warp_proof.rs:120`) and generation stops
  at a forced change (`:132`). v2 nodes full-sync until that is built.
- Late upgraders. A node that imported $P$ on v1 never re-imports it, so on v2 it would stay in the
  bootstrap set. If more than 1/3 of the weight switched before $P$, no v1 voter set can finalize
  $P$, and `revert` with the v1 binary to below $P$ works; otherwise the node purges. v2 detects the
  case at startup (§2.4).
- Hybrid-genesis chains. Local nets built with `pq-hybrid` already store hybrid data under aux
  schema 3. Aux v4 keeps a set that decodes with hybrid types and replaces only one that does not.
- Block production during the gap. Both services use
  `BackoffAuthoringOnFinalizedHeadLagging::default()` (`bin/node/cli/src/service.rs:429`,
  `Polymesh/src/service.rs:533`): past 50 unfinalized blocks an author waits $(u - 50)/2$ slots, at
  most 100 (`client/consensus/slots/src/lib.rs:728-740`, `:765`). A v2 node's finalized block stays
  where it was at the switch, so a long gap slows authorship; under Polymesh `ci-runtime` an epoch
  is 30 slots, below the 100-slot cap. Keep the gap under 50 blocks.
- Key scripts. `pq-insert-keys.py` and `pq-spec-keys.py` (both repos) and `pq-session-keys.py` map
  GRANDPA to `gran`. The hybrid key needs `grpq`, and existing hybrid local nets need new keystores.

### 1.8 Recommendation

Keep option (a). The corrections add, in the client, a bootstrap set, the runtime set id, aux v4 and
a startup check; in `pallet_grandpa`, a session gate; per runtime, two key migrations; and an N1
node build. Option (b) would need the same N1 build and key type fix, plus legacy decoders in six
places, and gains nothing before 2/3 of the weight is hybrid.

## 2. Corrected design

### 2.1 Builds, runtimes and order

| Name | GRANDPA types | Hybrid host functions | Role |
|---|---|---|---|
| N1 | ed25519 | Provided | Runs U0, U1, U2; classical voter |
| v2 | hybrid (`pq-hybrid`) | Provided | Bootstrap set until $P$, hybrid voter after |
| U0 | ed25519 | Not imported | `develop` runtime: classical session keys, BEEFY |
| U1 | ed25519 | Imported | Adds the PQ ImOnline, seal and hybrid `grpq` keys to `SessionKeys` |
| U2 | hybrid | Imported | Drops the `gran` key, arms the switch at session $k$ |

The FN-DSA path uses the same steps with N1 and U1 built with `fn-dsa` and v2 and U2 with
`pq-fn-dsa`.

Order:
1. Every node moves from the `develop` binary to N1. No consensus effect.
2. U1 by `set_code`. Its migration gives each validator placeholder ImOnline, seal and `grpq` keys.
   Validators call `author_rotateKeysWithOwner` and `set_keys`, then sudo `set_seal_required`
   turns the seal on.
3. Readiness: every validator's `NextKeys` holds a real `grpq` key. Checked by script, and on chain
   by the gate in step 6.
4. U2 by `set_code` at $X$, any block. Its migrations at $X + 1$ translate `SessionKeys`, clear the
   classical GRANDPA storage and set `PqSwitchSession = k`. Until $k$, `pallet_grandpa` emits
   nothing; the frozen classical set keeps finalizing on N1.
5. Once $X$ is classically final, validators restart on v2 during session $k - 1$, as late as their
   operations allow. Classical finality stops at $F$ when more than 1/3 of the weight has switched.
6. At the rotation into $k - 1$, if any queued validator still holds its placeholder `grpq` key,
   $k$ moves one session later (event `PqSwitchPostponed`). At the rotation into $k$, block $P$:
   forced change to the validators' `grpq` keys, delay 0, median $P - 1$; `CurrentSetId` goes from
   $s - 1$ to $s$.
7. v2 nodes import $P$, move from the bootstrap set to set $s$ and vote. Finality resumes when 2/3
   of set $s$ runs v2; the first commit finalizes the gap.
8. A validator still on N1 reverts below $P$ with N1 and restarts on v2.
9. A later v2 release pins $(P, \mathrm{hash}(P))$ in the chain spec's `forkBlocks`. Warp sync from
   $P$ is a separate item.

### 2.2 Primitives (`sp-consensus-grandpa`)

- `GRANDPA_PQ: KeyTypeId = KeyTypeId(*b"grpq")`.
- `classical`: `app_crypto!(ed25519, GRANDPA)`, always compiled.
- `hybrid`: `app_crypto!(ed25519_ml_dsa65, GRANDPA_PQ)` under feature `hybrid-ed25519-ml-dsa-65`;
  the FN-DSA variant under `hybrid-ed25519-fn-dsa-512`.
- `pq-hybrid` implies `hybrid-ed25519-ml-dsa-65`, sets `app = hybrid` and `KEY_TYPE = GRANDPA_PQ`;
  `pq-hybrid-fn-dsa` likewise with `hybrid-ed25519-fn-dsa-512`. With both hybrid features on,
  `hybrid` is FN-DSA; `pq-hybrid` with `hybrid-ed25519-fn-dsa-512` is a `compile_error!`.
- `hybrid::placeholder(who: &[u8])`: the key whose 1,984 bytes are the concatenation of
  `blake2_256(("grandpa-pq-placeholder", who, i))` for $i = 0, \ldots, 61$, with `who` the encoded
  validator id. `hybrid::bootstrap_authority()`: the same with tag `grandpa-pq-bootstrap` and empty
  `who`.

### 2.3 Runtime

U1, the default build:
- `pallet_grandpa::HybridKeyHandler<T>`: `BoundToRuntimeAppPublic` with
  `Public = hybrid::AuthorityId`, and a `OneSessionHandler` that does nothing. The session genesis
  build requires one handler per key type (`frame/session/src/lib.rs:527-541`), and both runtimes
  derive the handler tuple from `SessionKeys` (`Polymesh/pallets/runtime/common/src/runtime.rs:375-376`,
  `bin/node/runtime/src/lib.rs:718`).
- `SessionKeys` gains `grandpa_pq: pallet_grandpa::HybridKeyHandler<Runtime>`.
- Migration `AddPqSessionKeys`, when `QueuedKeys` does not decode as U1 keys:
  `Session::upgrade_keys` from the `develop` keys (`grandpa`, `babe`, sr25519 `im_online`,
  `authority_discovery`, `beefy`), keeping the four classical keys and putting full-length
  placeholders in `im_online`, `pq_seal` and `grandpa_pq` (`hybrid::placeholder(stash)`).

U2, the `pq-hybrid` build, in `pallet_grandpa` under `pq-hybrid` / `pq-hybrid-fn-dsa`:
- Storage `PqSwitchSession: Option<SessionIndex>`.
- `migrations::SwitchToHybrid<T, D>`: when the raw `Authorities` value exists and does not
  `decode_all` with hybrid types, kill `Authorities`, `PendingChange`, `NextForced` and `Stalled`,
  and set `PqSwitchSession = current_index + D` with $D \ge 2$. A second run, or a chain hybrid from
  genesis, changes nothing.
- `on_new_session` while `PqSwitchSession = Some(k)`: rotations into $i < k - 1$ only record
  `SetIdSession`; the rotation into $k - 1$ also sets `PqSwitchSession = k + 1` if any queued key
  equals `placeholder(who)`; the rotation into $k$ kills `PqSwitchSession`, puts
  `Stalled = (0, n - 1)` and falls through to the upstream code.

U2 runtime migration `SwitchGrandpaKeys` (kitchensink and Polymesh): `Session::upgrade_keys` from U1
keys to U2 keys with `grandpa = grandpa_pq`, dropping the `gran` key. `upgrade_keys` clears the
`gran` `KeyOwner` entries and puts the `grpq` ones back (`frame/session/src/lib.rs:888-921`). It
runs before `SwitchToHybrid` in `SingleBlockMigrations`.

Between $X + 1$ and $P$, `GrandpaApi::grandpa_authorities` returns an empty list, and equivocation
reports are refused, as classical ones already are under `RejectInPqMode`.

### 2.4 Client (`sc-consensus-grandpa`, under `pq-hybrid` / `pq-hybrid-fn-dsa`)

- Protocol: `NAME = "/grandpa/2"` and no `LEGACY_NAMES` (`communication/mod.rs:79-81`).
- Genesis provider: a `CallResultDecode` error at genesis returns `[(bootstrap_authority(), 1)]`; a
  hybrid genesis list is used as is.
- `AuthoritySet::is_bootstrap()`: the current list is exactly the bootstrap authority.
- Aux schema 4. Classical builds stay at 3 and refuse 4, so N1 cannot open a v2 database.
  - Version 3 whose `AuthoritySet` passes `decode_all`: kept, version 4 written.
  - Version 3 whose set does not: bootstrap set and `Paused` voter state written,
    `grandpa_best_justification` deleted, version 4 written. `grandpa_concluded_rounds` entries
    stay, unread.
  - No data: genesis path; a bootstrap list gets the `Paused` state.
- Forced change with delay 0, in `make_authorities_changes`: `next = current_set_id(parent) + 1`.
  If the current set already has id `next` and the same authorities, the change is dropped: no
  pending change, no `Pause`. Otherwise it is applied with id `next`.
- `import_justification` rejects every justification while the bootstrap set is current.
- Startup check: with the bootstrap set current, if `grandpa_authorities` at the best block decodes
  to a non-empty hybrid list, the switch block was imported without hybrid tracking. The node fails
  with a message naming `revert` with the previous binary, and purge.

### 2.5 Nodes

- N1: the node crate enables both hybrid features on `sp-io` and, through
  `sp-consensus-grandpa/hybrid-ed25519-*`, on `sp-keystore`, and not
  `sp-consensus-grandpa/pq-hybrid`. N1 for FN-DSA is the `fn-dsa` build.
- v2: the `pq-hybrid` build; for FN-DSA, `pq-fn-dsa`.
- Polymesh `Extensions` gains `fork_blocks` and `bad_blocks` for the later pin.

## 3. Implementation plan

SDK, in order. For each step, `SKIP_WASM_BUILD=1 cargo check -p <crate>` with no feature and with
`pq-hybrid`, and `cargo +nightly fmt` on edited files only.

1. `sp-consensus-grandpa`: §2.2. Tests: key type ids; `hybrid::AuthorityId` is `AuthorityId` under
   `pq-hybrid`; placeholder and bootstrap keys contain no run of 32 zero bytes.
2. `pallet-grandpa`: `HybridKeyHandler`; `PqSwitchSession`, `SwitchToHybrid` and the
   `on_new_session` gate. The mock gains a `pq-hybrid` path with session keys. Tests in §4.1.
3. `sc-consensus-grandpa`: a forwarding `pq-hybrid` feature, the protocol name, genesis fallback,
   `is_bootstrap`, aux 4, the set id rule with the sibling no-op, bootstrap justification rejection
   and the startup check. Tests in §4.1.
4. Kitchensink runtime: U1 `SessionKeys` and `AddGrandpaHybridKey` in the default build;
   `SwitchGrandpaKeys` and `SwitchToHybrid<Runtime, 2>` (3 under `fast-epochs`) in the `pq-hybrid`
   build; full-length placeholders. Spec versions U0 < U1 < U2, through scratch worktrees as in §6.
5. Kitchensink node: N1 features (§2.5). Scripts: `grpq` in `pq-insert-keys.py` and
   `pq-spec-keys.py`; `pq-net.py` gains `grandpa` (runtime `CurrentSetId`, `PqSwitchSession`,
   length of `Authorities`, each node's finalized head) and a readiness report over `NextKeys`.
6. Kitchensink rehearsal (§4.2).

Polymesh, after the kitchensink rehearsal passes, with `scripts/sdk-local-patch.sh --enable` still
on:

7. Root and node `Cargo.toml`: N1 features. `src/chain_spec/common.rs`: `grpq` genesis keys in the
   default build; `Extensions` with `fork_blocks` and `bad_blocks`.
8. `pallets/runtime/common/src/runtime.rs`: U1 and U2 `SessionKeys`; `AddGrandpaHybridKey` folded
   into `pq_upgrade` for classical, U0 and U1 inputs; `SwitchGrandpaKeys`; `SingleBlockMigrations`
   under `pq-hybrid`; full-length placeholders. All three runtimes take these from `common`. The
   `pq-weights-2` session edits the GRANDPA weight config in this file; coordinate before editing.
9. `pallets/runtime/tests`: U1 keys in genesis. `src/pq_tests.rs`: hybrid reports under `grpq`.
   `pq_upgrade_test` covers U0 to U1 and U1 to U2.
10. Scripts: `grpq` in `scripts/pq-insert-keys.py` and `scripts/pq-session-keys.py`.
11. Polymesh rehearsal (§4.2) on the develop runtime with `ci-runtime`.
12. Fold the outcome into §2.3, §2.4, §3.10, §4 and §6 of `pqc-consensus-poc.md`.

## 4. Tests

### 4.1 Unit tests

`pallet-grandpa` under `pq-hybrid` and `pq-hybrid-fn-dsa`:
- `SwitchToHybrid` on classical-encoded `Authorities`, `PendingChange`, `NextForced` and `Stalled`:
  all killed, `PqSwitchSession = index + D`; a second run changes nothing.
- Rotations before $k$: no `PendingChange`, no digest, `CurrentSetId` unchanged.
- Rotation into $k$: one `ForcedChange(n - 1, {delay: 0, keys})` digest, `Authorities` written in
  `on_finalize`, `CurrentSetId` incremented, `SetIdSession(s) = k`.
- A placeholder among the queued keys at the rotation into $k - 1$: `PqSwitchSession = k + 1` and
  the event.
- Rotation into $k + 1$: an upstream `ScheduledChange`.
- Default build: a genesis with U1 `SessionKeys` builds; `HybridKeyHandler` changes no storage.

`sc-consensus-grandpa` under `pq-hybrid`, with hybrid test keys and a `TestApi` whose
`current_set_id` is settable:
- Aux: a hand-encoded classical v3 set (`[u8; 32]` keys) becomes the bootstrap set with a `Paused`
  state, no best justification, version 4. A hybrid v3 set is kept. A classical build refuses a
  version 4 database.
- Genesis provider: a decode error gives the bootstrap list; a hybrid list passes through.
- Import under the bootstrap set: classical `ScheduledChange` and `ForcedChange` digests add
  nothing; a block carrying a classical justification imports; `import_justification` rejects.
- Switch: a hybrid `ForcedChange` (delay 0, median $P - 1$) on the bootstrap set yields set id
  `current_set_id(parent) + 1`, the digest's authorities, voter base
  $\min(\text{finalized}, P - 1)$ and one `ChangeAuthorities`.
- Siblings: a second child of $P - 1$ with the same change leaves the set alone and sends no
  command; one with a different list replaces the list under the same set id.
- Startup check: bootstrap set plus a best block whose runtime returns a hybrid list fails with the
  revert message.
- The protocol name ends in `/grandpa/2`; no legacy names.
- Network test (`GrandpaTestNet`, 4 hybrid voters): blocks with classical digests and no finality,
  then $P$; all four finalize past $P$.

Kitchensink runtime and Polymesh: default and `fn-dsa` builds, classical to U1 keeps the classical
keys, puts full-length placeholders in the three PQ slots, and a second run changes nothing;
`pq-hybrid` and `pq-fn-dsa` builds, U1 to U2 moves `grpq` into `grandpa`, removes the `gran`
`KeyOwner` entries and keeps the `grpq` ones; `call_size` under each.

### 4.2 Local-net rehearsal

Kitchensink with `fast-epochs` in every build (1-minute epochs), 4 validators, ports away from 9944,
9933 and 30333, base paths in the scratchpad. Each step names what to observe.

1. Start on a `local` spec with U0 code and `sealRequired`, all nodes on N1: every block sealed,
   finality 2-3 blocks behind the head.
2. `set_code` U1: migration log line, placeholders in `NextKeys`. `author_rotateKeysWithOwner` and
   `set_keys` for all four: real `grpq` keys in `NextKeys`, one `grpq` keystore file per node.
3. `set_code` U2 at $X$: `PqSwitchSession = k`, `Authorities` empty, classical finality passes $X$.
4. During session $k - 1$, restart Alice, then Bob, on v2: v2 logs the bootstrap set; finality
   continues after the first restart (3 of 4 classical) and stops at $F$ after the second.
5. Restart Charlie on v2 before $P$. Leave Dave on N1.
6. Block $P$: each v2 node logs the forced change at $P$ with set id $s$ equal to the runtime's
   `CurrentSetId`; finality resumes with three on v2; the first justification carries 3 precommits
   (16,225 B); no error lines.
7. Dave on N1 past $P$: no GRANDPA log line, finality stuck at $F$. Stop him, `revert` with N1 to
   below $P$, start him on v2: he imports $P$, joins set $s$, his finalized head catches up, and
   justifications then carry 4 precommits (21,618 B).
8. Rotation into $k + 1$: a standard change, set $s + 1$ in the client and the runtime.
9. A fresh v2 node with `--sync full`: imports the classical era, applies the switch at $P$, reaches
   the finalized head.
10. A second node with Alice's keys: a GRANDPA equivocation offence recorded for set $s$.
11. Readiness gate, on a second run with one validator left on its placeholder: `PqSwitchPostponed`
    at each rotation into $k - 1$ until it calls `set_keys`.
12. Record $F$, $P$, the first hybrid-final block, the gap in blocks and seconds, and slots skipped
    by backoff.

Polymesh: the same steps on the develop runtime with `ci-runtime` (30-block sessions), 4
validators, through `pq-net.py` with `PQ_BIN` and `PQ_TOOL`. `pq_tx.rs` needs nothing new, since
`set-code` and `set-keys` exist.

## 5. Open risks

- Forks at $P$ with different parents and different queued keys leave nodes on different lists
  under one set id; GRANDPA safety between them is not guaranteed until the next set change.
- The gap: authorship backs off past 50 unfinalized blocks, unfinalized state stays in memory, and
  BEEFY, which both nodes run, waits for finality.
- A reorg that drops $X$ before it is final would put the hybrid set on a classical-runtime fork.
  §2.1 step 5 avoids it; nothing enforces it.
- Nodes left on N1 stall finality without a log line and must revert or purge.
- v2 nodes give no warp sync, finality proofs or light-client support below $P$; smoldot decodes
  GRANDPA keys as ed25519 and cannot follow the hybrid chain at all.
- History below $P$ is unpinned on fresh v2 nodes until the `forkBlocks` release.
- A fresh v2 node with BEEFY on (Polymesh's default; `--no-beefy` turns it off) and pruned state
  stopped at its first finality notification, the first hybrid commit after $P$. With no persisted
  BEEFY state, `init_state` walks back from that block to the BEEFY genesis block looking for a
  stored BEEFY justification (`client/consensus/beefy/src/lib.rs:360-453`). There is none, since
  `BeefyBlockImport` hands BEEFY justifications only to a running BEEFY worker and does not store
  them. At the BEEFY genesis block, `validator_set` needs state that pruning has dropped once $P$ is
  more than 256 blocks past it, so the walk reached the chain genesis, `wait_for_parent_header`
  errored (`:721`), and the essential `beefy-gadget` task stopped the node. Classical nodes miss
  this because their first finality notification comes early in the sync, while that state is
  still there. Fixed in `sc-consensus-beefy` (§6): the voter state starts at the oldest session
  boundary the walk saw, with best BEEFY 0. Left: such a node fetches every older mandatory
  justification from peers, and never BEEFY-finalizes the BEEFY genesis block itself.
- `Environment::report_equivocation` (upstream) builds the key ownership proof at the parent of
  the pending change's signal block (`client/consensus/grandpa/src/environment.rs:534-560`), found
  by `AuthoritySet::next_change` with `is_descendent_of(signal, best)` (`authorities.rs:299-303`),
  which is false when the best block is the signal block itself. An equivocation reported in that
  block's slot carries a proof from the next session, and `pallet_grandpa` rejects it with
  `InvalidEquivocationProof` (§7). Not specific to hybrid keys. Fixed in `next_change`, which now
  counts a change signalled by `best_hash` itself (unit test `next_change_works`). The report then
  carries a proof from the old set's last session, which meets the next issue.
- Key ownership proofs from a past session failed whenever a validator changed keys during the
  era (upstream `pallet_session::historical`, `frame/session/src/historical/mod.rs`). `prove` built
  the current session's trie from `NextKeys`, and `check_proof` checks a past session's proof
  against `HistoricalSessions(s)`. When the session manager planned no new era, `do_new_session`
  copied the previous session's root, so every session of an era kept the root from the era's
  planning. After any `set_keys` in that era, a proof made in session $s$ was `BadProof` once $s$
  had ended, and the report left the pool without a log line; an offender that rotated keys in its
  session could not be reported at all. This hit reports that straddle a session boundary:
  upstream's path when the best block is past a pending change's signal block, and the
  signal-block case above. Fixed in the fork's `pallet_session::historical` (§6), which stores
  the keys each session signs with when it is planned and proves from them. Left: the session in
  which that runtime upgrade lands still proves from `NextKeys`.
- Equivocations of classical sets cannot be reported after the switch.
- The gate postpones the switch for as long as a validator keeps its placeholder; governance must
  chill that validator.
- N1 must ship every hybrid host function that U1 and U2 import, including any added later.

## 6. Implementation

Built as §2, with these differences:
- `sc-consensus-grandpa` follows `sp_consensus_grandpa::HYBRID` (true when `AuthorityId` is the
  hybrid key), so a node needs no client feature. Its `pq-hybrid` feature only swaps the ed25519
  unit tests for `pq_switch_tests`.
- Placeholders: `sp_application_crypto::placeholder_public(tag, who)` gives `P::LEN` bytes of
  `blake2_256(("pq-upgrade-placeholder", tag, who, i))`. The runtimes' ImOnline and seal
  placeholders and `hybrid::placeholder(who)` (tag `grpq`) use it; the bootstrap authority is
  `placeholder_public(b"boot", b"grandpa")`.
- The startup check calls `GrandpaApi_grandpa_authorities` through the executor, so
  `block_import` keeps its bounds. It has no unit test, since the test runtime's authority list is
  fixed; the rehearsals ran it (§7).
- A forced change with delay 0 that matches the current set id and list is dropped before it is
  added, so no `Pause` is sent for it.
- `SwitchDelay`: 2 sessions on the kitchensink (3 with `fast-epochs`), 3 on Polymesh.
- One upgrade path, from the `develop` keys; `AddPqSessionKeys` has no branch for the seal-only
  layout of earlier PoC runs.
- BEEFY: `BeefyWorkerBuilder::init_state` (`client/consensus/beefy/src/lib.rs:394-420`) falls back
  to the sessions it walked over when `expect_validator_set` fails at the BEEFY genesis block, and
  still errors when it saw none. Tests
  `should_initialize_voter_at_oldest_session_when_genesis_state_unavailable` and
  `should_fail_voter_init_when_genesis_state_unavailable_and_no_session_found`; 52 tests in the
  crate.
- FN-DSA: `sp-consensus-grandpa` and `pallet-grandpa` feature `hybrid-ed25519-fn-dsa-512` gives the
  FN-DSA `hybrid` module, a 929 B key, beside ed25519 GRANDPA; `pq-hybrid-fn-dsa` implies it. Both
  repos split their FN-DSA feature in two: `fn-dsa` (FN-DSA seal, ImOnline and `grpq` keys, ed25519
  GRANDPA; N1 and U1) and `pq-fn-dsa` (`fn-dsa` and hybrid FN-DSA GRANDPA; v2 and U2). The U2
  migrations run under both `pq-hybrid` and `pq-fn-dsa`.
- Genesis of the default builds gives each validator its stash's `grpq` placeholder, the state
  after U1, so local nets start where a live chain is after U1.
- Session history (`frame/session/src/historical/mod.rs`): `do_new_session` stores
  `SessionSigningKeys(s+1)`, the raw `(KeyTypeId, key)` pairs from `NextKeys` of each validator in
  the planned set (the current set when the session manager returns `None`), and writes
  `HistoricalSessions(s+1)` from them instead of copying $r_s$. `start_session(s)` drops
  `SessionSigningKeys(s-1)`, and stores `QueuedKeys` as `SessionSigningKeys(s)` when planning
  stored none, as in the session after the upgrade. `prove`, the current-session branch of
  `check_proof` and `current_session_keys_of` read `SessionSigningKeys` of the current session,
  and `NextKeys` without it. `BabeApi::generate_key_ownership_proof` in both runtimes takes the
  offender's seal key from `current_session_keys_of`. One session's entry is 24,217 B for 4
  validators on Polymesh. Tests: 5 new in `pallet-session` (47 in the crate, upstream's
  unchanged); Polymesh node `pq_tests` `grandpa_report_from_earlier_session_survives_key_rotation`
  and `babe_report_from_earlier_session_survives_offender_key_rotation`.
- Spec versions: kitchensink 270 (default, `fn-dsa`) and 271 (`pq-hybrid`, `pq-fn-dsa`); Polymesh
  8,002,011 in all three runtimes, the U2 wasm for the rehearsals built at 8,002,012 in the working
  tree and reset.
- Unit tests: `sp-consensus-grandpa` 2 under any hybrid feature (1 without); `pallet-grandpa`
  `pq_switch_tests` 5 (16 in all under `pq-hybrid` and under `pq-hybrid-fn-dsa`, 26 with no feature
  or either `hybrid-ed25519-*`); `sc-consensus-grandpa` `pq_switch_tests` 8 under `pq-hybrid` (92
  ed25519 tests without it); kitchensink runtime lib 22 under each of default, `fn-dsa`,
  `pq-hybrid` and `pq-fn-dsa` with `fast-epochs`; Polymesh `pq_upgrade_test` 1 (default and
  `fn-dsa`, which also checks the 929 B key) and `pq_grandpa_switch_test` 1 (`pq-hybrid` and
  `pq-fn-dsa`). `sp-consensus-grandpa` refuses `pq-hybrid` with `hybrid-ed25519-fn-dsa-512`.

## 7. Rehearsals

Every node binary and runtime came from the working trees: N1 is the default build, v2 the
`pq-hybrid` build; U1 is the default runtime, U2 the `pq-hybrid` one; for FN-DSA, N1 and U1 are the
`fn-dsa` builds and v2 and U2 the `pq-fn-dsa` ones. Ports 30340+i and 9950+i; one machine. The
first two runs started from the `local` spec of the N1 build, so every validator's `grpq` key began
as its placeholder. The last two started from a `develop` chain.

Kitchensink, `fast-epochs` (1-minute sessions of 20 blocks), 4 validators, from U1 genesis:
- N1 on U1 (spec 270): every block sealed, finality 2 blocks behind the head, `pq-net.py keys`
  reports a placeholder `grandpa_pq` for all four.
- Alice, Bob and Charlie: `author_rotateKeysWithOwner` and `set_keys` in session 1, real `grpq`
  keys in `NextKeys`. Dave kept his placeholder.
- U2 (spec 271) by sudo `set_code` in #36, during session 3. The migrations in #37 translated the
  keys (`grandpa` now the hybrid key), emptied `Authorities` and set `PqSwitchSession = 6`.
  Classical finality continued on N1.
- Readiness gate: the rotation into session 5 (#58) moved the switch to session 7, since Dave's
  queued key was his placeholder. Dave called `set_keys` with U2 keys in session 5.
- Session 6 (#68): Alice, Bob and Charlie restarted on v2. Each replaced the ed25519 set with the
  bootstrap set at startup. Classical finality stopped at #68 after the second restart.
- $P$ = #87, the first block of session 7: every v2 node applied the forced change with set id 2,
  the runtime's `CurrentSetId`; `Authorities` held 4 hybrid keys (7,969 B). 5 s later #86 was
  final, then finality stayed 2-3 blocks behind the head. Gap: #69 to #86, about 55 s.
- Dave on N1 past $P$: no GRANDPA log line, finality stuck at #68. N1 `revert` took him back 33
  blocks to #68; on v2 he imported $P$ and finalized with the others (#112, set 2).
- Eve, an N1 full node synced to #135, restarted on v2: refused with the startup check's
  message. Ferdie, a fresh v2 node, full-synced from genesis through the switch and finalized
  (#138 of #141).
- Rotation into session 12 (#188): a standard change, set 3 in the runtime and every client.
- Justifications from `grandpa_subscribeJustifications`: 21,618 B with 4 precommits.
- A second node with Alice's keys: 9 BABE equivocation offences. The nodes detected 106 GRANDPA
  equivocations, each one vote signed twice, which they do not report (§3.7 of the PoC plan), so
  no GRANDPA offence.
- No error lines in any v2 log.

Polymesh develop runtime, `ci-runtime` (1-minute sessions of 30 blocks), 4 validators, from U1
genesis:
- N1 on U1 (spec 8,002,011): every block sealed, finality 2 blocks behind the head, placeholder
  `grandpa_pq` for all four. Alice, Bob and Charlie rotated in session 1.
- U2 (spec 8,002,012) by sudo `set_code` in session 1: `PqSwitchSession = 4`.
- The rotation into session 3 (#91) moved the switch to session 5; Dave then called `set_keys`
  with U2 keys.
- Session 4 (#121): Alice, Bob and Charlie restarted on v2; classical finality stopped at #121.
- $P$ = #151, the first block of session 5: forced change with set id 1, the runtime's
  `CurrentSetId`. 2 s later #150 was final, then finality stayed 2-3 blocks behind the head. Gap:
  #122 to #150, about 55 s.
- Dave: N1 `revert` of 50 blocks to #121, then v2; he finalized with the others (#189).
- Rotation into session 6: a standard change, set 2 in the runtime and every client.
- Justifications: 21,618 B with 4 precommits, 16,225 B with 3.
- A fresh v2 node full-synced through the switch and finalized (#216 of #219).
- No error lines in any v2 log.

Polymesh from a `develop` chain, ML-DSA-65, `ci-runtime`, 4 validators:
- Start: the `develop` binary (`ci-runtime`, spec 8,002,009) on its `local` spec with Dave added
  under a second identity, since `develop` caps one identity at 3 validators. GRANDPA and BEEFY
  finality.
- Each node restarted on N1 on its `develop` database; finality and BEEFY continued (#234, set 2).
- U1 (spec 8,002,011) by sudo `set_code` in #243, migration in #244: `NextKeys` of all four held
  their classical keys, their `beefy` key, and placeholders in `im_online`, `pq_seal` and
  `grandpa_pq`. No error lines.
- `author_rotateKeysWithOwner` and `set_keys` for all four; every block sealed by #322; sudo
  `set_seal_required(true)`.
- U2 (spec 8,002,012) in #338, session 11: `PqSwitchSession = 14`, `Authorities` empty; the frozen
  ed25519 set kept finalizing (set 4).
- Session 13 (#379), no postponement: all four restarted on v2 in two halves, {Alice, Bob} and
  {Charlie, Dave}, with `--reserved-only`. Classical finality stopped at #377; the halves forked
  after #380.
- Each half crossed into session 14 on its own fork: two blocks $P$ at #391 with different
  parents, each carrying the forced change (7,985 B digest). Every node took set id 5, the
  runtime's. On the {Charlie, Dave} side both authored #391 in one slot on the same parent;
  Charlie applied the change on his block, then reorged to Dave's. Each node applied the forced
  change once. Neither half finalized.
- Healed at #405: Alice and Bob reorged 25 blocks, from #404 to the common ancestor #380 and onto
  the other half's fork. 6 s later all four had finalized #406 under set 5. The rotation into
  session 15 (#412) moved runtime and clients to set 6; BEEFY resumed (#420).
- Equivocation, first attempt: Charlie and Dave stopped, so Alice and Bob stalled in set 6 round
  62 with each other's prevotes; Alice stopped. A second node with a copy of Alice's keystore and
  an empty database joined Bob, caught up into round 62 and prevoted #477; Alice's stored prevote
  was for #454. Bob reported; the report (11,369 B) went into #486 and failed with
  `InvalidEquivocationProof`. Bob had imported #485, the block signalling set 7, one second
  before, so the key ownership proof came from session 18 while `SetIdSession(6) = 17` (§5).
- Second attempt, away from a set change: Bob and Charlie stalled in set 9 round 7 holding the
  second node's prevote for #554. Its database wiped and restarted, the node caught up into round
  7 and prevoted #586. Bob and Charlie both reported; #598 holds the report and
  `Offences::Offence { kind: "grandpa:equivoca", time slot (9, 7) }` with Alice's stash as
  offender, and a Staking event for that stash. The second node refused to report its own
  equivocation.
- Fresh v2 full nodes from genesis: with BEEFY on and default pruning, the node stopped at its
  first finality notification (#412) with `header … is Genesis, there is no parent for it` from
  the BEEFY worker (§5); so did the second Alice node before it ran with `--no-beefy`. With
  `--state-pruning archive` the node initialised BEEFY from genesis, synced through $P$ and
  finalized with the others (#783, BEEFY #779). With the BEEFY fix (§6), a fresh node on default
  pruning logged `No validator set at BEEFY genesis block 1. Starting voting rounds at block 31`,
  concluded 43 mandatory rounds from on-demand justifications and reached the validators' BEEFY
  head (#1053).
- Signal-block report, after the `next_change` fix: Bob rotated his keys so that the first block
  of session 78 (#1530) signalled set 20. With Alice and Bob stalled in set 19 round 57, Alice
  stopped and Bob's BABE keys moved aside at #1530, a second node with Alice's keystore and no BABE
  key caught up into round 57 and prevoted a different target. Bob reported with his best still
  #1530; the proof came from #1529, session 77, as intended. The report left the pool before Bob
  authored again: `validate_transaction` gives `BadProof` for proofs from sessions 77 to 82 and
  accepts one from the current session (83). Era 17 had started at session 51 and no era followed
  (the elections failed with `SnapshotUnavailable` after the node restarts), so every later
  session carried session 51's root, from before Bob's two rotations (§5). A fresh node joining a
  stalled round caught up only after it reconnected: it requests a catch-up only on a neighbor
  packet for its own set, and peers rebroadcast those every 5 minutes (`REBROADCAST_AFTER`).
- All four back on v2 with full connectivity: finality 2-3 blocks behind the head, BEEFY 4-8. No
  error lines in any v2 log. `system_removeReservedPeer` did not drop a reserved-only connection;
  isolating a node took stopping it.
- Session history fix (§6), upgraded into the same chain as spec 8,002,013 (keys written at
  session start) and then 8,002,014 (at planning, as built). Bob rotated his keys in sessions 87
  and 103. `validate_transaction` accepted reports with proofs built in those sessions after the
  rotation, in each of the two sessions that followed, and accepted the session-104 proof in the
  state of #2039, in session 103. Proofs from sessions before the first upgrade stayed `BadProof`:
  their roots are the old copies. The signal-block report ran on each build: Bob rotated in session
  89 (105), the first block of 91 (107) signalled the next set, and with Bob held there the second
  Alice node equivocated in round 42. Bob's report, its proof from session 90 (106), recorded a
  `grandpa:equivoca` offence in #1723 (#2145). Under 8,002,013 the same report was `BadProof` in
  the state of the finalized block #1703, from session 89, which had no root for session 90 yet;
  writing at planning removed that. `Submitted equivocation report` does not mean the pool kept
  it: the fork-aware pool's `submit_local` returns `Ok` after dropping a transaction that no view
  accepts (`client/transaction-pool/src/fork_aware_txpool/fork_aware_txpool.rs:1209`), and
  `author_pendingExtrinsics` lists only the most recent view.

Polymesh from a `develop` chain, FN-DSA-512, `ci-runtime`, 4 validators:
- Start and N1 step as above, with the `fn-dsa` build as N1.
- U1 (spec 8,002,011) in #74: placeholders of FN-DSA length in `NextKeys` (897 B ImOnline and
  seal, 929 B `grpq`). Rotation put a 929 B `grpq` key in each keystore; every block sealed by
  #168; seal enforced.
- U2 (spec 8,002,012) in #173, session 5: `PqSwitchSession = 8`.
- Session 7 (#207): all four restarted on v2; classical finality stopped at #206.
- $P$ = #235: forced change (3,765 B digest), set id 3, the runtime's; #235 final 6 s after it
  arrived. Gap: #207 to #234, about 60 s.
- Rotation into session 9 (#265): a standard change, set 4; its justification is 5,131 B with 3
  precommits, 1,695 B each.
- A fresh `--state-pruning archive` v2 node synced through the switch and finalized with the
  others. No error lines in any v2 log.

Not run: warp sync and a `forkBlocks` pin at $P$ (not built); forks at $P$ whose queued keys
differ.
