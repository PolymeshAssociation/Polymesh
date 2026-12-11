use frame_support::pallet_prelude::DispatchError;
use frame_support::{assert_noop, assert_ok, dispatch::DispatchResult};
use frame_system::{EventRecord, Phase};
use sp_core::H256;
use sp_keyring::Sr25519Keyring;
use sp_runtime::traits::Hash;
use std::convert::TryFrom;

use pallet_committee::{self as committee, Event as CommitteeRawEvent, Members};
use pallet_committee::{PolymeshVotes, Proposals, ReleaseCoordinator, VoteThreshold, Voting};
use pallet_group as group;
use pallet_identity as identity;
use pallet_pips::{PipId, ProposalState, ProposalStates, SnapshotResult};
use polymesh_primitives::{IdentityId, MaybeBlock};

use super::ext_builder::{ExtBuilder, COOL_OFF_PERIOD};
use super::storage::{fast_forward_blocks, get_identity_id, register_keyring_account};
use super::storage::{root, EventTest, RuntimeCall, TestStorage};

type Committee = committee::Pallet<TestStorage, committee::Instance1>;
type CommitteeGroup = group::Pallet<TestStorage, group::Instance1>;
type System = frame_system::Pallet<TestStorage>;
type Identity = identity::Pallet<TestStorage>;
type Pips = pallet_pips::Pallet<TestStorage>;
type Origin = <TestStorage as frame_system::Config>::RuntimeOrigin;

#[test]
fn motions_basic_environment_works() {
    let committee = [
        Sr25519Keyring::Alice.to_account_id(),
        Sr25519Keyring::Bob.to_account_id(),
    ]
    .to_vec();
    ExtBuilder::default()
        .governance_committee(committee)
        .build()
        .execute_with(motions_basic_environment_works_we);
}

fn motions_basic_environment_works_we() {
    let mut committee = [Sr25519Keyring::Alice, Sr25519Keyring::Bob]
        .iter()
        .map(|key| get_identity_id(*key).unwrap())
        .collect::<Vec<_>>();
    committee.sort();

    System::set_block_number(1);
    assert_eq!(
        Members::<TestStorage, committee::Instance1>::get(),
        committee
    );
    assert_eq!(
        Proposals::<TestStorage, committee::Instance1>::get(),
        vec![]
    );
}

fn make_proposal(value: u64) -> RuntimeCall {
    RuntimeCall::Identity(identity::Call::accept_primary_key {
        rotation_auth_id: value,
    })
}

const APPROVE_0: &[(PipId, SnapshotResult)] = &[(PipId(0), SnapshotResult::Approve)];

pub fn set_members(ids: Vec<IdentityId>) {
    CommitteeGroup::reset_members(root(), ids).unwrap();
}

fn assert_mem_len(len: u32) {
    assert_ok!(
        u32::try_from((Members::<TestStorage, committee::Instance1>::get()).len()),
        len
    );
}

fn assert_mem(who: IdentityId, is: bool) {
    assert_eq!(Committee::ensure_did_is_member(&who).is_ok(), is);
}

fn abdicate_membership(who: IdentityId, signer: &Origin, n: u32) {
    assert_mem_len(n);
    assert_mem(who, true);
    assert_ok!(CommitteeGroup::abdicate_membership(signer.clone()));
    assert_mem(who, false);
    assert_mem_len(n - 1);
}

fn prepare_proposal(ring: Sr25519Keyring) {
    let proposal = make_proposal(42);
    let acc = ring.to_account_id();
    assert_ok!(Pips::propose(
        Origin::signed(acc),
        Box::new(proposal.clone()),
        50,
        None,
        None,
    ));
    fast_forward_blocks(COOL_OFF_PERIOD);
}

fn check_scheduled(id: PipId) {
    assert_eq!(
        ProposalStates::<TestStorage>::get(id).unwrap(),
        ProposalState::Scheduled
    );
}

fn enact_snapshot_results_call() -> RuntimeCall {
    RuntimeCall::Pips(pallet_pips::Call::enact_snapshot_results {
        results: APPROVE_0.into(),
    })
}

fn hash_enact_snapshot_results() -> H256 {
    let call = enact_snapshot_results_call();
    <TestStorage as frame_system::Config>::Hashing::hash_of(&call)
}

fn vote(who: &Origin, approve: bool) -> DispatchResult {
    Committee::vote_or_propose(
        who.clone(),
        approve,
        Box::new(enact_snapshot_results_call()),
    )
}

