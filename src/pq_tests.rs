//! PQC POC: offence reports under `SealRequired`, on the develop runtime's CI `local` genesis at
//! block 1. `ci_chain_spec` embeds `WASM_BINARY`, so these tests need a WASM build and panic
//! under `SKIP_WASM_BUILD=1`; CI does not run the root package's tests.

use codec::Encode;
use frame_support::{
    assert_err, assert_ok, dispatch::DispatchResultWithPostInfo, traits::KeyOwnerProofSystem,
};
use polymesh_primitives::AccountId;
use polymesh_runtime_develop::runtime::{
    Babe, Beefy, Block, Executive, Grandpa, Header, Historical, Runtime, RuntimeEvent,
    RuntimeOrigin, System,
};
use sp_consensus_babe::{
    digests::{CompatibleDigestItem, PreDigest, SecondaryPlainPreDigest},
    runtime_decl_for_babe_api::BabeApiV2,
    Slot,
};
use sp_core::{Pair as _, H256};
use sp_runtime::{traits::Header as _, BuildStorage, Digest, DigestItem, DispatchError};

use crate::chain_spec::{ci_runtime::ci_chain_spec, common::ChainSpecMode};

const SLOT: u64 = 100;
const PQ_MODE_DISABLED: DispatchError =
    DispatchError::Other("offence reports are disabled in PQ mode");

fn pair<P: sp_core::Pair>(name: &str) -> P {
    P::from_string(&format!("//{name}"), None).unwrap()
}

fn reporter() -> AccountId {
    pair::<sp_core::sr25519::Pair>("Bob").public().into()
}

fn pre_digest() -> DigestItem {
    DigestItem::babe_pre_digest(PreDigest::SecondaryPlain(SecondaryPlainPreDigest {
        authority_index: 0,
        slot: Slot::from(SLOT),
    }))
}

/// CI `local` state with block 1 initialized at `SLOT` and `SealRequired = required`.
fn new_ext(required: bool) -> sp_io::TestExternalities {
    let storage = ci_chain_spec(ChainSpecMode::Local).build_storage().unwrap();
    let mut ext = sp_io::TestExternalities::new(storage);
    ext.execute_with(|| {
        let parent = System::block_hash(0);
        let digest = Digest {
            logs: vec![pre_digest()],
        };
        Executive::initialize_block(&Header::new(1, H256::zero(), H256::zero(), parent, digest));
        pallet_pq_seal::SealRequired::<Runtime>::put(required);
    });
    ext
}

fn babe_seal(header: &mut Header) {
    let signature = pair::<sp_consensus_babe::AuthorityPair>("Alice").sign(header.hash().as_ref());
    header.digest_mut().push(DigestItem::babe_seal(signature));
}

/// Block 2 at `SLOT` by Alice, with `state_root` filled with `root`, PQ-sealed when `pq`, then
/// BABE-sealed.
fn header(root: u8, pq: bool) -> Header {
    let mut header = Header::new(
        2,
        H256::zero(),
        H256::repeat_byte(root),
        System::block_hash(1),
        Digest {
            logs: vec![pre_digest()],
        },
    );
    if pq {
        let payload = sp_consensus_pq_seal::signing_payload(header.hash().as_ref());
        let signature = pair::<sp_consensus_pq_seal::AuthorityPair>("Alice").sign(&payload);
        let raw = AsRef::<[u8]>::as_ref(&signature).to_vec();
        header
            .digest_mut()
            .push(DigestItem::Seal(sp_consensus_pq_seal::ENGINE_ID, raw));
    }
    babe_seal(&mut header);
    header
}

type BabeKeyOwnerProof = <Runtime as pallet_babe::Config>::KeyOwnerProof;

/// Alice's BABE key ownership proof from the runtime API.
fn babe_owner() -> BabeKeyOwnerProof {
    let offender = pair::<sp_consensus_babe::AuthorityPair>("Alice").public();
    <Runtime as BabeApiV2<Block>>::generate_key_ownership_proof(Slot::from(SLOT), offender)
        .unwrap()
        .decode::<BabeKeyOwnerProof>()
        .unwrap()
}

/// Reports Alice with the key ownership proof from the runtime API.
fn report_babe(first_header: Header, second_header: Header) -> DispatchResultWithPostInfo {
    report_babe_with(first_header, second_header, babe_owner())
}

