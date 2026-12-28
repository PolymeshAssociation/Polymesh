//! Transactions signed with post-quantum keys (ML-DSA-65 and ML-DSA-87, the
//! `pq-recommended` schemes) and 2-of-2 hybrid keys (classical + post-quantum), using the
//! upstream Substrate support: `sp_runtime::pq::PqMultiSignature` as the runtime's `Signature`,
//! and `frame_system`'s account-key registry (`AccountKeys`, `upgrade_account_key`,
//! `register_account_key`).
//!
//! A native post-quantum account's id is a hash of its key; it may leave the key out of its
//! signatures once registered.  A classical account upgrades in place to a single post-quantum
//! key or a hybrid key; from then on classical signatures for it are rejected (transactions,
//! and Polymesh's off-chain signatures).

use codec::Encode;
use frame_support::assert_noop;
use frame_support::assert_ok;
use frame_support::dispatch::GetDispatchInfo;
use frame_support::traits::Currency;
use frame_system::verify_weights::WeightInfo as _;
use polymesh_runtime_common::off_chain_signature::OffChainSignature;
use sp_core::pq::Seed;
use sp_core::{ml_dsa65, ml_dsa87, sr25519, Pair};
use sp_keyring::Sr25519Keyring;
use sp_runtime::generic;
use sp_runtime::pq::signing::{self, HybridPair};
use sp_runtime::pq::{EcSignature, PqMultiSigner};
use sp_runtime::traits::{Checkable, IdentifyAccount, Verify};
use sp_runtime::transaction_validity::{InvalidTransaction, TransactionValidityError};
use sp_runtime::Weight;

use pallet_identity::KeyRecords;
use polymesh_primitives::secondary_key::{KeyRecord, Signatory};
use polymesh_primitives::{AccountId, AuthorizationData, IdentityId, Permissions, Signature};

use super::ext_builder::ExtBuilder;
use super::storage::{
    get_last_auth_id, make_account_with_balance, signed_extra, Address, Executive, RuntimeCall,
    RuntimeOrigin, TestStorage, UncheckedExtrinsic, User,
};

type Balances = pallet_balances::Pallet<TestStorage>;
type Identity = pallet_identity::Pallet<TestStorage>;
type System = frame_system::Pallet<TestStorage>;
type VerifyWeights = <TestStorage as frame_system::Config>::VerifyWeightInfo;
type E = frame_system::Error<TestStorage>;

const FUNDS: u128 = 1_000_000_000_000;

/// One read of the account-key registry.
fn registry_read() -> Weight {
    <TestStorage as frame_system::Config>::DbWeight::get().reads(1)
}

/// ML-DSA-65's verification weight beyond the sr25519 check `ExtrinsicBaseWeight` covers.
fn ml_dsa65_extra() -> Weight {
    VerifyWeights::verify_ml_dsa65().saturating_sub(VerifyWeights::verify_sr25519())
}

/// ML-DSA-87's verification weight beyond the sr25519 check.
fn ml_dsa87_extra() -> Weight {
    VerifyWeights::verify_ml_dsa87().saturating_sub(VerifyWeights::verify_sr25519())
}

fn bad_proof() -> sp_runtime::ApplyExtrinsicResult {
    Err(TransactionValidityError::Invalid(
        InvalidTransaction::BadProof,
    ))
}

fn pq_pair(b: u8) -> ml_dsa65::Pair {
    ml_dsa65::Pair::from_seed(&Seed([b; 64]))
}

/// The native account of a post-quantum key.
fn native_account(public: impl Into<PqMultiSigner>) -> AccountId {
    public.into().into_account()
}

fn pq_account(pair: &ml_dsa65::Pair) -> AccountId {
    native_account(pair.public())
}

/// Sign `call` from `acc` with any signer (`sign` gets the signed payload, hashed if over 256
/// bytes).
fn signed_xt_by(
    acc: AccountId,
    call: RuntimeCall,
    sign: impl FnOnce(&[u8]) -> Signature,
) -> UncheckedExtrinsic {
    let nonce = frame_system::Account::<TestStorage>::get(&acc).nonce;
    let ext = signed_extra(nonce);
    let payload = generic::SignedPayload::new(call.clone(), ext.clone()).expect("implicit");
    let sig = payload.using_encoded(sign);
    generic::UncheckedExtrinsic {
        preamble: generic::Preamble::Signed(Address::Id(acc), sig, ext),
        function: call,
        encoded_call: None,
    }
    .into()
}

