use frame_support::pallet_prelude::DispatchError;
use frame_support::{assert_noop, assert_ok};
use sp_keyring::Sr25519Keyring;

use pallet_group::{self as group};
use pallet_identity as identity;
use polymesh_primitives::traits::group::GroupTrait;
use polymesh_primitives::IdentityId;

use super::storage::{get_identity_id, register_keyring_account, TestStorage};
use super::ExtBuilder;

type CommitteeGroup = group::Pallet<TestStorage, group::Instance1>;
type Origin = <TestStorage as frame_system::Config>::RuntimeOrigin;
type Identity = identity::Pallet<TestStorage>;

#[test]
fn query_membership_works() {
    let committee = [
        Sr25519Keyring::Alice.to_account_id(),
        Sr25519Keyring::Bob.to_account_id(),
    ]
    .to_vec();

    ExtBuilder::default()
        .governance_committee(committee)
        .build()
        .execute_with(|| {
            let committee = [
                get_identity_id(Sr25519Keyring::Bob).unwrap(),
                get_identity_id(Sr25519Keyring::Alice).unwrap(),
            ]
            .to_vec();

            assert_eq!(CommitteeGroup::get_members(), committee);
        });
}

#[test]
fn add_member_works() {
    let committee = [Sr25519Keyring::Alice.to_account_id()].to_vec();
    ExtBuilder::default()
        .governance_committee(committee)
        .build()
        .execute_with(add_member_works_we)
}

fn add_member_works_we() {
    let root = Origin::from(frame_system::RawOrigin::Root);
    let non_root = Origin::signed(Sr25519Keyring::Bob.to_account_id());

    assert_noop!(
        CommitteeGroup::add_member(non_root, IdentityId::from(3)),
        DispatchError::BadOrigin
    );

    let alice_id = get_identity_id(Sr25519Keyring::Alice).unwrap();

    assert_noop!(
        CommitteeGroup::add_member(root.clone(), alice_id),
        group::Error::<TestStorage, group::Instance1>::DuplicateMember
    );
    assert_ok!(CommitteeGroup::add_member(
        root.clone(),
        IdentityId::from(4)
    ));
    assert_eq!(
        CommitteeGroup::get_members(),
        vec![alice_id, IdentityId::from(4)]
    );
}

#[test]
fn active_limit_works() {
    ExtBuilder::default()
        .governance_committee([Sr25519Keyring::Alice.to_account_id()].to_vec())
        .build()
        .execute_with(|| {
            let root = Origin::from(frame_system::RawOrigin::Root);
            let alice_signer = Origin::signed(Sr25519Keyring::Alice.to_account_id());
            let alice_id = get_identity_id(Sr25519Keyring::Alice).unwrap();

            assert_ok!(CommitteeGroup::add_member(
                root.clone(),
                IdentityId::from(4)
            ));
            assert_eq!(
                CommitteeGroup::get_members(),
                vec![alice_id, IdentityId::from(4)]
            );

            let bob_id = register_keyring_account(Sr25519Keyring::Bob).unwrap();
            let charlie_id = register_keyring_account(Sr25519Keyring::Charlie).unwrap();
            assert_ok!(CommitteeGroup::set_active_members_limit(root.clone(), 1));
            assert_noop!(
                CommitteeGroup::add_member(root.clone(), bob_id),
                group::Error::<TestStorage, group::Instance1>::ActiveMembersLimitExceeded,
            );
            assert_ok!(CommitteeGroup::set_active_members_limit(root.clone(), 2));
            assert_noop!(
                CommitteeGroup::add_member(root.clone(), bob_id),
                group::Error::<TestStorage, group::Instance1>::ActiveMembersLimitExceeded,
            );
            assert_ok!(CommitteeGroup::set_active_members_limit(root.clone(), 3));
            assert_ok!(CommitteeGroup::add_member(root.clone(), bob_id));
            assert_eq!(
                CommitteeGroup::get_members(),
                vec![alice_id, IdentityId::from(4), bob_id]
            );
            assert_noop!(
                CommitteeGroup::add_member(root.clone(), charlie_id),
                group::Error::<TestStorage, group::Instance1>::ActiveMembersLimitExceeded,
            );

            // Test swap, remove, and abdicate.
            assert_ok!(CommitteeGroup::swap_member(
                root.clone(),
                alice_id,
                charlie_id,
            ));
            assert_ok!(CommitteeGroup::remove_member(root.clone(), charlie_id));
            assert_ok!(CommitteeGroup::add_member(root.clone(), alice_id));
            assert_ok!(CommitteeGroup::abdicate_membership(alice_signer));
            assert_ok!(CommitteeGroup::add_member(root.clone(), alice_id));

            // Lower limit below current size; remove, but then we cannot add.
            assert_ok!(CommitteeGroup::set_active_members_limit(root.clone(), 0));
            assert_ok!(CommitteeGroup::remove_member(root.clone(), alice_id));
            assert_noop!(
                CommitteeGroup::add_member(root.clone(), charlie_id),
                group::Error::<TestStorage, group::Instance1>::ActiveMembersLimitExceeded,
            );

            // Limit is 0, try to reset to empty vec.
            assert_ok!(CommitteeGroup::reset_members(root.clone(), vec![]));
            // Raise to 2, and reset to 2 members, should also work.
            assert_ok!(CommitteeGroup::set_active_members_limit(root.clone(), 2));
            assert_ok!(CommitteeGroup::reset_members(
                root.clone(),
                vec![alice_id, bob_id]
            ));
            // Resetting to 3 members doesn't, however.
            assert_noop!(
                CommitteeGroup::reset_members(root, vec![alice_id, bob_id, charlie_id]),
                group::Error::<TestStorage, group::Instance1>::ActiveMembersLimitExceeded,
            );
        });
}