#[test]
fn single_member_committee_works() {
    ExtBuilder::default()
        .build()
        .execute_with(single_member_committee_works_we);
}

fn single_member_committee_works_we() {
    System::set_block_number(1);

    let alice_ring = Sr25519Keyring::Alice;
    let alice_signer = Origin::signed(alice_ring.to_account_id());
    let alice_did = register_keyring_account(alice_ring).unwrap();

    set_members(vec![alice_did]);

    // Proposal is executed if committee is comprised of a single member
    prepare_proposal(alice_ring);
    assert_ok!(Pips::snapshot(alice_signer.clone(), 1000));
    assert_eq!(
        Proposals::<TestStorage, committee::Instance1>::get(),
        vec![]
    );

    assert_ok!(vote(&alice_signer, true));
    check_scheduled(PipId(0));
    let hash = hash_enact_snapshot_results();
    let expected_event = EventRecord {
        phase: Phase::Initialization,
        event: EventTest::PolymeshCommittee(CommitteeRawEvent::Executed(
            Some(alice_did),
            hash,
            Ok(()),
        )),
        topics: vec![],
    };
    assert_eq!(System::events().contains(&expected_event), true);
}

#[test]
fn preventing_motions_from_non_members_works() {
    ExtBuilder::default()
        .build()
        .execute_with(preventing_motions_from_non_members_works_we);
}

fn preventing_motions_from_non_members_works_we() {
    System::set_block_number(1);

    let alice_ring = Sr25519Keyring::Alice;
    let alice_signer = Origin::signed(alice_ring.to_account_id());
    let _ = register_keyring_account(alice_ring).unwrap();

    prepare_proposal(alice_ring);
    assert_noop!(
        Pips::snapshot(alice_signer.clone(), 1000),
        pallet_pips::Error::<TestStorage>::NotACommitteeMember
    );
    assert_eq!(
        Proposals::<TestStorage, committee::Instance1>::get(),
        vec![]
    );
    assert_noop!(
        vote(&alice_signer, true),
        committee::Error::<TestStorage, committee::Instance1>::NotAMember
    );
}

#[test]
fn preventing_voting_from_non_members_works() {
    ExtBuilder::default()
        .build()
        .execute_with(preventing_voting_from_non_members_works_we);
}

fn preventing_voting_from_non_members_works_we() {
    System::set_block_number(1);

    let alice_ring = Sr25519Keyring::Alice;
    let alice_signer = Origin::signed(alice_ring.to_account_id());
    let alice_did = register_keyring_account(alice_ring).unwrap();
    let bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let _ = register_keyring_account(Sr25519Keyring::Bob).unwrap();

    set_members(vec![alice_did]);
    prepare_proposal(alice_ring);
    assert_ok!(Pips::snapshot(alice_signer.clone(), 1000));
    assert_eq!(
        Proposals::<TestStorage, committee::Instance1>::get(),
        vec![]
    );
    assert_noop!(
        vote(&bob_signer, true),
        committee::Error::<TestStorage, committee::Instance1>::NotAMember
    );
}

#[test]
fn motions_revoting_works() {
    ExtBuilder::default()
        .build()
        .execute_with(motions_revoting_works_we);
}

fn motions_revoting_works_we() {
    System::set_block_number(1);

    let alice_ring = Sr25519Keyring::Alice;
    let alice_signer = Origin::signed(alice_ring.to_account_id());
    let alice_did = register_keyring_account(alice_ring).unwrap();
    let _bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
    let _charlie_signer = Origin::signed(Sr25519Keyring::Charlie.to_account_id());
    let charlie_did = register_keyring_account(Sr25519Keyring::Charlie).unwrap();

    set_members(vec![alice_did, bob_did, charlie_did]);
    prepare_proposal(alice_ring);
    assert_eq!(
        Proposals::<TestStorage, committee::Instance1>::get(),
        vec![]
    );

    assert_ok!(vote(&alice_signer, true));
    let enact_hash = hash_enact_snapshot_results();
    assert_eq!(
        Voting::<TestStorage, committee::Instance1>::get(&enact_hash),
        Some(PolymeshVotes {
            index: 0,
            ayes: vec![alice_did],
            nays: vec![],
            expiry: <_>::default(),
        })
    );
    assert_noop!(
        vote(&alice_signer, true),
        committee::Error::<TestStorage, committee::Instance1>::DuplicateVote
    );
    assert_ok!(vote(&alice_signer, false));
    assert_eq!(
        Voting::<TestStorage, committee::Instance1>::get(&enact_hash),
        Some(PolymeshVotes {
            index: 0,
            ayes: vec![],
            nays: vec![alice_did],
            expiry: <_>::default(),
        })
    );
    assert_noop!(
        vote(&alice_signer, false),
        committee::Error::<TestStorage, committee::Instance1>::DuplicateVote
    );
}