/// Sign `call` from `pair`'s native account, with or without the public key.
fn pq_signed_xt_with(
    pair: &ml_dsa65::Pair,
    call: RuntimeCall,
    include_key: bool,
) -> UncheckedExtrinsic {
    let acc = pq_account(pair);
    signed_xt_by(acc.clone(), call, |b| {
        signing::sign(pair, &acc, b, include_key)
    })
}

/// Sign `call` from `pair`'s native account, public key included.
fn pq_signed_xt(pair: &ml_dsa65::Pair, call: RuntimeCall) -> UncheckedExtrinsic {
    pq_signed_xt_with(pair, call, true)
}

/// Like [`pq_signed_xt`], but signing a payload with its first byte flipped.
fn tampered_pq_signed_xt(pair: &ml_dsa65::Pair, call: RuntimeCall) -> UncheckedExtrinsic {
    let acc = pq_account(pair);
    signed_xt_by(acc.clone(), call, |b| {
        let mut msg = b.to_vec();
        msg[0] ^= 1;
        signing::sign(pair, &acc, &msg, true)
    })
}

/// Sign `call` from an sr25519 keyring account.
fn sr_signed_xt(ring: Sr25519Keyring, call: RuntimeCall) -> UncheckedExtrinsic {
    signed_xt_by(ring.to_account_id(), call, |b| ring.sign(b).into())
}

fn remark() -> RuntimeCall {
    RuntimeCall::System(frame_system::Call::remark {
        remark: b"pq".to_vec(),
    })
}

/// The extra signature weight of `xt` (from its checked form).
fn extra_weight(xt: &UncheckedExtrinsic) -> Weight {
    let ctx = frame_system::ChainContext::<TestStorage>::default();
    xt.clone()
        .check(&ctx)
        .expect("valid signature")
        .extra_signature_weight
}

/// Register a new identity with `acc` as the primary key and fund it.  (CDD-provider path: no
/// signature from the post-quantum key is needed.)
fn pq_identity(acc: AccountId) -> IdentityId {
    let (_, did) = make_account_with_balance(acc, FUNDS).expect("register did");
    did
}

/// Upgrade `ring`'s classical account to `key` with a classical-signed transaction (funding the
/// account for the deposit and fees first).
fn upgrade(ring: Sr25519Keyring, key: PqMultiSigner, proof: sp_runtime::pq::PqSignature) {
    Balances::make_free_balance_be(&ring.to_account_id(), FUNDS);
    let call = RuntimeCall::System(frame_system::Call::upgrade_account_key { key, proof });
    let xt = sr_signed_xt(ring, call);
    assert_ok!(Executive::apply_extrinsic(xt).expect("valid sr25519 tx"));
}

/// A hybrid key pair for `ring`'s classical account: its own sr25519 key + ML-DSA-65.
fn hybrid_pair(ring: Sr25519Keyring, pq_seed: u8) -> HybridPair<sr25519::Pair, ml_dsa65::Pair> {
    HybridPair::new(ring.pair(), pq_pair(pq_seed))
}

/// The hybrid signature inside `sig`.
fn hybrid_parts(sig: Signature) -> sp_runtime::pq::HybridSignature {
    match sig {
        Signature::Hybrid(h) => *h,
        _ => panic!("hybrid signature"),
    }
}

#[test]
fn pq_primary_key_identity() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        let did = pq_identity(pq_account(&pq));
        assert_eq!(
            KeyRecords::<TestStorage>::get(pq_account(&pq)),
            Some(KeyRecord::PrimaryKey(did))
        );
    });
}

