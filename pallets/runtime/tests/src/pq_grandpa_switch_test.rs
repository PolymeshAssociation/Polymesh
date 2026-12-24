//! PQC POC: the `SessionKeys` translation of the switch to hybrid GRANDPA keys.

use crate::storage::pq_grandpa_switch::{HybridKeySessionKeys, SwitchGrandpaKeys};
use crate::storage::TestStorage;
use codec::Encode;
use frame_support::{storage::unhashed, traits::OnRuntimeUpgrade};
use polymesh_primitives::AccountId;
use sp_core::crypto::{key_types::GRANDPA, ByteArray};
use sp_runtime::app_crypto::placeholder_public;

#[test]
fn pq_grandpa_switch_moves_the_hybrid_key_into_grandpa() {
    sp_io::TestExternalities::default().execute_with(|| {
        let who = AccountId::from([1u8; 32]);
        let raw = who.encode();
        let old = HybridKeySessionKeys {
            grandpa: placeholder_public(b"gran", &raw),
            babe: placeholder_public(b"babe", &raw),
            im_online: placeholder_public(b"imon", &raw),
            authority_discovery: placeholder_public(b"audi", &raw),
            beefy: placeholder_public(b"beef", &raw),
            pq_seal: placeholder_public(b"pqsl", &raw),
            grandpa_pq: placeholder_public(b"grpq", &raw),
        };
        unhashed::put(
            &pallet_session::QueuedKeys::<TestStorage>::hashed_key(),
            &vec![(who.clone(), old.clone())],
        );
        unhashed::put(
            &pallet_session::NextKeys::<TestStorage>::hashed_key_for(&who),
            &old,
        );
        let grpq = sp_consensus_grandpa::GRANDPA_PQ;
        pallet_session::KeyOwner::<TestStorage>::insert((GRANDPA, old.grandpa.to_raw_vec()), &who);
        pallet_session::KeyOwner::<TestStorage>::insert((grpq, old.grandpa_pq.to_raw_vec()), &who);

        SwitchGrandpaKeys::on_runtime_upgrade();

        let next = pallet_session::NextKeys::<TestStorage>::get(&who).unwrap();
        assert_eq!(
            pallet_session::QueuedKeys::<TestStorage>::get(),
            vec![(who.clone(), next.clone())]
        );
        assert_eq!(next.grandpa, old.grandpa_pq);
        assert_eq!(next.pq_seal, old.pq_seal);
        let owner = |id, key: Vec<u8>| pallet_session::KeyOwner::<TestStorage>::get((id, key));
        assert_eq!(owner(GRANDPA, old.grandpa.to_raw_vec()), None);
        assert_eq!(owner(grpq, old.grandpa_pq.to_raw_vec()), Some(who.clone()));

        SwitchGrandpaKeys::on_runtime_upgrade();
        assert_eq!(
            pallet_session::NextKeys::<TestStorage>::get(&who),
            Some(next)
        );
    });
}
