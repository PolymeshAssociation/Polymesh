//! PQC POC: transactions signed with ML-DSA-65 keys.
//!
//! Only transaction signing is covered.  On-chain signatures (off-chain authorizations,
//! receipts, ...) keep their current types until a later, non-breaking change.
//!
//! The runtime's `Signature` is `polymesh_signatures::MultiSignature` (from polymesh-api), which
//! adds `MlDsa65` at codec index 200.  The public key may be left out of the signature, but
//! there is no on-chain key registry yet, so such transactions are rejected.

use codec::Encode;
use frame_support::assert_ok;
use frame_support::dispatch::GetDispatchInfo;
use frame_support::traits::Currency;
use polymesh_runtime_common::extrinsic::ML_DSA_65_EXTRA_VERIFY_WEIGHT;
use polymesh_signatures::{ml_dsa65, MultiPublicKey};
use sp_core::Pair;
use sp_keyring::Sr25519Keyring;
use sp_runtime::generic;
use sp_runtime::traits::{Checkable, IdentifyAccount};
use sp_runtime::transaction_validity::{InvalidTransaction, TransactionValidityError};

use pallet_identity::KeyRecords;
use polymesh_primitives::secondary_key::{KeyRecord, Signatory};
use polymesh_primitives::{AccountId, AuthorizationData, IdentityId, Permissions, Signature};

use super::ext_builder::ExtBuilder;
use super::storage::{
    make_account_with_balance, signed_extra, Address, Executive, RuntimeCall, TestStorage,
    UncheckedExtrinsic, User,
};

type Balances = pallet_balances::Pallet<TestStorage>;
type Identity = pallet_identity::Pallet<TestStorage>;
type System = frame_system::Pallet<TestStorage>;

const FUNDS: u128 = 1_000_000_000_000;

fn pq_pair(seed: u8) -> ml_dsa65::Pair {
    ml_dsa65::Pair::from_seed(&[seed; 32])
}

fn pq_account(pair: &ml_dsa65::Pair) -> AccountId {
    MultiPublicKey::from(pair.public()).into_account()
}

/// Sign `call` from an ML-DSA-65 account (public key included), exactly like `storage::sign`
/// does for sr25519.
fn pq_signed_xt(pair: &ml_dsa65::Pair, call: RuntimeCall, tamper: bool) -> UncheckedExtrinsic {
    pq_signed_xt_with(pair, call, tamper, true)
}

fn pq_signed_xt_with(
    pair: &ml_dsa65::Pair,
    call: RuntimeCall,
    tamper: bool,
    include_key: bool,
) -> UncheckedExtrinsic {
    let acc = pq_account(pair);
    let nonce = frame_system::Account::<TestStorage>::get(&acc).nonce;
    let ext = signed_extra(nonce);
    // Canonical payload: (call, extensions, implicit); hashed if > 256 bytes.
    let payload = generic::SignedPayload::new(call.clone(), ext.clone()).expect("implicit");
    let mut sig = payload.using_encoded(|b| {
        if include_key {
            pair.sign_with_key(b)
        } else {
            pair.sign_without_key(b)
        }
    });
    if tamper {
        sig.signature.0[0] ^= 1;
    }
    generic::UncheckedExtrinsic {
        preamble: generic::Preamble::Signed(Address::Id(acc), Signature::from(sig), ext),
        function: call,
        encoded_call: None,
    }
    .into()
}

/// Sign `call` from an sr25519 keyring account (for size comparison).
fn sr_signed_xt(ring: Sr25519Keyring, call: RuntimeCall) -> UncheckedExtrinsic {
    let acc = ring.to_account_id();
    let nonce = frame_system::Account::<TestStorage>::get(&acc).nonce;
    let ext = signed_extra(nonce);
    let payload = generic::SignedPayload::new(call.clone(), ext.clone()).expect("implicit");
    let sig = payload.using_encoded(|b| ring.sign(b));
    generic::UncheckedExtrinsic {
        preamble: generic::Preamble::Signed(Address::Id(acc), Signature::from(sig), ext),
        function: call,
        encoded_call: None,
    }
    .into()
}

fn remark() -> RuntimeCall {
    RuntimeCall::System(frame_system::Call::remark {
        remark: b"pq".to_vec(),
    })
}