/// A post-quantum key joins an existing identity as a secondary key, using only transaction
/// signing: the identity adds a `JoinIdentity` authorization for the key's account, and the key
/// accepts it with an ML-DSA-65 signed extrinsic.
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
        assert_ok!(Executive::apply_extrinsic(pq_signed_xt(&pq, call)).expect("valid transaction"));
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
        let acc = pq_account(&pq);
        pq_identity(acc.clone());

        assert_ok!(Executive::apply_extrinsic(pq_signed_xt(&pq, remark())).expect("valid tx"));
        assert_eq!(System::account_nonce(&acc), 1);
        assert!(Balances::free_balance(&acc) < FUNDS, "fee was charged");

        // A second transaction (nonce 1) also works.
        assert_ok!(Executive::apply_extrinsic(pq_signed_xt(&pq, remark())).expect("valid tx"));
        assert_eq!(System::account_nonce(&acc), 2);
    });
}

#[test]
fn pq_signed_transfer_to_identity_works() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let pq = pq_pair(1);
        pq_identity(pq_account(&pq));
        let bob_before = Balances::free_balance(&bob.acc());

        let call = RuntimeCall::Balances(pallet_balances::Call::transfer_with_memo {
            dest: bob.acc().into(),
            value: 1_000,
            memo: None,
        });
        assert_ok!(Executive::apply_extrinsic(pq_signed_xt(&pq, call)).expect("valid tx"));
        assert_eq!(Balances::free_balance(&bob.acc()), bob_before + 1_000);
    });
}

#[test]
fn tampered_pq_signature_is_bad_proof() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        pq_identity(pq_account(&pq));
        let xt = tampered_pq_signed_xt(&pq, remark());
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());
    });
}

#[test]
fn pq_signature_claimed_for_another_account_is_bad_proof() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        let attacker = pq_pair(9);
        pq_identity(pq_account(&pq));

        // The attacker signs with their own (valid) key but claims to be `pq`'s account.
        let good = pq_signed_xt(&attacker, remark());
        let generic::Preamble::Signed(_, sig, ext) = good.0.preamble.clone() else {
            panic!("signed")
        };
        let forged: UncheckedExtrinsic = generic::UncheckedExtrinsic {
            preamble: generic::Preamble::Signed(Address::Id(pq_account(&pq)), sig, ext),
            function: remark(),
            encoded_call: None,
        }
        .into();
        assert_eq!(Executive::apply_extrinsic(forged), bad_proof());
    });
}

/// Not only an assertion test: prints size and fee figures.
#[test]
fn pq_vs_sr25519_size_and_fee() {
    ExtBuilder::default()
        .monied(true)
        .transaction_fees(5, 1, 2)
        .build()
        .execute_with(|| {
            User::new(Sr25519Keyring::Alice);
            let pq = pq_pair(1);
            pq_identity(pq_account(&pq));

            let sr = sr_signed_xt(Sr25519Keyring::Alice, remark());
            // Control: the classical path through the same harness is valid.
            assert_ok!(Executive::apply_extrinsic(sr.clone()).expect("valid sr25519 tx"));
            let pq_xt = pq_signed_xt(&pq, remark());
            let (sr_len, pq_len) = (sr.encode().len() as u32, pq_xt.encode().len() as u32);
            let fee = |len, xt: &UncheckedExtrinsic| {
                let ctx = frame_system::ChainContext::<TestStorage>::default();
                let info = xt.clone().check(&ctx).expect("valid").get_dispatch_info();
                pallet_transaction_payment::Pallet::<TestStorage>::compute_fee(len, &info, 0)
            };
            let (sr_fee, pq_fee) = (fee(sr_len, &sr), fee(pq_len, &pq_xt));
            println!("sr25519 remark: {sr_len} bytes, fee {sr_fee} (test fee params)");
            println!("ml-dsa-65 remark: {pq_len} bytes, fee {pq_fee} (test fee params)");
            assert_eq!(
                pq_len - sr_len,
                (1 + 1952 + 3309) - 64,
                "PQ adds `Some` + pk + sig - sr25519 sig bytes"
            );
        });
}