#[test]
fn remove_member_works() {
    let committee = [
        Sr25519Keyring::Alice.to_account_id(),
        Sr25519Keyring::Bob.to_account_id(),
    ]
    .to_vec();

    ExtBuilder::default()
        .governance_committee(committee)
        .build()
        .execute_with(remove_member_works_we)
}

fn remove_member_works_we() {
    let root = Origin::from(frame_system::RawOrigin::Root);
    let non_root = Origin::signed(Sr25519Keyring::Charlie.to_account_id());

    assert_noop!(
        CommitteeGroup::remove_member(non_root, IdentityId::from(3)),
        DispatchError::BadOrigin
    );
    assert_noop!(
        CommitteeGroup::remove_member(root.clone(), IdentityId::from(5)),
        group::Error::<TestStorage, group::Instance1>::NoSuchMember
    );
    let alice_id = get_identity_id(Sr25519Keyring::Alice).unwrap();
    let bob_id = get_identity_id(Sr25519Keyring::Bob).unwrap();
    assert_ok!(CommitteeGroup::remove_member(root, alice_id));
    assert_eq!(CommitteeGroup::get_members(), [bob_id].to_vec());
}

#[test]
fn swap_member_works() {
    let committee = [
        Sr25519Keyring::Alice.to_account_id(),
        Sr25519Keyring::Bob.to_account_id(),
    ]
    .to_vec();

    ExtBuilder::default()
        .governance_committee(committee)
        .build()
        .execute_with(swap_member_works_we);
}

fn swap_member_works_we() {
    let root = Origin::from(frame_system::RawOrigin::Root);
    let non_root = Origin::signed(Sr25519Keyring::Charlie.to_account_id());
    let alice_id = get_identity_id(Sr25519Keyring::Alice).unwrap();
    let bob_id = get_identity_id(Sr25519Keyring::Bob).unwrap();
    let charlie_id = register_keyring_account(Sr25519Keyring::Charlie).unwrap();

    assert_noop!(
        CommitteeGroup::swap_member(non_root, alice_id, IdentityId::from(5)),
        DispatchError::BadOrigin
    );
    assert_noop!(
        CommitteeGroup::swap_member(root.clone(), IdentityId::from(5), IdentityId::from(6)),
        group::Error::<TestStorage, group::Instance1>::NoSuchMember
    );
    assert_noop!(
        CommitteeGroup::swap_member(root.clone(), alice_id, bob_id),
        group::Error::<TestStorage, group::Instance1>::DuplicateMember
    );
    assert_ok!(CommitteeGroup::swap_member(root.clone(), bob_id, bob_id));
    assert_eq!(CommitteeGroup::get_members(), [bob_id, alice_id].to_vec());
    assert_ok!(CommitteeGroup::swap_member(
        root.clone(),
        alice_id,
        charlie_id
    ));
    assert_eq!(CommitteeGroup::get_members(), [bob_id, charlie_id].to_vec());
}

#[test]
fn reset_members_works() {
    let committee = [
        Sr25519Keyring::Alice.to_account_id(),
        Sr25519Keyring::Bob.to_account_id(),
    ]
    .to_vec();
    ExtBuilder::default()
        .governance_committee(committee)
        .build()
        .execute_with(reset_members_works_we);
}

fn reset_members_works_we() {
    let root = Origin::from(frame_system::RawOrigin::Root);
    let non_root = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let new_committee = (4..=6).map(IdentityId::from).collect::<Vec<_>>();
    assert_noop!(
        CommitteeGroup::reset_members(non_root, new_committee.clone()),
        DispatchError::BadOrigin
    );
    assert_ok!(CommitteeGroup::reset_members(root, new_committee.clone()));
    assert_eq!(CommitteeGroup::get_members(), new_committee);
}

#[test]
fn rage_quit() {
    ExtBuilder::default().build().execute_with(rage_quit_we);
}