/// Register a new identity with `pair`'s account as the primary key and fund it.
/// (CDD-provider path: no signature from the post-quantum key is needed.)
fn pq_identity(pair: &ml_dsa65::Pair) -> IdentityId {
    let (_, did) = make_account_with_balance(pq_account(pair), FUNDS).expect("register did");
    did
}

#[test]
fn pq_primary_key_identity() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        let did = pq_identity(&pq);
        assert_eq!(
            KeyRecords::<TestStorage>::get(pq_account(&pq)),
            Some(KeyRecord::PrimaryKey(did))
        );
    });
}

/// A post-quantum key joins an existing identity as a secondary key, using only
/// transaction signing: the identity adds a `JoinIdentity` authorization for the
/// key's account, and the key accepts it with an ML-DSA-65 signed extrinsic.
#[test]
fn pq_key_joins_identity_with_signed_transaction() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let pq = pq_pair(1);
        let acc = pq_account(&pq);
        Balances::make_free_balance_be(&acc, FUNDS);
        let auth_id = Identity::add_auth(
            alice.did,
            Signatory::Account(acc.clone()),
            AuthorizationData::JoinIdentity(Permissions::default()),
            None,
        )
        .unwrap();

        let call = RuntimeCall::Identity(pallet_identity::Call::join_identity_as_key { auth_id });
        let xt = pq_signed_xt(&pq, call, false);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
        assert_eq!(
            KeyRecords::<TestStorage>::get(&acc),
            Some(KeyRecord::SecondaryKey(alice.did))
        );
    });
}

#[test]
fn pq_signed_extrinsic_is_applied() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        pq_identity(&pq);
        let acc = pq_account(&pq);

        let xt = pq_signed_xt(&pq, remark(), false);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
        assert_eq!(System::account_nonce(&acc), 1);
        assert!(Balances::free_balance(&acc) < FUNDS, "fee was charged");

        // A second transaction (nonce 1) also works.
        let xt = pq_signed_xt(&pq, remark(), false);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
        assert_eq!(System::account_nonce(&acc), 2);
    });
}

#[test]
fn pq_signed_transfer_to_identity_works() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let pq = pq_pair(1);
        pq_identity(&pq);
        let bob_before = Balances::free_balance(&bob.acc());

        let call = RuntimeCall::Balances(pallet_balances::Call::transfer_with_memo {
            dest: bob.acc().into(),
            value: 1_000,
            memo: None,
        });
        let xt = pq_signed_xt(&pq, call, false);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
        assert_eq!(Balances::free_balance(&bob.acc()), bob_before + 1_000);
    });
}

#[test]
fn tampered_pq_signature_is_bad_proof() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        pq_identity(&pq);

        let xt = pq_signed_xt(&pq, remark(), true);
        assert_eq!(
            Executive::apply_extrinsic(xt),
            Err(TransactionValidityError::Invalid(
                InvalidTransaction::BadProof
            ))
        );
    });
}

#[test]
fn pq_signature_claimed_for_another_account_is_bad_proof() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        let attacker = pq_pair(9);
        pq_identity(&pq);

        // Attacker signs with their own (valid) key but claims to be `pq`'s account.
        let good = pq_signed_xt(&attacker, remark(), false);
        let generic::Preamble::Signed(_, sig, ext) = good.inner().preamble.clone() else {
            panic!("signed")
        };
        let forged: UncheckedExtrinsic = generic::UncheckedExtrinsic {
            preamble: generic::Preamble::Signed(Address::Id(pq_account(&pq)), sig, ext),
            function: remark(),
            encoded_call: None,
        }
        .into();
        assert_eq!(
            Executive::apply_extrinsic(forged),
            Err(TransactionValidityError::Invalid(
                InvalidTransaction::BadProof
            ))
        );
    });
}