/// A signature that leaves out its public key is rejected until the key is registered, then
/// accepted (the key comes from the registry).
#[test]
fn pq_signature_without_key_needs_registered_key() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        let acc = pq_account(&pq);
        pq_identity(acc.clone());

        let xt = pq_signed_xt_with(&pq, remark(), false);
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());

        // Register its own key (a native account: its transaction signature is the proof).
        let key = PqMultiSigner::from(pq.public());
        assert_ok!(System::register_account_key(
            RuntimeOrigin::signed(acc.clone()),
            key.clone()
        ));
        assert_eq!(System::account_key(&acc), Some(key));
        let xt = pq_signed_xt_with(&pq, remark(), false);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));

        // Another key can't be registered for the account.
        assert_noop!(
            System::register_account_key(
                RuntimeOrigin::signed(acc),
                PqMultiSigner::from(pq_pair(2).public())
            ),
            E::AccountKeyAlreadyRegistered
        );
    });
}

/// A post-quantum signature's extra verification weight (above the sr25519 check that
/// `ExtrinsicBaseWeight` covers) and the registry read are added to the checked extrinsic's
/// extension weight, counted in the block weight, and not refunded.
///
/// The unchecked extrinsic's dispatch info (what `payment_queryInfo` uses) doesn't include
/// them: only the signature check knows them.
#[test]
fn pq_signature_extra_verify_weight_is_charged() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        User::new(Sr25519Keyring::Alice);
        let pq = pq_pair(1);
        pq_identity(pq_account(&pq));
        let ctx = frame_system::ChainContext::<TestStorage>::default();

        let sr = sr_signed_xt(Sr25519Keyring::Alice, remark());
        let pq_xt = pq_signed_xt(&pq, remark());
        let (sr_info, pq_info) = (sr.get_dispatch_info(), pq_xt.get_dispatch_info());
        assert_eq!(pq_info.call_weight, sr_info.call_weight);
        assert_eq!(pq_info.extension_weight, sr_info.extension_weight);

        let sr_checked = sr.clone().check(&ctx).expect("valid sr25519 signature");
        let pq_checked = pq_xt
            .clone()
            .check(&ctx)
            .expect("valid ML-DSA-65 signature");
        // A classical signature: the registry read (to reject upgraded accounts).
        assert_eq!(sr_checked.extra_signature_weight, registry_read());
        // A native post-quantum signature with its key: the check only (the key proves the
        // account, so the registry isn't read).
        assert_eq!(pq_checked.extra_signature_weight, ml_dsa65_extra());
        let mut expected = sr_info;
        expected.extension_weight += registry_read();
        assert_eq!(sr_checked.get_dispatch_info(), expected);
        let mut expected = pq_info;
        expected.extension_weight += ml_dsa65_extra();
        assert_eq!(pq_checked.get_dispatch_info(), expected);

        // Block weight: the extra weights are consumed.  (`CheckWeight` also adds each
        // extrinsic's length to the block's proof size.)
        let len_diff = (pq_xt.encode().len() - sr.encode().len()) as u64;
        let block_weight = || frame_system::BlockWeight::<TestStorage>::get().total();
        let before = block_weight();
        assert_ok!(Executive::apply_extrinsic(sr).expect("valid sr25519 tx"));
        let sr_used = block_weight() - before;
        let before = block_weight();
        assert_ok!(Executive::apply_extrinsic(pq_xt).expect("valid PQ tx"));
        let pq_used = block_weight() - before;
        assert_eq!(
            pq_used.ref_time() + registry_read().ref_time(),
            sr_used.ref_time() + ml_dsa65_extra().ref_time()
        );
        assert_eq!(pq_used.proof_size(), sr_used.proof_size() + len_diff);
    });
}

/// ML-DSA-87 accounts sign transactions like ML-DSA-65 ones, and are charged their own extra
/// verification weight.
#[test]
fn ml_dsa87_signed_extrinsics_are_applied() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let md87 = ml_dsa87::Pair::from_seed(&Seed([2; 64]));
        let acc = native_account(md87.public());
        let did = pq_identity(acc.clone());
        assert_eq!(
            KeyRecords::<TestStorage>::get(&acc),
            Some(KeyRecord::PrimaryKey(did))
        );
        let xt = signed_xt_by(acc.clone(), remark(), |b| {
            signing::sign(&md87, &acc, b, true)
        });
        assert_eq!(extra_weight(&xt), ml_dsa87_extra());
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
        assert_eq!(System::account_nonce(&acc), 1);

        // A tampered signature is rejected.
        let tampered = signed_xt_by(acc.clone(), remark(), |b| {
            let mut msg = b.to_vec();
            msg[0] ^= 1;
            signing::sign(&md87, &acc, &msg, true)
        });
        assert_eq!(Executive::apply_extrinsic(tampered), bad_proof());
    });
}