#[test]
fn first_vote_cannot_be_reject() {
    ExtBuilder::default()
        .build()
        .execute_with(first_vote_cannot_be_reject_we);
}

fn first_vote_cannot_be_reject_we() {
    System::set_block_number(1);

    let alice_ring = Sr25519Keyring::Alice;
    let alice_did = register_keyring_account(alice_ring).unwrap();
    let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
    let charlie_did = register_keyring_account(Sr25519Keyring::Charlie).unwrap();

    set_members(vec![alice_did, bob_did, charlie_did]);
    prepare_proposal(alice_ring);
    assert_eq!(
        Proposals::<TestStorage, committee::Instance1>::get(),
        vec![]
    );
    assert_noop!(
        vote(&Origin::signed(alice_ring.to_account_id()), false),
        committee::Error::<TestStorage, committee::Instance1>::FirstVoteReject
    );
}

#[test]
fn changing_vote_threshold_works() {
    ExtBuilder::default()
        .governance_committee_vote_threshold((1, 1))
        .build()
        .execute_with(changing_vote_threshold_works_we);
}

#[test]
fn set_vote_threshold_rejects_invalid_proportions() {
    ExtBuilder::default().build().execute_with(|| {
        for (n, d) in [(0, 1), (0, 0), (1, 0), (2, 1)] {
            assert_noop!(
                Committee::set_vote_threshold(gc_vmo(), n, d),
                committee::Error::<TestStorage, committee::Instance1>::InvalidProportion
            );
        }
        assert_ok!(Committee::set_vote_threshold(gc_vmo(), 1, 1));
        assert_ok!(Committee::set_vote_threshold(
            gc_vmo(),
            u32::MAX - 1,
            u32::MAX
        ));
        assert_eq!(
            VoteThreshold::<TestStorage, committee::Instance1>::get(),
            (u32::MAX - 1, u32::MAX)
        );
    });
}

#[test]
fn large_vote_threshold_does_not_overflow() {
    ExtBuilder::default()
        .governance_committee_vote_threshold((u32::MAX - 1, u32::MAX))
        .build()
        .execute_with(|| {
            let alice_signer = Origin::signed(Sr25519Keyring::Alice.to_account_id());
            let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
            let bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
            let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
            set_members(vec![alice_did, bob_did]);

            let call = Box::new(RuntimeCall::PolymeshCommittee(
                pallet_committee::Call::set_vote_threshold { n: 1, d: 2 },
            ));
            // One aye out of two seats is below the threshold.
            assert_ok!(Committee::vote_or_propose(alice_signer, true, call.clone()));
            assert_eq!(
                VoteThreshold::<TestStorage, committee::Instance1>::get(),
                (u32::MAX - 1, u32::MAX)
            );
            // Two ayes out of two seats meet it.
            assert_ok!(Committee::vote_or_propose(bob_signer, true, call));
            assert_eq!(
                VoteThreshold::<TestStorage, committee::Instance1>::get(),
                (1, 2)
            );
        });
}

/// Constructs an origin for the governance council voting majority.
pub fn gc_vmo() -> Origin {
    pallet_committee::Origin::<TestStorage, committee::Instance1>::Endorsed(<_>::default()).into()
}

fn changing_vote_threshold_works_we() {
    let alice_signer = Origin::signed(Sr25519Keyring::Alice.to_account_id());
    let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
    let bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
    set_members(vec![alice_did, bob_did]);

    assert_eq!(
        VoteThreshold::<TestStorage, committee::Instance1>::get(),
        (1, 1)
    );

    let call_svt = Box::new(RuntimeCall::PolymeshCommittee(
        pallet_committee::Call::set_vote_threshold { n: 4, d: 17 },
    ));
    assert_ok!(Committee::vote_or_propose(
        alice_signer,
        true,
        call_svt.clone()
    ));
    assert_ok!(Committee::vote_or_propose(
        bob_signer,
        true,
        call_svt.clone()
    ));

    assert_eq!(
        VoteThreshold::<TestStorage, committee::Instance1>::get(),
        (4, 17)
    );
}

