//! The `SessionKeys` migration from the classical runtime.

use crate::storage::pq_upgrade::{AddPqSessionKeys, ClassicalSessionKeys};
use crate::storage::{ImOnline, PqSeal, TestStorage};
use codec::Encode;
use frame_support::{storage::unhashed, traits::OnRuntimeUpgrade};
use polymesh_primitives::AccountId;
use sp_core::crypto::ByteArray;

#[test]
fn pq_upgrade_adds_placeholder_pq_keys() {
    sp_io::TestExternalities::default().execute_with(|| {
        let who = AccountId::from([1u8; 32]);
        let key = |b: u8, len: usize| vec![b; len];
        let old = ClassicalSessionKeys {
            grandpa: ByteArray::from_slice(&key(2, 32)).unwrap(),
            babe: ByteArray::from_slice(&key(3, 32)).unwrap(),
            im_online: ByteArray::from_slice(&key(4, 32)).unwrap(),
            authority_discovery: ByteArray::from_slice(&key(5, 32)).unwrap(),
            beefy: ByteArray::from_slice(&key(7, 33)).unwrap(),
        };
        unhashed::put(
            &pallet_session::QueuedKeys::<TestStorage>::hashed_key(),
            &vec![(who.clone(), old.clone())],
        );
        unhashed::put(
            &pallet_session::NextKeys::<TestStorage>::hashed_key_for(&who),
            &old,
        );

        AddPqSessionKeys::on_runtime_upgrade();

        let next = pallet_session::NextKeys::<TestStorage>::get(&who).unwrap();
        assert_eq!(
            pallet_session::QueuedKeys::<TestStorage>::get(),
            vec![(who.clone(), next.clone())]
        );
        assert_eq!(
            (&next.grandpa, &next.babe, &next.im_online, &next.beefy),
            (&old.grandpa, &old.babe, &old.im_online, &old.beefy)
        );
        assert_eq!(next.pq_seal, PqSeal::placeholder(&who));
        assert_eq!(next.im_online_pq, ImOnline::pq_placeholder(&who));
        assert_eq!(
            next.grandpa_pq,
            sp_consensus_grandpa::pq::placeholder(&who.encode())
        );
        assert_ne!(next.im_online_pq.as_slice(), next.pq_seal.as_slice());
        assert_ne!(next.grandpa_pq.as_slice(), next.pq_seal.as_slice());

        AddPqSessionKeys::on_runtime_upgrade();
        assert_eq!(
            pallet_session::NextKeys::<TestStorage>::get(&who),
            Some(next)
        );
    });
}