/// The signature commits to whether it carries its public key: once the key is registered,
/// nobody can strip the key from a signed transaction or add it to a keyless one (either would
/// change the extrinsic hash and its length fee).
#[test]
fn included_key_cannot_be_stripped_or_added() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let pq = pq_pair(1);
        let acc = pq_account(&pq);
        pq_identity(acc.clone());
        assert_ok!(System::register_account_key(
            RuntimeOrigin::signed(acc.clone()),
            pq.public().into()
        ));
        let resign = |xt: UncheckedExtrinsic, include: bool| -> UncheckedExtrinsic {
            let generic::Preamble::Signed(who, Signature::MlDsa65(mut sig), ext) =
                xt.0.preamble.clone()
            else {
                panic!("ML-DSA-65 signed")
            };
            sig.public = include.then(|| pq.public());
            generic::UncheckedExtrinsic {
                preamble: generic::Preamble::Signed(who, Signature::MlDsa65(sig), ext),
                function: remark(),
                encoded_call: None,
            }
            .into()
        };
        let stripped = resign(pq_signed_xt_with(&pq, remark(), true), false);
        assert_eq!(Executive::apply_extrinsic(stripped), bad_proof());
        let added = resign(pq_signed_xt_with(&pq, remark(), false), true);
        assert_eq!(Executive::apply_extrinsic(added), bad_proof());
        assert_eq!(System::account_nonce(&acc), 0);
        // Unmodified, both forms are valid.
        let xt = pq_signed_xt_with(&pq, remark(), true);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
        let xt = pq_signed_xt_with(&pq, remark(), false);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
    });
}

/// A hybrid key: Dave's sr25519 key + an ML-DSA-87 key, upgraded in place for Dave's account.
/// It is charged its post-quantum half's check and the registry read.  Its classical half is
/// the plain signature Dave's existing (hardware) wallet makes.
#[test]
fn hybrid_signed_extrinsic_is_applied() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let dave = User::new(Sr25519Keyring::Dave);
        let pair = HybridPair::new(
            Sr25519Keyring::Dave.pair(),
            ml_dsa87::Pair::from_seed(&Seed([4; 64])),
        );
        let acc = pair.account_id();
        assert_eq!(acc, dave.acc());
        upgrade(Sr25519Keyring::Dave, pair.signer(), pair.upgrade_proof());

        let xt = signed_xt_by(acc.clone(), remark(), |b| pair.sign(b));
        assert_eq!(extra_weight(&xt), ml_dsa87_extra() + registry_read());
        let nonce = System::account_nonce(&acc);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
        assert_eq!(System::account_nonce(&acc), nonce + 1);

        // The classical half is exactly the keyring's signature over the payload.
        let xt = signed_xt_by(acc.clone(), remark(), |b| {
            let mut sig = hybrid_parts(pair.sign(b));
            sig.ec = EcSignature::Sr25519(Sr25519Keyring::Dave.sign(b));
            sig.into()
        });
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid transaction"));
    });
}

/// A hybrid signature with one half over another message, or replaced by a valid signature from
/// another key, is rejected.
#[test]
fn incomplete_hybrid_signature_is_bad_proof() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        User::new(Sr25519Keyring::Dave);
        let pair = HybridPair::new(
            Sr25519Keyring::Dave.pair(),
            ml_dsa87::Pair::from_seed(&Seed([4; 64])),
        );
        let acc = pair.account_id();
        upgrade(Sr25519Keyring::Dave, pair.signer(), pair.upgrade_proof());
        let nonce = System::account_nonce(&acc);

        // The classical half signed something else.
        let xt = signed_xt_by(acc.clone(), remark(), |b| {
            let mut sig = hybrid_parts(pair.sign(b));
            sig.ec = hybrid_parts(pair.sign(b"other")).ec;
            sig.into()
        });
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());

        // The PQ half comes from another ML-DSA-87 key (over the right message).
        let other = ml_dsa87::Pair::from_seed(&Seed([5; 64]));
        let xt = signed_xt_by(acc.clone(), remark(), |b| {
            let mut sig = hybrid_parts(pair.sign(b));
            sig.pq = other.sign(&pair.key().pq_message(&acc, b)).into();
            sig.into()
        });
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());
        assert_eq!(System::account_nonce(&acc), nonce);
    });
}

