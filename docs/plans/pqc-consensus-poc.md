# PQ consensus keys: PoC plan (DRAFT)

**Scope.** What validators sign: block seal, primary-slot VRF, GRANDPA votes, BEEFY, ImOnline,
AuthorityDiscovery. Validator accounts and the `session.set_keys` extrinsic signature belong to the
PQ accounts work
([`pqc-user-signing-keys.md`](https://github.com/PolymeshAssociation/Polymesh/blob/pqc-multisignature-poc/docs/plans/pqc-user-signing-keys.md)).
libp2p peer identity and Noise follow upstream (`PQ_SIGNATURES_RESEARCH.md` §6.9.5).

Two targets, both on the polkadot-sdk branch
[`pqc-consensus-new`](https://github.com/PolymeshAssociation/polkadot-sdk/tree/pqc-consensus-new),
which is [`pqc-upstream`](https://github.com/PolymeshAssociation/polkadot-sdk/tree/pqc-upstream)
plus the consensus work (local clone `/Users/lovesh/dev/polymesh/polkadot-sdk`):
- **Polymesh** (this repo, branch `pqc-consensus`), which depends on that branch (§2.4).
- **Kitchensink** (the standard Substrate node,
  [`substrate/bin/node`](https://github.com/PolymeshAssociation/polkadot-sdk/blob/pqc-upstream/substrate/bin/node/runtime/src/lib.rs)).
The reusable pieces are SDK crates (§2.3).

## 0. Design explainer

This section explains the whole design: what each piece is for, why it has its shape, and what it
does not protect. §1-§7 are the terse spec, repo contents, status and decisions; use them as
reference after reading this.

**Sources.** BABE as specified in the [Polkadot spec, block production](https://github.com/w3f/polkadot-spec/blob/main/docs/sect-block-production.md);
GRANDPA from [Stewart and Kokoris-Kogia, GRANDPA](https://arxiv.org/abs/2007.01560);
ML-DSA from [FIPS 204](https://csrc.nist.gov/pubs/fips/204/final); FN-DSA from the
[Falcon specification](https://falcon-sign.info/); the VRF from
[schnorrkel](https://github.com/w3f/schnorrkel); the hybrid construction from
[RFC 10073](https://www.rfc-editor.org/rfc/rfc10073). Every size below is either computed from
these encodings or measured on the local nets in §6.

### 0.0 Notation

| Term | Meaning |
|---|---|
| CRQC | Cryptographically relevant quantum computer. It runs Shor's algorithm, so it recovers the secret key of any sr25519, ed25519 or ECDSA public key. |
| classical key | An sr25519, ed25519 or ECDSA key. |
| PQ key | An ML-DSA-65 key (default) or FN-DSA-512 key (one feature switches all of them). |
| hybrid key | An ed25519 key and an ML-DSA-65 key used as one key. A hybrid signature verifies only if both halves verify. |
| $N$ | Number of validators, all with equal weight. |
| $V$ | One honest validator the attacker targets. |
| authority index $i$ | Position of a block's author in BABE's authority list for the epoch. BABE writes it into every block. |
| BABE seal | Last digest item of a block, `Seal(*b"BABE", sig)`, an sr25519 signature by the author. |
| PQ seal | Digest item `Seal(*b"pqsl", sig)`, a PQ signature by the author with its key of key type `pqsl`. |
| seal key | A validator's `pqsl` session key. |
| pre-seal hash | Hash of a header with both seals removed. |
| PQ mode | The runtime flag `SealRequired = true`. |

---

### 0.1 What exactly is the threat?

This part pins down what a CRQC can do to consensus and what must stay true when it can.

Consensus is a stream of signatures that validators make with their session keys. Every session
public key is in chain state (`Session::NextKeys`, the BABE and GRANDPA authority lists), so the
attacker does not need to break into a validator's machine. A CRQC takes $V$'s sr25519 public key
from state, computes the discrete log, and holds the same secret $V$ has. The same holds for every
validator and every classical key at once.

For signatures, "harvest now, decrypt later" does not apply the way it does for encryption. A
forged signature matters only if the chain still accepts the classical key when the CRQC exists. So
the goal is a statement about which keys the chain must refuse to trust by then.

The goal (§1 has the full list). An attacker holding the classical secrets of every validator
1. authors no block that an honest node imports,
2. adds no weight to finality,
3. cannot get an honest validator slashed or disabled,

and we know the size, bandwidth and CPU price of making this true.

Validator accounts (stash and controller, which sign extrinsics such as `session.set_keys`) are not
part of this work. §0.10 shows why they are still a hard prerequisite.

### 0.2 What do BABE and GRANDPA sign today?

This part gives the minimum of BABE and GRANDPA needed to see where a forged signature hurts.

**BABE (block production).** Time is cut into slots (3 s on the kitchensink, 6 s on Polymesh) and
slots into epochs. For each slot, BABE decides who may author:

1. **Primary claim.** Each authority evaluates its VRF on `(epoch randomness, slot)` with its
   sr25519 key. It may author if the output is below a threshold. Zero, one or several authorities
   can win a slot.
2. **Secondary claim.** Every slot also has a fixed fallback owner, `hash(randomness, slot) mod N`,
   who authors a secondary block in it unless it won the slot as primary itself
   (`PrimaryAndSecondaryPlainSlots`). Fork choice prefers the chain with more primary blocks.
   Anyone can compute the owner, so secondary slots are public.

The constant `c = (1, 4)` sets the threshold so that a slot has at least one primary winner with
probability $c = 1/4$. Each authority wins independently with probability
$1 - (1 - c)^{1/N}$, so no authority wins with probability $\left((1 - c)^{1/N}\right)^N = 1 - c$.
The local nets saw 35 primary blocks out of 147, which is 23.8%.

A block header carries a **pre-runtime digest** with the claim type, the authority index $i$, the
slot, and for a primary claim the VRF output and its proof. The author then signs the header hash
with its sr25519 key and appends the signature as the last digest item, the BABE seal. An
importing node checks that the seal verifies under authority $i$'s key, and either the VRF proof
and threshold (primary) or that $i$ is the slot's fallback owner (secondary).

**GRANDPA (finality).** BABE can fork. GRANDPA voters vote in rounds, first a prevote and then a
precommit for a block. A block is final once precommits from more than 2/3 of the voters agree on
it or a descendant. With $N$ equal voters the threshold is $N - \lfloor (N - 1)/3 \rfloor$: 3 of
4, 34 of 50, 67 of 100. A **justification** is that set of signed precommits; syncing nodes, light
clients and bridges verify it instead of replaying votes. Each signed precommit holds the target
(32 B hash and 4 B number), the signature, and the voter's public key.

**The other signers.** ImOnline heartbeats (sr25519) say "I am online" once per session; a
validator with no heartbeat and no authored block is reported as unresponsive. BEEFY (ECDSA)
signs commitments for bridges. AuthorityDiscovery (sr25519) signs the network addresses a
validator publishes in the DHT.

So the design question for each signer is: what does a forged signature let the attacker do, and
what is the cheapest change that makes the forgery useless?

### 0.3 Which signer gets which treatment?

This part is the map; each row has its own section below.

| Signer | What a CRQC does with a forged signature | Treatment | Section |
|---|---|---|---|
| BABE seal | Authors a block in $V$'s slot | Kept; a PQ seal is added beside it and required | §0.4 |
| BABE VRF | Cannot win extra slots; learns $V$'s schedule | Kept on sr25519 | §0.5 |
| GRANDPA vote | Finalizes any chain once it holds more than 2/3 of the keys | Hybrid ed25519 + ML-DSA-65 | §0.6 |
| ImOnline heartbeat | Keeps an offline validator looking online | ML-DSA-65 | §0.8 |
| Offence evidence | Slashes and disables $V$ | Checked with PQ seals, or rejected in PQ mode | §0.9 |
| BEEFY, AuthorityDiscovery, Mixnet, libp2p | Misleads bridges or misdirects connections; cannot author or finalize | Out of scope (§3.8) | §0.10 |

**Key idea.** PQ protection goes exactly where a forgery changes which chain is canonical or who
loses stake. Everything else stays classical for now.

---

### 0.4 How does the PQ seal make block authorship quantum-safe?

This part answers how a block proves its author without changing BABE.

**Goal.** Every imported block must carry this statement in a form a CRQC cannot forge: "the
validator that BABE assigns to authority index $i$ for this slot authorized this exact header."
BABE's sr25519 seal already states it; only its key is breakable. So the block carries a second
signature with the same meaning under a PQ key, and nodes refuse blocks without it.

**Why not give BABE a PQ key instead?** BABE's authority key is also its VRF key, and that key is
woven through `sc-consensus-babe`, `pallet_babe` and the node's epoch-change database. There is no
standard PQ VRF to put in its place, and forking BABE means maintaining a fork of the consensus
engine. Aura has no VRF, but switching consensus engines on a live chain is a migration of its own,
and `ShouldEndSession`, `FindAuthor` and offences depend on BABE. Adding a signature beside BABE's
leaves BABE's code untouched.

**How the crates relate.** The PQ seal is BABE-specific, and the dependency runs one way.
`sc-consensus-babe` does not depend on `sc-consensus-pq-seal` and is unchanged. `sc-consensus-pq-seal`
depends on `sp-consensus-babe`. It reads the BABE pre-digest for the slot and authority index, and
`PqSealBlockImport` wraps `BabeBlockImport` and relies on BABE's verifier popping the BABE seal
first. `pallet-pq-seal` also depends on `sp-consensus-babe` and stores seal keys in the validator
order `pallet_babe` receives. The node wires both wrappers in its service (`src/service.rs`;
kitchensink `substrate/bin/node/cli/src/service.rs`). `sc-consensus-grandpa` does not use the PQ
seal. A GRANDPA vote is not a block header and has no digest for a second signature, so GRANDPA
changes its key type to the hybrid instead (§0.6). Another block-authoring engine such as Aura
would need its own pre-digest parsing and import wrapper.

**Authoring**, in `PqSealProposerFactory` (`substrate/client/consensus/pq-seal/src/lib.rs:69`) (a wrapper around the block proposer):

1. BABE's slot worker wins slot $s$ as authority $i$, writes the pre-runtime digest, and asks the
   proposer for a block.
2. The inner proposer builds the block. Its header $H$ has digest `[pre-runtime, runtime items]`.
3. The wrapper calls the runtime API `seal_key(s, i)` (`substrate/primitives/consensus/pq-seal/src/lib.rs:69`) at the parent block and gets $V$'s seal key
   $K$. It signs `TAG || hash(H)` with $K$ through the keystore, where `TAG` is
   `b"substrate:pq-seal"`.
4. It appends `Seal(pqsl, sig)` to $H$.
5. BABE hashes this header, which now includes the PQ seal, signs it with sr25519 and appends
   `Seal(BABE, sig)`.

The block goes out with digest `[pre-runtime, runtime items, PQ seal, BABE seal]`.

**Import**, in `PqSealBlockImport` (`substrate/client/consensus/pq-seal/src/lib.rs:191`), which wraps `BabeBlockImport` (`substrate/client/consensus/babe/src/lib.rs:1115`) and runs after BABE's verifier:

1. BABE's verifier pops the last digest item, its seal, and checks it over the hash of the rest. The
   rest includes the PQ seal, so the sr25519 seal also covers the PQ seal.
2. The wrapper passes the block through untouched when BABE skipped verification. Those are BABE's
   own skip conditions: warp sync (a new node jumping to a recent finalized state proven by
   GRANDPA), a block imported together with its state, and a block in the history gap a
   warp-synced node fills in later.
3. Otherwise it pops the PQ seal if the last remaining item is one, and moves it to
   `post_digests[0]`. `post_digests` is the list of digest items added after execution; BABE put
   its seal there in step 1.
4. It calls `seal_key(s, i)` (`substrate/bin/node/runtime/src/lib.rs:3561`; Polymesh `pallets/runtime/common/src/runtime.rs:1338`) at the parent and verifies the PQ seal over `TAG || pre_seal_hash`.
   A present seal that fails is always rejected. An absent seal is rejected in PQ mode and accepted
   otherwise.
5. The runtime executes the block with neither seal in its header. The stored header puts
   `post_digests` back in order, `[.., PQ seal, BABE seal]`, so it hashes to the same block hash
   as the header that came over the wire.

**Why the PQ seal sits before the BABE seal.** BABE's verifier treats the last item as its seal and
fails otherwise. Putting the PQ seal last would need a wrapper around the verifier, whose fields are
private (`sc-consensus-babe` `lib.rs:983`). Placed first, the PQ seal gets covered by BABE's
signature as a side effect.

**Why move the seal into `post_digests`.** `Executive::final_checks` (`substrate/frame/executive/src/lib.rs:923`) in the runtime requires the
header's digest to match the digest the runtime itself deposited, item for item. A seal the
runtime never deposited would fail that check. Post-digests exist for exactly this: items added
after execution that the runtime never sees.

**Why the skip uses BABE's conditions and not "the last item is a BABE seal".** A peer can insert a
second BABE-looking seal: BABE pops the real one and leaves the fake one last. A skip keyed on a
trailing BABE seal would then skip the PQ check. Execution catches the leftover item, but blocks
imported without execution would be unprotected.

**Which key is $V$'s seal key?** `pallet-pq-seal` (`PqSeal`, pallet index 24 on Polymesh) is a session
handler for the `pqsl` key: `pallet_session` hands it each new session's validators with their
`pqsl` keys. It stores `Authorities` and `NextAuthorities` in the order `pallet_babe`
receives validators, so index $i$ names the same validator in both lists. The runtime API runs on
the parent's state, but the block being checked may start a new epoch: a block whose slot is past
the end of the current epoch rotates the session in its own `on_initialize`, and its author belongs
to the next set. So `seal_key` reads from `NextAuthorities` when
`GenesisSlot != 0 && slot >= current_epoch_start + EpochDuration`, and from `Authorities`
otherwise. The `GenesisSlot != 0` part covers block 1: before it, no genesis slot is recorded and
every slot would look like a next-epoch slot. With 1-minute epochs, the local net crossed several
epoch changes with every block sealed and accepted.

**Turning it on.** `SealRequired` is a storage flag set by root and read at the parent. While it is
off, a present seal is still verified and an absent one is accepted, so validators can load seal
keys before enforcement starts. Once it is on, every block needs a seal. A live chain upgrades
every node binary first, since the PQ runtime imports host functions a classical node lacks, then
adds the `pqsl` key with a `Session::upgrade_keys` migration; §6 has the kitchensink and Polymesh
rehearsals.

**Numbers.** The PQ seal digest item is 3,316 B: 1 B variant, 4 B engine id, 2 B compact length
(3,309 is below $2^{14}$), and the 3,309 B ML-DSA-65 signature. The BABE seal item next to it is
71 B (64 B signature). At one block per 6 s the PQ seals add 47.75 MB per day.

**Key idea.** Every block carries two signatures on the same claim, one classical and one PQ, and
honest nodes require both. A CRQC can produce only the classical one. The seal is therefore hybrid
by composition: no new hybrid type is needed, because BABE's seal is already there.

**Conditions.**
- The guarantee rests on ML-DSA-65 being unforgeable (EUF-CMA) and on `seal_key` returning the
  right key. A wrong `seal_key` at an epoch boundary makes honest blocks fail, which costs
  liveness, not safety.
- A node does not verify the seals of blocks it authored itself (`BlockOrigin::Own`).
- Before PQ mode, a CRQC can still author unsealed blocks in $V$'s slots. The protection begins
  when `SealRequired` is set.

### 0.5 Why is the VRF left classical?

This part answers what a CRQC gains from $V$'s VRF key, given that the VRF picks primary authors.

**The VRF output cannot be ground.** schnorrkel's VRF output for key pair $(sk, pk = sk \cdot G)$
and input $m$ is $out = sk \cdot H(m)$, with a proof of equal discrete logs (DLEQ):
$\log_G pk = \log_{H(m)} out$. DLEQ is a Σ-protocol whose special soundness needs no hardness
assumption. Given two accepting transcripts with the same commitment and different challenges, you
compute an $sk'$ with $pk = sk' \cdot G$ and $out = sk' \cdot H(m)$. If $out \neq sk \cdot H(m)$, no
such $sk'$ exists, so for each commitment at most one challenge has an accepting response.
Fiat-Shamir makes the challenge a hash of the transcript, so a false output passes only with a hash
hit, probability about $Q/q$ after $Q$ queries with $q \approx 2^{252}$ the group order.
[Don, Fehr, Majenz and Schaffner](https://eprint.iacr.org/2019/190) show this kind of Fiat-Shamir
soundness carries over to quantum adversaries. Knowing $sk$ does not help: for fixed $pk$ and $m$,
only one output verifies. So the attacker cannot win slots $V$ did not win.

**What the CRQC does learn.** With $sk$ it computes $V$'s outputs, so it knows $V$'s primary slots
for the current epoch and the next one, since epoch randomness is fixed one epoch ahead. It cannot
author in them, because it has no seal key. It can use the schedule to aim a denial of service at
upcoming authors, or, if it runs validators of its own, to decide which of its own primary blocks to
withhold to bias future randomness. Withholding bias exists classically; this sharpens it.

**Why not switch primary slots off, `c = (0, 1)`?** With only secondary slots, the whole schedule
is public to everyone, not only to the CRQC, and epoch randomness stops taking fresh VRF input. It
blocks nothing the PQ seal does not already block.

**Key idea.** The VRF's job is an assignment nobody can grind and others cannot predict. A CRQC
keeps the first property intact and breaks the second only for itself. Authorization moved to the
PQ seal, so the VRF no longer has to carry it.

### 0.6 Why is GRANDPA hybrid, and how is the hybrid built?

This part answers why votes need a new key type when blocks did not.

**Goal.** A vote counts only if it is signed with a PQ key. A block could carry a second signature
in its digest; a GRANDPA vote cannot. `finality-grandpa` carries exactly one `AuthoritySignature`
per vote, so the vote's signature type itself has to change. `sc-consensus-grandpa` and
`finality-grandpa` are generic over that type; only `sp-consensus-grandpa` fixes it to ed25519.

**Why hybrid and not ML-DSA alone.** ML-DSA is young as deployed code; libcrux, the implementation
`sp-core` uses, shipped two signature-acceptance bugs (research doc §6.11). A hybrid key is
unforgeable while either half is: ed25519 until a CRQC exists, ML-DSA after. The seal got this
property from BABE's seal (§0.4); GRANDPA needs it built into one type.

**The construction** (`sp_core::hybrid::ed25519_ml_dsa65`):

1. Public key $= pk_{ed} \,\|\, pk_{ml}$, which is $32 + 1{,}952 = 1{,}984$ B. Signature
   $= \sigma_{ed} \,\|\, \sigma_{ml}$, which is $64 + 3{,}309 = 3{,}373$ B.
2. Both halves sign the RFC 10073 message representative
   $$M' = \texttt{Prefix} \,\|\, \texttt{Label} \,\|\, \mathrm{len}(ctx) \,\|\, ctx \,\|\, \mathrm{SHA512}(M)$$
   with $\texttt{Prefix} = $ `CompositeAlgorithmSignatures2025`,
   $\texttt{Label} = $ `COMPSIG-MLDSA65-Ed25519-SHA512` and empty $ctx$.
3. $\sigma_{ed} = \mathrm{Ed25519.Sign}(sk_{ed}, M')$ and
   $\sigma_{ml} = \mathrm{MLDSA.Sign}(sk_{ml}, M', \text{context} = \texttt{Label})$.
4. Verification checks both halves against $M'$. Either failing rejects.

**Why sign $M'$ and not $M$.** If each half signed $M$ directly, an attacker could strip the hybrid
signature and present $\sigma_{ml}$ alone as a plain ML-DSA signature on $M$, or pair it with a
different classical half. Because both halves sign $M'$, which names this composite through
$\texttt{Label}$, and the ML-DSA half also uses $\texttt{Label}$ as its FIPS 204 context, neither
half is a valid signature in any other setting.

**Seed and derivation.** A hybrid key comes from one 64-byte seed. The ML-DSA half uses
`key_seed(md65)` and the ed25519 half uses `key_seed(*b"he25")`; each is a blake2 hash of the seed
with its own tag. A CRQC that recovers the ed25519 scalar learns a hash output, not the seed, so it
learns nothing about the ML-DSA half. Derivation from a URI such as `//Alice` is hard-only and uses
its own tag, so the hybrid key's ML-DSA half differs from the plain ML-DSA key derived from the
same URI.

**Switch.** The feature `pq-hybrid` of `sp-consensus-grandpa` swaps the app crypto to the hybrid
type and makes `sign_message` (`substrate/primitives/consensus/grandpa/src/lib.rs:522`) call `Keystore::sign_with(GRANDPA, CRYPTO_ID, ..)`. It changes the
type for the whole build, so only the PQ node and runtime turn it on. `pq-hybrid-fn-dsa` selects
ed25519 + FN-DSA-512 instead.

**Numbers.** A signed precommit grows from $36 + 64 + 32 = 132$ B to $36 + 3{,}373 + 1{,}984 = 5{,}393$
B, 40.9 times larger (`finality-grandpa` `lib.rs:296`). A justification is 46 B (round, target hash and number, two length
prefixes) plus its precommits.

| | Classical | Hybrid ML-DSA-65 |
|---|---|---|
| Justification, $N = 4$ (3 precommits) | 442 B | 16,225 B, measured |
| Justification, $N = 50$ (34 precommits) | 4.5 KB | 183 KB |
| Justification, $N = 100$ (67 precommits) | 8.9 KB | 361 KB |
| Authority list in a session-change digest, $N = 50$ | 2.0 KB | 99.6 KB |

The public key is 37% of each precommit, because every precommit carries its voter's full key.
Referring to voters by index would remove that, but needs a change to `finality-grandpa` and is not
part of this work. With FN-DSA-512 the hybrid key is 929 B, the signature 730 B, and a precommit
1,695 B.

**Checked.** The `pq-attack` node signs votes with the ML-DSA half zeroed. With one honest validator
stopped, finality needed the attacker's vote: it stayed stuck for 75 s, and resumed within a minute
once the same validator ran the honest binary.

**Live switch.** A live chain cannot switch types in place: the authority list in storage, the
`ScheduledChange` digest, stored justifications and the node's GRANDPA database all change
encoding. §3.10 compares two migrations; option (a), a forced change to the hybrid keys at a
session boundary, is built and rehearsed on kitchensink and Polymesh local nets (§6).

### 0.7 How do PQ keys reach the runtime and the keystore?

This part answers what plumbing a new key type needs before any of the above can sign.

The runtime is Wasm and calls the node for crypto through host functions. `pqc-upstream` adds
`<scheme>_verify`, `_sign`, `_generate` and `_public_keys` for ML-DSA and FN-DSA. `pqc-consensus-new` adds
`<scheme>_verify_with_context`, which the hybrid verifier needs for the ML-DSA half, and hybrid
`sign`, `generate` and `public_keys`.

A session key type is declared with `app_crypto!(scheme, KEY_TYPE)`, which needs a `RuntimePublic`
implementation: verify, sign and generate through those host functions.
`sp-application-crypto` gains modules `ml_dsa65`, `fn_dsa512`, `ed25519_ml_dsa65` and
`ed25519_fn_dsa512` providing it. They have to live in the SDK: Rust's orphan rule forbids
implementing the foreign trait `RuntimePublic` for the foreign type `sp_core::ml_dsa65::Public`
from another crate. So the modules sit in `sp-application-crypto` beside `ed25519` and `sr25519`,
and any runtime can declare a PQ session key.

Keys live in the node's normal `LocalKeystore`, which stores each key's secret URI in a file named
after the public key. An ML-DSA public key in hex is 3,904 characters, past the 255-character file
name limit, so `pqc-upstream` names the file by a hash of the key. `Keystore::sign_with` dispatches
on the key's crypto id (`md65`, `fn51`, `em65`, `ef51`), which is how the seal and GRANDPA code
sign without knowing the scheme.

**Caveat for measurement.** `LocalKeystore` re-parses the URI and re-derives the key pair on every
signature. Signing time measured through it includes key generation, which matters most for
FN-DSA. Phase 6 must report signing and key loading separately.

### 0.8 What changes for ImOnline?

This part answers what heartbeats protect and why they got a plain PQ key, not a hybrid one.

`pallet_im_online`'s key type is a runtime parameter, so the change is one line: both runtimes
use `pallet_im_online::ml_dsa65::AuthorityId` (`fn_dsa512` under `fn-dsa`). The `heartbeat`
call takes the signature boxed, so the 3,309 B signature does not grow every `RuntimeCall`. The offchain worker signs each heartbeat through
the ML-DSA sign host function, and `validate_unsigned` (`substrate/frame/im-online/src/lib.rs:494`) verifies it, so a heartbeat included in a
block is one whose signature passed. The local net included heartbeats in blocks.

The stakes are low: a forged heartbeat only hides an offline validator from the unresponsiveness
offence, and cannot make an online validator look offline. The cost is a 3,309 B signature per
heartbeat and `N x 1,952 B` of keys read by each validation.

---

### 0.9 How could a CRQC get an honest validator slashed, and what stops it?

This part answers the third goal: no slash on evidence a CRQC can forge.

**How a report works.** Anyone may submit an equivocation report: two conflicting signed messages
from one key for the same slot or round, plus a **key-ownership proof** that the key belonged to a
given validator in that session. The proof is a membership proof in `pallet_session::historical`'s
per-session trie of session keys, so anyone can build it from public data. If both check out, the
runtime records an offence, which slashes and disables the validator.

**The attack.** With $V$'s sr25519 key, the CRQC signs two different headers for one of $V$'s
slots. That is a valid BABE equivocation, and $V$ is slashed for something it never did. The same
works against GRANDPA with ed25519 votes and BEEFY with ECDSA votes. The PQ seal does not help here
by itself: the report path checks only the classical signatures.

**The fix, per report type, in PQ mode.**

| Report | Evidence checked with | In PQ mode |
|---|---|---|
| BABE | sr25519 seals on two headers | Accepted only with PQ checks 1-3 below |
| GRANDPA, classical | ed25519 votes | Rejected (`RejectInPqMode`) |
| GRANDPA, hybrid | hybrid votes | Unchanged: forging two hybrid votes needs the ML-DSA key |
| BEEFY | ECDSA votes | Rejected (`RejectInPqMode`) |

`RejectInPqMode<T, Inner>` (`substrate/frame/pq-seal/src/equivocation.rs:24`) wraps a report system and refuses every report while `SealRequired`
holds: at submission (`publish_evidence`), in the transaction pool (`check_evidence`) and on
execution (`process_evidence`). Rejecting outright means real equivocations of those kinds go
unpunished in PQ mode. That is the accepted price until those messages carry PQ signatures.

BABE equivocation is too important to leave unpunished, so `PqBabeEquivocationReportSystem` (`substrate/frame/pq-seal/src/equivocation.rs:176`) checks
it with PQ evidence instead. A report is accepted in PQ mode only if:

1. **The PQ key belongs to the offender.** The key-ownership proof becomes
   `PqKeyOwnerProof { babe, pq_key, pq }` (`substrate/frame/pq-seal/src/equivocation.rs:62`): a membership proof for the BABE key, the offender's
   seal key, and a membership proof for that seal key. Both proofs must name the same validator in
   the same session. The seal pallet keeps only the current and next sets, so the historical trie
   is what supplies a past session's key.
2. **Both headers carry valid PQ seals** under `pq_key`, each in the second-to-last position, just
   before the BABE seal.
3. **The two pre-seal hashes differ.**

**Why check 3 is needed (the replay attack).** BABE's own check requires only that the two headers'
full hashes differ, and the full hash includes the BABE seal. Take one genuine block from $V$, with
digest `[pre-runtime, PQ seal σ, BABE seal β]`. The CRQC signs the same header again with $V$'s
sr25519 key and gets a different seal $β'$. sr25519 signing is randomized, and with the secret key
the attacker can pick any nonce anyway. The forged pair has these properties:

- Header 1 is `[pre-runtime, σ, β]` and header 2 is `[pre-runtime, σ, β']`.
- The full hashes differ because $β \neq β'$.
- Both have the same slot and author, and both BABE seals verify.
- $σ$ verifies on both, because it signs the pre-seal hash and the content without seals is
  identical.

Checks 1 and 2 pass, and without check 3, $V$ is slashed for one honest block. With it, the equal
pre-seal hashes reject the report. Check 3 is exactly the right test: $V$'s PQ key signed one
pre-seal hash for that slot. Two different pre-seal hashes, each sealed by $V$'s PQ key, are
equivocation evidence that only $V$ could have produced.

**Conditions.**
- An equivocation from before PQ mode carries no PQ seals, so it cannot be reported once PQ mode
  is on.
- The checks are unit-tested (`pallet-pq-seal` tests, under both ML-DSA and FN-DSA). A runtime-level
  test that a real report records an offence is not written yet (§4).

### 0.10 What can the attacker still do?

This part is the threat model after the changes, kitchensink in PQ mode.

| The CRQC tries to | Result | How we know |
|---|---|---|
| Author in $V$'s slot | Rejected: no valid PQ seal | Local net: `invalid PQ seal`, attacker disconnected |
| Win slots $V$ did not win | Impossible: VRF output is unique (§0.5) | Argument |
| Finalize a chain | No weight: votes with a bad ML-DSA half are ignored | Local net: finality stalled with the attacker as needed voter |
| Slash $V$ with a forged BABE equivocation | Rejected by checks 1-3 (§0.9) | Unit tests |
| Slash $V$ with forged GRANDPA or BEEFY evidence | Hybrid GRANDPA votes cannot be forged; BEEFY reports are rejected | Argument; `RejectInPqMode` unit tests |
| Learn $V$'s primary slots in advance | Yes, current and next epoch | Argument |
| Forge $V$'s heartbeat | No | Design |
| Forge $V$'s AuthorityDiscovery records | Yes: misdirects peers' connections to $V$ | Out of scope |
| Call `session.set_keys` from $V$'s classical account | **Yes**: installs its own PQ session keys, effective next session, and all of the above falls for $V$ | Out of scope; needs PQ accounts |

The last row is the critical dependency. A session key proves possession of itself (the PQ proof
of possession), not authorization; authorization comes from the account that signs `set_keys`.
Consensus keys are only as quantum-safe as the stash and controller accounts that can replace them,
which is the PQ accounts work ([`pqc-user-signing-keys.md`](https://github.com/PolymeshAssociation/Polymesh/blob/pqc-multisignature-poc/docs/plans/pqc-user-signing-keys.md)).

### 0.11 What does it cost?

This part collects the price. Sizes are measured on the local net where marked, otherwise computed
from the encodings. Times are criterion medians on an Apple M3 Max, native code; the runtime
verifies through host functions, so the native numbers apply to it too. $t = N - \lfloor (N-1)/3
\rfloor$ is the number of precommits a justification carries.

**Sizes.** The seal and heartbeat columns use the plain PQ scheme; the GRANDPA rows use the hybrid.

| Item | Classical | ML-DSA-65 | FN-DSA-512 | Source |
|---|---|---|---|---|
| PQ seal digest item | none (BABE seal 71 B) | 3,316 B | 673 B | Measured (ML-DSA) |
| PQ seal bytes per day, 6 s blocks | none | 47.75 MB | 9.69 MB | Computed |
| Heartbeat signature | 64 B | 3,309 B | 666 B | Encoding |
| GRANDPA authority id | 32 B | 1,984 B | 929 B | Encoding |
| Signed precommit (target, signature, id) | 132 B | 5,393 B | 1,695 B | Measured (ML-DSA) |
| Justification, $N = 4$ | 442 B | 16,225 B | 5,131 B | Measured |
| Justification, $N = 16$ | 1,498 B | 59,369 B | 18,691 B | Computed |
| Justification, $N = 50$ | 4,534 B | 183,408 B | 57,676 B | Computed |
| Justification, $N = 100$ | 8,891 B | 361,378 B | 113,612 B | Computed |
| `ScheduledChange` digest item, $N = 100$ | 4,014 B | 199,216 B | 93,716 B | Computed |
| Signed votes received per round, $N = 100$ | 26,334 B | 1,068,012 B | 335,808 B | Computed |

The `ScheduledChange` item is in the header of a block that changes the validator set. Votes per
round count $2(N-1)$ signed messages (a prevote and a precommit from every other validator),
without gossip framing.

**Raw signature times** (`sp-core` bench `consensus/*`, 64-byte message; key from seed averaged
over 64 seeds).

| Scheme | Key from seed | Sign | Verify |
|---|---|---|---|
| ed25519 | 9.8 µs | 10.2 µs | 28.4 µs |
| sr25519 | 10.2 µs | 12.7 µs | 35.0 µs |
| ML-DSA-65 | 51.3 µs | 187 µs | 43.1 µs |
| FN-DSA-512 | 3.04 ms | 176 µs | 15.7 µs |
| ed25519 + ML-DSA-65 | 60.1 µs | 177 µs | 71.6 µs |
| ed25519 + FN-DSA-512 | 2.89 ms | 184 µs | 45.6 µs |

The `sp-core` features `pq-simd128` and `pq-simd256` select libcrux's runtime-dispatched NEON and
AVX2 backends. Both are off by default, so every build verifies with the portable backend. On
Apple silicon the NEON backend measured no verify change (42.7 µs against 42.1 µs portable for
ML-DSA-65), since only the Keccak and sampling paths are vectorized there. The AVX2 backend
compiles for x86_64 but no test or bench has run it. libcrux 0.0.13 has no precomputed-verify API
and re-expands $\hat A$ on every verification; RustCrypto `ml-dsa` 0.1.3 keeps $\hat A$, $\mathrm{NTT}(2^d
t_1)$ and $tr$ in its `VerifyingKey` (open items below).

**Keystore signing** (`sc-keystore` bench `sign`, `LocalKeystore::sign_with` on a key stored as a
phrase, as `author_rotateKeys` stores it). Every call used to re-derive the pair: BIP39 phrase to
seed (about 0.75 ms for every scheme), then key generation, then signing. The PQ `derive` used to
run key generation a second time for an empty derivation path; it now returns the pair unchanged.
`LocalKeystore` now caches derived pairs by (key type, pair type, public key, phrase hash), so a
repeat signature pays only the phrase file read and signing; the phrase hash keeps a replaced key
file from being served stale.

| Scheme | Before the `derive` fix | After | With pair cache |
|---|---|---|---|
| ed25519 | 754 µs | 761 µs | 11 µs |
| ML-DSA-65 | 979 µs | 937 µs | 172 µs |
| FN-DSA-512 | 9.23 ms | 5.05 ms | 171 µs |
| ed25519 + ML-DSA-65 | 1.02 ms | 962 µs | 183 µs |
| ed25519 + FN-DSA-512 | 9.45 ms | 5.19 ms | 184 µs |

The first two columns are criterion medians on an Apple M3 Max; the pair-cache column is the same
bench on Apple silicon after the change, where signing itself is now the whole cost (raw sign is
177–187 µs for every PQ scheme above). FN-DSA key generation time depends on the seed (rejection
sampling); the fixed dev phrase gives a slower key than the 64-seed average.

**Justification signature checks** (`sp-consensus-grandpa` bench `justification`:
`check_message_signature` on $t$ precommits).

| $N$ | $t$ | Classical | ed25519 + ML-DSA-65 | ed25519 + FN-DSA-512 |
|---|---|---|---|---|
| 4 | 3 | 87 µs | 209 µs | 132 µs |
| 16 | 11 | 320 µs | 772 µs | 481 µs |
| 50 | 34 | 971 µs | 2.37 ms | 1.52 ms |
| 100 | 67 | 1.91 ms | 4.70 ms | 2.97 ms |

**Per-block overhead.** Polymesh mainnet parameters: 6 s slots (14,400 blocks a day), 10 MiB
maximum block length, 4-hour epochs, a justification stored every 512 blocks
(`GRANDPA_JUSTIFICATION_PERIOD`) and at every authority-set change; $N = 100$ validators. Sizes
from the tables above; GRANDPA traffic and verification scale linearly in $N$.

| Per block or round | Classical | ML-DSA-65 | FN-DSA-512 |
|---|---|---|---|
| Header (about 100 B fixed fields plus digest) | about 230 B | about 3,550 B | about 900 B |
| Seal bytes per day / per year | none | 47.75 MB / 17.4 GB | 9.69 MB / 3.5 GB |
| Seal against the 10 MiB block length | none | 0.032% | 0.006% |
| Author: seal signature through the keystore (pair cache) | none | 0.17 ms | 0.17 ms |
| Import: seal check (one PQ verify) | none | 43 µs | 16 µs |
| GRANDPA votes received per node | 4.4 KB/s | 178 KB/s | 56 KB/s |
| GRANDPA: verify $2(N-1)$ votes per round | 5.6 ms | 14.2 ms | 9.0 ms |
| GRANDPA: sign 2 votes per round (keystore, pair cache) | 0.02 ms | 0.37 ms | 0.37 ms |
| Stored justifications per day | 0.25 MB | 10.2 MB | 3.2 MB |
| Warp-sync proof per set change (justification + `ScheduledChange`) | 13 KB | 561 KB | 207 KB |
| Heartbeat signatures per session | 6.4 KB | 331 KB | 67 KB |

The header does not count against the block length limit, so the seal costs bandwidth and storage,
not extrinsic capacity. In time, the largest PQ item per slot is GRANDPA vote verification:
14.2 ms in a 6 s slot (0.24%), which is spread over the round as votes arrive. The seal adds one
keystore signature to proposing and one verify to import; each also makes one runtime call
(`seal_key`, which returns `SealRequired` with the key). Through the node's compiled wasm executor
on the CI `local` state at block 1, Apple M3 Max, median of 2,000 calls, with $N$ keys in both
`Authorities` and `NextAuthorities` (`seal_key_wasm_call_time` in Polymesh `src/pq_tests.rs`):

| `seal_key` | $N = 4$ | $N = 100$ |
|---|---|---|
| Slot in the current epoch (`Authorities`) | 398 µs | 505 µs |
| Slot past the current epoch (`NextAuthorities`) | 396 µs | 520 µs |

`Core_version` on the same state takes 398 µs, so at $N = 4$ the call costs what any runtime call
costs, and decoding the whole key set (open items below) adds 107 to 124 µs at $N = 100$. Absolute
times move with machine load: a run on a loaded machine gave 589 and 773 µs on the current set
against 586 µs for `Core_version`. A full node grows by the
seal bytes per day plus the stored justifications; an archive node keeps both forever.

**Verification paths.** Gossip votes, commit messages and catch-up messages verify against the
current set only (`is_valid_message_signature_with_buffer` in `sp-consensus-grandpa`), so a bad
signature costs one verify. Justification import keeps the retry with the previous set id, so an
invalid precommit there costs two. The runtime verifies a hybrid signature in one host call
(`ed25519_ml_dsa65_verify`, `ed25519_fn_dsa512_verify` in `sp-io`). ImOnline's `validate_unsigned`
decodes every id in `Keys` to read one, and the whole list is in the storage proof (the
$1{,}952 k$ B term in the heartbeat benchmark below); a per-index map would read and prove one id
and needs a migration (TODO in `pallet-im-online`).

PQ account signatures (the PQ accounts work in polymesh-api's `polymesh-signatures`) verify in
wasm through `DefaultPqVerifier`, so libcrux's ML-DSA verifier and `fn-dsa-vrfy` are compiled into
the runtime. Host verification is parked. The local polymesh-api clone has an uncommitted branch
`pq-host-verify` at `06cb747` (the commit Polymesh's lock pins) with a `pq-host-verify` feature,
under which `DefaultPqVerifier` calls the `sp_io` host functions `ml_dsa65_verify_with_context`,
`ml_dsa87_verify_with_context` (added to the SDK) and `fn_dsa512_verify_with_context`, and a
`PurePqVerifier` that verifies in wasm under every feature set. The host functions run the same
libcrux 0.0.13 and `fn-dsa-vrfy` 0.4 code with the same 255-byte context limit. Wired into
Polymesh, the develop runtime had no ML-DSA or FN-DSA code left and an equivalence test of both
paths passed on valid, altered and malformed inputs for all three schemes. Polymesh is not wired
to it: the wiring needs a `[patch."https://github.com/PolymeshAssociation/polymesh-api"]` entry
pointing at the clone (a `[patch.crates-io]` entry does not apply to a git dependency) and the
feature plus `sp-io`'s `ml-dsa-65`, `ml-dsa-87` and `fn-dsa-512` in `primitives`.

**GRANDPA message size limit.** A catch-up message carries every prevote and precommit of the last
completed round, at most two of each per voter. With the classical 1 MiB notification limit a
hybrid ML-DSA catch-up stops fitting at $N = 98$ (1,078,600 B at $N = 100$), a hybrid FN-DSA one
at $N = 310$, and a commit at $N = 194$ and $N = 618$. `sc-consensus-grandpa` sizes the limit as
`MAX_NOTIFICATION_SIZE`: at least 1 MiB, and room for a catch-up from `MAX_CATCH_UP_VOTERS` (256)
voters that each equivocated once in both phases. That is 1 MiB classical, 5.31 MiB hybrid ML-DSA
and 1.70 MiB hybrid FN-DSA. Every node checks inbound notifications against its own limit, so all
nodes of a network need the change; the integration test `tests/notification_size.rs` checks the
bound under each key type.

**Open performance items.** Found in code, not built. Sizes are for $N = 100$ with hybrid ML-DSA,
computed, not measured.

| Item | Cost | Possible change |
|---|---|---|
| `write_voter_set_state` re-encodes the last two completed rounds with all their votes, and the voter list, at proposed, prevoted, precommitted, completed and concluded | About 2.4 MB per write, about 10 MB per round against 0.25 MB classical | Store completed rounds under their own key, written at completion only |
| `write_concluded_round` stores every concluded round's votes under `grandpa_concluded_rounds` ++ round number and never deletes them; nothing reads them. Round numbers restart with each authority set, so a node keeps one set's worth ([#13287](https://github.com/paritytech/polkadot-sdk/issues/13287)) | About 1.08 MB per round against 26 KB classical. Mainnet runs about 4.2 rounds per block and changes set about daily, so about 63 GB per node against 1.6 GB classical | Parked: backport upstream's removal of the write, [polkadot-sdk#14045](https://github.com/paritytech/polkadot-sdk/pull/14045) (in `stable2612`; this fork is on `stable2603`). Records already on disk stay |
| `update_best_justification` rewrites the best justification on every finalized block | 361 KB per finalization against 8.9 KB classical | Write it less often, or point at the stored justification |
| `pallet_pq_seal::seal_key` decodes the whole seal key set to return one key, on every proposed and imported block (TODO in `pallet-pq-seal`) | 195 KB decoded in wasm per call (FN-DSA 90 KB) | A per-index storage map (migration), or a client cache by epoch and authority index |
| A precommit is verified as a gossip vote and again inside the commit (`check_compact_commit`); catch-up re-verifies seen votes | About 67 hybrid verifies, 4.8 ms, per commit | A cache of verified (set id, round, message, signature, id) |
| Per-key verify state | ML-DSA-65 verify with a cached RustCrypto `VerifyingKey` 26.5 µs, against 69 µs decoding the key each time and 50 µs for libcrux (scratch bench, minimum of 40 runs, loaded machine) | Cache decoded verifying keys per authority in the native host functions; keep the libcrux/RustCrypto differential tests passing |
| Justification, warp-sync and catch-up checks verify their votes one after another | $t$ verifies per justification on one core | Verify in parallel |
| The authority id is in every vote (37% of a precommit) | See the vote and justification sizes | Refer to voters by index (`finality-grandpa` wire change) |
| `KeyOwner` in `pallet-session` uses `Twox64Concat` over the raw public key | About 2 KB storage keys per ML-DSA or hybrid session key | Hash the key (migration) |
| The FN-DSA hybrid verifies ed25519 (28.4 µs) before FN-DSA (15.7 µs) | A bad signature costs the slower half first | Verify FN-DSA first |
| BABE's `check_equivocation` stores sealed headers | +3,316 B per slot in the aux rotation | None needed; the seal is the equivocation evidence |
| Keystore signing reads the key file and hashes the phrase; listing PQ public keys opens every key file | About 11 µs per signature; one directory read per ImOnline offchain run | Cache the phrase hash by file modification time |
| The runtime wasm links PQ verification: Polymesh verifies PQ account signatures in wasm through `polymesh_signatures::DefaultPqVerifier`. The kitchensink genesis presets also derive PQ dev keys from seeds in wasm, as upstream does for sr25519 | Wasm size, and wasm-speed verification of PQ account signatures | Host verification, parked (above) |

**ML-DSA-65 vs FN-DSA-512.** FN-DSA is 3.2 times smaller per vote and justification, 2.1 times
per authority id (so per `ScheduledChange`) and 4.9 times in the seal, and its hybrid verifies 36%
faster. Raw signing costs the same. Key generation is 48 to 59 times slower, and the keystore used
to pay it on every signature: 5.19 ms per hybrid FN-DSA vote against 0.96 ms for hybrid ML-DSA,
and 5.05 ms per plain FN-DSA seal against 0.94 ms for plain ML-DSA. Per 6 s block that is one seal
signature for the author and two or three vote signatures per validator, so neither scheme's
signing time limits block production. The pair cache removes the key generation and the phrase
stretching from signing (table above), leaving one raw signature per seal or vote.

**Local nets** ($N$ validators on one Apple M3 Max, 3 s slots; `pq-measure.py metrics` over 120 s
from each node's Prometheus endpoint after 60 s of warm-up, mean of the $N$ nodes, two runs per
build at $N = 8$ and 16). The classical column runs the `pqc-upstream` node and runtime; the PQ
columns run the kitchensink with hybrid GRANDPA and 1-minute epochs. At $N = 4$ the spec is `local`
(`pq-local-net.sh --prometheus`). Above 4 it is `local` extended to $N$ stakers, each node's session
keys from `author_rotateKeys` through `pq-session-keys.py`, nodes started with the
`pq-local-net.sh` arguments. Finality lag is best minus finalized height, sampled every second on
every node; round duration is the window over the number of GRANDPA rounds.

| Per node | $N$ | Classical | ed25519 + ML-DSA-65 | ed25519 + FN-DSA-512 |
|---|---|---|---|---|
| Block verification and import, mean | 4 | 2.71 ms | 3.13 ms | 2.55 ms |
| | 8 | 2.47 ms | 3.01 ms | 2.96 ms |
| | 16 | 2.36 ms | 3.43 ms | 2.84 ms |
| GRANDPA notifications sent per round | 4 | 4.2 KB | 149 KB | 47 KB |
| | 8 | 14.0 KB | 500 KB | 161 KB |
| | 16 | 32.8 KB | 1,201 KB | 380 KB |
| GRANDPA notifications sent per second | 4 | 3.1 KB/s | 110 KB/s | 35 KB/s |
| | 8 | 10.4 KB/s | 371 KB/s | 120 KB/s |
| | 16 | 24.3 KB/s | 886 KB/s | 280 KB/s |
| Justification, $t$ precommits / largest seen (its precommits) | 4 ($t = 3$) | 442 / 574 B (4) | 16,225 / 21,618 B (4) | 5,131 / 6,826 B (4) |
| | 8 ($t = 6$) | 838 / 1,102 B (8) | 32,404 / 43,190 B (8) | 10,216 / 13,606 B (8) |
| | 16 ($t = 11$) | 1,498 B | 59,369 / 75,548 B (14) | 18,691 B |
| Finality lag, mean (max) | 4 | 2.46 (3) blocks | 2.52 (4) blocks | 2.46 (3) blocks |
| | 8 | 2.32 (3) blocks | 2.42 (3) blocks | 2.53 (3) blocks |
| | 16 | 2.41 (3) blocks | 2.30 (3) blocks | 2.48 (3) blocks |
| GRANDPA round duration | 4, 8, 16 | 1.34–1.36 s | 1.35–1.36 s | 1.35–1.36 s |

The $N = 4$ import, traffic and justification rows are from earlier runs; one later run per build
reproduced the traffic and justifications within 1%, gave 2.46, 2.94 and 2.62 ms for import, and
gave the $N = 4$ lag and round rows. Traffic of the two runs at $N = 8$ and 16 agrees within 2%;
import time within 0.18 ms, except 3.23 and 3.62 ms for ML-DSA-65 at $N = 16$.
The import times differ by more than the seal's one verify (16 to 43 µs), and FN-DSA imports
faster than classical at $N = 4$, so the row compares runtimes, not the seal. GRANDPA traffic is
36, 36 and 37 times the classical traffic for ML-DSA-65 at $N = 4$, 8 and 16, and 11, 12 and 12
times for FN-DSA-512, against 40.9 and 12.8 times for one signed vote; it grows faster than $N$
because every node relays to every peer. Each justification precommit adds 132, 5,393 and 1,695 B,
as computed. Finality lag and round duration do not move with $N$ or the scheme: rounds are paced
by GRANDPA's gossip timer, and vote verification on one machine does not reach it. The 16 nodes of
a net used under 1.4 cores of 16 in total, and no node logged an error line.

**Runtime benchmarks** (kitchensink ML-DSA-65 runtime, `benchmark pallet --steps 10 --repeat 20`,
compiled wasm): `pallet_session::set_keys` 290 µs with 8 reads, 8 writes and a 2,633 B proof;
`pallet_im_online::validate_unsigned_and_then_heartbeat` $88.4 + 1.60 k$ µs with a
$363 + 1{,}952 k$ B proof, $k$ the number of ImOnline keys. Polymesh's committed sr25519 weights
(AMD EPYC-Milan) are 293 µs and $98.9 + 0.036 k$ µs.

The Polymesh develop runtime, same settings, on an idle Apple M3 Max. The classical column is
`develop` at the merge base `5823de6d`; the PQ columns are `pqc-consensus` with `pq-hybrid` and with
`pq-fn-dsa`. Two passes agreed within 1%.

| Benchmark | Checks | Classical | ed25519 + ML-DSA-65 | ed25519 + FN-DSA-512 |
|---|---|---|---|---|
| `pallet_grandpa::check_equivocation_proof` | Two vote signatures | 56 µs | 145 µs | 90 µs |
| `pallet_babe::check_equivocation_proof` | Two sr25519 header seals | 62 µs | 62 µs | 62 µs |
| `pallet_pq_seal::check_equivocation_pq_seals` | Two PQ header seals | none | 94 µs | 37 µs |
| `pallet_session::set_keys` | Session key proofs | 167 µs, 648 B proof | 305 µs, 2,583 B proof | 208 µs, 1,602 B proof |
| `pallet_im_online::validate_unsigned_and_then_heartbeat` | One heartbeat signature | $69.4 + 0.017 k$ µs, $329 + 32 k$ B proof | $112 + 1.54 k$ µs, $329 + 1{,}952 k$ B proof | not run |

At $k = 1$ the heartbeat takes 46 µs classical and 66 µs ML-DSA-65; the $k$ term is decoding the
whole `Keys` list. An earlier pass of the same `pq-hybrid` binary on a loaded machine gave 200, 82
and 129 µs for the first three rows and $89.3 + 1.69 k$ µs for the heartbeat, about 1.35 times the
idle values; the kitchensink figures above and its classical 68 and 75 µs come from that pass. A
GRANDPA report's proof check costs 2.6 times the classical one with ML-DSA-65 and 1.6 times with
FN-DSA-512. A BABE report in PQ mode checks the PQ seals of both headers
(`PqBabeEquivocationReportSystem`) and two membership proofs (`PqKeyOwnerProofSystem::check_proof`:
the BABE and the `pqsl` key), against one classically.

Applied in Polymesh: `pallets/weights/src/pallet_im_online.rs` from the loaded heartbeat pass
($84 + 1.87 k$ µs); `pallets/weights/src/pallet_babe.rs` (hand-written) doubles the membership-proof
term and adds 129 µs, the loaded ML-DSA-65 value, for every build; `pallet_grandpa` uses
`polymesh_weights::pallet_grandpa::SubstrateWeight` in all three runtimes, whose proof-check term
follows the GRANDPA key length: 95 µs (the upstream ed25519 value), 145 µs for ed25519 + ML-DSA-65,
90 µs for ed25519 + FN-DSA-512, and a compile error for any other key type. The PQ terms are M3 Max
times while the classical term is the upstream reference-machine value (56 µs here), so the hybrid
terms are low by that ratio on reference hardware.

Not measured: local nets across machines, where latency and bandwidth limits apply; the
FN-DSA-512 heartbeat benchmark.

### 0.12 Where is each piece in the code?

The crates live in polkadot-sdk `pqc-consensus-new` under `substrate/`; Polymesh depends on that
branch (§2.4).

| Piece | polkadot-sdk crate | Polymesh wiring |
|---|---|---|
| PQ key types and host-function crypto | `sp-application-crypto/src/{ml_dsa65,fn_dsa512}.rs` | |
| Hybrid type | `sp-core/src/hybrid.rs`, `sp-application-crypto/src/ed25519_*.rs` | |
| Seal key type, `TAG`, `PqSealApi` | `primitives/consensus/pq-seal` | `pallets/runtime/common/src/runtime.rs` (runtime API) |
| Seal key sets, `SealRequired`, report guards | `frame/pq-seal` (`equivocation.rs` for reports) | `pallets/runtime/common/src/runtime.rs`, `PqSeal` in each runtime |
| Proposer and import wrappers | `client/consensus/pq-seal` | `src/service.rs` |
| Hybrid GRANDPA switch | `primitives/consensus/grandpa` feature `pq-hybrid` | root and runtime feature `pq-hybrid` |
| GRANDPA live migration (§3.10) | `frame/grandpa` (`PqSwitchSession`, `migrations.rs`), `client/consensus/grandpa` (`aux_schema.rs`, `import.rs`, `lib.rs`) | `pq_upgrade`, `pq_grandpa_switch` in `pallets/runtime/common/src/runtime.rs` |
| ImOnline PQ keys | `frame/im-online` modules `ml_dsa65`, `fn_dsa512` | `pallets/runtime/common/src/runtime.rs` |
| Chain spec keys | | `src/chain_spec/common.rs` |
| Local net | `bin/node/scripts/pq-local-net.sh` | `scripts/pq-local-net.sh`, `scripts/pq-insert-keys.py` |

### 0.13 Summary

A CRQC turns every public session key into a secret key, so the design asks of each consensus
signature whether forging it changes the canonical chain or someone's stake. Two signers do: the
block seal and the GRANDPA vote. The seal stays and gains a PQ twin that every block must carry,
which makes authorship hybrid without touching BABE. The vote, which has room for only one
signature, becomes a hybrid ed25519 + ML-DSA signature. The VRF stays classical, because its output
is unique for a fixed key; the attacker learns schedules but cannot win slots. Offence reports,
which would otherwise let the attacker slash honest validators with forged classical evidence, are
either rejected in PQ mode or, for BABE, required to show two distinct PQ-sealed headers. All of it
rests on the validator accounts being PQ as well.

### 0.14 Check yourself

1. A block arrives with a valid BABE seal and no PQ seal. What happens with `SealRequired = false`,
   and with `true`? What if the PQ seal is present but invalid and `SealRequired = false`?
2. The BABE seal signs a header that includes the PQ seal, but the PQ seal signs a header without
   the BABE seal. Why can the order not be reversed with the same code?
3. With $N = 100$ equal validators, how many precommits does a justification need, and how large is
   it with hybrid ML-DSA-65 keys?
4. Suppose sr25519 signing were deterministic, so re-signing a header always gave the same seal.
   Would check 3 of §0.9 become unnecessary?
5. A CRQC holds the classical key of $V$'s controller account but none of $V$'s session keys. Which
   part of this design stops it from authoring in $V$'s slots two sessions later?

Answers:

1. Accepted with `false`, rejected with `true`. A present but invalid seal is rejected in both
   cases.
2. BABE's verifier requires its own seal to be the last digest item, and its private verifier
   fields leave no hook to pop a later item first. So the PQ seal must come before it, and it can
   only sign what exists when it is added.
3. $100 - \lfloor 99/3 \rfloor = 67$ precommits, so $46 + 67 \times 5{,}393 = 361{,}377$ B, about
   361 KB (8,890 B classical).
4. No. Determinism binds an honest signer, not the attacker. With $V$'s secret key the CRQC can sign
   with any nonce it likes, so it can still produce $β' \neq β$, and check 3 is still needed.
5. None. It signs `set_keys` with $V$'s account and installs its own seal key, which takes effect
   at a session boundary. Only PQ account keys stop this (§0.10).

---

## 1. Goal

A chain of 4+ validators where an attacker holding every validator's classical session secrets
(sr25519, ed25519) can neither author an accepted block nor contribute to finality. Size,
bandwidth and CPU cost measured at realistic validator counts.

Success criteria, on both targets:
- Every imported block carries a valid PQ seal from the slot's author. A block without one is
  rejected once enforcement is on.
- GRANDPA votes, commits and justifications carry hybrid ed25519 + ML-DSA-65 signatures. A vote
  whose ML-DSA half fails is ignored.
- ImOnline heartbeats carry ML-DSA-65 signatures.
- A primary (VRF) claim is accepted only with the PQ seal of the claimed authority, as a secondary
  claim is.
- No validator is slashed or disabled on evidence signed only with classical keys once enforcement
  is on.
- `author_rotateKeys` generates the new keys, and `set_keys` accepts them with a PQ proof of
  possession.
- A node started with copies of all classical session secrets and no PQ keys authors no accepted
  block and finalizes nothing.
- Every PQ consensus key switches from ML-DSA-65 to FN-DSA-512 with one Cargo feature, for the
  phase 6 comparison.

## 2. Current state

### 2.1 Classical signers

| Signer | Scheme | Signed / checked | Scheme fixed in |
|---|---|---|---|
| Block seal | sr25519 | `sc-consensus-babe` `lib.rs:821` / `verification.rs:162` | `sp-consensus-babe` `app_crypto!(sr25519, BABE)` |
| Primary-slot VRF | sr25519 VRF | same | same key as the seal |
| GRANDPA votes | ed25519 | `sp-consensus-grandpa` `sign_message` (`lib.rs:506`, calls `ed25519_sign`) | `sp-consensus-grandpa` `app_crypto!(ed25519, GRANDPA)` (`lib.rs:47`) |
| BEEFY | ECDSA | `sc-consensus-beefy` | generic `AuthorityIdBound`; Polymesh and kitchensink pick `ecdsa_crypto` |
| ImOnline | sr25519 | runtime offchain worker / `validate_unsigned` | `pallet_im_online::Config::AuthorityId` (generic) |
| AuthorityDiscovery | sr25519 | `sc-authority-discovery` DHT records | `sp-authority-discovery` app crypto |

### 2.2 Base: polkadot-sdk `pqc-upstream`

`pqc-upstream` (`6255f11e`) is `polymesh-v8-stable2603-7` (`e313b08`, the branch Polymesh
`develop` pins) plus three commits. Only `substrate/` differs, in these crates:

- **`sp-core`.** Modules `ml_dsa44`, `ml_dsa65`, `ml_dsa87` (libcrux, portable) and `fn_dsa512`,
  `fn_dsa1024` (`fn-dsa` 0.4, padded 666 B signatures), each behind a Cargo feature of the same
  name (`ml-dsa-65`, `fn-dsa-512`, ...; `pq-recommended` = ML-DSA-65 + ML-DSA-87, `pq-extended` =
  all). Each module has `Public`, `Signature`, `Pair`, `ProofOfPossession`, `CRYPTO_ID`
  (`md65`, `fn51`, ...), `verify` / `verify_with_context` and `Pair::sign_with_context`.
  `sp_core::pq` holds the shared 64-byte `Seed`, with per-scheme key seeds
  `blake2_256("substrate:pq-seed:" || id || seed)` and hard derivation only. Signing is hedged under
  `std`. `Pair::sign` uses the empty FIPS 204/206 context.
- **`sp-io`.** In the `crypto` interface (part of `SubstrateHostFunctions`), per scheme:
  `<scheme>_verify`, `<scheme>_public_keys`, `<scheme>_generate`, `<scheme>_sign` (empty context),
  behind the same features. A node has them only if its `sp-io` has the features.
- **`sp-keystore` / `sc-keystore`.** `Keystore::<scheme>_{public_keys,generate_new,sign}` and
  `sign_with` arms for each PQ crypto id. `LocalKeystore` names a key file
  `hex(key_type) || hex(blake2_256(public)) || HASHED_SUFFIX` when `hex(public)` would pass 255
  characters (`local.rs:801`).
- **`sp-runtime` / `frame-system`.** PQ account signatures (`sp_runtime::pq`: `PqMultiSignature`,
  `PqMultiSigner`, `HybridKey`) and the `AccountKeys` registry with `upgrade_account_key` /
  `register_account_key`, behind `pq` features. Account side; not used here.
- **Not provided** (`pqc-consensus-new` adds the first two, §2.3). No `sp-application-crypto`
  modules for the PQ schemes (so no `RuntimePublic` impls and no `app_crypto!` over them), no hybrid
  consensus key type, no PQ support in `sc-cli` (`key insert --scheme`). `paired_crypto::Pair` cannot hold an ML-DSA half: its seed is
  32 bytes and `LeftPair::Seed: From<[u8; 32]>` fails for the 64-byte `pq::Seed`.

### 2.3 polkadot-sdk `pqc-consensus-new`

Branch on top of `pqc-upstream` (`6255f11e`); Polymesh locks `244e7b88`.

| Crate | Adds | Features |
|---|---|---|
| `sp-core` | `hybrid::{ed25519_ml_dsa65, ed25519_fn_dsa512}` (§3.4) | `hybrid-ed25519-ml-dsa-65`, `hybrid-ed25519-fn-dsa-512` |
| `sp-crypto-hashing` | `sha2_512` for the RFC 10073 representative | |
| `sp-io` | `<hybrid>_{public_keys,generate,sign}`, `{ml_dsa65,fn_dsa512}_verify_with_context` | same as `sp-core` |
| `sp-keystore`, `sc-keystore` | `<hybrid>_{public_keys,generate_new,sign}`, `sign_with` arms for `em65`, `ef51` | same as `sp-core` |
| `sp-application-crypto` | `ml_dsa65`, `fn_dsa512`, `ed25519_ml_dsa65`, `ed25519_fn_dsa512` with `RuntimePublic` (§3.5); `placeholder_public` for upgrade placeholders (§3.10) | `ml-dsa-65`, `fn-dsa-512`, the two hybrid features |
| `sp-consensus-pq-seal` (new) | Key type and engine id `pqsl`, `SIGNING_TAG`, `signing_payload`, `PqSealApi` | `fn-dsa` |
| `pallet-pq-seal` (new) | `Authorities`, `NextAuthorities`, `SealRequired`, `set_seal_required` (`AdminOrigin`), `OneSessionHandler`; `equivocation` module (§3.7) | `fn-dsa` |
| `sc-consensus-pq-seal` (new) | `PqSealProposerFactory`, `PqSealBlockImport` (§3.3) | `fn-dsa`, `pq-attack`, `pq-attack-unsealed` |
| `sp-consensus-grandpa`, `pallet-grandpa` | Hybrid `AuthorityId` under `grpq`, `sign_message` through `sign_with` (§3.4); `classical` and `hybrid` key modules, `HybridKeyHandler`, `PqSwitchSession`, `migrations::SwitchToHybrid` (§3.10) | `hybrid-ed25519-ml-dsa-65`, `pq-hybrid`, `pq-hybrid-fn-dsa`, `pq-attack` |
| `pallet-im-online` | `ml_dsa65`, `fn_dsa512` app modules (§3.6) | `ml-dsa-65`, `fn-dsa-512` |
| `sc-consensus-babe`, `sc-consensus-grandpa` | Sealed headers in node-built BABE reports; no GRANDPA report for two signatures on one vote (§3.7); with hybrid keys the bootstrap set, aux schema 4, the runtime set id for forced changes and `/grandpa/2` (§3.10) | `pq-hybrid` (`sc-consensus-grandpa` tests only) |
| `sc-consensus-beefy` | Voter state starts at the oldest session boundary when the state at BEEFY genesis is pruned (§3.10) | None |
| `pallet-session` | `historical::SessionSigningKeys`: each validator's raw session keys for the current and the queued session, written when the session is planned; the session root, `prove` and `current_session_keys_of` read them (§3.10) | None |
| Kitchensink runtime and node | `PqSeal`, `pq_seal` session key, hybrid GRANDPA, ML-DSA ImOnline, PQ-checked BABE reports, `pq_upgrade` migration; `grandpa_pq` key in the default build and `pq_grandpa_switch` in the `pq-hybrid` build (§3.10) | `pq-hybrid`, `pq-fn-dsa`, `pq-attack`, `pq-attack-unsealed`, `fast-epochs` |

Scripts in `substrate/bin/node/scripts/`: `pq-local-net.sh` (`-n`, `--no-pq-seal NAMES`,
`--classical --bin PATH` for the baseline, `--prometheus` for metrics on port 9615+i),
`pq-insert-keys.py`, `pq-spec-keys.py`, `pq-digests.py` (engine id and length of each digest
item), `pq-measure.py` (header digest sizes; `justifications PORT N` over
`grandpa_subscribeJustifications`; `metrics SECONDS PORT...` for import time and GRANDPA traffic)
and `pq-net.py` (`spec`, `upgrade`, `rotate`, `enforce`, `watch` and `status` for the phase 7
upgrade; `keys` for placeholder or real PQ keys in `NextKeys` and `grandpa` for the runtime and
node GRANDPA state of the §3.10 switch; `join`, `chill`, `force-era` and `validators` for set changes; `report-babe VICTIM` for a
forged BABE report). The runtime's `pq_upgrade` module holds the classical-to-PQ session-key
migration, and `substrate/bin/node/testing/examples/pq_tx.rs` signs the scripts' extrinsics. The
runtime tests in `substrate/bin/node/runtime/src/pq_tests.rs` cover §3.7 reports.

### 2.4 Polymesh `pqc-consensus`

Branch `pqc-consensus`. Every polkadot-sdk dependency, including the four
`[patch.crates-io]` redirects (`sp-core`, `sp-io`, `sp-runtime`, `sp-crypto-hashing`), is a git
dependency on branch `pqc-consensus-new`, locked at `244e7b88`.

- **Runtimes** (develop, testnet, mainnet; shared config in `pallets/runtime/common`): `PqSeal` at
  pallet index 24 (genesis key `pqSeal`), `pq_seal` in `SessionKeys`, `PqSealApi`. ImOnline on
  `ml_dsa65` (`fn_dsa512` under `fn-dsa`). GRANDPA hybrid under `pq-hybrid` / `pq-fn-dsa`. BABE
  reports through `PqBabeEquivocationReportSystem` over `PqKeyOwnerProofSystem<Historical>`;
  `generate_key_ownership_proof` finds the offender's `pqsl` key with
  `Historical::current_session_keys_of`. BEEFY
  in `RejectInPqMode`, and GRANDPA too with neither feature. The develop runtime benchmarks
  `pallet_grandpa` under every key feature, and `pallet_pq_seal`. Weights (§0.11):
  `pallet_im_online`, `pallet_babe` and `pallet_grandpa` take theirs from `pallets/weights`;
  GRANDPA's proof-check term is picked by the length of `pallet_grandpa::AuthorityId`.
- **Features.** Root `pq-hybrid`, `fn-dsa`, `pq-fn-dsa`, `pq-attack` (§3.9). Each runtime crate
  and `pallets/runtime/tests` forward `pq-hybrid`, `fn-dsa` and `pq-fn-dsa`.
- **Node.** `src/service.rs` wraps the proposer in `PqSealProposerFactory` and the BABE import in
  `PqSealBlockImport`. `src/chain_spec/common.rs` builds the `pqsl` and PQ ImOnline keys. Both
  `local` specs have 4 validators and `c = (1, 4)`.
- **`pallet_validators` genesis.** An identity's intended count is the larger of 3 and its number of
  genesis validators.
- **Upgrade from the classical runtime.** `pq_upgrade::AddPqSessionKeys` in
  `pallets/runtime/common/src/runtime.rs`, set as `frame_system::Config::SingleBlockMigrations` in
  all three runtimes: the kitchensink migration with Polymesh's five classical keys, from the
  `develop` keys to `SessionKeys` with the PQ ImOnline, seal and `grandpa_pq` keys (§3.10). Tests
  in `pq_upgrade_test`. Compiled only without `pq-hybrid` / `pq-fn-dsa`, so in the default and
  `fn-dsa` builds. Under `pq-hybrid` and `pq-fn-dsa` the migrations are `pq_grandpa_switch::SwitchGrandpaKeys` and `pallet_grandpa`'s `SwitchToHybrid`
  (`SwitchDelay` 3 sessions), tested in `pq_grandpa_switch_test`. `examples/pq_tx.rs` signs a
  develop-runtime extrinsic for every `pq-net.py` call except `bond` (`set-code`,
  `seal-required`, `set-keys`, `force-new-era`, `validate`, `chill`, `report-babe`), so
  polkadot-sdk `pq-net.py` drives a Polymesh net through `PQ_BIN` and `PQ_TOOL`.
- **Report tests.** `src/pq_tests.rs` in the node crate runs §3.7 reports on the develop runtime
  with the CI `local` genesis, taking the BABE key ownership proof from the runtime API. Root
  dev-dependencies `finality-grandpa`, `pallet-grandpa`, `pallet-offences`, `pallet-pq-seal`.
- **Attacker builds.** `pq-attack` (§3.9); the unsealed proposer through
  `--features sc-consensus-pq-seal/pq-attack-unsealed`, which needs an SDK with that feature.
- **Test runtime** (`pallets/runtime/tests`): `PqSeal` at index 24 and the two crates.
- **Scripts.** `scripts/pq-local-net.sh` (`--no-pq-seal` starts the node with `--rpc-methods unsafe`
  and inserts every session key but `pqsl` with `scripts/pq-insert-keys.py`),
  `scripts/pq-session-keys.py` (§3.9) and `scripts/sdk-local-patch.sh`.

## 3. Design

### 3.1 Scheme

ML-DSA-65 from `sp-core` (`pqc-upstream`). Public key 1,952 B, signature 3,309 B. NIST security
category 3 ([FIPS 204](https://csrc.nist.gov/pubs/fips/204/final), Table 1). Same scheme as PQ
accounts and as [CometBFT's PQ consensus keys](https://docs.cosmos.network/sdk/latest/keys/enable-ml-dsa-keys).

FN-DSA-512 (897 B key, 666 B signature) is the comparison scheme. Both are always compiled; one
feature switches every consensus key (seal, GRANDPA hybrid, ImOnline) to FN-DSA-512. Phase 6
measures both.

All consensus signatures use the empty FIPS 204/206 context, which is what the SDK host functions
sign with. Key types separate roles; the seal payload carries its own domain tag.

### 3.2 VRF: kept on sr25519

BABE keeps its sr25519 VRF for primary slots (`c = (1, 4)`, `PrimaryAndSecondaryPlainSlots`, the
existing genesis config on both targets). The PQ seal (§3.3) authorizes every block. Its key comes
from the authority index in the BABE pre-digest, which primary and secondary claims both carry, so
the seal code does not depend on the claim type.

A CRQC that recovers a validator's sr25519 key:
- cannot claim a slot the validator did not win. The VRF output is `sk * H(input)` with a
  Chaum-Pedersen DLEQ proof, whose special soundness holds without any hardness assumption, so a
  fixed public key has one valid output per slot. Fiat-Shamir keeps this in the quantum random
  oracle model ([Don, Fehr, Majenz, Schaffner 2019](https://eprint.iacr.org/2019/190)).
- cannot author in a slot the validator won. It has no PQ seal key.
- learns the validator's primary slots for the current and the next epoch (epoch randomness is
  fixed one epoch ahead) and its VRF outputs before its blocks appear. Secondary-slot owners are
  public to everyone already.
- if it also runs validators, can choose which of its own primary blocks to withhold knowing the
  broken validators' next-epoch slots. Withholding bias exists classically; this refines it.
- can forge classical offence evidence against the validator. §3.7 closes this.

Polymesh's runtime randomness (`RandomnessFromOneEpochAgo`) is public one epoch ahead already, so
the CRQC gains nothing there.

Rejected: `c = (0, 1)` (primary slots off). It makes the whole schedule public to everyone, not
only to a CRQC, and epoch randomness then takes no fresh input. It blocks nothing the PQ seal does
not.

### 3.3 Block seal: PQ seal beside the BABE seal

BABE keeps its sr25519 seal. Each block also carries `DigestItem::Seal(*b"pqsl", sig)` from the
author's PQ seal key. No change to `sc-consensus-babe`.

- **Digest order** `[pre-runtime.., runtime.., PQ seal, BABE seal]`. The PQ seal signs
  `b"substrate:pq-seal" || header.hash()` over the header without both seals. The BABE seal signs the header including the PQ seal.
- **Authoring.** A `Proposer` wrapper appends the PQ seal to the built header. BABE's slot worker
  then hashes and seals unchanged.
- **Import.** BABE's verifier pops the last item (its seal) and checks it. `find_pre_digest` ignores
  the foreign `Seal`. An outermost `PqSealBlockImport<BabeBlockImport>` (`substrate/client/consensus/pq-seal/src/lib.rs:191`; `substrate/client/consensus/babe/src/lib.rs:1115`) pops the PQ seal from
  `params.header`, verifies it and inserts it at `post_digests[0]`. The runtime never sees it, and
  `post_header()` hashes to the same block hash.
- **Key lookup.** Key type `pqsl` in `SessionKeys`. A seal pallet implements `OneSessionHandler`
  for it and stores `Authorities` / `NextAuthorities` in the validator order `pallet_babe`
  receives. Runtime API `seal_key(slot, authority_index)` (`substrate/primitives/consensus/pq-seal/src/lib.rs:69`) at the parent returns from the next set
  if `GenesisSlot != 0 && slot >= Babe::current_epoch_start() + EpochDuration`, else from the
  current set. The index comes from the BABE pre-digest.
- **Activation.** Storage flag `SealRequired`, set by root, read through the runtime API at the
  parent. Off: a present seal is verified, an absent one accepted. On: required.
- **Skipped** for blocks BABE did not verify, under BABE's own conditions: `origin == WarpSync`,
  `block.with_state()`, or the number inside `client.info().block_gap`. A trailing BABE seal is not
  taken as a sign that BABE skipped, because a peer can append one.

A CRQC attacker with the sr25519 key passes BABE's check (including a primary claim's VRF check)
and fails the PQ seal check.

Rejected:
- PQ `AuthorityId` in a BABE fork. The VRF is tied to the authority key across
  `sc-consensus-babe`, `pallet_babe` and the client's epoch-change DB.
- Aura (generic over `Pair`, no VRF). Changes consensus engine on a live chain. `ShouldEndSession`,
  `FindAuthor` and offences depend on BABE.
- PQ seal after the BABE seal. Needs a verifier wrapper, and `BabeVerifier` fields are private
  (`substrate/client/consensus/babe/src/lib.rs:983`).

### 3.4 GRANDPA: hybrid authority crypto

`sc-consensus-grandpa` and `finality-grandpa` are generic over `AuthorityId` / `AuthoritySignature`.
The scheme is fixed only in `sp-consensus-grandpa` (`app_crypto!` and `sign_message` (`substrate/primitives/consensus/grandpa/src/lib.rs:522`)).

- **Hybrid type** `sp_core::hybrid::ed25519_ml_dsa65` (`substrate/primitives/core/src/hybrid.rs:290`). Public key 32 + 1,952 = 1,984 B,
  signature 64 + 3,309 = 3,373 B. Both halves must verify. Both sign the
  [RFC 10073](https://www.rfc-editor.org/rfc/rfc10073) message representative
  `M' = "CompositeAlgorithmSignatures2025" || Label || len(ctx) || ctx || SHA-512(M)` with empty
  `ctx`; the ML-DSA half signs `M'` with context `Label`, the ed25519 half signs `M'`. `Label` is
  `COMPSIG-MLDSA65-Ed25519-SHA512` (RFC 10073), and `COMPSIG-FNDSA512-Ed25519-SHA512` for the
  FN-DSA variant. Same construction as the `polymesh-signatures` hybrid accounts.
- **Seed.** One 64-byte `pq::Seed`; the ML-DSA half from `key_seed(md65)` as in `sp-core`, the
  ed25519 half from `key_seed(*b"he25")`. A CRQC that recovers the ed25519 scalar learns nothing
  about the seed.
- **Switch.** Feature `pq-hybrid` of `sp-consensus-grandpa` makes `app` use the hybrid module and
  `sign_message` (`substrate/primitives/consensus/grandpa/src/lib.rs:522`) call `Keystore::sign_with(GRANDPA, AuthorityId::CRYPTO_ID, ..)`. Feature
  `pq-hybrid-fn-dsa` selects the FN-DSA variant. A build enables at most one. The feature changes
  the type for every crate in the build graph, so only the PQ node and runtime enable it.
  `hybrid-ed25519-ml-dsa-65` and `hybrid-ed25519-fn-dsa-512` give the `hybrid` module, the `grpq`
  key of the migration (§3.10), without switching `AuthorityId`; with both on it is FN-DSA.
- Runtime-side verification (equivocation reports, `set_keys` PoP) has no hybrid host function. It
  splits key and signature, builds `M'`, and calls `ed25519_verify` and
  `ml_dsa65_verify_with_context` (or `fn_dsa512_verify_with_context`) with context `Label`.
- Hybrid guards against an ML-DSA verifier bug before a CRQC exists; libcrux shipped two
  signature-acceptance bugs (research doc §6.11).
- **Live migration**: §3.10, built and rehearsed.

### 3.5 PQ application crypto

Shared by §3.3, §3.4 and §3.6.

- `sp-application-crypto` modules `ml_dsa65`, `fn_dsa512`, `ed25519_ml_dsa65`, `ed25519_fn_dsa512`,
  each re-exporting the `sp-core` module and implementing `RuntimePublic` over `sp-io` host
  functions, as `sp-application-crypto/src/ed25519.rs` does. `app_crypto!(ml_dsa65, KEY_TYPE)`
  then works in any runtime. The orphan rule forbids this `RuntimePublic` impl outside the SDK
  (§0.7).
- Keys live in the normal `LocalKeystore`; the node passes `keystore_container.keystore()` as usual.
  `CRYPTO_ID` is the `sp-core` id (`md65`, `fn51`, `em65`, `ef51`), so `sign_with` dispatches on it.
- `SessionKeys` PoP: `generate_proof_of_possession` signs `Pair::proof_of_possession_statement(owner)`
  through the host `sign`; `verify_proof_of_possession` verifies through the host `verify`.

### 3.6 ImOnline

`pallet_im_online::Config::AuthorityId` becomes an ML-DSA-65 app public (`pallet_im_online::ml_dsa65`,
or `fn_dsa512`). Heartbeats are signed in the offchain worker through `ml_dsa65_sign` and verified
in `validate_unsigned` (`substrate/frame/im-online/src/lib.rs:494`) through `ml_dsa65_verify`. Each heartbeat is an unsigned transaction carrying
a 3,309 B signature; `validate_unsigned` reads `Keys`, N x 1,952 B. `heartbeat` takes the signature
as `Box<Signature>`, which encodes as before and keeps it out of `RuntimeCall` (§3.9). The
kitchensink keeps `MaxKeys = 10_000`, a `Keys` bound of about 19.5 MB.

### 3.7 Offence reports

An equivocation report slashes and disables a validator on evidence the runtime checks against the
offender's session keys. The signed report calls (`report_equivocation`, `report_double_voting`,
...) are open to any account, and the key ownership proof is built from public session keys, so
evidence signed only with classical keys lets a CRQC slash honest validators. "PQ mode" below means
`SealRequired = true`.

| Report | Evidence checked with | In PQ mode |
|---|---|---|
| BABE (`pallet_babe`) | sr25519 seals of two headers (`sp-consensus-babe` `check_equivocation_proof`, `lib.rs:282`) | Both headers must also carry valid PQ seals |
| GRANDPA (`pallet_grandpa`) | ed25519 votes; hybrid after §3.4 | Rejected while GRANDPA is classical; unchanged once hybrid |
| BEEFY (`pallet_beefy`, double, fork and future-block voting) | ECDSA votes | Rejected |

- **Guard.** `RejectInPqMode<T, Inner>` (`substrate/frame/pq-seal/src/equivocation.rs:24`) implements `OffenceReportSystem<Reporter, Evidence>`
  (`sp-staking` `offence.rs:201`) for any `Inner` of the same type. In PQ mode `publish_evidence`
  returns `Err(())`, `check_evidence` returns `InvalidTransaction::Call` and `process_evidence`
  returns an error; otherwise each delegates to `Inner`. Runtimes wrap BEEFY's report system and,
  while GRANDPA is classical, GRANDPA's (the kitchensink wraps GRANDPA when neither hybrid feature
  is on; Polymesh likewise when neither `pq-hybrid` nor `pq-fn-dsa` is on).
- **PQ-checked BABE reports.** `PqBabeEquivocationReportSystem<T, Inner>` (`substrate/frame/pq-seal/src/equivocation.rs:176`). In PQ mode, for each
  header in the proof, it pops the BABE seal and then the `pqsl` seal, and verifies the PQ seal over
  `signing_payload(pre_seal_hash)` (`substrate/primitives/consensus/pq-seal/src/lib.rs:37`) with the offender's PQ seal key for that session, where
  `pre_seal_hash` is the header hash with both seals removed. The two pre-seal hashes must differ:
  `check_equivocation_proof` only requires the full hashes to differ, and a CRQC can re-sign one
  genuine block's sr25519 seal to get a second full hash over the same PQ-sealed content. Then it
  delegates to `pallet_babe::EquivocationReportSystem`. Outside PQ mode it delegates directly.
- **Key for a past session.** The seal pallet holds only the current and next sets.
  `pallet_session::historical` keeps a per-session trie over every session key, so a membership
  proof for `(pqsl, key)` gives it. The runtime sets `pallet_babe::Config::KeyOwnerProof` to
  `PqKeyOwnerProof { babe: MembershipProof, pq_key: Box<AuthorityId>, pq: MembershipProof }` (`substrate/frame/pq-seal/src/equivocation.rs:62`)
  (`GetSessionNumber`, `GetValidatorCount` from `babe`). The check requires both proofs to resolve to
  the same validator in the same session. `PqKeyOwnerProofSystem<Historical>` (`substrate/frame/pq-seal/src/equivocation.rs:84`) adapts `Historical` to
  this proof type for the inner `pallet_babe::EquivocationReportSystem` (its `P` must have
  `Proof = T::KeyOwnerProof`, `equivocation.rs:119`). `BabeApi::generate_key_ownership_proof` (`substrate/bin/node/runtime/src/lib.rs:3618`) builds
  both proofs, taking the `pqsl` key that the BABE key's holder signs with in the current session
  from `Historical::current_session_keys_of`. `pallet_babe` is
  unchanged: `KeyOwnerProof` and `EquivocationReportSystem` are runtime types.
- An equivocation from before activation carries no PQ seals, so it cannot be reported after.
- **Node-side detection.** `BabeBlockImport::check_inherents_and_equivocations`
  (`substrate/client/consensus/babe/src/lib.rs:1237`) builds the equivocation proof from
  `block.header` after the verifier moved the seals to `post_digests` (inherited from
  `pqc-upstream`). It appends `post_digests` to the header first, so the proof carries the BABE and
  `pqsl` seals and passes the PQ check. Without that, every node-built report lacks seals and is
  dropped at the pool. In `sc-consensus-grandpa`, `Environment::report_equivocation`
  (`substrate/client/consensus/grandpa/src/environment.rs`) skips an equivocation whose two votes
  have the same target. ML-DSA and FN-DSA signing is randomized, so one vote signed twice (two
  nodes holding the same key) carries two signatures, and `finality-grandpa`'s `VoteTracker` dedups
  on `(vote, signature)` and records it as an equivocation; `check_equivocation_proof` rejects equal
  targets, so the report would fail in the runtime every time.

### 3.8 Out of scope

- **BEEFY.** Generic over the key type, but consumers such as Ethereum light clients verify ECDSA;
  each consumer upgrades first. Its offence reports are rejected in PQ mode (§3.7). Its ECDSA key
  stays in `SessionKeys`, carried through both key migrations unchanged. On a fresh v2 node its
  worker starts at the oldest session boundary it finds, since the state at BEEFY genesis is pruned
  (§3.10 step 8).
- **AuthorityDiscovery, Mixnet.** sr25519 fixed in their primitives. Forged records misdirect
  connections and cannot sign blocks.
- **libp2p** peer identity and Noise.
- **PQ accounts.** `sp_runtime::pq` and `frame-system` `AccountKeys` on the SDK side,
  `polymesh-signatures` / `polymesh-crypto-host` on the Polymesh side.

### 3.10 GRANDPA live migration (design)

**What carries the GRANDPA key type.** `sp_consensus_grandpa::AuthorityId` and
`AuthoritySignature` are one concrete type per build, used by both `pallet_grandpa` and
`sc-consensus-grandpa`. Switching them changes the encoding of:
- runtime storage: `pallet_grandpa::Authorities`, `PendingChange`; `pallet_session` `NextKeys`,
  `QueuedKeys` and `KeyOwner` (the GRANDPA field of `SessionKeys`); the historical session roots
  behind key-owner proofs;
- header digests: `ConsensusLog::ScheduledChange` and `ForcedChange` (`GRANDPA_ENGINE_ID`);
- runtime API and calls: `GrandpaApi::grandpa_authorities`, `report_equivocation` arguments;
- node state: aux keys `grandpa_voters` (`AuthoritySet`, with pending changes) and
  `grandpa_completed_round` (`VoterSetState`, which holds the signed votes of completed rounds);
- stored justifications (one per 512 blocks and per set change) and warp-sync proofs;
- gossip messages on `/grandpa/1`;
- the keystore entry under `gran`.

A node that follows the chain across the switch must either decode both encodings or never decode
the old one again. That choice separates the two options.

**Facts from the SDK that constrain the design.**
- `sc-consensus-grandpa` supports authority-set hard forks: `AuthoritySetHardFork { set_id, block,
  authorities, last_finalized }` passed to `block_import_with_authority_set_hard_forks`, and
  honoured by warp-sync proofs (`warp_proof.rs`). A hard fork replaces the change announced at one
  block hash and rejects no other chain, so it pins nothing; chain-spec `forkBlocks` does.
- The client ignores `ConsensusLog::Pause`/`Resume` digests: `pallet_grandpa::schedule_pause`
  emits one, and the runtime can emit a `ForcedChange` after `note_stalled`, which the voter
  honours by pausing the old authority set (`sc-consensus-grandpa` `import.rs`). Without one,
  the voter does not pause.
- The aux schema is versioned (`grandpa_schema_version`, 3, with migrations from 0, 1 and 2), so a
  version 4 migration has a place to go.
- A `SessionKeys` with both keys during the transition needs a second key type id. The hybrid
  key now sits under `grpq` in every build, and the voter looks its key up by `AuthorityId::ID`.
- Digests decode with `decode_all`, so an ed25519 and a hybrid build each read the other's
  GRANDPA digests as absent.

**Option (a), built: switch at a session boundary, never decode the classical era again.** Details,
code references and the check of each step against the SDK are in
[pqc-grandpa-migration.md](pqc-grandpa-migration.md).
1. Node build N1 before U1: ed25519 GRANDPA types with the hybrid host functions and keystore
   (`hybrid-ed25519-ml-dsa-65` on `sp-io`), since a runtime that carries a hybrid session key
   imports them.
2. Runtime upgrade U1, default build: `SessionKeys` gains `grandpa_pq`, the hybrid key under
   `grpq` (`sp_consensus_grandpa::hybrid`, the same type U2 uses), handled by the no-op
   `pallet_grandpa::HybridKeyHandler`. From the classical `develop` keys, `AddPqSessionKeys`
   fills it, the ImOnline and the seal slot with the stash's placeholders. Validators call
   `author_rotateKeysWithOwner` and `set_keys`, then sudo turns the seal on.
3. Runtime upgrade U2, `pq-hybrid` build, at any block: `SwitchGrandpaKeys` makes `grandpa_pq`
   the GRANDPA key and drops the ed25519 one; `pallet_grandpa::migrations::SwitchToHybrid` kills
   `Authorities`, `PendingChange`, `NextForced` and `Stalled` and sets `PqSwitchSession` to the
   current session plus `SwitchDelay`. Until then `pallet_grandpa` emits no GRANDPA digest, and
   the frozen ed25519 set keeps finalizing on N1 nodes.
4. Readiness, on chain: at the rotation before the switch session, a queued validator whose
   `grpq` key is still its placeholder postpones the switch by one session (`PqSwitchPostponed`).
5. At the first block $P$ of the switch session, `on_new_session` marks the set stalled with delay
   0 and median $P - 1$, so the upstream code schedules a forced change to the validators' hybrid
   keys and increments `CurrentSetId` to $s$; `on_finalize` emits the `ForcedChange` and writes
   `Authorities`.
6. Node build v2 (`pq-hybrid`): before $P$ it holds a bootstrap set, one unforgeable placeholder
   authority with a paused voter. Aux schema 4 replaces an ed25519 set with it (a hybrid set is
   kept); a fresh node gets it from the genesis provider when the genesis list does not decode.
   Classical digests and justifications do not decode and are skipped. At $P$ the forced change
   applies with set id `current_set_id(parent) + 1`, and a repeat of the same change on a sibling
   is dropped. Votes travel on `/grandpa/2` with no legacy names. A v2 node whose database
   already holds $P$ imported by N1 refuses to start until it is reverted below $P$.
7. Validators restart on v2 during the session before $P$, after the U2 block is classically
   final. Classical finality stops once more than 1/3 of the weight runs v2; hybrid finality
   starts once 2/3 of set $s$ does, and its first commit finalizes the gap. A node left on N1
   keeps the frozen ed25519 set, cannot follow hybrid finality, and accepts classical
   justifications a CRQC can forge.
8. Not built: pinning $(P, \mathrm{hash}(P))$ in the chain spec's `forkBlocks` (an
   `AuthoritySetHardFork` pins nothing), and warp sync from $P$; v2 nodes full-sync. A fresh v2
   node's first finality notification comes after $P$, past the state of the BEEFY genesis block,
   so the BEEFY worker starts its voter state at the oldest session boundary it walks over and
   fetches the older mandatory justifications on demand
   ([pqc-grandpa-migration.md](pqc-grandpa-migration.md) §5).

The FN-DSA path runs the same steps with N1 and U1 built with `fn-dsa` and v2 and U2 with
`pq-fn-dsa`.

**Reports across the rollout.** Every validator calls `set_keys` after U1, and a GRANDPA report
built past a set change carries a proof from the old set's last session. Upstream
`pallet_session::historical` makes every such past-session proof `BadProof` for the rest of the era.
The fork's `SessionSigningKeys` holds the keys of the current and the queued session, written at
planning; the session root and `prove` are built from them, so a proof stays valid after later
`set_keys` calls ([pqc-grandpa-migration.md](pqc-grandpa-migration.md) §5).

Cost: a finality gap while validators switch; GRANDPA history below $P$ kept as opaque bytes and
unpinned until the `forkBlocks` release; no finality proofs below $P$; equivocation reports for
sets below $s$ rejected (`RejectInPqMode` rejects classical GRANDPA reports in PQ mode anyway).

**Option (b): tagged-enum key type, mixed sets.** `AuthorityId = enum { Ed25519, Hybrid }`, the
same for the signature. Old data has no tag, so every place in the list above needs a legacy
decoder chosen by era (set id below $s$): runtime storage (one-time re-encoding in U2), digests in
historical headers, stored justifications, warp-sync proofs, the aux DB (re-encoded by aux schema
v4), and gossip (`/grandpa/2` carrying tagged votes). Validators then rotate one at a time.

A CRQC forges every classical key. GRANDPA is safe while the forgeable weight stays below 1/3, so
a mixed set gains nothing until more than 2/3 of its weight is hybrid. Past that point it is safe,
and finality never stops. Before it, the set is as forgeable as a classical one.

**Comparison.**

| | (a) hard switch | (b) mixed sets |
|---|---|---|
| Finality gap | Yes, while validators switch builds; 55-60 s in the rehearsals | No |
| Rotation | All validators before $P$, checked on chain | One at a time |
| PQ-safe from | Block $P$ | More than 2/3 of the weight hybrid |
| Legacy decoding | None (old GRANDPA data never decoded) | Six places, chosen by era |
| Pre-switch history | Unverified; pinned by `forkBlocks` (not built) | Verified |
| Code size | Moderate: bootstrap set, aux v4, runtime set id, session gate, two key migrations, an N1 node build | Large: enum types through runtime, client, warp sync and gossip |

**Recommendation.** (a). The mixed sets of (b) buy no security before 2/3 of the weight has
rotated, which (a) requires before $P$ anyway; (b)'s gains are no finality gap and verified
pre-switch history, at the cost of era-dependent decoding in six places. A finality gap of one
build switch matches a scheduled node upgrade. Rehearsed on the kitchensink, and on Polymesh from a
`develop` chain with ML-DSA-65 and with FN-DSA-512, including forks at $P$ and an equivocation
offence after the switch (§6).

### 3.9 Build and tooling

- **One feature switches the scheme.** The PQ key types are Rust types fixed at compile time: the
  `app_crypto!` modules in `sp-consensus-pq-seal` and `sp-consensus-grandpa`, and the runtime's
  ImOnline `AuthorityId`. `fn-dsa` switches the seal, ImOnline and `grpq` keys and `pq-fn-dsa`
  adds hybrid GRANDPA, so one build measures one scheme.
- **Hybrid GRANDPA is opt-in per build.** `pq-hybrid` and `pq-hybrid-fn-dsa` change GRANDPA's type
  for every crate in the build graph, and `sp-consensus-grandpa` rejects both together with
  `compile_error!`. So both targets expose root features: `pq-hybrid` (ed25519 + ML-DSA-65),
  `fn-dsa` (FN-DSA-512 seal, ImOnline and `grpq` keys, ed25519 GRANDPA), `pq-fn-dsa` (`fn-dsa` and
  ed25519 + FN-DSA-512 GRANDPA). With neither `pq-hybrid` nor `pq-fn-dsa`, GRANDPA stays ed25519
  and its report system stays wrapped in `RejectInPqMode` (§3.7).
- **No `--workspace` builds in the SDK.** Feature unification would turn hybrid GRANDPA on for the
  other runtimes in the SDK workspace, which do not build with it. Build `-p staging-node-cli` and
  `-p kitchensink-runtime`.
- **Local path patch.** `scripts/sdk-local-patch.sh --enable` writes a `[patch]` entry for every
  polkadot-sdk crate in Polymesh's `Cargo.lock` and points the four `[patch.crates-io]` redirects
  (`sp-core`, `sp-io`, `sp-runtime`, `sp-crypto-hashing`) at the same clone, so no crate is built
  from two sources. Cargo accepts a patch for a crate the git branch lacks, which is how the three
  pq-seal crates resolve. The branch is read from the `sp-core` entry in `Cargo.toml`.
- **`RuntimeCall` size.** `pallet_session::Call::set_keys` takes `Box<T::Keys>`, so the PQ session
  keys do not enlarge `RuntimeCall`, `CALL_ALIGN` stays at 1,024 B and the kitchensink's
  `call_size` test passes. The ImOnline signature and `PqKeyOwnerProof::pq_key` are boxed too.
- **Key generation and insertion.** `key insert` cannot create ML-DSA or hybrid keys. To bootstrap
  a network, each validator's node generates its keys with `author_rotateKeys` (needs
  `--rpc-methods unsafe`), and `pq-session-keys.py` (both repos) decodes them with the
  `SessionKeys_decode_session_keys` runtime API and writes them into the spec's `session.keys`. The
  steps are in the Polymesh `README.md` and the SDK's `substrate/frame/pq-seal/README.md`. The
  local-net scripts insert dev keys over RPC (`author_insertKey`) from the chain spec's public keys
  for `--no-pq-seal`: `pq-insert-keys.py` in both repos, `pq-spec-keys.py` in the SDK.
- **Short epochs.** Kitchensink feature `fast-epochs` sets 1-minute epochs (20 blocks), so a local
  net crosses epoch boundaries and exercises the next-set lookup of `seal_key`. Polymesh has none.
- **Staging testnet keys.** The kitchensink staging testnet's hard-coded hex session keys do not
  parse as the new types; its keys come from `Staging//<n>` seeds.
- **Finality proofs.** `grandpa_proveFinality` answers only for blocks up to the last authority set
  change and returns `Block not covered by authority set changes` while the validator set never
  changes. Justification sizes are read from `grandpa_subscribeJustifications`.
- **Attacker node.** Feature `pq-attack` (implies `pq-hybrid`; no CLI flag, every node built with it
  attacks). The proposer flips the last byte of the PQ seal, a well-formed but invalid seal, so the
  verifier's signature check runs rather than the missing-seal path. GRANDPA signing zeroes the PQ
  half of every vote signature.

## 4. Status

| # | Phase | Polymesh | Kitchensink |
|---|---|---|---|
| 0 | Classical baseline | Header digest measured | Measured on a local net (§0.11) |
| 1 | PQ app crypto (§3.5) | Built (SDK crates) | Built |
| 2 | VRF kept, primary claims sealed (§3.2) | Built | Built |
| 3 | PQ seal (§3.3) | Built | Built |
| 3b | Offence reports (§3.7) | Built; runtime tests and live reports (§6) | Built; runtime tests and live reports (§6) |
| 4 | Hybrid GRANDPA (§3.4) | Built, feature `pq-hybrid` | Built, feature `pq-hybrid` |
| 4b | ImOnline (§3.6) | Built | Built |
| 5 | Attacker node (§3.9) | Built, feature `pq-attack` | Built, feature `pq-attack` |
| 6 | Measurements, ML-DSA vs FN-DSA (§0.11) | Shared SDK benches; header digest, `seal_key` call and runtime benchmarks (classical, ML-DSA-65, FN-DSA-512) measured; GRANDPA weight by key type | Local nets at $N = 4$, 8 and 16 and runtime benchmarks measured |
| 7 | Live seal activation; GRANDPA live migration (§3.10) | Seal and ImOnline upgrade rehearsed on a live develop chain; full `develop`-to-hybrid-GRANDPA path rehearsed with ML-DSA-65 and FN-DSA-512, with forks at $P$ and an equivocation offence (§6) | Seal and ImOnline upgrade rehearsed on a live chain; GRANDPA switch built and rehearsed on a live chain (§6) |

Tests not yet run:
- Phase 6: local nets across machines; the FN-DSA-512 heartbeat benchmark.
- Phase 7: warp sync or a `forkBlocks` pin at $P$ (not built); forks at $P$ whose queued keys
  differ; a live BABE report whose offender rotated keys in the session it equivocated (node unit
  test only).

## 5. Ground rules

Written for an implementing agent.

- **Git.** Never push, in either repo, without asking the user and getting a yes for that push.
  Commit only when the user asks. In Polymesh, never stage or commit
  `pallets/confidential-assets/src/lib.rs` (an unrelated change). The plan doc is tracked on
  `pqc-consensus`; it changes with the code it describes.
- **Polymesh checks** (from `AGENTS.md`): `SKIP_WASM_BUILD=1` for `cargo check`, clippy and unit
  tests; `./scripts/rustfmt.sh`; runtime changes in all three runtimes. Release build:
  `cargo build --locked --release --features ci-runtime`. Do not stop a chain or eth-rpc you did
  not start.
- **polkadot-sdk checks.** Tabs, `cargo +nightly fmt` per crate (`rustfmt.toml` at the root).
  `SKIP_WASM_BUILD=1 cargo check -p <crate>` and `cargo test -p <crate> --features ...`. Build only
  the packages you need (`-p staging-node-cli`, `-p kitchensink-runtime`); never
  `--workspace`, since the GRANDPA feature breaks other runtimes under feature unification. No
  umbrella (`umbrella/`) or `prdoc/` updates for the PoC.
- **Comment style.** Terse, declarative, what not why; no blank `///` separator lines; no worked
  examples; cite the spec section (FIPS 204, RFC 10073) where a constant comes from.
- **Feature names.** One feature per scheme, mirroring `sp-core`: `ml-dsa-65`, `fn-dsa-512`,
  `hybrid-ed25519-ml-dsa-65`, `hybrid-ed25519-fn-dsa-512`. Consensus crates default to ML-DSA-65
  and take an `fn-dsa` feature for the switch.

## 6. Checks and results

Polymesh and SDK checks:
- `cargo check --workspace --all-targets` with no feature, `pq-hybrid`, `pq-fn-dsa`, `pq-attack`,
  and `runtime-benchmarks` alone, with `pq-hybrid` and with `pq-fn-dsa` (excluding
  `polymesh-transaction-payment`'s test target, whose `benchmarking.rs` calls a missing
  `crate::mock`). Release builds with `pq-hybrid` and `pq-attack`.
- `scripts/test.sh --no-fail-fast`: 952 of 952 pass. The test runtime's integrity and batch-limit
  tests pass with no feature, `pq-hybrid` and `pq-fn-dsa`.
- SDK: `pallet-pq-seal` 18 tests under ML-DSA and FN-DSA: `check_pq_sealed` (valid, wrong key, PQ
  seal missing, PQ seal after the BABE seal), `RejectInPqMode`, `PqBabeEquivocationReportSystem`
  (distinct headers pass, replayed header with a re-signed BABE seal rejected, missing or forged
  seal rejected, pass-through outside PQ mode) and `PqKeyOwnerProofSystem::check_proof` (another
  validator's `pq` proof and a session mismatch rejected); with `runtime-benchmarks` 19, adding the
  `check_equivocation_pq_seals` benchmark. `pallet-im-online` 17 tests under
  `ml-dsa-65` and under `fn-dsa-512`, including a heartbeat signed with the PQ key that
  `validate_unsigned` accepts and rejects with one signature byte flipped; its benchmarks compile.
  `pallet-grandpa` with `runtime-benchmarks` 26 classical tests, and under `pq-hybrid` and
  `pq-hybrid-fn-dsa` 11 tests, among them 5 hybrid equivocation tests: a report with both halves
  valid is accepted; one with a flipped byte in the ed25519 half, one in the PQ half, votes by two
  authorities, or two equal votes is rejected. Its benchmarks sign the equivocation with a fresh
  keystore key of the configured scheme, so both benchmarks run under every key feature.
  `pallet-session` 42 tests with `set_keys` taking `Box<T::Keys>`; kitchensink `call_size` passes.
- SDK: `sc-consensus-babe` 19 tests and `sc-consensus-grandpa` 91 after the §3.7 node-side changes.
  Kitchensink runtime `pq_upgrade_translates_classical_session_keys`, and in `pq_tests.rs` under no
  feature, `pq-hybrid` and `pq-fn-dsa` 6 tests on state from the `local_testnet` preset with
  `SealRequired`: a BABE report with sr25519 seals only is rejected and outside PQ mode accepted; one
  with PQ seals records an offence; one whose second header is a copy with a re-signed BABE seal is
  rejected; a BEEFY double-voting report is rejected; a classical GRANDPA report is rejected, or
  under the hybrid features a hybrid one is accepted. Polymesh `pq_upgrade_test`.
- SDK: the kitchensink `runtime-benchmarks` wasm failed to compile once `set_keys` took
  `Box<T::Keys>`: `pallet-session-benchmarking`, `pallet-offences-benchmarking`,
  `cumulus-pallet-session-benchmarking` and `pallet-collator-selection`'s benchmarks call
  `Box::new` without importing `alloc::boxed::Box`, which `std` builds get from the prelude. Fixed
  in the SDK. Polymesh's develop runtime enables `pallet-session-benchmarking` under
  `runtime-benchmarks`; its benchmark wasm builds against the fixed SDK through
  `scripts/sdk-local-patch.sh` (`cargo build --release --features runtime-benchmarks,pq-hybrid`
  with `SKIP_PALLET_REVIVE_FIXTURES=1`, since the `pallet-revive` fixtures need `solc`).

Polymesh report tests (`cargo test --release --features ci-runtime --lib pq_tests`, 7 pass with no
feature and with `pq-hybrid`):
`generate_key_ownership_proof` returns a `PqKeyOwnerProof` with the validator's `pqsl` key; a BABE
report with sr25519 seals only is rejected in PQ mode and accepted outside it; one with PQ seals
records an offence; one with a re-signed BABE seal on the same content is rejected; BEEFY double
voting is rejected; a classical GRANDPA report is rejected, or under `pq-hybrid` a hybrid one
records an offence.

Polymesh live reports, set change and unsealed peer (release build with `ci-runtime` against the
local SDK with the §3.7 node-side changes; `local` chain, 4 validators, 1-minute sessions; sudo
`set_seal_required(true)` near #20):
- Forged BABE report: `pq-net.py report-babe alice` on Alice's #24 dry-runs `Ok(Err(Other))` and
  records no offence. With `SealRequired` off the same report on #38 dry-runs `Ok(Ok(()))`.
- Dave chilled with a forced era: the BABE set became [Charlie, Alice, Bob] at #90, the first block
  of session 3. Dave validated with a forced era: back to four at #180, the first block of session
  6, and his 9 blocks up to #217 are sealed. Both first blocks sealed with keys from
  `NextAuthorities`; finality 2-3 blocks behind the head; no error lines in any log.
- Dave on the `pq-attack-unsealed` build: all 4 of his proposals rejected at import with
  `block has no PQ seal` (20 log lines across the three honest nodes); no unsealed block in the
  chain; finality 3 blocks behind the head.
- A second node with Alice's keys: 22 `babe:equivocatio` offences recorded from the nodes' own
  reports. The other nodes detected GRANDPA prevote equivocations with different targets (two
  forks at #328); no GRANDPA report reached a block, consistent with `RejectInPqMode` refusing them
  while GRANDPA is classical; the two Alice nodes refused to report their own equivocation.

Polymesh local-net runs (`pq-hybrid` release build, `local` chain, 4 validators, `pqSeal.sealRequired
= true` at genesis):
- Honest: every block carries `[pqsl 3,309 B, BABE 64 B]`; primary and secondary-plain blocks; all
  four authorities author; finality 2-3 blocks behind head. Justifications 16,225 B with 3
  precommits and 21,618 B with 4, the same as the kitchensink.
- Dave without a seal key: his proposals fail with `seal key ... not in the keystore`; the other
  three author and finalize.
- Dave on the `pq-attack` build: honest nodes reject his blocks with `invalid PQ seal`; the chain
  holds only sealed honest blocks. With Charlie stopped, finality stays at #11 for 75 s while head
  reaches #20. Dave on the honest build with a fresh database: finality resumes within 20 s (#11 to
  #44). Restarting the honest build on Dave's attacker database does not resume it: GRANDPA keeps
  the votes Dave signed with a zeroed PQ half and does not sign again in those rounds.

Measurements (N=4 local net): classical header digest 129 B (BABE pre-digest 19 B, BEEF 39 B,
BABE seal 71 B); PQ header digest 3,445 B (adds a 3,316 B `pqsl` seal). Block rate over a short
sample: 4 vs 3 blocks/10 s.

Bootstrap from generated keys (`pq-hybrid` builds, 4 validators, `sealRequired` at genesis, no dev
seeds): each validator's keys come from `author_rotateKeys` on a throwaway node, written into the
`local` spec with `pq-session-keys.py`; each keystore holds exactly the six (Polymesh) or seven
(kitchensink, plus `mixn`) generated keys. Both chains seal every block (`pqsl` 3,316 B before the
BABE seal) and finalize 2-3 blocks behind the head, with no seal errors in any log; on Polymesh all
four authorities author. The Polymesh run used the build from `pqc-consensus-new` `f0371509`,
whose runtime code is the same as `f8d18a8a`; the kitchensink binary predates that commit.

Local-net runs (kitchensink `pq-hybrid,fast-epochs`, 4 validators, 1-minute epochs):
- Honest net: every block carries `[pqsl 3,309 B payload, BABE 64 B]` across epoch changes; primary
  and secondary-plain pre-digests (9 of 45 primary); all four authorities author; finality 2-3
  blocks behind head; ML-DSA heartbeats included in blocks.
- `sealRequired` at genesis, Dave without a seal key: Dave's proposals fail with `seal key ... not
  in the keystore`; the other three author and finalize. Polymesh `local` in PQ mode behaves the
  same.
- `pq-attack` Dave with three honest nodes under `sealRequired`: honest nodes reject its blocks
  with `invalid PQ seal` and drop it as a peer; the chain holds only honest blocks and finalizes.
  With Charlie stopped and Dave holding only its GRANDPA key, finality stays at its height for
  75 s with the attacker voting and resumes within 60 s once Dave runs the honest binary: votes
  with a zeroed PQ half do not count.
- GRANDPA justifications from `grandpa_subscribeJustifications`: 16,225 B with 3 precommits,
  21,618 B with 4. Each precommit adds 5,393 B (3,373 B hybrid signature, 1,984 B hybrid authority
  id, 36 B target).

Upgrade rehearsal (kitchensink, phase 7; default features, so GRANDPA stays ed25519; 10-minute
epochs of 200 blocks, since a live chain cannot change its epoch length):
- Start: 4 validators (`pq-local-net.sh --classical`) on a `local` spec whose code is the
  `pqc-upstream` runtime (`6255f11e`, spec 268), with no `pqSeal` genesis and sr25519 ImOnline keys
  (`pq-net.py spec`). The nodes run the PQ build. The node checks `PqSealApi` with
  `has_api` before sealing or verifying, so it imports and authors classical blocks unchanged.
- Upgrade: sudo `set_code` with the spec 269 runtime, included at #19. Its migration
  `pq_upgrade::AddPqSessionKeys` runs only when `QueuedKeys` does not decode as the new
  `SessionKeys`. It translates every `NextKeys`, `QueuedKeys` and `KeyOwner` entry with
  `Session::upgrade_keys`, keeping the four classical keys and putting a placeholder in `im_online`
  and `pq_seal`: `blake2_256("pq-upgrade-placeholder", tag, stash)` padded with zeros to 1,952 B,
  which no keystore holds. It clears `ImOnline::Keys`. A runtime test checks the translation and
  that a second run changes nothing.
- Rotation: each node's `author_rotateKeysWithOwner(stash)`, then `set_keys` signed by the stash
  (`pq_tx` example in `node-testing`), all included by #36. `NextKeys` then held real
  ML-DSA keys for all four.
- Session 2 (#200-#399): current keys are the placeholders, so no block is sealed, no heartbeat is
  signed, and no offence is reported: every validator authors, which counts as online.
- Session 3 (#400 on): `PqSeal::Authorities` holds the real keys and every block from #400 is
  sealed (3,316 B `pqsl` item before the 71 B BABE seal). The first sealed block is the first of an
  epoch, whose seal key came from `NextAuthorities`.
- Enforcement: sudo `set_seal_required(true)` at #420 (`SealRequired = 0x01`). Dave restarted
  without his `pqsl` key: 14 of his slots fail with `seal key ... not in the keystore`, the other
  three author and finalize. Dave restarted with the key: he seals again, with no errors.
- Through #640 (session 4): every block from #400 sealed, finality 2-3 blocks behind the head, no
  error lines in any node log, no offence reports. `ReceivedHeartbeats` stays empty because
  `send_single_heartbeat` skips a validator with an authored block in the session
  (`AlreadyOnline`).

The same chain, restarted after an hour down (default build, `SealRequired`):
- Alice, Bob and Charlie resumed authoring and finalizing within a minute, every block sealed.
- A `pqc-upstream` node cannot follow it: the spec 269 runtime imports
  `ext_crypto_ml_dsa65_public_keys_version_1`, which that host lacks. Node binaries upgrade before
  `set_code`.
- Dave on the `pq-attack-unsealed` build, whose proposer returns before sealing: the honest nodes
  logged `Import failed: block has no PQ seal` for both of his blocks and kept finalizing.
- Charlie with no BABE key in his keystore: his ML-DSA heartbeat (a 3,331 B extrinsic) was included
  at #773 and `ReceivedHeartbeats` held session 6, index 0.

Offence reports on kitchensink nets (`pq-hybrid,fast-epochs`, `SealRequired` at genesis):
- Forged BABE report: `pq-net.py report-babe alice` took Alice's sealed #14, made a copy with one
  state-root byte flipped and a BABE seal re-signed with her sr25519 key, and kept the PQ seal. Dry
  run `Ok(Err(Other))` (the PQ seal fails over the copy's pre-seal hash); submitted, no offence. With
  `SealRequired` off the same report dry-runs `Ok(Ok(()))`.
- Validator-set change: Eve bonded, set keys from `author_rotateKeysWithOwner` and validated; Dave
  chilled; sudo `force_new_era`. The set changed from [Charlie, Alice, Dave, Bob] to [Charlie, Eve,
  Alice, Bob] at #81, which Eve authored and sealed with a key from `NextAuthorities`. Finality
  continued, no errors in any log.
- Two nodes with Alice's keys, before the §3.7 node-side changes: each GRANDPA round produced an
  equivocation of one vote under two randomized signatures, and an 11,433 B report entered nearly
  every block and failed with `InvalidEquivocationProof`; the BABE reports lacked seals and never
  left the pool; no offence. After them: 11 BABE equivocation offences recorded, 140 GRANDPA
  detections and no GRANDPA report in #150 to #205.

Upgrade rehearsal (Polymesh develop runtime with `ci-runtime`: 2 s slots, 1-minute sessions of 30
blocks):
- Start: a `local` spec from the classical `develop` node (its `spec_version` lowered to 8,002,009
  in a scratch worktree), 3 validators, since `develop` caps an identity at 3. The nodes run the
  `pqc-consensus` build (`scripts/pq-local-net.sh --chain`).
- Upgrade: `pq-net.py upgrade` with `PQ_BIN` and `PQ_TOOL` pointing at the Polymesh node and
  `examples/pq_tx.rs`; `set_code` at #28, spec 8,002,010; `NextKeys` grew from 161 to 4,033 B. Each
  node logged one `Corrupted state` line for `ImOnline::Keys`, after #28 and before #29 ran the
  migration, which matches the ImOnline offchain worker reading the sr25519 keys under the new
  code. No other error lines.
- Rotation: real ML-DSA keys in `NextKeys` for all three by #73. Placeholders current in sessions 2
  and 3 (#61 to #120); every block from #121, the first of session 4, sealed.
- Enforcement: sudo `set_seal_required(true)` near #200. Charlie restarted with no BABE key: his
  ML-DSA heartbeats (3,331 B) included at #223, #254 and #269 (sessions 7 to 9). Through #279 every
  block sealed, finality 3 blocks behind the head.

GRANDPA live migration (§3.10; details and every step in
[pqc-grandpa-migration.md](pqc-grandpa-migration.md) §7). Unit tests: `sp-consensus-grandpa` 2,
`pallet-grandpa` 5 switch tests (16 in all under `pq-hybrid` and `pq-hybrid-fn-dsa`, 26 with no
feature), `sc-consensus-grandpa` 8 switch tests under `pq-hybrid` (aux schema 4 from an ed25519
and from a hybrid set, the genesis fallback, ed25519 digests and justifications skipped, the
runtime set id and a sibling's repeat dropped, four hybrid voters finalizing after the switch)
and its 92 ed25519 tests without it; kitchensink runtime and Polymesh key-migration tests. Local
nets, 4 validators each, starting on N1 and U1 with placeholder `grpq` keys:
- Kitchensink (`fast-epochs`): U2 in #36, the switch armed for session 6 and postponed to 7 by
  Dave's placeholder until he set his keys; Alice, Bob and Charlie on v2 in session 6, classical
  finality stopped at #68; at $P$ = #87 every v2 node took set id 2, the runtime's, and #86 was
  final 5 s later. Dave on N1 stayed at #68, reverted 33 blocks with N1 and rejoined on v2. An N1
  database past $P$ restarted on v2 was refused; a fresh v2 node full-synced through the switch.
  The next standard change moved runtime and clients to set 3. Justifications 21,618 B with 4
  precommits. A second node with Alice's keys: 9 BABE equivocation offences, no GRANDPA report
  (every detected equivocation was one vote signed twice).
- Polymesh develop (`ci-runtime`): U2 in session 1, switch postponed from session 4 to 5 by Dave's
  placeholder; classical finality stopped at #121; at $P$ = #151 set id 1, the runtime's, and #150
  final 2 s later. Dave reverted 50 blocks and rejoined; the next standard change moved both to
  set 2; justifications 21,618 B and 16,225 B; a fresh v2 node full-synced.
- No error lines in any v2 log on either net. The gap without finality was about 55 s on both.

The full path on Polymesh, from a 4-validator chain started by the `develop` binary (`ci-runtime`,
spec 8,002,009), nodes moved to N1 on their `develop` databases, then U1, rotation, seal
enforcement, U2 and v2:
- ML-DSA-65: U1 kept each validator's classical and `beefy` keys and filled the three PQ slots
  with placeholders. The v2 restart split the validators into {Alice, Bob} and {Charlie, Dave}, so
  each half switched at its own $P$ = #391, on forks that parted after #380, and Charlie and Dave
  also authored two siblings at #391 on one parent. Every node applied the forced change once with
  set id 5, the runtime's; 6 s after the halves reconnected all four had finalized #406, with Alice
  and Bob reorging 25 blocks. After the switch a second node holding Alice's keystore prevoted a
  different target in a round where Alice had voted: Bob and Charlie reported it, and the report in
  #598 recorded a `grandpa:equivoca` offence against Alice's stash. An earlier report of the same
  kind failed with `InvalidEquivocationProof`: it was built in the slot of a set-change block, and
  upstream `report_equivocation` then takes the key ownership proof from the next session.
  `AuthoritySet::next_change` now counts a change signalled by the best block itself, so the proof
  comes from the old set's last session. Rerun live, that proof was `BadProof`: upstream
  `pallet_session::historical` keeps one root per era, and a validator had changed keys during it
  ([pqc-grandpa-migration.md](pqc-grandpa-migration.md) §5, §7). After an upgrade to
  `SessionSigningKeys` (§2.3) on the same chain, the same kind of report, its proof from the
  session before the signal block, recorded a `grandpa:equivoca` offence in #2145. A fresh
  v2 node with BEEFY on and pruned state stopped at its first finality notification in the BEEFY
  worker. With the `sc-consensus-beefy` change it started at the oldest session boundary (#31),
  concluded 43 mandatory rounds from on-demand justifications and reached the validators' BEEFY
  head.
- FN-DSA-512 (`fn-dsa`, then `pq-fn-dsa`): 929 B `grpq` keys, $P$ = #235 with set id 3, #235 final
  6 s after it arrived, a gap of about 60 s; justifications 5,131 B with 3 precommits.

## 7. Decisions

| Decision | Why | Section |
|---|---|---|
| End state: classical-to-PQ upgrade on default features, live seal activation, GRANDPA switch to hybrid keys by two runtime upgrades and two node builds | A classical chain upgrades through `AddPqSessionKeys` (PQ ImOnline and seal keys), and the seal switches on with a flag on a running chain. Hybrid GRANDPA's key type changes the encoding of its authority list, `ScheduledChange` digest, stored justifications and aux DB, so it switches by a forced change at a session boundary (§3.10) | §3.3, §3.4, §3.10 |
| GRANDPA migration: hard switch, not mixed sets | Mixed sets are not PQ-safe until more than 2/3 of the weight is hybrid, and they need legacy decoding in six places; the hard switch costs one finality gap, about 55 s in the rehearsals | §3.10 |
| GRANDPA switch at a session boundary U2 arms, not at U2's block | The first block of a BABE session depends on empty slots, so `set_code` cannot land on it, and mid-session no storage holds the current hybrid keys. U2 sets `PqSwitchSession`; the rotation into it reuses the stalled path for a forced change with delay 0 | §3.10 |
| Hybrid GRANDPA key under its own key type `grpq` | Keys are filed and found by key type; under `gran` the keys validators set in U1 would not be found after U2, and both keys must sit side by side in U1's `SessionKeys` | §3.10 |
| Client set id from the runtime at a forced change with delay 0 | A v2 node holds a bootstrap set with id 0 before the switch; taking `current_set_id(parent) + 1` matches the runtime, and the same change on a sibling becomes a no-op instead of a second set | §3.10 |
| Upgrade placeholders are full-length hash output | A hash followed by zeros gives an ML-DSA key with $t_1 = 0$, for which anyone can sign | §3.10 |
| One upgrade path, from `develop` | The live chains run `develop`; `AddPqSessionKeys` translates its five keys in one step and has no branch for intermediate PoC layouts | §2.4, §3.10 |
| FN-DSA upgrade path through `fn-dsa`, then `pq-fn-dsa` | U1 needs FN-DSA seal, ImOnline and `grpq` keys beside ed25519 GRANDPA, which `pq-fn-dsa` alone could not express; `hybrid-ed25519-fn-dsa-512` gives the `hybrid` module without switching `AuthorityId` | §3.9, §3.10 |
| BEEFY key kept as is | BEEFY is not post-quantum and its reports are rejected in PQ mode; the key passes through both migrations unchanged | §3.7, §3.8 |
| BEEFY voter state starts at the oldest session boundary when the BEEFY genesis state is pruned | A fresh v2 node finalizes nothing below $P$, so its first finality notification comes past the pruning window of the BEEFY genesis block, and the worker, an essential task, stopped the node. Every session boundary carries the BEEFY set in its digest, so only the genesis session is skipped | §3.8, §3.10 |
| Key-owner proofs from the keys that sign, stored for the current and the queued session | Upstream copies an era's root into its later sessions and proves from `NextKeys`, so after any `set_keys` in the era every past-session proof is `BadProof`, and an offender that rotates keys cannot be reported. Writing the keys and the root at planning keeps upstream's root timing, so a proof also checks in a state of the previous session; it costs about 6 KB per validator for each of the two stored sessions | §3.10 |
| Mainnet and testnet runtimes change without PQ features | `SessionKeys`, the ImOnline key type, the `PqSeal` pallet and BABE's `KeyOwnerProof` change in all three runtimes, which move together from `spec_version` 8,002,010 to 8,002,011 (workspace version 8.2.1 unchanged). `AddPqSessionKeys` translates a classical chain under default features; a hybrid-GRANDPA upgrade then runs the §3.10 switch | §2.4, §3.10 |
| `PqSealApi::seal_key` returns the seal flag with the key, changed in place at API version 1 | One runtime call per proposed or imported block. PQ nodes and runtimes from before the change do not interoperate; classical runtimes have no `PqSealApi` | §0.11 |
| PQ account signatures through host functions (parked), wasm verification kept as a build-time choice | A runtime that imports a host function cannot be loaded by a node without it (nodes reject missing imports by default), so the runtime cannot fall back at call time. A node release with the PQ host functions comes first; a runtime built with `pq-host-verify` follows once validators run it. Without the feature, or with `PurePqVerifier`, verification stays in wasm and needs no new host function | §0.11 |
| Hybrid verification is one host function per scheme | A runtime that imports `ed25519_ml_dsa65_verify` or `ed25519_fn_dsa512_verify` cannot be instantiated by an older node, so nodes upgrade before the runtime | §0.11 |
| GRANDPA notification limit sized from the vote encoding, for 256 voters | A hybrid ML-DSA catch-up from 98 or more voters does not fit 1 MiB, so a voter that falls behind cannot catch up. The limit stays 1 MiB for classical keys and is 5.31 MiB for hybrid ML-DSA; a larger limit lets a peer send larger notifications | §0.11 |
| ML-DSA SIMD backends opt-in, portable by default | NEON measured no verify gain and AVX2 has not run. A backend that accepts a different set of signatures splits nodes on seal and justification validity, so `pq-simd256` waits for the `sp-core` PQ known-answer and differential tests to pass on an AVX2 host | §0.11 |
| PQ-affected Polymesh weights from one PoC machine | From Apple M3 Max runs, not the reference machine. The heartbeat weight is regenerated; BABE's `report_equivocation` adds the PQ seal check and a second membership proof; GRANDPA's proof-check term is 145 µs for ed25519 + ML-DSA-65 and 90 µs for ed25519 + FN-DSA-512, selected by key length, and stays 95 µs for ed25519. The heartbeat and BABE terms come from a loaded-machine pass, about 1.35 times the idle values, and BABE adds the ML-DSA-65 seal check under `fn-dsa` and `pq-fn-dsa` too. The classical M3 Max proof check is 56 µs against the 95 µs reference value, so the PQ terms are low by that ratio on reference hardware | §0.11, §2.4 |
| PQ seal beside BABE's seal, not a PQ BABE key or Aura | BABE's key is also its VRF key and there is no standard PQ VRF; Aura means a consensus-engine migration. The extra seal leaves BABE untouched | §0.4, §3.3 |
| BABE keeps its sr25519 VRF, `c = (1, 4)` | The VRF output is unique per key, so a CRQC wins no extra slots. Primary slots off would make the schedule public to everyone and block nothing more | §0.5, §3.2 |
| GRANDPA hybrid ed25519 + ML-DSA-65 | A vote has one signature slot. A hybrid holds while either half holds, which covers ML-DSA implementation bugs | §0.6, §3.4 |
| ML-DSA-65 by default, FN-DSA-512 behind `fn-dsa` (`pq-fn-dsa` with hybrid GRANDPA); ML-DSA-44 not measured | Category 3, same as PQ accounts and CometBFT. FN-DSA-512 has 666 B signatures; phase 6 compares the two | §3.1, §3.9 |
| Hedged signing, empty FIPS 204/206 context | The `sp-core` default under `std` and what the host functions sign with. Key types separate roles; the seal payload carries its own tag | §3.1 |
| Offence evidence signed only with classical keys rejected in PQ mode; BABE reports need PQ seals and distinct pre-seal hashes | Otherwise a CRQC slashes honest validators, including by replaying one honest block | §0.9, §3.7 |
| ImOnline covered; BEEFY, AuthorityDiscovery, Mixnet not | ImOnline's key type is a runtime parameter, so the change is small. BEEFY consumers verify ECDSA; forged discovery or mixnet records misdirect connections but cannot author or finalize | §0.8, §3.8 |
| Reusable pieces are SDK crates; Polymesh uses the SDK's PQ types, host functions and `LocalKeystore` | The orphan rule keeps `RuntimePublic` for `sp-core` types in the SDK; one copy serves both targets | §0.7, §3.5 |
| Polymesh base `pqc-multisignature-poc`; SDK branch `pqc-consensus-new` | The PQ accounts work lives on that base; the consensus crates live on that SDK branch | §2.4 |
| `RuntimeCall` limit raised to 8 KiB rather than boxing `set_keys` | Boxing `keys` touches about 97 SDK call sites | §3.9 |
| All three Polymesh runtimes wired | `SessionKeys` is shared | §2.4 |
| Kitchensink covers the same keys as Polymesh | | §2.3 |