#[test]
fn rage_quit() {
    ExtBuilder::default()
        .governance_committee_vote_threshold((2, 3))
        .build()
        .execute_with(rage_quit_we);
}

fn rage_quit_we() {
    // 1. Add members to committee
    let alice_ring = Sr25519Keyring::Alice;
    let alice_signer = Origin::signed(alice_ring.to_account_id());
    let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
    let bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
    let charlie_signer = Origin::signed(Sr25519Keyring::Charlie.to_account_id());
    let charlie_did = register_keyring_account(Sr25519Keyring::Charlie).unwrap();
    let dave_did = register_keyring_account(Sr25519Keyring::Dave).unwrap();
    let ferdie_signer = Origin::signed(Sr25519Keyring::Ferdie.to_account_id());
    let ferdie_did = register_keyring_account(Sr25519Keyring::Ferdie).unwrap();
    set_members(vec![alice_did, bob_did, charlie_did, dave_did]);
    assert_mem_len(4);

    // Ferdie is NOT a member
    assert_mem(ferdie_did, false);
    assert_noop!(
        CommitteeGroup::abdicate_membership(ferdie_signer),
        group::Error::<TestStorage, group::Instance1>::NoSuchMember
    );

    // Make a proposal... only Alice & Bob approve it.
    prepare_proposal(alice_ring);
    assert_ok!(Pips::snapshot(alice_signer.clone(), 1000));
    assert_eq!(
        Proposals::<TestStorage, committee::Instance1>::get(),
        vec![]
    );

    assert_ok!(vote(&bob_signer, true));
    assert_ok!(vote(&charlie_signer, false));
    let enact_hash = hash_enact_snapshot_results();
    assert_eq!(
        Voting::<TestStorage, committee::Instance1>::get(&enact_hash),
        Some(PolymeshVotes {
            index: 0,
            ayes: vec![bob_did],
            nays: vec![charlie_did],
            expiry: <_>::default(),
        })
    );

    // Bob quits, its vote should be removed.
    abdicate_membership(bob_did, &bob_signer, 4);
    assert_eq!(
        Voting::<TestStorage, committee::Instance1>::get(&enact_hash),
        Some(PolymeshVotes {
            index: 0,
            ayes: vec![],
            nays: vec![charlie_did],
            expiry: <_>::default(),
        })
    );

    // Charlie quits, its vote should be removed.
    abdicate_membership(charlie_did, &charlie_signer, 3);
    assert_eq!(
        Voting::<TestStorage, committee::Instance1>::get(&enact_hash),
        Some(PolymeshVotes {
            index: 0,
            ayes: vec![],
            nays: vec![],
            expiry: <_>::default(),
        })
    );

    set_members(vec![alice_did, bob_did, charlie_did]);
    assert_ok!(vote(&bob_signer, false));
    assert_noop!(
        vote(&bob_signer, false),
        committee::Error::<TestStorage, committee::Instance1>::DuplicateVote
    );
    assert_eq!(
        Voting::<TestStorage, committee::Instance1>::get(&enact_hash),
        Some(PolymeshVotes {
            index: 0,
            ayes: vec![],
            nays: vec![bob_did],
            expiry: <_>::default(),
        })
    );
    assert_ok!(vote(&alice_signer, true));
    assert_eq!(
        Voting::<TestStorage, committee::Instance1>::get(&enact_hash),
        Some(PolymeshVotes {
            index: 0,
            ayes: vec![alice_did],
            nays: vec![bob_did],
            expiry: <_>::default(),
        })
    );

    // Alice should not quit because she is the last member.
    System::reset_events();
    abdicate_membership(charlie_did, &charlie_signer, 3);
    abdicate_membership(bob_did, &bob_signer, 2);
    assert_eq!(
        Voting::<TestStorage, committee::Instance1>::get(&enact_hash),
        None
    );
    assert_mem(alice_did, true);
    assert_noop!(
        CommitteeGroup::abdicate_membership(alice_signer),
        group::Error::<TestStorage, group::Instance1>::LastMemberCannotQuit
    );
    assert_mem(alice_did, true);

    // By quitting, only alice remains, so threshold passes, and therefore proposal is executed.
    check_scheduled(PipId(0));
    let hash = hash_enact_snapshot_results();
    let expected_event = EventRecord {
        phase: Phase::Initialization,
        event: EventTest::PolymeshCommittee(CommitteeRawEvent::Executed(None, hash, Ok(()))),
        topics: vec![],
    };
    assert_eq!(System::events().contains(&expected_event), true);
}