/// A classical account upgrades in place: it keeps its account id and identity, signs with its
/// hybrid key from then on, and classical signatures for it are rejected (transactions and
/// off-chain signatures).  The upgrade is one-way: the key can't be replaced.
#[test]
fn classical_account_upgrades_to_hybrid_in_place() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        System::set_block_number(1);
        let alice = User::new(Sr25519Keyring::Alice);
        let acc = alice.acc();
        let pair = hybrid_pair(Sr25519Keyring::Alice, 11);
        assert_eq!(pair.account_id(), acc);

        // Before: a classical off-chain signature verifies.
        let msg = b"off-chain message";
        let off_chain = OffChainSignature::<TestStorage>::from(Sr25519Keyring::Alice.sign(msg));
        assert!(off_chain.verify(&msg[..], &acc));

        // 1. Upgrade with a classical-signed transaction and a PQ proof.
        upgrade(Sr25519Keyring::Alice, pair.signer(), pair.upgrade_proof());
        assert_eq!(System::account_key(&acc), Some(pair.signer()));
        assert!(!Identity::classical_signature_allowed(&acc));
        System::assert_has_event(
            frame_system::Event::<TestStorage>::AccountKeyUpgraded {
                account: acc.clone(),
                key_hash: pair.signer().key_hash(),
            }
            .into(),
        );

        // 2. Classical signatures are rejected from now on.
        let xt = sr_signed_xt(Sr25519Keyring::Alice, remark());
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());
        assert!(!off_chain.verify(&msg[..], &acc));

        // 3. Hybrid signatures (key from the registry) work, and act for the same identity.
        let nonce = System::account_nonce(&acc);
        let xt = signed_xt_by(acc.clone(), remark(), |b| pair.sign(b));
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid hybrid tx"));
        assert_eq!(System::account_nonce(&acc), nonce + 1);
        assert_eq!(
            KeyRecords::<TestStorage>::get(&acc),
            Some(KeyRecord::PrimaryKey(alice.did))
        );

        // A hybrid signature with another PQ key (same classical key) is rejected.
        let attacker = hybrid_pair(Sr25519Keyring::Alice, 12);
        let xt = signed_xt_by(acc.clone(), remark(), |b| attacker.sign(b));
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());

        // 4. One-way: the key can't be replaced, even with a valid proof for the new one.
        let replacement = hybrid_pair(Sr25519Keyring::Alice, 13);
        assert_noop!(
            System::upgrade_account_key(
                RuntimeOrigin::signed(acc.clone()),
                replacement.signer(),
                replacement.upgrade_proof()
            ),
            E::AccountKeyAlreadyRegistered
        );
    });
}

