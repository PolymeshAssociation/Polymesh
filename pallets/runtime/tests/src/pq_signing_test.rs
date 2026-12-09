//! PQC POC: transactions signed with ML-DSA-65 keys.
//!
//! Only transaction signing is covered.  On-chain signatures (off-chain authorizations,
//! receipts, ...) keep their current types until a later, non-breaking change.
//!
//! Uses the Polymesh polkadot-sdk fork branch `pqc-multisignature-poc`, which adds
//! `MultiSignature::MlDsa65` / `MultiSigner::MlDsa65` at codec index 200.

use codec::Encode;
use frame_support::assert_ok;
use frame_support::dispatch::GetDispatchInfo;
use frame_support::traits::Currency;
use sp_core::{ml_dsa65, Pair};
use sp_keyring::Sr25519Keyring;
use sp_runtime::traits::IdentifyAccount;
use sp_runtime::transaction_validity::{InvalidTransaction, TransactionValidityError};
use sp_runtime::{generic, MultiSignature, MultiSigner};

use pallet_identity::KeyRecords;
use polymesh_primitives::secondary_key::{KeyRecord, Signatory};
use polymesh_primitives::{AccountId, AuthorizationData, IdentityId, Permissions};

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
    MultiSigner::from(pair.public()).into_account()
}

/// Sign `call` from an ML-DSA-65 account, exactly like `storage::sign` does for sr25519.
fn pq_signed_xt(pair: &ml_dsa65::Pair, call: RuntimeCall, tamper: bool) -> UncheckedExtrinsic {
    let acc = pq_account(pair);
    let nonce = frame_system::Account::<TestStorage>::get(&acc).nonce;
    let ext = signed_extra(nonce);
    // Canonical payload: (call, extensions, implicit); hashed if > 256 bytes.
    let payload = generic::SignedPayload::new(call.clone(), ext.clone()).expect("implicit");
    let mut sig = payload.using_encoded(|b| pair.sign_with_public(b));
    if tamper {
        sig.signature.0[0] ^= 1;
    }
    generic::UncheckedExtrinsic {
        preamble: generic::Preamble::Signed(Address::Id(acc), MultiSignature::from(sig), ext),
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
        preamble: generic::Preamble::Signed(Address::Id(acc), MultiSignature::from(sig), ext),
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
        let generic::Preamble::Signed(_, sig, ext) = good.0.preamble.clone() else {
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
                (1952 + 3309) - 64,
                "PQ adds pk + sig - sr25519 sig bytes"
            );
        });
}