/// Not an assertion test: prints size and fee figures for the plan doc.
#[test]
fn pq_vs_sr25519_size_and_fee() {
    ExtBuilder::default()
        .monied(true)
        .transaction_fees(5, 1, 2)
        .build()
        .execute_with(|| {
            User::new(Sr25519Keyring::Alice);
            let pq = pq_pair(1);
            pq_identity(&pq);

            let sr = sr_signed_xt(Sr25519Keyring::Alice, remark());
            // Control: the classical path through the same harness is valid.
            assert_ok!(Executive::apply_extrinsic(sr.clone()).expect("valid sr25519 tx"));
            let pq_xt = pq_signed_xt(&pq, remark(), false);
            let (sr_len, pq_len) = (sr.encode().len() as u32, pq_xt.encode().len() as u32);
            let sr_fee = pallet_transaction_payment::Pallet::<TestStorage>::compute_fee(
                sr_len,
                &sr.get_dispatch_info(),
                0,
            );
            let pq_fee = pallet_transaction_payment::Pallet::<TestStorage>::compute_fee(
                pq_len,
                &pq_xt.get_dispatch_info(),
                0,
            );
            println!("sr25519 remark: {sr_len} bytes, fee {sr_fee} (test fee params)");
            println!("ml-dsa-65 remark: {pq_len} bytes, fee {pq_fee} (test fee params)");
            assert_eq!(
                pq_len - sr_len,
                (1 + 1952 + 3309) - 64,
                "PQ adds `Some` + pk + sig - sr25519 sig bytes"
            );
        });
}

/// Without an on-chain key registry, a signature that leaves out its public key can't be
/// verified, so the transaction is rejected.
#[test]
fn pq_signature_without_key_is_bad_proof_without_registry() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        pq_identity(&pq);

        let xt = pq_signed_xt_with(&pq, remark(), false, false);
        assert_eq!(
            Executive::apply_extrinsic(xt),
            Err(TransactionValidityError::Invalid(
                InvalidTransaction::BadProof
            ))
        );
    });
}

/// An ML-DSA-65 signature adds its extra verification weight (above sr25519, which
/// `ExtrinsicBaseWeight` covers) to the extrinsic's weight. The unchecked extrinsic (used by
/// `payment_queryInfo`) and the checked one (used by the pool and block execution) agree, and
/// the weight is counted in the block weight and not refunded.
#[test]
fn pq_signature_extra_verify_weight_is_charged() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        User::new(Sr25519Keyring::Alice);
        let pq = pq_pair(1);
        pq_identity(&pq);
        let ctx = frame_system::ChainContext::<TestStorage>::default();

        let sr = sr_signed_xt(Sr25519Keyring::Alice, remark());
        let pq_xt = pq_signed_xt(&pq, remark(), false);
        let (sr_info, pq_info) = (sr.get_dispatch_info(), pq_xt.get_dispatch_info());
        assert_eq!(pq_info.call_weight, sr_info.call_weight);
        assert_eq!(
            pq_info.extension_weight,
            sr_info.extension_weight + ML_DSA_65_EXTRA_VERIFY_WEIGHT
        );

        // The checked extrinsics report the same weights as the unchecked ones.
        let sr_checked = sr.clone().check(&ctx).expect("valid sr25519 signature");
        let pq_checked = pq_xt
            .clone()
            .check(&ctx)
            .expect("valid ML-DSA-65 signature");
        assert_eq!(sr_checked.extra_weight, Default::default());
        assert_eq!(pq_checked.extra_weight, ML_DSA_65_EXTRA_VERIFY_WEIGHT);
        assert_eq!(sr_checked.get_dispatch_info(), sr_info);
        assert_eq!(pq_checked.get_dispatch_info(), pq_info);

        // Block weight: the PQ transaction consumes exactly the extra weight more.
        // (`CheckWeight` also adds each extrinsic's length to the block's proof size.)
        let len_diff = (pq_xt.encode().len() - sr.encode().len()) as u64;
        let block_weight = || frame_system::BlockWeight::<TestStorage>::get().total();
        let before = block_weight();
        assert_ok!(Executive::apply_extrinsic(sr).expect("valid sr25519 tx"));
        let sr_used = block_weight() - before;
        let before = block_weight();
        assert_ok!(Executive::apply_extrinsic(pq_xt).expect("valid PQ tx"));
        let pq_used = block_weight() - before;
        assert_eq!(
            pq_used.ref_time(),
            sr_used.ref_time() + ML_DSA_65_EXTRA_VERIFY_WEIGHT.ref_time()
        );
        assert_eq!(pq_used.proof_size(), sr_used.proof_size() + len_diff);
    });
}