#[test]
fn release_coordinator() {
    let committee = [
        Sr25519Keyring::Alice.to_account_id(),
        Sr25519Keyring::Bob.to_account_id(),
    ]
    .to_vec();
    ExtBuilder::default()
        .governance_committee(committee)
        .governance_committee_vote_threshold((2, 3))
        .build()
        .execute_with(release_coordinator_we);
}

fn release_coordinator_we() {
    let alice = Origin::signed(Sr25519Keyring::Alice.to_account_id());
    let alice_id = get_identity_id(Sr25519Keyring::Alice).expect("Alice is part of the committee");
    let bob = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let bob_id = get_identity_id(Sr25519Keyring::Bob).expect("Bob is part of the committee");
    let charlie_id = register_keyring_account(Sr25519Keyring::Charlie).unwrap();

    assert_eq!(
        ReleaseCoordinator::<TestStorage, committee::Instance1>::get(),
        Some(IdentityId::from(999))
    );

    assert_noop!(
        Committee::set_release_coordinator(alice.clone(), bob_id),
        DispatchError::BadOrigin
    );

    assert_noop!(
        Committee::set_release_coordinator(gc_vmo(), charlie_id),
        committee::Error::<TestStorage, committee::Instance1>::NotAMember
    );

    assert_ok!(Committee::set_release_coordinator(gc_vmo(), bob_id));
    assert_eq!(
        ReleaseCoordinator::<TestStorage, committee::Instance1>::get(),
        Some(bob_id)
    );

    // Bob abdicates
    assert_ok!(CommitteeGroup::abdicate_membership(bob));
    assert_eq!(
        ReleaseCoordinator::<TestStorage, committee::Instance1>::get(),
        None
    );

    assert_ok!(Committee::set_release_coordinator(gc_vmo(), alice_id));
    assert_eq!(
        ReleaseCoordinator::<TestStorage, committee::Instance1>::get(),
        Some(alice_id)
    );
}

#[test]
fn release_coordinator_majority() {
    let committee = [
        Sr25519Keyring::Alice.to_account_id(),
        Sr25519Keyring::Bob.to_account_id(),
    ]
    .to_vec();
    ExtBuilder::default()
        .governance_committee(committee)
        .governance_committee_vote_threshold((2, 3))
        .build()
        .execute_with(release_coordinator_majority_we);
}

fn release_coordinator_majority_we() {
    let alice = Origin::signed(Sr25519Keyring::Alice.to_account_id());
    let bob = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let bob_id = get_identity_id(Sr25519Keyring::Bob).expect("Bob is part of the committee");

    assert_eq!(
        ReleaseCoordinator::<TestStorage, committee::Instance1>::get(),
        Some(IdentityId::from(999))
    );

    // Vote to change RC => bob.
    let call = RuntimeCall::PolymeshCommittee(pallet_committee::Call::set_release_coordinator {
        id: bob_id,
    });
    assert_ok!(Committee::vote_or_propose(
        alice.clone(),
        true,
        Box::new(call.clone()),
    ));

    // No majority yet.
    assert_eq!(
        ReleaseCoordinator::<TestStorage, committee::Instance1>::get(),
        Some(IdentityId::from(999))
    );

    // Bob votes for themselves, this time *via hash*.
    let hash = <TestStorage as frame_system::Config>::Hashing::hash_of(&call);
    assert_ok!(Committee::vote(bob, hash, 0, true));

    // Now we have a new RC.
    assert_eq!(
        ReleaseCoordinator::<TestStorage, committee::Instance1>::get(),
        Some(bob_id)
    );
}

#[test]
fn enact() {
    let committee = vec![
        Sr25519Keyring::Alice.to_account_id(),
        Sr25519Keyring::Bob.to_account_id(),
        Sr25519Keyring::Charlie.to_account_id(),
    ];
    ExtBuilder::default()
        .governance_committee(committee)
        .build()
        .execute_with(enact_we);
}