fn rage_quit_we() {
    let root = Origin::from(frame_system::RawOrigin::Root);

    // 1. Add members to committee
    let alice_signer = Origin::signed(Sr25519Keyring::Alice.to_account_id());
    let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
    let bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
    let charlie_signer = Origin::signed(Sr25519Keyring::Charlie.to_account_id());
    let charlie_did = register_keyring_account(Sr25519Keyring::Charlie).unwrap();
    let ferdie_signer = Origin::signed(Sr25519Keyring::Ferdie.to_account_id());
    let ferdie_did = register_keyring_account(Sr25519Keyring::Ferdie).unwrap();

    // 0. Threshold is 2/3
    let committee = vec![alice_did, bob_did, charlie_did];
    assert_ok!(CommitteeGroup::reset_members(root.clone(), committee));

    // Ferdie is NOT a member
    assert_eq!(CommitteeGroup::is_member(&ferdie_did), false);
    assert_noop!(
        CommitteeGroup::abdicate_membership(ferdie_signer),
        group::Error::<TestStorage, group::Instance1>::NoSuchMember
    );

    // Bob quits, its vote should be removed.
    assert_eq!(CommitteeGroup::is_member(&bob_did), true);
    assert_ok!(CommitteeGroup::abdicate_membership(bob_signer.clone()));
    assert_eq!(CommitteeGroup::is_member(&bob_did), false);

    // Charlie quits, its vote should be removed and
    // propose should be accepted.
    assert_eq!(CommitteeGroup::is_member(&charlie_did), true);
    assert_ok!(CommitteeGroup::abdicate_membership(charlie_signer.clone()));
    assert_eq!(CommitteeGroup::is_member(&charlie_did), false);

    // Alice should not quit because she is the last member.
    assert_eq!(CommitteeGroup::is_member(&alice_did), true);
    assert_noop!(
        CommitteeGroup::abdicate_membership(alice_signer),
        group::Error::<TestStorage, group::Instance1>::LastMemberCannotQuit
    );
    assert_eq!(CommitteeGroup::is_member(&alice_did), true);
}

#[test]
fn disable_member() {
    ExtBuilder::default()
        .build()
        .execute_with(disable_member_we);
}

fn disable_member_we() {
    let root = Origin::from(frame_system::RawOrigin::Root);
    let alice_id = register_keyring_account(Sr25519Keyring::Alice).unwrap();
    let bob_id = register_keyring_account(Sr25519Keyring::Bob).unwrap();
    let charlie_id = register_keyring_account(Sr25519Keyring::Charlie).unwrap();

    let mut committee = vec![alice_id, bob_id, charlie_id];
    committee.sort();
    assert_ok!(CommitteeGroup::reset_members(
        root.clone(),
        committee.clone()
    ));

    assert_eq!(CommitteeGroup::get_members(), committee);

    // Revoke.
    assert_ok!(CommitteeGroup::disable_member(
        root.clone(),
        bob_id,
        None,
        None
    ));
    assert_eq!(CommitteeGroup::get_members(), vec![alice_id, charlie_id]);
    assert_eq!(
        CommitteeGroup::get_valid_members(),
        vec![alice_id, charlie_id, bob_id]
    );

    // Revoke at
    assert_ok!(CommitteeGroup::disable_member(
        root.clone(),
        charlie_id,
        Some(10),
        None
    ));
    assert_eq!(CommitteeGroup::get_members(), vec![alice_id]);
    assert_eq!(
        CommitteeGroup::get_valid_members_at(10),
        vec![alice_id, bob_id]
    );
    assert_eq!(
        CommitteeGroup::get_valid_members_at(9),
        vec![alice_id, bob_id, charlie_id]
    );
}

#[test]
fn remove_inactive_member_keeps_order() {
    ExtBuilder::default().build().execute_with(|| {
        let root = Origin::from(frame_system::RawOrigin::Root);
        let mut ids = [
            Sr25519Keyring::Alice,
            Sr25519Keyring::Bob,
            Sr25519Keyring::Charlie,
            Sr25519Keyring::Dave,
        ]
        .iter()
        .map(|k| register_keyring_account(*k).unwrap())
        .collect::<Vec<_>>();
        ids.sort();

        assert_ok!(CommitteeGroup::reset_members(root.clone(), ids.clone()));
        for id in &ids {
            assert_ok!(CommitteeGroup::disable_member(
                root.clone(),
                *id,
                None,
                None
            ));
        }

        let inactive_ids = || -> Vec<IdentityId> {
            CommitteeGroup::inactive_members()
                .iter()
                .map(|m| m.id)
                .collect()
        };
        assert_eq!(inactive_ids(), ids);

        // Removing the first inactive member must not move the last one into its place.
        assert_ok!(CommitteeGroup::remove_member(root.clone(), ids[0]));
        assert_eq!(inactive_ids(), ids[1..].to_vec());

        // The last member is still found by lookups.
        assert_ok!(CommitteeGroup::remove_member(root.clone(), ids[3]));
        assert_eq!(inactive_ids(), ids[1..3].to_vec());
    });
}