/// A classical account upgrades in place to a single ML-DSA-65 key.  The key's signatures are
/// bound to the account: the same key's signature for its own native account doesn't verify
/// for the upgraded one.
#[test]
fn classical_account_upgrades_to_single_pq_key_in_place() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let charlie = User::new(Sr25519Keyring::Charlie);
        let acc = charlie.acc();
        let pq = pq_pair(31);
        let key = PqMultiSigner::from(pq.public());
        upgrade(
            Sr25519Keyring::Charlie,
            key.clone(),
            signing::upgrade_proof(&pq, &key, &acc),
        );
        assert_eq!(System::account_key(&acc), Some(key));
        assert!(!Identity::classical_signature_allowed(&acc));

        let xt = sr_signed_xt(Sr25519Keyring::Charlie, remark());
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());

        // A signature made for the key's native account, claimed for the upgraded one.
        let native = pq_account(&pq);
        let xt = signed_xt_by(acc.clone(), remark(), |b| {
            signing::sign(&pq, &native, b, false)
        });
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());

        let nonce = System::account_nonce(&acc);
        let xt = signed_xt_by(acc.clone(), remark(), |b| {
            signing::sign(&pq, &acc, b, false)
        });
        assert_eq!(extra_weight(&xt), ml_dsa65_extra() + registry_read());
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid PQ tx"));
        assert_eq!(System::account_nonce(&acc), nonce + 1);
        assert_eq!(
            KeyRecords::<TestStorage>::get(&acc),
            Some(KeyRecord::PrimaryKey(charlie.did))
        );
        // An included key must equal the registered one.
        let xt = signed_xt_by(acc.clone(), remark(), |b| signing::sign(&pq, &acc, b, true));
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid PQ tx"));
        let other = pq_pair(32);
        let xt = signed_xt_by(acc.clone(), remark(), |b| {
            signing::sign(&other, &acc, b, true)
        });
        assert_eq!(Executive::apply_extrinsic(xt), bad_proof());
    });
}

/// Upgrades that must fail.
#[test]
fn invalid_upgrades_are_rejected() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let origin = || RuntimeOrigin::signed(bob.acc());
        let pair = hybrid_pair(Sr25519Keyring::Bob, 21);

        // A proof by another PQ key, or for another account.
        let other = hybrid_pair(Sr25519Keyring::Bob, 22);
        assert_noop!(
            System::upgrade_account_key(origin(), pair.signer(), other.upgrade_proof()),
            E::InvalidAccountKeyProof
        );
        let charlie = hybrid_pair(Sr25519Keyring::Charlie, 21);
        assert_noop!(
            System::upgrade_account_key(origin(), pair.signer(), charlie.upgrade_proof()),
            E::InvalidAccountKeyProof
        );
        // A hybrid key whose classical half is another account's key.
        assert_noop!(
            System::upgrade_account_key(origin(), charlie.signer(), charlie.upgrade_proof()),
            E::AccountKeyNotUpgradable
        );
        // A single PQ key with the hybrid key's proof (same PQ key, but the proof commits to the
        // whole hybrid key).
        let single = PqMultiSigner::from(pq_pair(21).public());
        assert_noop!(
            System::upgrade_account_key(origin(), single, pair.upgrade_proof()),
            E::InvalidAccountKeyProof
        );
        // A classical key.
        assert_noop!(
            System::upgrade_account_key(
                origin(),
                Sr25519Keyring::Bob.public().into(),
                pair.upgrade_proof()
            ),
            E::AccountKeyNotUpgradable
        );
        assert!(Identity::classical_signature_allowed(&bob.acc()));

        // An Ethereum-derived account can't be upgraded.
        let mut eth = [0xEEu8; 32];
        eth[..20].copy_from_slice(&[0x42; 20]);
        let eth = AccountId::new(eth);
        let pq = pq_pair(23);
        let key = PqMultiSigner::from(pq.public());
        assert_noop!(
            System::upgrade_account_key(
                RuntimeOrigin::signed(eth.clone()),
                key.clone(),
                signing::upgrade_proof(&pq, &key, &eth)
            ),
            E::AccountKeyNotUpgradable
        );
    });
}

/// A classical off-chain signature is never accepted for a native post-quantum account.
#[test]
fn off_chain_signature_rejected_for_pq_account() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let acc = pq_account(&pq_pair(1));
        assert!(!Identity::classical_signature_allowed(&acc));
        // Whatever the signature, the guard rejects it before any curve arithmetic.
        let sig = OffChainSignature::<TestStorage>::from(Sr25519Keyring::Alice.sign(b"m"));
        assert!(!sig.verify(&b"m"[..], &acc));
    });
}