fn enact_we() {
    System::set_block_number(1);

    let alice = Sr25519Keyring::Alice;
    let alice_signer = Origin::signed(alice.to_account_id());
    let _ = register_keyring_account(alice);
    let bob = Sr25519Keyring::Bob.to_account_id();
    let _ = register_keyring_account(Sr25519Keyring::Bob);
    let dave = Sr25519Keyring::Dave.to_account_id();
    let _ = register_keyring_account(Sr25519Keyring::Dave);

    // 1. Create the PIP.
    prepare_proposal(alice);
    assert_ok!(Pips::snapshot(alice_signer.clone(), 1000));
    assert_eq!(
        Proposals::<TestStorage, committee::Instance1>::get(),
        vec![]
    );

    // 2. Alice and Bob vote to enact that pip, they are 2/3 of committee.
    assert_ok!(vote(&alice_signer, true));
    assert_noop!(
        vote(&Origin::signed(dave), true),
        committee::Error::<TestStorage, committee::Instance1>::NotAMember,
    );
    assert_ok!(vote(&Origin::signed(bob), true));
    check_scheduled(PipId(0));
}

#[test]
fn mesh_1065_regression_test() {
    ExtBuilder::default().build().execute_with(|| {
        System::set_block_number(1);

        let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
        let bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
        let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
        let charlie_did = register_keyring_account(Sr25519Keyring::Charlie).unwrap();
        set_members(vec![alice_did, bob_did, charlie_did]);
        assert_mem_len(3);

        let assert_ayes = |ayes| {
            assert_eq!(
                Voting::<TestStorage, committee::Instance1>::get(&hash_enact_snapshot_results()),
                Some(PolymeshVotes {
                    index: 0,
                    ayes,
                    nays: vec![],
                    expiry: <_>::default(),
                })
            );
        };

        // Bob votes for something.
        // It doesn't matter that no PIP exist; we're only testing voting itself.
        assert_ok!(vote(&bob_signer, true));
        assert_ayes(vec![bob_did]);

        // Bob abdicates.
        abdicate_membership(bob_did, &bob_signer, 3);
        assert_ayes(vec![]);

        // Bob rejoins.
        set_members(vec![alice_did, bob_did, charlie_did]);
        assert_mem_len(3);
        assert_ayes(vec![]);

        // Bob revotes, and there's no `DuplicateVote` error.
        assert_ok!(vote(&bob_signer, true));
        assert_ayes(vec![bob_did]);
    });
}

#[test]
fn removing_multiple_members_retracts_all_their_votes() {
    ExtBuilder::default()
        .governance_committee_vote_threshold((1, 1))
        .build()
        .execute_with(removing_multiple_members_retracts_all_their_votes_we);
}

fn removing_multiple_members_retracts_all_their_votes_we() {
    System::set_block_number(1);

    let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
    let bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
    let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
    let charlie_signer = Origin::signed(Sr25519Keyring::Charlie.to_account_id());
    let charlie_did = register_keyring_account(Sr25519Keyring::Charlie).unwrap();
    let dave_did = register_keyring_account(Sr25519Keyring::Dave).unwrap();
    set_members(vec![alice_did, bob_did, charlie_did, dave_did]);
    assert_mem_len(4);

    let hash = hash_enact_snapshot_results();
    let ayes = || {
        let mut ayes = Voting::<TestStorage, committee::Instance1>::get(&hash)
            .expect("motion should still be open")
            .ayes;
        ayes.sort();
        ayes
    };

    // Bob and Charlie both vote for the same motion.
    assert_ok!(vote(&bob_signer, true));
    assert_ok!(vote(&charlie_signer, true));
    let mut expected = vec![bob_did, charlie_did];
    expected.sort();
    assert_eq!(ayes(), expected);

    // Remove Bob and Charlie in a single membership change.
    set_members(vec![alice_did, dave_did]);
    assert_mem_len(2);
    assert_mem(bob_did, false);
    assert_mem(charlie_did, false);

    // Both outgoing members' votes must be retracted, not only the first one.
    assert_eq!(ayes(), Vec::<IdentityId>::new());
}

