//! PQC POC: the `SessionKeys` migration from the classical runtime.

use crate::storage::pq_upgrade::{placeholder, AddPqSessionKeys, ClassicalSessionKeys};
use crate::storage::TestStorage;
use codec::Encode;
use frame_support::{storage::unhashed, traits::OnRuntimeUpgrade};
use polymesh_primitives::AccountId;
use sp_core::crypto::ByteArray;

#[test]
fn pq_upgrade_translates_classical_session_keys() {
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

        let queued = pallet_session::QueuedKeys::<TestStorage>::get();
        let next = pallet_session::NextKeys::<TestStorage>::get(&who).unwrap();
        assert_eq!(queued, vec![(who.clone(), next.clone())]);
        assert_eq!(next.babe, old.babe);
        assert_eq!(next.grandpa, old.grandpa);
        assert_eq!(next.beefy, old.beefy);
        assert_eq!(next.im_online, placeholder(&who, b"imon"));
        assert_eq!(next.pq_seal, placeholder(&who, b"pqsl"));
        assert_eq!(
            next.grandpa_pq,
            sp_consensus_grandpa::hybrid::placeholder(&who.encode())
        );
        assert!(!zero_run(next.im_online.as_slice()));
        assert!(!zero_run(next.pq_seal.as_slice()));
        assert!(!zero_run(next.grandpa_pq.as_slice()));
        #[cfg(feature = "fn-dsa")]
        assert_eq!(next.grandpa_pq.as_slice().len(), 32 + 897);
        #[cfg(not(feature = "fn-dsa"))]
        assert_eq!(next.grandpa_pq.as_slice().len(), 32 + 1952);

        AddPqSessionKeys::on_runtime_upgrade();
        assert_eq!(
            pallet_session::NextKeys::<TestStorage>::get(&who),
            Some(next)
        );
    });
}

fn zero_run(key: &[u8]) -> bool {
    key.windows(32).any(|w| w.iter().all(|b| *b == 0))
}
