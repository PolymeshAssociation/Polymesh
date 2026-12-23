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

/// Reports Alice with the key ownership proof from the runtime API.
fn report_babe(first_header: Header, second_header: Header) -> DispatchResultWithPostInfo {
    let offender = pair::<sp_consensus_babe::AuthorityPair>("Alice").public();
    let owner = <Runtime as BabeApiV2<Block>>::generate_key_ownership_proof(
        Slot::from(SLOT),
        offender.clone(),
    )
    .unwrap()
    .decode::<<Runtime as pallet_babe::Config>::KeyOwnerProof>()
    .unwrap();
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

/// Two prevotes by Alice in round 1 of set 0 for different targets.
fn report_grandpa() -> DispatchResultWithPostInfo {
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
    let owner = Historical::prove((sp_consensus_grandpa::KEY_TYPE, key.public())).unwrap();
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