/// An identity rotates its primary key from sr25519 to ML-DSA-65 with transaction signing only:
/// the current (sr25519) primary key authorizes the rotation, and the post-quantum key accepts
/// it with an ML-DSA-65 signed extrinsic.
#[test]
fn rotate_primary_key_from_sr25519_to_ml_dsa65() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let pq = pq_pair(7);
        let pq_acc = pq_account(&pq);
        Balances::make_free_balance_be(&pq_acc, FUNDS);

        // 1. Alice's sr25519 primary key authorizes the rotation.
        let target = Signatory::Account(pq_acc.clone());
        let call = RuntimeCall::Identity(pallet_identity::Call::add_authorization {
            target: target.clone(),
            data: AuthorizationData::RotatePrimaryKey,
            expiry: None,
        });
        let xt = sr_signed_xt(Sr25519Keyring::Alice, call);
        assert_ok!(Executive::apply_extrinsic(xt).expect("valid sr25519 tx"));
        let rotation_auth_id = get_last_auth_id(&target);

        // 2. The ML-DSA-65 key accepts it.
        let call =
            RuntimeCall::Identity(pallet_identity::Call::accept_primary_key { rotation_auth_id });
        assert_ok!(Executive::apply_extrinsic(pq_signed_xt(&pq, call)).expect("valid PQ tx"));

        assert_eq!(
            KeyRecords::<TestStorage>::get(&pq_acc),
            Some(KeyRecord::PrimaryKey(alice.did))
        );
        assert_eq!(KeyRecords::<TestStorage>::get(&alice.acc()), None);
        assert_eq!(
            pallet_identity::DidRecords::<TestStorage>::get(alice.did)
                .expect("identity")
                .primary_key,
            Some(pq_acc.clone())
        );

        // The new primary key acts for the identity.
        assert_ok!(Executive::apply_extrinsic(pq_signed_xt(&pq, remark())).expect("valid PQ tx"));
    });
}

/// The deposit held for a registered key: a flat 10 POLYX, whatever the key's size.
fn account_key_deposit() -> u128 {
    10 * polymesh_primitives::constants::currency::POLY
}

fn held_for_key(acc: &AccountId) -> u128 {
    use frame_support::traits::fungible::InspectHold;
    let reason = super::storage::RuntimeHoldReason::System(frame_system::HoldReason::AccountKey);
    Balances::balance_on_hold(&reason, acc)
}

/// Upgrading a classical account (single ML-DSA-65 key, or a larger ML-DSA-87 hybrid key) and
/// registering a native account's key each hold the same flat deposit.
#[test]
fn registered_keys_hold_a_flat_deposit() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let charlie = User::new(Sr25519Keyring::Charlie);
        let pq = pq_pair(31);
        let key = PqMultiSigner::from(pq.public());
        assert_eq!(held_for_key(&charlie.acc()), 0);
        let free = FUNDS;
        upgrade(
            Sr25519Keyring::Charlie,
            key.clone(),
            signing::upgrade_proof(&pq, &key, &charlie.acc()),
        );
        assert_eq!(held_for_key(&charlie.acc()), account_key_deposit());
        assert!(Balances::free_balance(&charlie.acc()) <= free - account_key_deposit());

        let dave = User::new(Sr25519Keyring::Dave);
        let pair = HybridPair::new(
            Sr25519Keyring::Dave.pair(),
            ml_dsa87::Pair::from_seed(&Seed([4; 64])),
        );
        upgrade(Sr25519Keyring::Dave, pair.signer(), pair.upgrade_proof());
        assert_eq!(held_for_key(&dave.acc()), account_key_deposit());

        let native = pq_pair(1);
        let acc = pq_account(&native);
        pq_identity(acc.clone());
        assert_ok!(System::register_account_key(
            RuntimeOrigin::signed(acc.clone()),
            native.public().into()
        ));
        assert_eq!(held_for_key(&acc), account_key_deposit());
    });
}

/// An account that can't pay the deposit can't register a key.
#[test]
fn key_registration_needs_the_deposit() {
    ExtBuilder::default().monied(true).build().execute_with(|| {
        let native = pq_pair(1);
        let acc = pq_account(&native);
        Balances::make_free_balance_be(&acc, account_key_deposit() - 1);
        assert!(System::register_account_key(
            RuntimeOrigin::signed(acc.clone()),
            native.public().into()
        )
        .is_err());
        assert_eq!(System::account_key(&acc), None);
        assert_eq!(held_for_key(&acc), 0);
    });
}