fn report_babe_with(
    first_header: Header,
    second_header: Header,
    owner: BabeKeyOwnerProof,
) -> DispatchResultWithPostInfo {
    let offender = pair::<sp_consensus_babe::AuthorityPair>("Alice").public();
    let proof = sp_consensus_babe::EquivocationProof {
        offender,
        slot: Slot::from(SLOT),
        first_header,
        second_header,
    };
    Babe::report_equivocation(RuntimeOrigin::signed(reporter()), Box::new(proof), owner)
}

fn offence_reported() -> bool {
    System::events().iter().any(|record| {
        matches!(
            record.event,
            RuntimeEvent::Offences(pallet_offences::Event::Offence { .. })
        )
    })
}

fn offence_of_kind_reported(kind: &[u8; 16]) -> bool {
    System::events().iter().any(|record| {
        matches!(
            &record.event,
            RuntimeEvent::Offences(pallet_offences::Event::Offence { kind: k, .. }) if k == kind
        )
    })
}

#[test]
fn babe_key_ownership_proof_carries_the_pq_seal_key() {
    new_ext(true).execute_with(|| {
        let offender = pair::<sp_consensus_babe::AuthorityPair>("Alice").public();
        let owner =
            <Runtime as BabeApiV2<Block>>::generate_key_ownership_proof(Slot::from(SLOT), offender)
                .unwrap()
                .decode::<pallet_pq_seal::equivocation::PqKeyOwnerProof>()
                .unwrap();
        assert_eq!(
            *owner.pq_key,
            pair::<sp_consensus_pq_seal::AuthorityPair>("Alice").public()
        );
    });
}

#[test]
fn babe_report_with_classical_seals_is_rejected_in_pq_mode() {
    new_ext(true).execute_with(|| {
        assert_err!(
            report_babe(header(1, false), header(2, false)).map_err(|e| e.error),
            DispatchError::Other("invalid PQ seal on BABE equivocation")
        );
        assert!(!offence_reported());
    });
}

#[test]
fn babe_report_with_classical_seals_is_accepted_outside_pq_mode() {
    new_ext(false).execute_with(|| {
        assert_ok!(report_babe(header(1, false), header(2, false)));
        assert!(offence_reported());
    });
}

#[test]
fn babe_report_with_pq_seals_is_accepted_in_pq_mode() {
    new_ext(true).execute_with(|| {
        assert_ok!(report_babe(header(1, true), header(2, true)));
        assert!(offence_reported());
    });
}

#[test]
fn babe_report_with_resigned_babe_seal_is_rejected_in_pq_mode() {
    new_ext(true).execute_with(|| {
        let first = header(1, true);
        let mut second = first.clone();
        second.digest_mut().pop();
        babe_seal(&mut second);
        assert_ne!(first.hash(), second.hash());
        assert_err!(
            report_babe(first, second).map_err(|e| e.error),
            DispatchError::Other("invalid PQ seal on BABE equivocation")
        );
        assert!(!offence_reported());
    });
}

#[test]
fn beefy_double_voting_report_is_rejected_in_pq_mode() {
    use sp_consensus_beefy::{
        ecdsa_crypto::Pair as BeefyPair, known_payloads::MMR_ROOT_ID, Commitment,
        DoubleVotingProof, Payload, VoteMessage,
    };
    new_ext(true).execute_with(|| {
        let key = pair::<BeefyPair>("Alice");
        let vote = |root: u8| {
            let commitment = Commitment {
                payload: Payload::from_single_entry(MMR_ROOT_ID, vec![root]),
                block_number: 1u32,
                validator_set_id: 0,
            };
            let signature = key.sign(&commitment.encode());
            VoteMessage {
                commitment,
                id: key.public(),
                signature,
            }
        };
        let proof = DoubleVotingProof {
            first: vote(1),
            second: vote(2),
        };
        let owner = Historical::prove((sp_consensus_beefy::KEY_TYPE, key.public())).unwrap();
        assert_err!(
            Beefy::report_double_voting(RuntimeOrigin::signed(reporter()), Box::new(proof), owner)
                .map_err(|e| e.error),
            PQ_MODE_DISABLED
        );
        assert!(!offence_reported());
    });
}

type GrandpaKeyOwnerProof = <Runtime as pallet_grandpa::Config>::KeyOwnerProof;

