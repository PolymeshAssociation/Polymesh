# Parallel classical and PQ consensus (DRAFT)

Plan for running classical and post-quantum consensus messages side by side, with a phase per
engine that decides which of them is authoritative, so the chain can fall back to classical
consensus when the PQ path fails. It replaces the hard switch of
[`pqc-grandpa-migration.md`](pqc-grandpa-migration.md) (the replan) and does not build on
`pqc-consensus-new` / `pqc-consensus`. Parts of those branches are ported (§10). The measured sizes,
times and weights in [`pqc-consensus-poc.md` §0.11](pqc-consensus-poc.md#011-what-does-it-cost)
(the plan) still hold for the pieces that carry over.

SDK paths are relative to `polkadot-sdk/substrate/`, Polymesh paths are links relative to this
repo. Code is cited by symbol. Sizes marked "computed" use the plan's encodings and a 4-byte voter
index; none of the new numbers is measured.

Notation: $B_i$ = BABE key (sr25519, `babe`), $Q_i$ = seal key (ML-DSA-65, `pqsl`), $G_i$ = GRANDPA
key (ed25519, `gran`), $R_i$ = GRANDPA PQ key (ML-DSA-65, `grpq`), $I_i$ = ImOnline key (sr25519,
`imon`), $J_i$ = ImOnline PQ key (ML-DSA-65, `impq`), all of validator $i$. $\phi_B$ = BABE phase,
which ImOnline follows. $\phi_G(s)$ = phase of GRANDPA authority set $s$. FN-DSA-512 replaces every
ML-DSA-65 key under the `fn-dsa` feature, as in the plan.

## 0. Decisions

| # | Decision | Reason |
|---|---|---|
| 1 | SDK branch `pqc-parallel-consensus` from `polymesh-v8-stable2603-7-pqc` (`9895242a`); Polymesh branch `pqc-parallel-consensus` from `pqc-multisignature-poc` (`11553b1e`); polymesh-api stays on `pqc-multisignature-poc` | `polymesh-v8-stable2603-7-pqc` is `pqc-upstream` plus account-side work (verify weights, deposits, `pq-runtime-verify`); it has the PQ schemes, host functions and keystore. `pqc-multisignature-poc` has PQ accounts, which root and stash accounts need before any phase protects against a CRQC (§7) |
| 2 | Phases 0 to 3 per engine: BABE seal, GRANDPA votes; ImOnline follows BABE | Each engine fails and recovers on its own |
| 3 | Classical messages stay byte-identical to upstream in every phase. PQ messages travel beside them: a seal item, a second gossip protocol, a second heartbeat signature | A phase can then drop back to classical without touching the classical path |
| 4 | BABE phase in runtime storage, read at the parent block. GRANDPA phase per authority set, announced in the set-change digest | §1.2 |
| 5 | Phases move only on chain, by root. One exception: a node override for a BABE chain halted in Phase 2 (§8), built last | A node-local flag that changes block validity splits the chain |
| 6 | Phase 3 is design only (§9) | |
| 7 | ImOnline dual-signed, following $\phi_B$ (§3) | |
| 8 | No hybrid composite key; each PQ signature is plain ML-DSA-65 under its own key type | The classical half already exists as the upstream message |

## 1. Phases

### 1.1 What each phase does

| Phase | Enum | BABE | ImOnline | GRANDPA set $s$ |
|---|---|---|---|---|
| 0 | `PqPhase::Off` | sr25519 seal only. A PQ seal, if present, is stripped unchecked | sr25519 only | ed25519 votes only. No PQ messages sent |
| 1 | `PqPhase::Shadow` | Both seals produced. sr25519 decides; the PQ seal is verified, failures logged and counted, the block accepted | Both signatures sent. sr25519 decides; the PQ signature is checked in the pool only and logged | Both sent. ed25519 decides; PQ signatures verified and counted |
| 2 | `PqPhase::Required` | Both required | Both required | A vote counts only with both |
| 3 | `PqPhase::Locked` | As 2, and no way down (§9, design only) | As 2 | As 2, no way down |

Phase 0 is where PQ keys get registered: the upgrade gives every validator placeholder PQ keys,
and validators rotate to real ones (§5).

### 1.2 Where a node reads the phase

BABE. `pallet_pq_seal::Phase`, returned by `PqSealApi::seal_key(slot, authority_index) ->
(PqPhase, Option<AuthorityId>)` at the block's parent. Every node that checks block $n$ reads the
same parent state, so the phase can change at any block. A change by root in block $n$ applies
from block $n + 1$. ImOnline reads the same storage in the runtime.

GRANDPA. A vote is not part of any block. Nodes receive the same vote at different best blocks, and
syncing nodes check justifications built from it much later, so "phase at my best block" gives
different answers for one vote. Every vote already names its set id, and a justification is checked
against one set. So the phase is a property of the set: the runtime announces
$(s, [R_1, ... R_n], \phi_G(s))$ in the same header as set $s$'s `ScheduledChange` or
`ForcedChange` digest, and the node stores it with the set. A phase change is a set change, with the
same validators if only the phase moves.

### 1.3 How a phase moves

| Move | BABE | GRANDPA |
|---|---|---|
| Up, 0 to 1 or 1 to 2 | Root `PqSeal::set_phase(p)` | Root `GrandpaPq::set_phase(p)`: standard change with the current validators, enacted when the signal block is final |
| Down, chain healthy | Root `set_phase(p)` | Root `set_phase(p)`: standard change |
| Down, PQ broken in Phase 2 | Blocks still made by some authors: root `set_phase(1)`. No block can be made: override (§8) | Finality stalled, so no standard change can be enacted: root `GrandpaPq::force_phase(p, delay, best_finalized)`, a forced change, applied on import |
| From 3 | Node release (§9) | Node release |

Raising to Phase 2 is refused while any current or queued PQ key of that engine is a placeholder,
the readiness gate of the replan's `wait_for_pq_switch` turned into a call precondition.

`force_phase` is needed because `note_stalled` only marks the set stalled and the forced change
waits for the next session rotation (`pallet_grandpa::on_new_session`), up to 4 hours on mainnet.
Authorship backs off past 50 unfinalized blocks (`BackoffAuthoringOnFinalizedHeadLagging`, Replan
§1.7), which also delays the root call; root has to act within minutes.

## 2. BABE seal

Ported from `pqc-consensus-new` (plan §0.4 describes it), with the boolean flag replaced by the
phase.

- `sp-consensus-pq-seal`: `PqPhase` (SCALE enum `Off`, `Shadow`, `Required` at discriminants 0 to
  2, `Ord`; 3 is kept for `Locked`, §9); `seal_key` returns it in place of `bool`. API version 1,
  since nothing is deployed.
- `pallet-pq-seal`: `SealRequired` becomes `Phase: PqPhase`; `set_seal_required` becomes
  `set_phase(p)`, `AdminOrigin`, refused above `Shadow` while a placeholder is current or queued.
  `PlaceholderKeys` counts them at each session change, against `Pallet::placeholder(who)`, which
  the upgrade migration uses too. The seal keys are maps by authority index, `Authorities` and
  `NextAuthorities`, with `AuthorityCount` and `NextAuthorityCount`, so `seal_key` reads one key.
- `sc-consensus-pq-seal`, `PqSealProposer::seal`: seal when the phase is at least `Shadow` and the
  key is in the keystore.
- `PqSealBlockImport::process` / `verify_seal`: move a present seal to `post_digests[0]` in every
  phase, since `Executive::final_checks` rejects an unstripped one. Then:
  - `Off`: no check.
  - `Shadow`: verify; on a missing or invalid seal log, increment the counter, accept.
  - `Required`, `Locked`: reject a missing or invalid seal.
- Metrics: `substrate_pq_seal_checks_total{result = valid | missing | no_key | malformed | invalid}`
  and `substrate_pq_seal_failures_total{authority}`, through `PqSealBlockImport::new(inner,
  client, prometheus_registry)`.
- Reports: `PqBabeEquivocationReportSystem` and `RejectInPqMode` key on `Phase >= Required` in
  place of `SealRequired`. Below that, BABE and BEEFY reports use upstream's classical checks.

Phase 1 trusts sr25519 alone: a CRQC authors in any validator's slot, and the counters only show it
afterwards. It is a measurement phase, not a protection phase. A verifier that differs between node
builds shows up in Phase 1 as one author's failures on some nodes and not on others, and does not
split the chain, since the result never decides validity. In Phase 2 the same divergence splits the
nodes, so Phase 2 waits until the counters have stayed at zero on every node.

## 3. ImOnline, dual-signed

- Session key `im_online_pq` ($J_i$, key type `impq`, `pallet_im_online::ml_dsa65` under the
  pallet's `ml-dsa-65` feature) beside the sr25519 `im_online` key. `Config::PqAuthorityId` is its
  type. `PqKeyHandler<T>`, a second `OneSessionHandler`, stores `PqKeys` in the order of `Keys` and
  counts `pq_placeholder` keys among the current and queued ones in `PqPlaceholderKeys`.
  `pallet_pq_seal::Config::OtherPlaceholderKeys` reads that count, so `set_phase(Required)` also
  waits for real $J_i$.
- Call `heartbeat(heartbeat, signature, pq_signature: Option<Box<PqSignature>>)`. Both signatures
  are over `b"substrate:imonline-pq" || heartbeat.encode()` for $J_i$ and the upstream payload for
  $I_i$. The offchain worker attaches `pq_signature` when $\phi_B \ge$ `Shadow` and the keystore
  holds $J_i$.
- `validate_unsigned(source, call)`, with $\phi_B$ from `Config::PqPhase: Get<PqPhase>` wired to
  `pallet_pq_seal::Phase`:
  - `Off`: sr25519 only.
  - `Shadow`: sr25519 decides. When `source` is `Local` or `External`, verify the PQ signature and
    `log::warn!` on failure. When `source` is `InBlock`, skip it.
  - `Required`: both, in every source.
- Weight: the `validate_unsigned_and_then_heartbeat` benchmark runs `check_pq_signature` beside
  `validate_unsigned`, so its result covers one ML-DSA verify and the `PqKeys` read in every phase.
  The upstream `SubstrateWeight` numbers are not re-run. Polymesh's (step 11) are 111 µs + 0.877
  µs per key, 6 reads, against 98.9 µs + 0.036 µs per key and 4 reads classical; the per-key term is
  decoding the 1,952 B `impq` keys of `PqKeys`.

The `InBlock` skip matters. The default `pre_dispatch` calls `validate_unsigned` with
`TransactionSource::InBlock` (`primitives/runtime/src/traits/mod.rs`), so heartbeat checks run in
block execution too. In Phase 1 a PQ verify that differs between node builds would then reach the
state root and split the chain; skipping it there keeps Phase 1 node-local. In Phase 2 such a
divergence splits nodes, the same as for every runtime-side PQ check (§12).

A validator whose $J_i$ signing breaks in Phase 2 has its heartbeats rejected and is reported in an
`UnresponsivenessOffence`, unless it authored a block that session. Root lowers $\phi_B$; that also
lowers the seal phase, which follows from decision 7.

## 4. GRANDPA: classical votes plus paired PQ signatures

### 4.1 Construction

Set $s$ has voters $1, ... n$ holding $G_i, R_i$. For round $r$ and vote message $m$ (prevote or
precommit target), the upstream payload is $p = localized\_payload(r, s, m)$.

For each vote, voter $i$ creates following:

$$
\sigma_i = Sign_{G_i}(p), \quad \rho_i = Sign_{R_i}(tag \,||\, p)
$$

with $tag$ = `b"substrate:grandpa-pq"`. It sends $(m, \sigma_i, G_i)$ as the upstream
`SignedMessage` on `/grandpa/1`, unchanged, and `PqVote { round: r, set_id: s, index: i, message: m,
signature: \rho_i }` on `/grandpa-pq/1`.

A node counting votes of set $s$ does:
1. Verifies $\sigma_i$ as upstream does, in the gossip validator.
2. Verifies $\rho_i$ against $R_i$ of set $s$, in the PQ gossip validator.
3. Under $\phi_G(s)$ = 1, passes the classical vote to the voter at once and counts the PQ result.
4. Under $\phi_G(s) \ge 2$, holds the classical vote until a `PqVote` with the same
   $(r, s, i, m)$ verifies, then passes it on. A vote whose pair never arrives is never counted.

$(r, s, i, m)$ is the pairing key: this is the "ensure msgs are same" of the brainstorm. A voter
that sends $m$ classically and $m'$ in its `PqVote` has no counted vote under Phase 2, which the
voter state machine sees as an absent voter, not an equivocation. An equivocation is two paired
votes for $m \ne m'$, and it is evidence under both keys.

Commits and catch-ups follow the same rule. Beside each classical commit, the sender gossips
`PqCommit` = `PqGossipMessage::Commit(PqFullCommit { round, set_id, commit, signatures })` on
`/grandpa-pq/1`: the classical commit and the $\rho_i$ of each of its precommits, in their order.
A node answering a catch-up request also sends the requester `PqCatchUp` =
`PqGossipMessage::CatchUp(PqFullCatchUp { set_id, catch_up, prevote_signatures,
precommit_signatures })`. Under Phase 2 a node takes commits and catch-ups only from
`/grandpa-pq/1`. Carrying the classical
message makes them self-contained, so they need no pairing; it costs 8,884 B of a 230,606 B
`PqCommit` at $N = 100$ (computed).

A node that counts a subset of what another node counts (Phase 2 vs Phase 1, or a node missing PQ
messages) is, to GRANDPA, a node that has not received some votes yet. GRANDPA is safe under any
message delay, so before a CRQC nodes on different sides of a phase change never finalize
conflicting blocks. After a CRQC the subset is what protects Phase 2 nodes, and Phase 1 nodes follow
forged votes.

### 4.2 Primitives (`sp-consensus-grandpa`)

Module `pq`, behind the crate's `pq` feature:
- `KEY_TYPE = KeyTypeId(*b"grpq")`; `AuthorityId`, `AuthoritySignature`, `AuthorityPair` from
  `app_crypto!(ml_dsa65, KEY_TYPE)`; `placeholder(who)` over `KEY_TYPE`.
- `ENGINE_ID = *b"FRNQ"`. Digest `PqSetChange { set_id, authorities: Vec<AuthorityId>, phase:
  PqPhase }`, in the order of the `ScheduledChange` / `ForcedChange` list it accompanies. `PqPhase`
  is the seal's (`sp_consensus_pq_seal`).
- `signing_payload(r, s, m)` = `b"substrate:grandpa-pq" || localized_payload(r, s, m)`;
  `PqVote { round, set_id, index, message, signature }` with `verify`.
- Runtime API `GrandpaPqApi { pq_set() -> PqSetChange }`, for the genesis provider and for state
  sync.
- `PqJustification { signatures }`: the $\rho_i$ of each precommit of the commit in the `FRNK`
  justification it accompanies, in their order, stored under `FRNQ`. `PqCommit` and `PqCatchUp`
  are gossip messages of the client (§4.4).

### 4.3 Runtime (`pallet-grandpa-pq`, new, plus one call in `pallet-grandpa`)

- `OneSessionHandler` for `grpq` keys. It receives the same validator iterator, in the same order,
  as `pallet_grandpa::on_new_session`, and keeps it as `SessionKeys`. `PlaceholderKeys` counts
  `pq::placeholder` keys among the current and queued ones.
- `on_finalize`: when `pallet_grandpa::CurrentSetId` differs from `LastSignaledSet`, a change was
  scheduled in this block (in a session rotation or a call, both before `on_finalize`). Deposit
  `PqSetChange` for that set id with `SessionKeys` and `NextPhase` (else the latest set's phase),
  record `SetIdPhase` (pruned like `SetIdSession` by `MaxSetIdSessionEntries`), and enact it as
  `CurrentSet` at once for delay 0, else at `scheduled_at + delay` through `PendingSet`. Reading the
  set id rather than `PendingChange` works whatever the order of the two pallets' `on_finalize`:
  `pallet_grandpa` removes a delay-0 change in the block it schedules it.
- `set_phase(p)`, `AdminOrigin`: refused for `Required` while `PlaceholderKeys` > 0; schedules a
  standard change with the current authorities through
  `pallet_grandpa::Pallet::schedule_change_now`, then sets `NextPhase`. `ChangePending` while
  another change waits.
- `force_phase(p, delay, best_finalized)`, `AdminOrigin`: the same with a forced change.
- `pallet-grandpa` gains `schedule_change_now`: `schedule_change`, then what `on_new_session` does
  when it schedules: the set id increment, the `SetIdSession` insert and prune, and clearing
  `Stalled` for a forced change. It is the only `pallet-grandpa` change.
- `pq_set()`: the enacted `CurrentSet`.
- `on_runtime_upgrade`: on a chain that adds the pallet by upgrade (no `CurrentSet`, no
  `LastSignaledSet`), `LastSignaledSet` starts at `pallet_grandpa::CurrentSetId`. Without it a
  chain past set 0 would deposit a `PqSetChange` with no keys in the first block, for a set with no
  GRANDPA change. The first `PqSetChange` is then that of the next GRANDPA change, by which time a
  session rotation has filled `SessionKeys`.
- Reports (§4.5) read `SetIdPhase`.

### 4.4 Client (`sc-consensus-grandpa`)

| Piece | Where | Change |
|---|---|---|
| Set tracking | `authorities.rs` `PendingChange`, `AuthoritySet` | Field `pq: Option<PqSet { authorities, phase }>`, `None` meaning Phase 0; applied with the change, so forks keep their own. A change whose `PqSet` has another number of keys than its authority list fails import (`InvalidPqSet`), as an empty list does |
| Digest | `import.rs` `check_new_change` | `find_pq_set_change` reads `FRNQ` and attaches it to the forced change, else the standard one; a change without it, or with no keys, gets `None`. State import reads `GrandpaPqApi::pq_set` at the imported block |
| Aux DB | `aux_schema.rs` | Version 3 to 4: sets and pending changes get `pq: None`; versions 0 to 2 go through the version 3 types. `GenesisAuthoritySetProvider::get_pq` (default `None`) calls `GrandpaPqApi_pq_set` when the genesis runtime lists the API |
| Protocol | `communication/pq.rs`, `lib.rs` | `/grandpa-pq/1` (`pq_protocol_standard_name`, `grandpa_pq_peers_set_config`), registered beside `/grandpa/1`. `GrandpaParams::pq` carries its notification service and a spawner; its `GossipEngine` runs in the task `grandpa-pq`, not essential, which ends alone if the engine ends. `pq: None` runs no PQ code |
| PQ gossip validator | `communication/pq.rs` | Accepts a `PqVote` for $(r, s)$ only when the classical validator's local view would (`consider_vote`), for a set in phase `Shadow` or above, from a known index, with a valid $\rho_i$; same reputation costs as a classical vote. A `PqCommit` when the local view would take its commit (`consider_global`) and it passes `check_compact_commit` and every $\rho_i$; a `PqCatchUp` only from the peer of the pending catch-up request (`catch_up_expected`), for a set in `Required`, passing `check_catch_up` and every $\rho_i$. Sends a peer what `/grandpa/1` sends it under the same topic (`vote_allowed`, `commit_allowed`, from the classical peer views); votes expire with the classical round topics, commits below the best commit. Notification limit 4 MiB: a catch-up of 256 voters that each equivocated in both stages, 1,024 ML-DSA-65 signatures and the classical catch-up, is 3,527,745 B (computed, `largest_catch_up_fits_the_notification_limit`) |
| Outgoing | `OutgoingMessages::start_send`, `CommitsOut` | For a set in phase `Shadow` or above, the vote after the `has_voted` substitution goes to the `grandpa-pq` task, which signs $\rho_i$ with $R_i$, puts it in the pairing and gossips the `PqVote`. A keystore without $R_i$ logs once per set. `CommitsOut` and `gossip_commit` add a `PqCommit` built from the pairing; a commit missing any $\rho_i$ goes out classical only |
| Incoming votes | `NetworkBridge::round_communication` | Each classical vote, the local voter's included, and each valid `PqVote` go to the pairing, keyed $(s, r, i, stage)$, at most two votes of each kind; rounds leave it 3 rounds back, and a classical vote of another voter then unmatched counts `missing` (no PQ vote of its voter and stage) or `mismatch`. Phase 1: the classical stream is unchanged. Phase 2: a classical vote reaches the voter only once a `PqVote` with its message is in; until then the pairing holds it and releases it into the round's stream when the `PqVote` verifies. A vote still held when its round leaves is dropped |
| Commits, catch-ups | `incoming_global`, `pq_incoming_global` | Phase 2: `incoming_global` drops classical commits and catch-ups; checked `PqCommit` and `PqCatchUp` reach the voter instead. A good commit is noted (`note_commit_finalized`) and gossiped on `/grandpa/1` as well, for nodes without `/grandpa-pq/1`; a bad one costs its sender `INVALID_COMMIT`. A processed catch-up ends the pending request. A node answers a catch-up request it answers on `/grandpa/1` (`CatchUpReply`) with a `PqCatchUp` when every vote has its $\rho_i$ |
| Persistence | `environment.rs`, `aux_schema.rs` | Phase 2: `grandpa_pq_completed_round`, the $\rho_i$ of the votes of the last completed round, rewritten when a round completes or concludes. At start it is registered with the PQ gossip engine and answers catch-ups, so voters that restart together at different rounds can still catch up. `grandpa_completed_round` stays classical |
| Justifications | `environment::finalize_block`, `GrandpaBlockImport` | Phase 1 and above: the voter builds `PqJustification` from the pairing and stores it under `FRNQ` after `FRNK` in the finality's database commit, through `BlockImportOperation::append_justification` (new in `sc-client-api`), and names the block in `grandpa_pq_latest_justified`. Under Phase 1 the voter finalizes once the classical precommits are in, often before the last `PqVote`, so a block may get `FRNK` alone; under Phase 2 every counted precommit is paired. On import `FRNK` and `FRNQ` come together: from the block, or through `JustificationImport::import_justifications` (new in `sc-consensus`, called by the import queue with every justification of a block). A valid `FRNQ` is stored. Phase 2: a `FRNK` justification counts only with a valid `FRNQ`; a missing one is `OutdatedJustification`, so sync asks another peer without banning, an invalid one fails the import. The classical and PQ checks read the set once, so a change the voter enacts during the import does not split them. An import of a block that enacts a change returns `Ok` when the voter finalized the block during the import |
| Finality and warp proofs | `warp_proof.rs` | The encoded `WarpSyncProof` is followed by the `FRNQ` of each fragment when any fragment has one, so a proof without them is upstream's. `verify` follows the PQ set from each fragment's `FRNQ` digest, starting from the genesis set's, and requires a valid `FRNQ` for fragments of sets in Phase 2. The justifications it hands to import include `FRNQ`. A server whose current set is in Phase 2 ends the proof at `grandpa_pq_latest_justified`, the latest set-change or justification-period block, in place of the best justification, which has no `FRNQ`; the syncing node gets the rest by block sync. `FinalityProof` (`grandpa_proveFinality`) is followed by the `FRNQ` of its block when there is one (`decode_finality_proof_with_pq`); a block of a Phase 2 current set is proven from `grandpa_pq_latest_justified` when that is at or above it |
| Metrics | `communication/pq.rs` | `substrate_finality_grandpa_pq_votes_total{result}`: `valid`, `invalid`, `unknown_voter`. `substrate_finality_grandpa_pq_pairs_total{result}`: `paired`, `missing`, `mismatch`. `substrate_finality_grandpa_pq_failures_total{voter, reason}`, voter = authority list index, reason `invalid`, `missing`, `mismatch`. `substrate_finality_grandpa_pq_pairing_delay_seconds`: PQ vote arrival minus classical vote arrival, 0 when the PQ vote came first. `substrate_finality_grandpa_pq_global_total{kind, result}`: `commit` or `catch_up`, `valid` or `invalid` |

An authority set hard fork (`AuthoritySetHardFork`) carries no `FRNQ`, so its set gets `pq: None`
and drops to Phase 0. This includes a forced change listed in `grandpaForcedChanges` (below): warp
`verify` checks its set's fragments classical only, until the next standard change's `FRNQ`. A hard fork under Phase 2 needs the PQ set added to `AuthoritySetHardFork`;
the operator configuring the hard fork owns that until then. The `set_id` in `PqSetChange` is not
checked against the client's: the PQ messages sign the client's set id, and a mismatch shows only
in reports, which key `SetIdPhase` on the runtime's.

Upstream's `grandpa_completed_round` and `grandpa_concluded_rounds` keep classical votes only. The
voter-state rewrites of about 10 MB per round and the 63 GB of concluded rounds in plan §0.11 come
from storing hybrid votes there, so they do not arise.

Light clients and nodes without the PQ protocol (smoldot, an un-upgraded node) follow `FRNK`
justifications in every phase. That is finality with classical security, which a CRQC forges. A
light client gets PQ finality by verifying `FRNQ` as well, with
`sp_consensus_grandpa::pq::verify_justification_for_set`, `no_std`, the check the voter and block
import run. It gets `FRNQ` from warp proofs and `grandpa_proveFinality`, and the PQ keys and phase
of each set from the `FRNQ` digest beside the set's change. Smoldot does none of this; changing it
is not in this plan.

### 4.5 Equivocation reports

- $\phi_G(s) \le 1$: upstream reports, classical evidence. A PQ report is taken as well.
- $\phi_G(s) \ge 2$: classical evidence is refused, since a CRQC forges both votes of an honest
  validator. `pallet_grandpa_pq::RejectInPqMode` wraps `pallet_grandpa`'s report system and
  refuses a report whose set has `SetIdPhase` $\ge$ `Required`: in the pool (`check_evidence`), at
  dispatch (`PqEvidenceRequired`) and when the node submits (`publish_evidence`). A set without
  `SetIdPhase` counts as `Off`.

Validator $i$ equivocates in round $r$ of set $s$ when it signs two votes $m \ne m'$ of one stage.
The reporter creates following:

$$
(m, \sigma, \rho), (m', \sigma', \rho'), \quad \sigma = Sign_{G_i}(localized\_payload(r, s, m)),
\quad \rho = Sign_{R_i}(tag \,||\, localized\_payload(r, s, m))
$$

as `PqEquivocationProof { set_id, equivocation, first_signature, second_signature }`, with
`equivocation` upstream's `Equivocation` holding $(m, \sigma), (m', \sigma')$, and `PqKeyOwnerProof
{ grandpa, pq_key, pq }`, membership proofs of $G_i$ and $R_i$. `pallet_grandpa_pq` takes it through
`report_pq_equivocation` (signed) and `report_pq_equivocation_unsigned` (local or in-block only).
`EquivocationReportSystem` checks:
1. $\sigma, \sigma'$ under $G_i$, and different targets (upstream `check_equivocation_proof`).
2. $\rho, \rho'$ under the proof's $R_i$ (`check_pq_equivocation_proof`).
3. Both membership proofs against one session's historical root, and the same validator behind
   both (`PqKeyOwnerProofSystem`, as `pallet-pq-seal`'s for BABE).
4. The session within set $s$ (`SetIdSession`), as upstream.

It then reports `pallet_grandpa::EquivocationOffence` with time slot $(s, r)$, so a classical and a
PQ report of the same $(i, s, r)$ are one offence and the second gets `DuplicateOffenceReport`.

Checking $\sigma, \sigma'$ adds nothing after a CRQC. It keeps a PQ report a classical report plus
$\rho, \rho'$ and one membership proof, so both describe the same offence.

The node. `Environment::report_equivocation`, for a set in `Required`, takes $\rho, \rho'$ from the
pairing or the persisted completed round, gets the key-owner proof from
`GrandpaPqApi::generate_pq_key_ownership_proof` at the set's last block (the runtime looks $R_i$ up
in `SessionSigningKeys`, §10), and submits through
`GrandpaPqApi::submit_report_pq_equivocation_unsigned_extrinsic` at the best block. It calls both by
name and does nothing when the runtime has no `GrandpaPqApi`, so `sc-consensus-grandpa` needs no new
runtime API bound. Under `Required` the voter sees only votes released by the pairing, so both
$\rho$ are there when it detects the equivocation. Under `Shadow` the node reports classically.

The weight is `pallet_grandpa`'s report plus a second membership proof and the
`check_pq_equivocation_proof` benchmark (`pallet_grandpa_pq`): two ed25519 and two ML-DSA-65
verifications, 146 µs on an Apple M3 Max in the Polymesh develop runtime, which is also the
SDK's default for `()`. The ed25519 checks are counted twice, once in `pallet_grandpa`'s report.

### 4.6 Sizes

Computed for $N = 100$ ($t = 67$ precommits), set against the hybrid encoding the plan computed.

| | Classical | Parallel, ML-DSA-65 | Hybrid, ML-DSA-65 | Parallel, FN-DSA-512 | Hybrid, FN-DSA-512 |
|---|---|---|---|---|---|
| Signed vote (classical part + PQ part) | 132 B | 132 + 3,350 B | 5,393 B | 132 + 707 B | 1,695 B |
| Votes received per round | 26,334 B | about 690 KB | 1,068,012 B | about 167 KB | 335,808 B |
| Justification | 8,891 B | about 231 KB | 361,378 B | about 54 KB | 113,612 B |
| Catch-up | about 26 KB | about 714 KB | 1,078,600 B | about 194 KB | about 339 KB |

The difference from the hybrid encoding is the voter's public key in every hybrid vote (37% of a
precommit, plan §0.11). The PQ messages name the voter by index. A parallel catch-up is the
classical one on `/grandpa/1` plus the `PqCatchUp`, which repeats it. CPU per vote is the same as the
hybrid: one ed25519 and one ML-DSA verify, 71.6 µs (plan §0.11).

## 5. Session keys and the upgrade

- `SessionKeys`: the five `develop` keys (`grandpa`, `babe`, `im_online`, `authority_discovery`,
  `beefy`), plus `pq_seal` (`pqsl`), `grandpa_pq` (`grpq`) and `im_online_pq` (`impq`), all
  ML-DSA-65.
- Migration `AddPqSessionKeys`: `Session::upgrade_keys` from the `develop` keys, keeping the five
  and putting `placeholder_public` keys in the three new fields. A placeholder must be full-length
  hash output: an ML-DSA key with $t_1 = 0$ accepts a forged signature on every message (Replan
  §1.2, §1.7).
- `set_keys` proofs of possession for the three PQ keys through the ported `RuntimePublic` impls.
- No second upgrade. GRANDPA's ed25519 key stays the GRANDPA key; `grpq` sits beside it in every
  phase.
- `set_keys(keys: Box<T::Keys>, proof)`. The three ML-DSA-65 public keys add 5,856 B to
  `SessionKeys`, and inline they would set the size of every `RuntimeCall` value, since an enum is
  as large as its largest variant. Boxed, the variant is pointer-sized and the kitchensink
  `call_size` test passes. SCALE encodes `Box<T>` as `T`, so the extrinsic format is unchanged. The
  ImOnline `pq_signature` and `PqKeyOwnerProof::pq_key` are boxed for the same reason.
- Keystore pair cache (`LocalKeystore`, keyed by key type, pair `TypeId`, public key and
  `blake2_256` of the phrase). Without it every `sign_with` turns the stored phrase into a seed
  (about 0.75 ms) and re-runs key generation (about 5 ms for FN-DSA-512). The PQ seal and PQ votes
  sign on the author's and voter's critical path, so with the cache a repeat signature costs the
  file read and the signing only: 172 µs for ML-DSA-65 against 937 µs without
  ([Plan §0.11](pqc-consensus-poc.md#011-what-does-it-cost), "Keystore signing"). The
  phrase hash keeps a replaced key file from being served stale. Values are
  `Box<dyn Any + Send + Sync>` because one map holds pairs of every scheme, recovered with
  `downcast_ref` under the `TypeId` in the key.
- `SessionSigningKeys` in `pallet_session::historical`. Upstream (`paritytech/polkadot-sdk`
  master, and Polymesh `develop` through its SDK fork) builds a key-owner proof from `NextKeys` at
  proving time, and gives every session after the first of an era a copy of that era's root. After
  any validator calls `set_keys`, every past-session proof of the era fails with `BadProof`, so
  equivocations that cross a session boundary go unreported. The rollout makes every validator call
  `set_keys`. The fork stores the keys each session signs with and proves from them
  ([reading path 1.9](pqc-consensus-reading-path.md#19-offences-how-does-forged-evidence-get-someone-slashed)).

## 6. Rollout

| Step | Action | Effect |
|---|---|---|
| 1 | Every node moves to binary N: PQ host functions, seal wrappers, `/grandpa-pq/1`, the dual heartbeat | None. The runtime is classical, so `has_api` is false and the PQ code returns early |
| 2 | Runtime R1 by `set_code`: `PqSeal`, `GrandpaPq`, the ImOnline PQ key, `AddPqSessionKeys` | All phases 0. Placeholders |
| 3 | Validators `author_rotateKeysWithOwner`, `set_keys` | Real keys two sessions later |
| 4 | Root `PqSeal::set_phase(Shadow)`, `GrandpaPq::set_phase(Shadow)` | Both messages flow; counters run |
| 5 | Measurement window (§11, R8) | Counters at zero on every node, traffic within budget |
| 6 | Root raises BABE and GRANDPA to `Required`, separately | PQ protects block authorship and finality |

A node that skips step 1 cannot instantiate R1, which imports PQ host functions (Replan §1.7,
reading path §1.2), so step 1 is the one binary upgrade. After it nothing needs a coordinated
restart, a forced change or a finality gap.

## 7. Failures and recovery

Legend: Survives = chain and finality unaffected. Slower = fewer blocks or later finality. Halts =
no blocks. Stalls = no finality. Splits = nodes disagree on validity. Unsafe = a CRQC forges
authorship or finality. Safe = it cannot.

| Failure | Phase 1 | Phase 2 | Recovery |
|---|---|---|---|
| Some validators lose PQ keys | Survives | BABE slower (their slots empty); GRANDPA stalls once they pass 1/3 of the weight | `set_keys`, real two sessions later; or lower the phase |
| All PQ signing or verifying fails, same on every node | Survives, counters show it | BABE halts, GRANDPA stalls | GRANDPA `force_phase(Shadow)`; BABE override (§8), then `set_phase(Shadow)`; node release with the fix |
| PQ verifier differs between builds | Survives, counters show it per node | Splits | Lower the phase, fix the build |
| PQ traffic too high | Same as Phase 2 | Finality slows | GRANDPA `set_phase(Off)`: no PQ messages, upstream traffic |
| Bug in the pairing or the PQ protocol code | Phase 1 bypasses pairing; the PQ task is not essential, so it fails alone | Stalls | `force_phase(Shadow)` or `Off` |
| CRQC | Unsafe: classical decides | Safe for BABE and GRANDPA, if root is PQ | Phase 3 (§9) |

Root is the phase authority, so a CRQC that forges root's classical signature lowers every phase.
PQ accounts for root and for validator stash accounts (which sign `set_keys`, plan §0.10) are a
precondition of Phase 2 meaning anything against a CRQC. They come from `pqc-multisignature-poc`;
moving root to one is an operational step outside this plan.

A forced change breaks warp sync unless it is listed: `WarpSyncProof::generate` stops collecting
set changes at one (Replan §1.7) and ends the proof with the latest justification, signed by the
set after it, which the syncing node checks against the set before it. The node rejects every
proof, stays at #0 and does not fall back (R13).

- Chain spec extension `grandpaForcedChanges: [{setId, number, hash, authorities}]` (Polymesh
  `GrandpaForcedChanges`): the new set id, the last block of the old set (the `median_last_finalized`
  passed to `force_phase`) by number and hash, and the new set's classical authorities as
  `[ss58, weight]`. The node passes them to `warp_proof::NetworkProvider` as `AuthoritySetHardFork`s.
- `generate` crosses a listed forced change without a fragment. `verify`, before each fragment,
  replaces the set with the latest listed one below the fragment that has a higher set id.
- Both sides need the list: a serving node without it still stops at the change, a syncing node
  without it checks the new set's fragment against the old set.
- Gap sync after the warp imports the forced change block without a justification and records the
  old set as ending at `median_last_finalized` (`GrandpaBlockImport::import_block`). Upstream
  required a justification for every set change below the finalized block, which a forced change
  never has, so gap sync stopped there and the node's sync wedged (R13).
- A warp-synced node serves warp proofs. Upstream it answers `MissingData`: the import queue drops
  the justifications of the fragment blocks (`verify_single_block_metered`), and gap sync skips
  those blocks as already in chain, so the node has neither their justifications nor the set
  changes they end. The import queue and `GrandpaBlockImport` store the fragment justifications,
  and gap sync re-importing a fragment block records its set change (`note_gap_synced_change`).
  This holds with or without a forced change (R13).
- An entry with the wrong set id, block or authorities breaks warp sync for every node using the
  spec: `verify` checks the fragments after it against the wrong set and rejects the proof
  (`outdated justification` or `invalid signature for precommit`). The entry is read from the chain
  after the change: the hash at `median_last_finalized`, the set id and authorities from
  `GrandpaApi_grandpa_authorities` and `GrandpaApi_current_set_id` at a block after the change is
  applied.

After a `force_phase` the next release adds its entry; until nodes run it, fresh nodes need
`--sync full`.

## 8. BABE override (built last)

A chain halted in Phase 2 has no block to carry root's `set_phase`.

- Flag `--pq-seal-override` (kitchensink and Polymesh `Cli`, through `new_full_base` and
  `new_partial` into `SealOverrides::required_as_shadow`): `verify_seal` reads `Required` as
  `Shadow`, so a missing or invalid seal is logged, counted and accepted. It covers `Required`
  only, so `Locked` (§9) rejects as before once it exists.
- Chain spec extension `pqSealExemptions: [[number, hash]]` (`sc_consensus_pq_seal::Exemptions`,
  in the kitchensink and Polymesh `Extensions`, `serde(default)` so existing specs parse):
  `new_partial` reads it into `SealOverrides::exemptions`. `PqSealBlockImport` strips the seal of
  a block whose number and post-seal hash are listed and checks nothing else, in every phase;
  `Locked` should not honour it when it is built.
- Procedure: operators restart with the flag; the chain resumes; root calls `set_phase(Shadow)`; a
  release lists the blocks authored between the halt and that call in `pqSealExemptions`; the flag
  goes.

Nodes with the flag and nodes without it disagree on the blocks produced under it until all flip.
GRANDPA finalizes the side with more than 2/3 of the voting weight, and the other side stalls until
it flips. Those blocks stay invalid under the on-chain rule at their parents, which is what the
exemption list is for: without it every node that full-syncs later needs the flag. After a CRQC the
flag is the downgrade an attacker wants, who only has to make the PQ path fail and wait for
operators to flip it. Refusing it under `Locked` is the bound; under `Required` it is an operator
decision.

The list replaces the flag rather than widening it. The flag accepts any unsealed block under
`Required`, while an entry accepts exactly one block. An entry matches on both number and hash,
where the hash is the block's own hash (`post_hash` at import), so a different block cannot take
its place and the same hash at another height is not exempt
(`exempt_blocks_are_accepted_without_a_seal_when_required`). `Extensions` is node-side chain spec
JSON. The runtime never reads it and no block or state changes. A Polymesh release carries the list
in the specs shipped under `src/chain_specs/`, and nodes stay on that release or a later one.
`grandpaForcedChanges` (§7) does the same for GRANDPA: it names the forced changes from
`force_phase` that warp sync is allowed to cross.

GRANDPA has no override. BABE keeps producing blocks during a finality stall, so `force_phase` gets
in. A node-local GRANDPA rule would also make justifications from flagged nodes fail on the others.

## 9. Phase 3 (design only)

- Checks as Phase 2.
- `set_phase` and `force_phase` refuse any value below `Locked` once it is reached, for each engine.
- The node ratchets: once a finalized block's state has $\phi_B$ = `Locked`, or a finalized set has
  $\phi_G$ = `Locked`, every descendant is treated as `Locked` whatever its state says. A forged or
  mistaken `set_code` then changes nothing on honest nodes.
- Leaving it is a node release: a fixed verifier, or a checkpoint plus new PQ keys.
- Entry: once Phase 2 has run long enough to trust ML-DSA, or a CRQC timeline is credible. Waiting
  for an announcement leaves the window in which classical root is forgeable.

The brainstorm's version, PQ decides alone with classical ignored and revertible to Phase 1, is not
used. Reverting to Phase 1 after a CRQC is trusting signatures the attacker forges, so it is the
attack rather than a recovery. Ignoring classical saves 28 µs per vote and nothing else. Honest
validators still produce the classical signature, so checking it never blocks them, and before a
CRQC it is the protection against an ML-DSA verifier that accepts forgeries.

Recovery from Phase 3 without a trusted checkpoint needs keys committed before the CRQC: each
validator commits $H(pk_{backup})$ of an SLH-DSA key ([FIPS 205](https://csrc.nist.gov/pubs/fips/205/final)),
32 B, and a recovery release accepts a set change signed by more than 2/3 of the revealed backup
keys. Not planned.

## 10. What carries over

Legend: Port = take the code as is. Change = take it and change it as noted. Drop = not used. New
= written for this plan.

polkadot-sdk, from `pqc-upstream..pqc-consensus-new`:

| Area | Files | Verdict |
|---|---|---|
| ML-DSA, FN-DSA app crypto | `primitives/application-crypto/src/{ml_dsa65,fn_dsa512}.rs`, `placeholder_public` in `lib.rs`, `test/src/pq.rs` | Port |
| Hybrid composite | `primitives/core/src/hybrid.rs`, `application-crypto/src/{ed25519_ml_dsa65,ed25519_fn_dsa512}.rs`, hybrid host functions in `primitives/io`, hybrid arms in `primitives/keystore` and `client/keystore`, `sha2_512` in `primitives/crypto/hashing` | Drop |
| Keystore | `client/keystore/src/local.rs` derived-pair cache | Port, without the hybrid arms |
| `*_verify_with_context` host functions | `primitives/io/src/lib.rs` | Drop; consensus signs with the empty context. The account side's `pq-host-verify` uses them, if it is revived |
| Seal | `primitives/consensus/pq-seal`, `frame/pq-seal`, `client/consensus/pq-seal` | Change: phase (§2) |
| BABE reports | `client/consensus/babe/src/lib.rs` (sealed headers in node-built reports) | Port |
| Session history | `frame/session/src/historical/mod.rs` `SessionSigningKeys` | Port |
| GRANDPA switch | `client/consensus/grandpa` bootstrap set, aux schema 4, runtime set id, `/grandpa/2`, startup check, `pq_switch_tests.rs`; `frame/grandpa` `PqSwitchSession`, `HybridKeyHandler`, `migrations.rs`, `hybrid_tests.rs`; `primitives/consensus/grandpa` `classical` / `hybrid` modules | Drop |
| `AuthoritySet::next_change` fix | `client/consensus/grandpa/src/authorities.rs` | Port (upstream bug, Replan §5) |
| Notification-size test | `client/consensus/grandpa/tests/notification_size.rs` | Change: for `/grandpa-pq/1`, as a unit test in `communication/pq.rs` |
| BEEFY init fix | `client/consensus/beefy/src/lib.rs` | Optional: the switch triggered it, nothing in this plan does |
| ImOnline | `frame/im-online` `ml_dsa65`, `fn_dsa512` modules, `pq_mock.rs` | Change: the PQ key becomes the second key (§3) |
| GRANDPA PQ | `primitives/consensus/grandpa`, `frame/grandpa-pq`, `client/consensus/grandpa` | New (§4) |
| Kitchensink | `bin/node/runtime`, `bin/node/cli`, `bin/node/testing` | Change: session keys, phases, `GrandpaPq`, dual heartbeat |
| Scripts | `bin/node/scripts/pq-*.{sh,py}` | Change: `pq-net.py` gets `phase`, `grandpa-phase` and `grandpa-force-phase` in place of `enforce`, and `grandpa` shows the PQ set from `GrandpaPqApi_pq_set` in place of the switch state; `grpq` and `impq` in the key scripts |
| Compile fixes elsewhere | `bridges`, `cumulus`, `polkadot`, `frame/staking`, `frame/offences` | Port as the new session keys require |

Polymesh, from `pqc-multisignature-poc..pqc-consensus`:

| Area | Files | Verdict |
|---|---|---|
| SDK dependencies | [`Cargo.toml`](../../Cargo.toml) | Change: every SDK crate and the four `[patch.crates-io]` redirects to the new SDK branch, as `58e51310` did for `pqc-consensus-new`; keep the account-signature dependencies of `pqc-multisignature-poc` |
| Runtime | [`pallets/runtime/common/src/runtime.rs`](../../pallets/runtime/common/src/runtime.rs) | Change: keep `pallet_pq_seal::Config`, `PqSealApi`, BABE report system, `AddPqSessionKeys` with the §5 layout; add `pallet_grandpa_pq`, `GrandpaPqApi`, dual ImOnline; drop `pq_grandpa_switch` and the `pq-hybrid` / `pq-fn-dsa` GRANDPA wiring |
| Weights | [`pallets/weights/src/`](../../pallets/weights/src/) `pallet_babe.rs`, `pallet_im_online.rs`, `pallet_grandpa.rs`, `pallet_grandpa_pq.rs` (new) | Change: re-benchmark; `pallet_grandpa` returns to ed25519, plus `report_pq_equivocation` |
| Node | [`src/service.rs`](../../src/service.rs), [`src/chain_spec/`](../../src/chain_spec/) | Change: seal wrappers as before; register `/grandpa-pq/1`; `grpq` and `impq` dev keys |
| Tests | [`src/pq_tests.rs`](../../src/pq_tests.rs), [`pallets/runtime/tests/src/pq_upgrade_test.rs`](../../pallets/runtime/tests/src/pq_upgrade_test.rs) | Change; `pq_grandpa_switch_test.rs` dropped |
| `pallet_validators` identity cap | [`pallets/validators/src/lib.rs`](../../pallets/validators/src/lib.rs) | Port; 4-validator local nets need it |
| Scripts, README, `examples/pq_tx.rs` | [`scripts/`](../../scripts/), [`README.md`](../../README.md) | Change: phases in place of `set-seal-required` |
| Confidential assets settlement check | [`pallets/confidential-assets/src/lib.rs`](../../pallets/confidential-assets/src/lib.rs) | Not PQ; not ported |

`85210bad` and `244e7b88` mix ported and dropped work, so the port goes by file and hunk, not by
cherry-pick.

## 11. Implementation order

SDK first. Each step ends with `SKIP_WASM_BUILD=1 cargo check -p <crate>`, with no feature and with
`fn-dsa`, and its unit tests.

1. Branch from `polymesh-v8-stable2603-7-pqc`. Port app crypto, keystore cache, `SessionSigningKeys`, the BABE report
   change, the `next_change` fix, and the empty-path `derive` fix in `sp-core`'s ML-DSA and FN-DSA
   pairs. Tests carried over must pass unchanged. `set_keys` taking `Box<T::Keys>`, with the caller
   fixes in `bridges`, `cumulus`, `polkadot` and the staking mocks, waits for the session keys that
   need it (step 9 and the kitchensink).
2. Seal with `PqPhase` (§2). Tests: a present invalid seal is accepted under `Shadow` and rejected
   under `Required`; a present seal is stripped under `Off`; `set_phase(Required)` refused with a
   placeholder.
3. Dual ImOnline (§3). Tests: each phase against valid, invalid and missing PQ signatures, for each
   `TransactionSource`.
4. GRANDPA PQ primitives, `pallet-grandpa-pq`, `schedule_change_now` (§4.2, §4.3). Tests: a
   `PqSetChange` in every block with a GRANDPA change; `set_phase` and `force_phase` set ids;
   `SetIdPhase` pruning. The kitchensink gets `GrandpaPq` at index 94, the `grandpa_pq` session
   key with a placeholder in `AddPqSessionKeys`, `GrandpaPqApi`, and `pq_tx grandpa-phase` /
   `grandpa-force-phase`. Nothing reads the `FRNQ` digest until step 5.
5. Client set tracking, digest, aux schema 4 (§4.4, first three rows). Tests: forks with different
   `PqSetChange`, forced change, upgrade from schema 3. A database at schema 4 is refused by an
   older binary, so a node rolls back only with a resync.
6. `/grandpa-pq/1`, outgoing PQ parts, Phase 1 counting, metrics. Votes only: `PqCommit` and
   `PqCatchUp` come with step 7. The kitchensink registers the protocol; `pq-attack` also flips a
   byte of every `PqVote` signature. Polymesh passes `pq: None` until step 9. Tests: the
   validator against valid, invalid, unknown-index, past, future and `Off`-set votes; pairing in
   either order, equivocations, pruning; on the test network, a `Shadow` set pairs every voter, a
   voter without $R_i$ shows as `missing` while finality goes on, an `Off` set sends nothing. This
   is the Phase 1 milestone: rehearsals R1, R2, then the measurement R8.
7. Phase 2: pairing for votes, commits and catch-ups, PQ persistence, `FRNQ` justifications,
   warp proofs, the `/grandpa-pq/1` notification-size test. Outside `sc-consensus-grandpa` it
   adds `BlockImportOperation::append_justification` (`sc-client-api`, implemented in
   `sc-client-db` and the in-memory backend) and `JustificationImport::import_justifications`
   (`sc-consensus`, the import queue passes a block's justifications together, and keeps those of
   warp-synced blocks). Tests: the pairing holds a vote until paired and releases it; the
   validator against valid, invalid and malformed `PqCommit`s and an unrequested `PqCatchUp`; a
   catch-up reply from the completed round after the pairing lost it; `PqJustification` checks;
   on the test network, a `Required` set finalizes with a valid `FRNQ` beside every stored `FRNK`,
   finalizes with one voter of four without $R_i$, stalls with two, and a node that joins 10
   rounds late catches up through a `PqCatchUp`; import under `Required` refuses `FRNK` alone and
   an invalid `FRNQ`, from the block and through sync; a warp proof across a `Required` set needs
   its `FRNQ`, and one without `FRNQ` keeps upstream's encoding; a warp proof crosses a forced
   change listed as a hard fork and stops at an unlisted one; warp sync stores the justifications
   of its blocks, and gap sync records their set changes, forced ones at `median_last_finalized`;
   across a fork of a `Shadow` and a
   `Required` signal, the finalized `Shadow` one is enacted and finality goes on with a voter
   without $R_i$ (R6). Rehearsal R3.
8. Reports under Phase 2 (§4.5): `PqEquivocationProof`, `check_pq_equivocation_proof` and the two
   `GrandpaPqApi` methods; `RejectInPqMode`, `PqKeyOwnerProof`, `PqKeyOwnerProofSystem`,
   `EquivocationReportSystem` and the two report calls in `pallet-grandpa-pq`; the node's report
   from the pairing. The kitchensink wraps `pallet_grandpa`'s report system in `RejectInPqMode`
   and gets `pq_tx report-grandpa` / `report-grandpa-pq` and `pq-net.py offences`. Tests, on the
   kitchensink runtime: a classical report refused under `Required` (signed and in the pool) and
   taken under `Shadow`; a PQ report taken under `Required` from the local pool only; swapped
   $\rho$ refused; $R_i$ of another validator refused; a classical then a PQ report of one
   equivocation are one offence. In the client, the pairing yields both $\rho$ of an equivocation
   and the proof built from them checks. Rehearsal R7.
9. Polymesh branch (§10). `Cargo.toml` adds `pallet-pq-seal`, `pallet-grandpa-pq`,
   `sp-consensus-pq-seal` and `sc-consensus-pq-seal`, and every SDK dependency moves to the SDK
   branch `pqc-parallel-consensus`. The
   three runtimes get `PqSeal` (index 24) and `GrandpaPq` (45), the §5 `SessionKeys` with
   `AddPqSessionKeys`, the BABE `PqKeyOwnerProof` report system, `RejectInPqMode` for BEEFY (seal
   phase) and GRANDPA (set phase), the heartbeat PQ signature following the seal phase,
   `PqSealApi`, `GrandpaPqApi`, and `spec_version` 8_002_011. The node wraps BABE import and the
   proposer with the seal, registers `/grandpa-pq/1` and passes `GrandpaParams::pq`. Chain specs
   carry the three PQ keys; the CI and develop `local` specs gain Dave as a fourth validator, with
   the `pallet_validators` genesis cap ported. Weights: the BABE report counts the second membership
   proof and the two PQ seal checks; the heartbeat and `report_pq_equivocation` came in step 11. Tests: `AddPqSessionKeys` (`pq_upgrade_test`); on the CI `local` genesis with
   WASM (`src/pq_tests.rs`), BABE, BEEFY and GRANDPA reports by phase, both PQ key-owner proofs
   from the runtime APIs, and reports across a key rotation. Scripts: `scripts/pq-local-net.sh`,
   `pq-insert-keys.py`, `pq-session-keys.py`, `examples/pq_tx.rs`; the SDK's `pq-net.py` drives the
   net with `PQ_BIN`, `PQ_TOOL` and `PQ_SESSION_KEYS`. Rehearsal P1.
10. BABE override and exemptions (§8): `SealOverrides` and `Exemptions` in
    `sc-consensus-pq-seal`, `PqSealBlockImport::new` taking them; the flag and the extension in both
    nodes; chain ops pass no override. Tests: an invalid and a missing seal accepted and counted
    under `Required` with the override; a listed block accepted without a valid seal under
    `Required`, one listed under another number rejected; the extension's JSON. `pq_tx`
    `grandpa-note-stalled` and `pq-net.py grandpa-stall` came with R1. Rehearsal R4b.
11. Release preparation. README section "Post-quantum consensus": the local net, `pq-net.py`
    phase commands, and both recoveries. `pallet_grandpa_pq` gets the `check_pq_equivocation_proof`
    benchmark and `WeightInfo::report_pq_equivocation` becomes a provided method over it.
    Polymesh weights from the develop runtime with `runtime-benchmarks`, `-s 100 -r 5`, on an Apple
    M3 Max: `pallet_grandpa_pq` (146 µs) and `pallet_im_online` (§3). The other weight files come
    from the AMD EPYC bench host, so both need a rerun there before a release. `.metadata`
    snapshots for `8002011` of the three chains. Clippy with the CI flags and the integration suite
    without `revive_*` (no eth-rpc), results in §12.1.
12. Node and runtime costs. `pallet-pq-seal` seal keys in maps by authority index. `FRNQ` in the
    finality commit through `BlockImportOperation::append_justification`, replacing
    `Finalizer::append_justification`. `grandpa_pq_latest_justified` in place of
    `grandpa_pq_best_justification`, and warp proofs from a Phase 2 set ending there. Tests: a
    smaller session set removes trailing seal keys; the database stores an appended justification
    with the finality and refuses one for a block the operation does not finalize or of an engine
    already there; a warp proof from a `Required` set ends at the latest PQ-justified block and
    verifies; on the test network the pointer names the latest block stored with `FRNQ`.
    Light clients: the `FRNQ` check as `sp_consensus_grandpa::pq::verify_justification`, which
    the client calls with its index cache, and `verify_justification_for_set`; `FRNQ` after the
    encoded `FinalityProof`. Test: a proof of a block of an earlier set carries that set's `FRNQ`,
    one of the latest `Required` set comes from the latest PQ-justified block, and the proof
    alone still decodes. `seal_key` through the compiled wasm executor
    (`seal_key_wasm_call_time`, Apple M3 Max, median of 2,000 calls): 200 µs at $N = 4$ and
    206 µs at $N = 100$, against 152 µs for `Core_version` in the same run. Decoding the whole
    set added 107 to 124 µs at $N = 100$ before.

## 12. Rehearsals

Polymesh `ci-runtime` from a `develop` chain unless noted, 4 validators, ML-DSA-65 and then
FN-DSA-512. `pq-attack` builds: seal and `PqVote` PQ signatures with one flipped byte; heartbeat
PQ signatures untouched. `pq-attack-heartbeat` builds (`sc-keystore`): ML-DSA-65 signatures by
`impq` keys with one flipped byte, seals and votes untouched. Run on: where it has run (§12.1), kitchensink being the SDK `local`
preset; Not run where it has not.

| # | Run | Expect | Run on |
|---|---|---|---|
| R1 | Steps 1 to 4 of §6 | No error lines; every block sealed; counters at zero; finality 2-3 blocks behind | Polymesh |
| R2 | Phase 1, one validator on `pq-attack` | Every block kept, finality unchanged, its index in the seal and vote failure counters | kitchensink |
| R3 | GRANDPA Phase 2, two of four on `pq-attack` | Finality stalls; `force_phase(Shadow)` resumes it; honest builds and `set_phase(Required)` restore Phase 2; a fresh node full-syncs and checks every set | kitchensink, Polymesh |
| R4a | BABE Phase 2, one author on `pq-attack` | Its slots lost, chain continues | kitchensink |
| R4b | BABE Phase 2, all four on `pq-attack` | Halt; override; `set_phase(Shadow)`; exemption release; a fresh node without the flag syncs | Polymesh |
| R5 | ImOnline Phase 2, one validator without $J_i$ | Unresponsiveness offence unless it authored | Polymesh |
| R6 | Fork across a `set_phase` signal block | Both forks keep their own `PqSetChange`; the finalized one is enacted | Test network, Polymesh |
| R7 | GRANDPA equivocation in Phase 2 | PQ report records an offence; classical-only report refused | kitchensink; forged reports on Polymesh |
| R8 | $N = 100$ across machines, Phases 0, 1, 2, both schemes | GRANDPA traffic, round duration, finality lag, import time; decides ML-DSA-65 vs FN-DSA-512 | Not run |
| R9 | BABE and GRANDPA Phase 2, all four on `pq-attack` | Halt and stall; override restart resumes blocks; `force_phase(Shadow)` resumes finality; `set_phase(Shadow)`; exemption release; a fresh node without the flag full-syncs; honest builds and both `set_phase(Required)` restore Phase 2 | Polymesh |
| R10 | GRANDPA Phase 2, one of four on `pq-attack` | Finality continues on 3 of 4; its index in the vote failure counters | Polymesh |
| R11 | ImOnline Phase 2, validators on `pq-attack-heartbeat` | Heartbeats refused; unresponsiveness offence unless it authored | Polymesh |
| R12 | BABE Phase 2, one author on `pq-attack` until its peers drop it, then on the honest build | It reconnects, imports the chain and authors again; time to rejoin with and without a restart | Polymesh |
| R13 | Warp sync of a fresh node across a `force_phase`, and across a standard change to `Required` | Fails at an unlisted forced change (§7); completes across one listed in `grandpaForcedChanges` on the serving and syncing nodes, and across the `Required` set, checking its PQ justification; a warp-synced, gap-synced node serves warp proofs across both | Polymesh |
| R14 | §6 steps 1 to 6 on a fork of testnet state, its validator count and real stake | As R1; `AddPqSessionKeys` and the first rotations within block weight | Not run |
| R15 | BABE Phase 2 with one validator's seal key missing (`--no-pq-seal`) | Its slots empty, chain continues; `set_keys` makes it author again two sessions later | Polymesh |

R8 needs $N = 100$ validators on separate machines. R14 needs a `try-runtime` feature in the
runtimes and the `try-runtime` CLI for `AddPqSessionKeys` on testnet state, or a forked testnet
chain with its validators for the rest of §6.

### 12.1 Results

Kitchensink `local` preset, 4 validators on one machine, `fast-epochs`, ML-DSA-65. Alice, Bob and
Charlie run the default node, Dave the `pq-attack` build (`pq-local-net.sh --bin-for`). Dave is
BABE authority index 2. Phase changes through `pq-net.py phase`.

- `Off`, blocks #1 to #18: no block sealed, finality 2 behind the head.
- R2, `Shadow`, #19 to #58: every block sealed and kept, Dave's included (5 in the first 30).
  Finality 2 to 3 behind the head. Each honest node counted 7 `invalid` checks, all under
  `authority="2"`, and logged `Accepting block .. in seal phase Shadow: invalid PQ seal` 7 times;
  Dave counted only `valid`. No other warnings or errors.
- R4a, `Required`, from #59: no Dave block in the honest chain (30 blocks, authors 0, 1 and 3).
  Each honest node logged `Error importing block .. invalid PQ seal` for his blocks, and finality
  kept 3 behind the head (#87 at #90) with 3 of 4 voters. Dave's node lost its peers after the
  rejected imports and stopped at its own block #80; its finalized #77 is on the honest chain.

A validator whose seal breaks under `Required` therefore ends up disconnected, not just
unproductive: after the fix it needs its peers back, a restart or the bans expiring.

Step 4 smoke run, same net, all four on the default node, `pq-net.py grandpa-phase` and
`grandpa-force-phase`. No client reads `FRNQ` yet, so this checks the runtime side only.

- Genesis: `GrandpaPqApi::pq_set` = set 0, 4 keys, `Off`. Each node's keystore holds exactly one
  of the 4 `grpq` keys, and PQ index $i$ and GRANDPA index $i$ belong to the same validator.
- A session rotation without a validator change carries neither `FRNK` nor `FRNQ`.
- `set_phase(Shadow)`: #25 carries `FRNK` `ScheduledChange` (delay 0) and `FRNQ` set 1, 4 keys,
  `Shadow`, 7,818 B. `pq_set` moves to set 1 at #25.
- `force_phase(Off, 5, 36)`: #39 carries `FRNK` `ForcedChange` (median 36, delay 5) and `FRNQ`
  set 2. `pq_set` stays at set 1 through #43 and moves to set 2 at #44, where the nodes apply
  the forced change.
- `set_phase(Required)`, no placeholders: #58, `FRNQ` set 3, `Required`.
- Every node followed each set, finality stayed 2 behind the head, no warnings or errors.

Step 5 run: the same four nodes restarted on the step 4 database (GRANDPA aux schema 3) with the
step 5 node, then one fresh chain.

- Upgrade: every node opened the schema 3 database, kept set 3 with `pq: None`, and finalized on
  (#80 at #82).
- `set_phase(Shadow)` at #87: every node logged `Set 4 has post-quantum keys in phase Shadow` when
  it applied the change; client set id, `CurrentSetId` and the `FRNQ` set id are all 4.
- Fresh chain: every node logged `Genesis set has post-quantum keys in phase Off`, from
  `GrandpaPqApi_pq_set`.
- No warnings or errors in either run.

Step 6 run: two fresh chains, the step 6 node on all four with `/grandpa-pq/1` and Prometheus.
GRANDPA voter index 2 and BABE authority index 2 are Dave. Counters are each node's after 135 s in
`Shadow`.

- R1, all four on the default node. Under `Off`, to #10, no PQ vote was counted.
  `grandpa-phase shadow` enacted set 1 in `Shadow` on every node. Each node counted 564 valid PQ
  votes and paired 563 or 564 of them, with no `invalid`, `missing` or `mismatch`. Mean pairing
  delay 1.6 ms. Finality 2 behind the head (#53 at #55).
- R2, Dave on `pq-attack`, seal and GRANDPA both `Shadow`. Each honest node counted 374 valid and
  187 invalid PQ votes: 187 `invalid` and 180 `missing` under `voter="2"`, none under another
  voter, and 17 invalid seals under `authority="2"`. The 7 between `invalid` and `missing` are in
  rounds still in the pairing. Dave's node counted 561 valid PQ votes. Finality 3 behind (#55 at
  #58). Heartbeats are not covered: `pq-attack` does not touch the heartbeat PQ signature.
- No warnings or errors in either run. R8 needs $N = 100$ across machines and is not run.

Step 7 run, R3: one fresh chain, Alice and Bob on the step 7 node, Charlie and Dave on its
`pq-attack` build; BABE stays `Off`. GRANDPA voter indices 0 and 2 are Charlie and Dave.

- `grandpa-phase required` at #11 enacted set 1 in `Required` on every node. Finality stayed at
  #11: 45 s and 105 s later (head #46) every node was still at #11. Alice and Bob counted invalid
  PQ votes only under voters 0 and 2; each attack node only under the other attack node.
- `grandpa-force-phase shadow 5 11`: the forced change applied at #47, set 2 in `Shadow`.
  Finality resumed, #68 at #71 75 s later.
- Charlie and Dave restarted on the step 7 node. `grandpa-phase required` enacted set 3 at #86,
  `grandpa-phase required` again set 4 at #106, and an era change set 5 at #119, `Required` from
  set 4. Finality 2 to 3 behind the head (#103 at #105, #136 at #139). Each node counted 33 to 40
  valid `PqCommit`s by the end.
- `FRNQ`: #106 and #119, finalized by sets 3 and 4, hold `FRNK` (442 B) and `FRNQ` (9,928 B,
  three signatures) on Alice and on Eve. #86, finalized by set 2 in `Shadow`, holds `FRNK` alone
  (§4.4).
- Eve, a fresh non-validator, full-synced from genesis in under 10 s to set 5 and the validators'
  finalized head (#126 at #129), across the forced change and the `Required` sets' justifications.
- No warnings or errors on any of the seven logs, the attack builds' included.

R6 runs on the test network (`phase_of_the_finalized_fork_decides_how_votes_count`), and live on
Polymesh by partitioning the net (below).

Step 8 run, R7: one fresh chain, all four on the step 8 node, BABE `Off`.

- `grandpa-phase required` at #10 enacted set 1 in `Required`.
- `pq-net.py report-grandpa alice`: Bob's signed `Grandpa::report_equivocation` of two forged
  prevotes of Alice in set 1, signed with her ed25519 dev key. Dry run `Module { index: 94, error:
  1 }`, `GrandpaPq::PqEvidenceRequired`; no offence.
- `report-grandpa-pq alice`: the same votes with post-quantum signatures by her `grpq` dev key,
  through `GrandpaPq::report_pq_equivocation`. Dry run `Ok`; offence `grandpa:equivoca` at
  (set 1, round 1300886).
- A fifth node with Alice's keys (`--alice`) joined. Its blocks in Alice's slots gave 37 BABE
  equivocation offences in 6 minutes, reported classically. After 6 minutes Bob, Charlie and Dave
  each detected a prevote equivocation of Alice in set 2 (a session rotation's set, still
  `Required`) and submitted a PQ report built from its pairing; the chain recorded one offence at
  (set 2, round 61). Both Alice nodes logged that they do not report their own equivocation.
- Finality 3 behind the head throughout (#148 at #151). No warnings or errors.

Step 9 run, P1: Polymesh `ci-runtime` `local` chain (2 s blocks, 1-minute sessions), four
validators on the step 9 node, fresh genesis with real PQ keys, so §6 steps 1 to 3 are not
exercised. Counters are each node's, from its own start.

- `Off` to #10: `PqSeal::Phase` and the genesis PQ set `Off`, every validator's three PQ keys
  real.
- `phase shadow` and `grandpa-phase shadow`: set 1 in `Shadow`, every block sealed. After 90 s
  each node counted 375 valid PQ votes, all paired, 37 to 46 valid seals and 20 to 27 valid
  `PqCommit`s; nothing invalid. Finality 2 behind the head (#52 at #54).
- `phase required` and `grandpa-phase required`: sets 2 and 3 (a session rotation) in
  `Required`. After 90 s each node counted 777 to 779 valid PQ votes, 776 to 779 paired, 0 to 2
  `missing`, 68 to 86 valid seals, 54 to 56 valid `PqCommit`s; nothing invalid. Finality 3 behind
  (#97 at #100, #112 30 s later). #90, finalized by set 2, holds `FRNK` (442 B) and `FRNQ`
  (9,928 B).
- `report-grandpa alice`: dry run `Module { index: 45, error: 1 }`, `GrandpaPq::PqEvidenceRequired`.
  `report-grandpa-pq alice`: offence at (set 3, round 1303416). In one of two runs its dry run gave
  `ExhaustsResources`, and the submitted report went into a later block. A GRANDPA report weighs
  about 412 ms of the 1.5 s normal-class budget, the classical one about the same, mostly the
  `MaxNominators` term (1,024) of `pallet_grandpa`'s default report weight.
- No warnings or errors on the four logs. Polymesh prefixes metric names with `polymesh_`, which
  `pq-net.py counters` drops.

R1 on Polymesh, §6 steps 1 to 4 and 6: the same `ci-runtime` `local` chain with genesis runtime R0,
`develop` at `11553b1e` (spec 8_002_010) plus the `pallet_validators` genesis cap so it starts with
four validators, built from a `git archive` of that commit. Every node is on the step 9 binary
N from the start and holds only classical keys (`pq-local-net.sh --classical`).

- R0 on N: no seal, no `GrandpaPqApi`, finality 2 behind the head. `pq-net.py grandpa-stall`
  (`Grandpa::note_stalled`) moved GRANDPA to set 1, as a running chain is past set 0.
- `upgrade` (`set_code` of R1, spec 8_002_011) went in at #41. `AddPqSessionKeys` gave every
  validator placeholder seal, heartbeat and `grpq` keys; `GrandpaPqApi::pq_set` returned the empty
  default, not a set 1 with no keys (the `on_runtime_upgrade` above).
- `rotate` (`author_rotateKeysWithOwner`, `set_keys`): two sessions later every PQ key was real,
  `PlaceholderKeys` 0, and set 3 carried the four real `grpq` keys in phase `Off`.
- `phase shadow`, `grandpa-phase shadow`: sets 4 and 5 in `Shadow`, every block sealed. After 90 s
  each node counted 373 or 374 valid PQ votes, 372 to 374 paired, 0 to 2 `missing`, 36 to 41
  valid seals, 23 to 30 valid `PqCommit`s; nothing invalid.
- `phase required`, `grandpa-phase required`: set 6 in `Required`. After 90 s each node counted 773
  to 775 valid PQ votes, 772 to 774 paired, 1 to 3 `missing`, 80 to 87 valid seals; nothing
  invalid. Finality 3 behind (#246 at #249, #261 30 s later). The change blocks #180 and #205,
  finalized by `Shadow` sets, hold `FRNK` alone (§4.4).
- No warnings or errors on the four logs.

R4b on Polymesh: the `ci-runtime` `local` chain, all four validators on the step 10 `pq-attack`
build (seal with one flipped byte), GRANDPA `Off`.

- `phase required` at #11. Every node rejected the others' blocks (`invalid PQ seal`) and extended
  only its own: 90 s later the heads were #13 to #16 and finality was still at #11.
- All four restarted with `--pq-seal-override`. 45 s later they were on one chain, #31 finalized
  at #29, each node logging `Accepting block .. in seal phase Required under
  --pq-seal-override: invalid PQ seal`.
- `phase shadow`, included by #46; finality 3 behind (#44 at #47).
- The release spec: `build-spec --chain local --raw` plus `pqSealExemptions` with the 19 blocks of
  Alice's best chain whose parent has phase `Required`, #14 to #32.
- Fresh node Eve, honest build, no flag, built-in spec: stopped at #13, rejecting #14 with
  `invalid PQ seal`. Fresh node Ferdie, honest build, no flag, release spec: at the validators'
  head 60 s later (#77, finalized #75), accepting the later blocks' bad seals under `Shadow`.
- The four validators restarted on the honest build with the release spec and no flag: every
  block sealed, finality 2 behind (#102 at #104).
- No warnings or errors other than the seal lines above.

R5 on Polymesh: the `ci-runtime` `local` chain on the step 10 node, Charlie without its `impq`
key, Dave without `impq` and without his BABE key, so Dave never authors
(`pq-local-net.sh --skip-keys`, keys inserted and the nodes restarted on a fresh chain).
Sessions are one minute.

- `Off`, sessions 0 to 2: no unresponsiveness offence; finality 3 behind (#53 at #56).
- `phase shadow`, sessions 3 and 4: Dave's heartbeats, without a PQ signature, were accepted
  (`Accepting heartbeat of authority 2 in phase Shadow: no PQ signature` on the nodes that checked
  them); no offence.
- `phase required` in session 4: the pool refused Dave's heartbeats, which his node kept
  resending (16 `Reporting im-online` lines). `im-online:offlin` offences for Dave in sessions 4,
  5 and 6, none for Charlie, whose authored blocks count as online. Finality 3 behind (#176 at
  #179).
- No warnings or errors. A first attempt inserted Charlie's and Dave's keys after start without
  a restart: their GRANDPA voters never started, finality stayed at #0, block production backed
  off, and the offence counts of that run mean nothing.

R10 then R3 on Polymesh: the `ci-runtime` `local` chain on the step 10 node and its `pq-attack`
build, BABE `Off`. GRANDPA voter indices 0 and 2 are Charlie and Dave.

- R10, Dave alone on `pq-attack`. `grandpa-phase required` enacted set 1 in `Required` by #25.
  90 s later finality was 3 behind (#53 at #56) on 3 of 4 voters. Each honest node counted 125
  `invalid` and 118 `missing` under `voter="2"` only, 250 valid PQ votes all paired, and 9 or 10
  invalid `PqCommit`s (Dave's); Dave counted 375 valid.
- R3, the same database restarted with Charlie and Dave on `pq-attack`. Finality stayed at #53:
  90 s later the head was #93. `grandpa-force-phase shadow 5 53` resumed it, #113 at #115 45 s
  later, set 2 in `Shadow`. Alice and Bob counted `invalid` under voters 0 and 2 only, each attack
  node under the other only.
- All four restarted on the step 10 node, `grandpa-phase required`: set 5 in `Required`, finality
  3 behind (#184 at #187).
- Eve, a fresh non-validator with `--sync full`, reached the validators' finalized head (#206 at
  #209) and set 4 in 45 s, across the forced change. #163, the first block finalized by a
  `Required` set, holds `FRNK` (442 B) and `FRNQ` (9,928 B) on Alice and on Eve.
- No warnings or errors on the nine logs, the attack builds' included.

R9 on Polymesh: the `ci-runtime` `local` chain, all four validators on the step 10 `pq-attack`
build.

- `grandpa-phase required` at #11 enacted set 1 in `Required`, and finality stopped at #12.
  `phase required` then halted blocks: 90 s later every node was on its own block, heads #22 to
  #25, rejecting the others' (`invalid PQ seal`).
- All four restarted with `--pq-seal-override`: 45 s later one chain, head #44, every block
  sealed and accepted under the override, finality still at #12.
- `grandpa-force-phase shadow 5 12`: finality resumed, #61 at #64 40 s later, set 2 in `Shadow`.
- `phase shadow`: finality 3 behind (#81 at #84).
- The release spec lists the 43 blocks of Alice's best chain whose parent has seal phase
  `Required`, #23 to #65. Fresh node Eve, honest build, no flag, built-in spec, `--sync full`:
  stopped at #22, rejecting #23 with `invalid PQ seal`. Fresh node Ferdie, the same with the
  release spec: at the validators' head 60 s later (#115, finalized #112), across the exempt
  blocks and the forced change.
- The validators restarted on the honest build with the release spec and no flag; `grandpa-phase
  required` and `phase required`: set 5 in `Required`, every block sealed, finality 3 behind
  (#179 at #182), Ferdie following. Each node counted 1 to 3 `missing` per voter and nothing
  invalid.
- No warnings or errors other than the seal lines.

With both engines down the order is the override restart first, as `force_phase` needs a block
to carry it, then `force_phase`, then `set_phase(Shadow)` for BABE.

R15 on Polymesh: the `ci-runtime` `local` chain on the step 10 node, Dave started without his PQ
seal key (`--skip-keys dave=pqsl`); his on-chain seal key stays the genesis one. Dave is BABE
authority index 2.

- `Off`: authors 0, 1, 2 and 3 over 20 blocks.
- `phase required`: over 30 blocks authors 0, 1 and 3 only, every block sealed, finality 3 behind
  (#65 at #68). Dave's node logged `Proposing failed: .. Failed to sign: seal key .. not in the
  keystore` 12 times and authored nothing, so it stayed connected.
- `rotate` for Dave alone (`author_rotateKeysWithOwner`, `set_keys`): two sessions later authors
  0 to 3 over 30 blocks (Dave 8), finality 3 behind (#150 at #153), GRANDPA at set 3 after the
  key change.
- No warnings or errors.

R12 on Polymesh: the `ci-runtime` `local` chain, Dave (BABE index 2) on the step 10 `pq-attack`
build, the others on the step 10 node, GRANDPA `Off`. Peers from `system_health`.

- `phase required` at #15: within 10 s Dave had 0 peers (Alice 2) and stopped at #16, after his
  node logged `Same block request multiple times. Banned, disconnecting` 3 times. Alice logged
  `invalid PQ seal` for his blocks.
- Without a restart, `phase shadow`: Dave stayed at 0 peers for 57 s, then had all 3 back and
  Alice's head at 62 s, and his first block on Alice's chain at 73 s.
- `phase required` again: 0 peers within 10 s. Dave alone restarted on the step 10 node: 3 peers
  and Alice's head within 1 s, his first block on Alice's chain at 47 s, every block sealed,
  finality 3 behind (#75 at #78).
- No warnings or errors.

So the fix for a bad seal build is a restart on a good one, and a validator left running reconnects
by itself only once the phase is lowered and the bans expire, about a minute here.

R13 on Polymesh: three fresh `ci-runtime` `local` chains on the step 10 node, a fresh node Eve
with `--sync warp` (debug logs for `sync` and `grandpa` in the split runs).

- Control: after `grandpa-phase shadow` (a standard change), Ferdie warp-synced to the head in
  under 60 s (`Warp sync is complete`, then state sync and block sync).
- `grandpa-force-phase off` then `grandpa-phase required`: Eve stayed at #0 for 120 s, logging
  `Warping, 0 eras synced`.
- Forced change only (`grandpa-force-phase shadow`): Eve stayed at #0 for 90 s and logged `Bad warp
  proof response: bad justification for header: invalid signature for precommit in grandpa
  justification` 8 times, once per proof from each of her 3 peers and the retries.
- Standard change to `Required` only: Eve logged `Verified complete proof`, then imported the
  target block's state and reached the validators' head (#85, finalized #83) and set 1 in 90 s.
- No warnings or errors on the validators.

R13 with `grandpaForcedChanges`, on a node with the list: `grandpa-force-phase shadow 5 8` (set 1
at #8, forced change at #11), then `grandpa-phase required` (set 2, `Required`). The release spec
is `build-spec --chain local --raw` plus one entry, set 1 at #8 with the four authorities from
`GrandpaApi_grandpa_authorities`.

- Validators without the list: Eve (built-in spec) and Ferdie (release spec) stayed at #0, each
  logging `invalid signature for precommit` per proof.
- Validators restarted on the release spec: Ferdie then completed warp sync, as did a new node
  Gina (release spec), each logging `Verified complete proof` and importing the fragments #42 and
  #91 and the target #113. A new node Hal (built-in spec) stayed at #0 and banned peers for
  `Bad warp proof`.
- First run, before the gap sync change: Ferdie and Gina failed to import #11, `Justification
  required when importing an old block with authority set change` (9 times each), gap sync stayed
  at #10, Ferdie's head stopped 22 blocks behind, Gina's finality 37 behind.
- With the change: gap sync completed and both were `Idle` at the validators' head within 2
  minutes, finality 3 behind (#172 at #175), set 3. No import errors.
- A gossiped commit for #86, the first block of set 3, raced its justification import on Gina:
  the classical check passed against set 2, the PQ check then read set 3 and failed, and sync asked
  again. With one read of the set the race reached `assert!(!enacts_change)` after `finalize_block`
  returned `Ok` from its re-finalize path, and Gina panicked. With the assert relaxed (§4.4
  Justifications) Hana and Iris logged `Re-finalized block #ID (85)` once each and carried on.

R13 serving: the release spec run above, then three fresh nodes Gina, Hana and Iris (release spec)
warp-synced from the validators and gap-synced #1 to #82. The validators then stopped, and a new
node Ivy (release spec, bootnodes Gina, Hana and Iris) warp-synced from those three alone. Warp
sync needs 3 peers (`MIN_PEERS_TO_START_WARP_SYNC`), and a non-validator listens on `/ws` only, so
the bootnode addresses end in `/ws/p2p/<id>`. A control run did the same with `grandpa-phase
shadow` in place of `force_phase` and no entry.

- Before the serving change: in both runs the three servers answered every request with `Missing
  required data to be able to answer request` and Ivy stayed at #0 with 3 peers. In the forced run
  with gap sync recording the fragment's set change, the servers had the set changes `[(0, 8),
  (1, 41), (2, 84), (3, 143)]` and no justification at #41, the fragment block.
- With it: Ivy logged `Verified complete proof` in both runs, gap-synced, and was `Idle` at the
  servers' head 90 s after it started, finality 2 behind (#171 at #173) forced, 3 behind control.
- A first control run wrote an entry, set 1 at #7, for a chain with no forced change, and every
  syncing node rejected every proof with `outdated justification`.

R6 live on Polymesh: the `ci-runtime` `local` chain on the step 10 node, fixed node keys.

- Connected to #12, finalized #9. Restarted as two partitions, Alice and Bob, Charlie and Dave,
  each with `--reserved-only` and the other as its one reserved peer: both kept authoring and
  neither finalized past #9.
- Root's `grandpa-phase shadow` through Alice and `grandpa-phase required` through Charlie: #19 on
  each fork, different hashes, carries its own `FRNQ` (7,825 B). 70 s after the split the heads
  were #34 (Alice's fork) and #29 (Charlie's).
- Restarted connected: every node reorged to Charlie's fork, which BABE preferred though shorter,
  and finalized it (#54 at #56 60 s later). Every node logged `Set 1 has post-quantum keys in phase
  Required`; Alice's `Shadow` signal was not enacted anywhere. The next standard change gave set 2,
  still `Required`, finality 2 behind (#69 at #71).
- No warnings or errors on the eight logs.

R11 on Polymesh: the `ci-runtime` `local` chain, Charlie and Dave on the step 10 node built with
`pq-attack-heartbeat`, Dave without his BABE key, so Dave never authors (keys inserted and the
nodes restarted on a fresh chain, as in R5). Sessions are one minute.

- `Off`, sessions 0 to 2: no unresponsiveness offence.
- `phase shadow`, sessions 2 to 4: Charlie's and Dave's heartbeats accepted, the checking nodes
  logging `Accepting heartbeat of authority .. in phase Shadow: invalid PQ signature`; no offence.
- `phase required` in session 4: the pool refused Dave's heartbeats, which his node kept resending
  (13 `Reporting im-online` lines). `im-online:offlin` offences for Dave in sessions 5 and 6, none
  for Charlie, whose authored blocks count as online. Every block sealed, finality 3 behind (#193
  at #196).
- No warnings or errors.

Step 11 checks on Polymesh:

- Clippy with the CI flags (`-A clippy::all -W clippy::complexity -W clippy::perf`), root
  workspace and the SDK crates this branch changes: no warning on a line the branch adds, after
  four SDK fixes. With `-D warnings` the root workspace stops on code from develop
  (`native-crypto/src/lib.rs` a same-type cast, `worker/src/cache/modules.rs` a `&Box`), and the
  local SDK path patch turns the SDK's own warnings into errors, so `-D warnings` goes through the
  clippy arguments.
- `.metadata/polymesh_{dev,testnet,mainnet}/8002011.meta`, from the plain release node on
  `--chain dev`, `testnet-dev` and `mainnet-dev`. Against `8002000`: `PqSeal` (24) and `GrandpaPq`
  (45) added; Babe, Session, Historical and ImOnline changed by this plan; Identity and
  ConfidentialAssets by the account-signature base; Balances `RuntimeHoldReason` loses variants,
  from the SDK base.
- Integration suite on the `ci-runtime` node (`--bob --dev`): 146 run, 144 passed, 3 skipped. The
  2 failures, `multisig_permissions::ms_eth_wallet_signer` and
  `relayer::relayer_eth_account_subsidy`, call eth-rpc on `:8545`, not running (no Docker), as are
  the `revive_*` binaries. `tests/pq_signing.rs`, from the base, compiles after two fixes
  (ambiguous `from_string`, `AccountId` against `AccountId32`) and passes 5 of 5.

## 13. Open risks

- Runtime-side PQ checks go through host functions: heartbeats in Phase 2, `set_keys` proofs of
  possession, report checks. A verifier that differs between node builds splits block execution
  there. Identical builds and the libcrux / RustCrypto differential tests (plan §0.11) are the
  defence; verification in wasm removes it at wasm speed, as `sp-runtime`'s `pq-runtime-verify` feature
  does for account signatures on `polymesh-v8-stable2603-7-pqc`.
- `PendingChange` and `AuthoritySet` gain a field, the main upstream rebase conflict in this plan.
- The warp proof format changes for Phase 2 sets, so warp sync between nodes with and without the
  change fails for those sets.
- After a `force_phase`, warp sync fails for fresh nodes until a release lists it in
  `grandpaForcedChanges` and serving nodes run that release (§7, R13). A wrong entry breaks warp
  sync for every node on that release.
- Serving warp proofs from a warp-synced node needs the import queue change in `sc-consensus`, an
  upstream crate outside GRANDPA (§7).
- Smoldot follows classical finality only (§4.4). The in-repo pieces a light client needs exist;
  smoldot is a separate project.
- GRANDPA traffic at $N = 100$ across machines is unmeasured. At $N = 16$ on one machine the hybrid
  sent 886 KB/s against 24.3 KB/s classical, and it grows faster than $N$ (plan §0.11).
- `grandpa_pq_completed_round` is rewritten at each completed round under Phase 2, about $2N$
  ML-DSA-65 signatures, 661,800 B at $N = 100$ (computed) against the classical votes in
  `grandpa_completed_round`. It is one key, so it does not grow.
- A warp proof from a server in a Phase 2 set ends up to one justification period, 512 blocks on
  Polymesh, behind its best finalized block.
- Upstream changes outside GRANDPA, each a rebase conflict: `BlockImportOperation` gains a
  required method, `JustificationImport` a provided one, and the basic import queue passes a
  block's justifications in one message, so sync gets one result per block in place of one per
  engine.
- A node with `GrandpaParams::pq` = `None` in a Phase 2 set votes and follows commits classically,
  so its votes do not count elsewhere and it finalizes on classical commits. Its block import
  still requires `FRNQ`.
- The node calls `GrandpaPqApi`'s report methods by name. A runtime whose `GrandpaPqApi` predates
  them fails the call, so the equivocation goes unreported with a warning.
- A node with `GrandpaParams::pq` = `None` holds no $\rho$, so under Phase 2 it reports nothing.
- An exemption list names the blocks of one chain, by number and hash. A release built from a node
  that was on another fork at the time lists the wrong blocks; it should come from a node whose
  chain the validators finalized across the override.
- Polymesh's SDK dependencies name the SDK branch `pqc-parallel-consensus`, not
  `polymesh-v8-stable2603-7`, until the PQ consensus crates are merged there.