#[test]
fn expiry_works() {
    ExtBuilder::default().build().execute_with(|| {
        System::set_block_number(1);

        assert_ok!(Committee::set_expires_after(gc_vmo(), MaybeBlock::Some(13)));

        let alice_ring = Sr25519Keyring::Alice;
        let alice_signer = Origin::signed(alice_ring.to_account_id());
        let alice_did = register_keyring_account(alice_ring).unwrap();
        let _bob_signer = Origin::signed(Sr25519Keyring::Bob.to_account_id());
        let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
        let _charlie_signer = Origin::signed(Sr25519Keyring::Charlie.to_account_id());
        let charlie_did = register_keyring_account(Sr25519Keyring::Charlie).unwrap();

        set_members(vec![alice_did, bob_did, charlie_did]);
        prepare_proposal(alice_ring);
        assert_eq!(
            Proposals::<TestStorage, committee::Instance1>::get(),
            vec![]
        );

        assert_ok!(vote(&alice_signer, true));
        assert_eq!(
            Voting::<TestStorage, committee::Instance1>::get(&hash_enact_snapshot_results())
                .unwrap()
                .expiry,
            MaybeBlock::Some(System::block_number() + 13),
        );
        fast_forward_blocks(13 + 1);
        // NOTE(Centril): This is intentionally non-transactional.
        // If a proposal is expired, we will do some storage cleanup,
        // and that is what changed here.
        frame_support::assert_err!(
            vote(&alice_signer, true),
            committee::Error::<TestStorage, committee::Instance1>::ProposalExpired
        );
    });
}

/// Returns `true` if `hash` is still an open motion and was never executed.
fn motion_is_open_and_unexecuted(hash: H256) -> bool {
    let executed = System::events().iter().any(|record| {
        matches!(
            &record.event,
            EventTest::PolymeshCommittee(CommitteeRawEvent::Executed(_, h, _)) if *h == hash
        )
    });
    !executed
        && Voting::<TestStorage, committee::Instance1>::contains_key(&hash)
        && committee::ProposalOf::<TestStorage, committee::Instance1>::contains_key(&hash)
}

#[test]
fn resetting_to_empty_set_does_not_execute_pending_motions() {
    ExtBuilder::default()
        .governance_committee_vote_threshold((1, 1))
        .build()
        .execute_with(|| {
            System::set_block_number(1);

            let alice_signer = Origin::signed(Sr25519Keyring::Alice.to_account_id());
            let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
            let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
            let dave_signer = Origin::signed(Sr25519Keyring::Dave.to_account_id());
            let dave_did = register_keyring_account(Sr25519Keyring::Dave).unwrap();
            set_members(vec![alice_did, bob_did]);

            let hash = hash_enact_snapshot_results();
            assert_ok!(vote(&alice_signer, true));

            set_members(vec![]);
            assert_mem_len(0);
            assert!(motion_is_open_and_unexecuted(hash));

            // A later committee has to vote for the motion to execute it.
            set_members(vec![dave_did]);
            assert!(motion_is_open_and_unexecuted(hash));
            assert_ok!(vote(&dave_signer, true));
            assert!(!motion_is_open_and_unexecuted(hash));
        });
}

#[test]
fn removing_last_member_does_not_execute_pending_motions() {
    ExtBuilder::default()
        .governance_committee_vote_threshold((1, 1))
        .build()
        .execute_with(|| {
            System::set_block_number(1);

            let alice_signer = Origin::signed(Sr25519Keyring::Alice.to_account_id());
            let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
            let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
            set_members(vec![alice_did, bob_did]);

            let hash = hash_enact_snapshot_results();
            assert_ok!(vote(&alice_signer, true));

            // Bob holds no vote, so the motion isn't reassessed when Bob leaves.
            assert_ok!(CommitteeGroup::remove_member(root(), bob_did));
            assert!(motion_is_open_and_unexecuted(hash));

            assert_ok!(CommitteeGroup::remove_member(root(), alice_did));
            assert_mem_len(0);
            assert!(motion_is_open_and_unexecuted(hash));
        });
}

#[test]
fn zero_threshold_does_not_execute_motion_without_votes() {
    ExtBuilder::default()
        .governance_committee_vote_threshold((0, 1))
        .build()
        .execute_with(|| {
            System::set_block_number(1);

            let alice_signer = Origin::signed(Sr25519Keyring::Alice.to_account_id());
            let alice_did = register_keyring_account(Sr25519Keyring::Alice).unwrap();
            let bob_did = register_keyring_account(Sr25519Keyring::Bob).unwrap();
            let charlie_did = register_keyring_account(Sr25519Keyring::Charlie).unwrap();
            set_members(vec![alice_did, bob_did, charlie_did]);

            let hash = hash_enact_snapshot_results();
            assert_ok!(vote(&alice_signer, true));

            set_members(vec![bob_did, charlie_did]);
            assert!(motion_is_open_and_unexecuted(hash));
        });
}