/// Alice's GRANDPA key ownership proof in the current session.
fn grandpa_owner() -> GrandpaKeyOwnerProof {
    let key = pair::<sp_consensus_grandpa::AuthorityPair>("Alice").public();
    Historical::prove((sp_consensus_grandpa::KEY_TYPE, key)).unwrap()
}

/// Two prevotes by Alice in round 1 of set 0 for different targets.
fn report_grandpa() -> DispatchResultWithPostInfo {
    report_grandpa_with(grandpa_owner())
}

fn report_grandpa_with(owner: GrandpaKeyOwnerProof) -> DispatchResultWithPostInfo {
    use sp_consensus_grandpa::{AuthorityPair, Equivocation, EquivocationProof};
    let key = pair::<AuthorityPair>("Alice");
    let signed_prevote = |target: u8| {
        let prevote = finality_grandpa::Prevote {
            target_hash: H256::repeat_byte(target),
            target_number: 1,
        };
        let message = finality_grandpa::Message::Prevote(prevote.clone());
        (
            prevote,
            key.sign(&sp_consensus_grandpa::localized_payload(1, 0, &message)),
        )
    };
    let proof = EquivocationProof::new(
        0,
        Equivocation::Prevote(finality_grandpa::Equivocation {
            round_number: 1,
            identity: key.public(),
            first: signed_prevote(1),
            second: signed_prevote(2),
        }),
    );
    Grandpa::report_equivocation(RuntimeOrigin::signed(reporter()), Box::new(proof), owner)
}

#[cfg(not(any(feature = "pq-hybrid", feature = "pq-fn-dsa")))]
#[test]
fn classical_grandpa_report_is_rejected_in_pq_mode() {
    new_ext(true).execute_with(|| {
        assert_err!(report_grandpa().map_err(|e| e.error), PQ_MODE_DISABLED);
        assert!(!offence_reported());
    });
}

#[cfg(any(feature = "pq-hybrid", feature = "pq-fn-dsa"))]
#[test]
fn hybrid_grandpa_report_is_accepted_in_pq_mode() {
    new_ext(true).execute_with(|| {
        assert_ok!(report_grandpa());
        assert!(offence_reported());
    });
}

/// A report built in session 0, after the offender rotated its BABE and seal keys, and submitted
/// in session 1.
#[test]
fn babe_report_from_earlier_session_survives_offender_key_rotation() {
    new_ext(true).execute_with(|| {
        let alice = pair::<sp_consensus_babe::AuthorityPair>("Alice").public();
        let (stash, mut keys) = pallet_session::NextKeys::<Runtime>::iter()
            .find(|(_, keys)| keys.babe == alice)
            .unwrap();
        keys.babe = pair::<sp_consensus_babe::AuthorityPair>("Rotated").public();
        keys.pq_seal = pair::<sp_consensus_pq_seal::AuthorityPair>("Rotated").public();
        pallet_session::NextKeys::<Runtime>::insert(&stash, keys);

        let owner = babe_owner();
        assert_eq!(owner.babe.session, 0);
        assert_eq!(
            *owner.pq_key,
            pair::<sp_consensus_pq_seal::AuthorityPair>("Alice").public()
        );
        pallet_session::Pallet::<Runtime>::rotate_session();
        assert_eq!(pallet_session::CurrentIndex::<Runtime>::get(), 1);
        assert!(!offence_of_kind_reported(b"babe:equivocatio"));
        assert_ok!(report_babe_with(header(1, true), header(2, true), owner));
        assert!(offence_of_kind_reported(b"babe:equivocatio"));
    });
}

/// A report built in session 0, after another validator rotated its GRANDPA key, and submitted
/// in session 1.
#[test]
fn grandpa_report_from_earlier_session_survives_key_rotation() {
    use pallet_session::historical::SessionSigningKeys;
    new_ext(false).execute_with(|| {
        let alice = pair::<sp_consensus_grandpa::AuthorityPair>("Alice").public();
        let (other, mut keys) = pallet_session::NextKeys::<Runtime>::iter()
            .find(|(_, keys)| keys.grandpa != alice)
            .unwrap();
        keys.grandpa = pair::<sp_consensus_grandpa::AuthorityPair>("Rotated").public();
        pallet_session::NextKeys::<Runtime>::insert(&other, keys);

        let owner = grandpa_owner();
        assert_eq!(owner.session, 0);
        // A proof built from `NextKeys`, which hold the rotated key.
        let session_keys = SessionSigningKeys::<Runtime>::take(0).unwrap();
        let next_keys_owner = grandpa_owner();
        SessionSigningKeys::<Runtime>::insert(0, session_keys);

        pallet_session::Pallet::<Runtime>::rotate_session();
        assert_eq!(pallet_session::CurrentIndex::<Runtime>::get(), 1);
        assert_err!(
            report_grandpa_with(next_keys_owner).map_err(|e| e.error),
            pallet_grandpa::Error::<Runtime>::InvalidKeyOwnershipProof
        );
        assert!(!offence_of_kind_reported(b"grandpa:equivoca"));
        assert_ok!(report_grandpa_with(owner));
        assert!(offence_of_kind_reported(b"grandpa:equivoca"));
    });
}

/// Median wall time of `PqSealApi_seal_key` through the node's compiled wasm executor, on the CI
/// `local` state at block 1 with `SealRequired` and `n` keys in both seal key sets, for a slot in
/// the current epoch and one past it, and of `Core_version` on the same state. Run with `--ignored --nocapture`.
#[test]
#[ignore]
fn seal_key_wasm_call_time() {
    use sc_executor::{WasmExecutionMethod, WasmtimeInstantiationStrategy};
    use sp_core::traits::{CallContext, CodeExecutor, RuntimeCode, WrappedRuntimeCode};
    use std::time::{Duration, Instant};

    const CALLS: usize = 2_000;
    let wasm = polymesh_runtime_develop::WASM_BINARY.expect("WASM build");
    let executor = crate::service::RuntimeExecutor::builder()
        .with_execution_method(WasmExecutionMethod::Compiled {
            instantiation_strategy: WasmtimeInstantiationStrategy::PoolingCopyOnWrite,
        })
        .build();
    let code = WrappedRuntimeCode(wasm.into());
    let runtime_code = RuntimeCode {
        code_fetcher: &code,
        hash: sp_core::blake2_256(wasm).to_vec(),
        heap_pages: None,
    };
    let time = |ext: &mut sp_io::TestExternalities, method: &str, args: &[u8]| {
        let mut call = || {
            executor
                .call(
                    &mut ext.ext(),
                    &runtime_code,
                    method,
                    args,
                    CallContext::Offchain,
                )
                .0
                .unwrap()
        };
        let out = call();
        for _ in 0..100 {
            call();
        }
        let mut times: Vec<Duration> = (0..CALLS)
            .map(|_| {
                let start = Instant::now();
                call();
                start.elapsed()
            })
            .collect();
        times.sort();
        println!(
            "{method}: median {:?}, p10 {:?}, p90 {:?} over {CALLS} calls",
            times[CALLS / 2],
            times[CALLS / 10],
            times[CALLS * 9 / 10],
        );
        out
    };
    // A slot past the current epoch reads `NextAuthorities`.
    let paths = [("current", SLOT), ("next", SLOT + 1_000_000)];
    for n in [4usize, 100] {
        let mut ext = new_ext(true);
        let keys = ext.execute_with(|| {
            let pad = |keys: Vec<sp_consensus_pq_seal::AuthorityId>| {
                let padded = keys.iter().cycle().take(n).cloned().collect::<Vec<_>>();
                (
                    keys[0].clone(),
                    frame_support::WeakBoundedVec::force_from(padded, None),
                )
            };
            let (current, current_set) =
                pad(pallet_pq_seal::Authorities::<Runtime>::get().to_vec());
            let (next, next_set) = pad(pallet_pq_seal::NextAuthorities::<Runtime>::get().to_vec());
            pallet_pq_seal::Authorities::<Runtime>::put(current_set);
            pallet_pq_seal::NextAuthorities::<Runtime>::put(next_set);
            [current, next]
        });
        if n == 4 {
            time(&mut ext, "Core_version", &[]);
        }
        for ((path, slot), key) in paths.into_iter().zip(keys) {
            println!("n = {n}, {path} set");
            let out = time(&mut ext, "PqSealApi_seal_key", &(slot, 0u32).encode());
            let decoded: (bool, Option<sp_consensus_pq_seal::AuthorityId>) =
                codec::Decode::decode(&mut &out[..]).unwrap();
            assert_eq!(decoded, (true, Some(key)));
        }
    }
}
