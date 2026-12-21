use frame_support::{assert_noop, assert_ok};
use sp_keyring::Sr25519Keyring;

use pallet_asset::BalanceOf;
use pallet_permissions::StoreCallMetadata;
use pallet_portfolio::{PortfolioLockedAssets, PortfolioLockedNFT};
use pallet_settlement::{
    AffirmsReceived, Error, Event, InstructionAffirmsPending, InstructionDetails,
    InstructionLegStatus, InstructionLegs, InstructionMediatorsAffirmations, InstructionStatuses,
    LockedTimestamp, OffChainAffirmations, UserAffirmations, VenueInstructions, WeightInfo,
};
use polymesh_primitives::agent::{AGId, AgentGroup};
use polymesh_primitives::asset::AssetId;
use polymesh_primitives::settlement::{
    AssetCount, InstructionId, InstructionStatus, Leg, SettlementType,
};
use polymesh_primitives::{
    AssetPermissions, AuthorizationData, ExtrinsicPermissions, NFTId, NFTs, PalletPermissions,
    Permissions, PortfolioId, Signatory, SubsetRestriction, Ticker,
};
use polymesh_runtime_common::Weight;

use super::setup::{add_and_affirm_simple_instruction, create_and_issue_sample_asset_with_venue};
use crate::asset_pallet::setup::{create_and_issue_sample_asset, create_and_issue_sample_nft};
use crate::storage::{add_secondary_key_with_perms, next_block, EventTest, User};
use crate::{ExtBuilder, TestStorage};

type Asset = pallet_asset::Pallet<TestStorage>;
type ExternalAgents = pallet_external_agents::Pallet<TestStorage>;
type Identity = pallet_identity::Pallet<TestStorage>;
type Settlement = pallet_settlement::Pallet<TestStorage>;
type System = frame_system::Pallet<TestStorage>;

type ExternalAgentsError = pallet_external_agents::Error<TestStorage>;
type IdentityError = pallet_identity::Error<TestStorage>;

const INST_ID: InstructionId = InstructionId(0);

/// Sets the metadata that would be stored if `reject_instruction_as_controller` was called through an extrinsic.
fn set_call_metadata() {
    StoreCallMetadata::<TestStorage>::set_call_metadata(
        "Settlement".into(),
        "reject_instruction_as_controller".into(),
    );
}

/// Returns permissions for calling only `extrinsic_name` from the settlement pallet.
fn settlement_permission(extrinsic_name: &str) -> ExtrinsicPermissions {
    ExtrinsicPermissions::these([PalletPermissions::new(
        "Settlement".into(),
        SubsetRestriction::elem(extrinsic_name.into()),
    )])
}

/// Adds `agent` as an external agent of `asset_id`.
fn add_agent(asset_id: AssetId, owner: User, agent: User, group: AgentGroup) {
    let auth_id = Identity::add_auth(
        owner.did,
        Signatory::Identity(agent.did),
        AuthorizationData::BecomeAgent(asset_id, group),
        None,
    )
    .unwrap();
    assert_ok!(ExternalAgents::accept_become_agent(agent.origin(), auth_id));
}

/// Adds an instruction with one fungible and one off-chain leg. No party affirms the instruction.
fn add_instruction_with_off_chain_leg(sender: User, receiver: User) -> AssetId {
    let (asset_id, venue_id) = create_and_issue_sample_asset_with_venue(&sender);
    assert_ok!(Settlement::add_instruction(
        sender.origin(),
        venue_id,
        SettlementType::SettleManual(System::block_number() + 1),
        None,
        None,
        vec![
            Leg::Fungible {
                sender: PortfolioId::default_portfolio(sender.did).into(),
                receiver: PortfolioId::default_portfolio(receiver.did).into(),
                asset_id,
                amount: 1_000,
            },
            Leg::OffChain {
                sender_identity: sender.did,
                receiver_identity: receiver.did,
                ticker: Ticker::from_slice_truncated(b"OFFCHAIN".as_ref()),
                amount: 1,
            },
        ],
        None,
    ));
    asset_id
}

/// Asserts that the instruction was rejected by `controller` and that its storage has been pruned.
fn assert_instruction_rejected(controller: User) {
    assert_eq!(
        InstructionStatuses::<TestStorage>::get(INST_ID),
        InstructionStatus::Rejected(System::block_number())
    );
    assert_eq!(
        System::events().pop().unwrap().event,
        EventTest::Settlement(Event::InstructionRejected(controller.did, INST_ID))
    );

    assert!(!InstructionDetails::<TestStorage>::contains_key(INST_ID));
    assert!(!InstructionAffirmsPending::<TestStorage>::contains_key(
        INST_ID
    ));
    assert!(!LockedTimestamp::<TestStorage>::contains_key(INST_ID));
    assert_eq!(VenueInstructions::<TestStorage>::iter().next(), None);
    assert_eq!(UserAffirmations::<TestStorage>::iter().next(), None);
    assert_eq!(
        InstructionLegs::<TestStorage>::iter_prefix(INST_ID).next(),
        None
    );
    assert_eq!(
        InstructionLegStatus::<TestStorage>::iter_prefix(INST_ID).next(),
        None
    );
    assert_eq!(
        AffirmsReceived::<TestStorage>::iter_prefix(INST_ID).next(),
        None
    );
    assert_eq!(
        OffChainAffirmations::<TestStorage>::iter_prefix(INST_ID).next(),
        None
    );
    assert_eq!(
        InstructionMediatorsAffirmations::<TestStorage>::iter_prefix(INST_ID).next(),
        None
    );
}

/// Asserts whether the assets added by [`add_and_affirm_simple_instruction`] are locked.
fn assert_sender_locks(sender: User, asset_id: AssetId, nft_asset_id: AssetId, locked: bool) {
    let portfolio = PortfolioId::default_portfolio(sender.did);
    assert_eq!(
        PortfolioLockedAssets::<TestStorage>::get(&portfolio, asset_id),
        if locked { 1_000 } else { 0 }
    );
    assert_eq!(
        PortfolioLockedNFT::<TestStorage>::get(&portfolio, (nft_asset_id, NFTId(1))),
        locked
    );
}

#[test]
fn caller_missing_identity() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);
        let eve = User::new_with(dave.did, Sr25519Keyring::Eve);

        let (asset_id, _) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);

        // Eve's key is not linked to any identity
        assert_noop!(
            Settlement::reject_instruction_as_controller(eve.origin(), INST_ID, asset_id, None),
            IdentityError::MissingIdentity
        );
    });
}

#[test]
fn secondary_key_missing_extrinsic_permission() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);
        let eve = User::new_with(dave.did, Sr25519Keyring::Eve);

        let (asset_id, _) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);
        add_secondary_key_with_perms(
            dave.did,
            eve.acc(),
            Permissions {
                extrinsic: settlement_permission("reject_instruction"),
                ..Default::default()
            },
        );

        set_call_metadata();
        assert_noop!(
            Settlement::reject_instruction_as_controller(eve.origin(), INST_ID, asset_id, None),
            IdentityError::UnauthorizedCallerMissingPermissions
        );
    });
}

#[test]
fn secondary_key_missing_asset_permission() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);
        let eve = User::new_with(dave.did, Sr25519Keyring::Eve);

        let (asset_id, nft_asset_id) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);
        add_secondary_key_with_perms(
            dave.did,
            eve.acc(),
            Permissions {
                asset: AssetPermissions::elems(vec![nft_asset_id]),
                ..Default::default()
            },
        );

        assert_noop!(
            Settlement::reject_instruction_as_controller(eve.origin(), INST_ID, asset_id, None),
            ExternalAgentsError::SecondaryKeyNotAuthorizedForAsset
        );
    });
}

#[test]
fn caller_is_not_an_agent() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        let (asset_id, _) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);

        // Being a party of the instruction is not enough
        assert_noop!(
            Settlement::reject_instruction_as_controller(alice.origin(), INST_ID, asset_id, None),
            ExternalAgentsError::UnauthorizedAgent
        );
    });
}

#[test]
fn agent_group_missing_permission() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let eve = User::new(Sr25519Keyring::Eve);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        let (asset_id, _) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);
        assert_ok!(ExternalAgents::create_group(
            dave.origin(),
            asset_id,
            settlement_permission("set_venue_filtering"),
        ));
        add_agent(asset_id, dave, eve, AgentGroup::Custom(AGId(1)));

        set_call_metadata();
        assert_noop!(
            Settlement::reject_instruction_as_controller(eve.origin(), INST_ID, asset_id, None),
            ExternalAgentsError::UnauthorizedAgent
        );
    });
}

#[test]
fn underestimated_number_of_nfts() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        let (asset_id, _) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);

        assert_noop!(
            Settlement::reject_instruction_as_controller(
                dave.origin(),
                INST_ID,
                asset_id,
                Some(AssetCount::new(1, 0, 0))
            ),
            Error::<TestStorage>::NumberOfTransferredNFTsUnderestimated
        );
    });
}

#[test]
fn underestimated_number_of_fungible_transfers() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        let (asset_id, _) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);

        assert_noop!(
            Settlement::reject_instruction_as_controller(
                dave.origin(),
                INST_ID,
                asset_id,
                Some(AssetCount::new(0, 1, 0))
            ),
            Error::<TestStorage>::NumberOfFungibleTransfersUnderestimated
        );
    });
}

#[test]
fn underestimated_number_of_off_chain_transfers() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let alice = User::new(Sr25519Keyring::Alice);

        let asset_id = add_instruction_with_off_chain_leg(alice, bob);

        assert_noop!(
            Settlement::reject_instruction_as_controller(
                alice.origin(),
                INST_ID,
                asset_id,
                Some(AssetCount::new(1, 0, 0))
            ),
            Error::<TestStorage>::NumberOfOffChainTransfersUnderestimated
        );
    });
}

#[test]
fn weight_limit_exceeded() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let alice = User::new(Sr25519Keyring::Alice);
        let sender = PortfolioId::default_portfolio(alice.did);
        let receiver = PortfolioId::default_portfolio(bob.did);

        let (asset_id, venue_id) = create_and_issue_sample_asset_with_venue(&alice);
        let nft_asset_id = create_and_issue_sample_nft(&alice);

        // When no asset count is given, the weight limit covers 10 fungible, 100 non-fungible and 10 off-chain
        // assets. This instruction has 100 fungible and 20 non-fungible assets, which is more expensive.
        let mut legs = vec![
            Leg::Fungible {
                sender: sender.clone().into(),
                receiver: receiver.clone().into(),
                asset_id,
                amount: 1,
            };
            100
        ];
        for ids in [1..=10, 11..=20] {
            legs.push(Leg::NonFungible {
                sender: sender.clone().into(),
                receiver: receiver.clone().into(),
                nfts: NFTs::new_unverified(nft_asset_id, ids.map(NFTId).collect()),
            });
        }
        assert_ok!(Settlement::add_instruction(
            alice.origin(),
            venue_id,
            SettlementType::SettleOnAffirmation,
            None,
            None,
            legs,
            None,
        ));

        assert_noop!(
            Settlement::reject_instruction_as_controller(alice.origin(), INST_ID, asset_id, None),
            Error::<TestStorage>::WeightLimitExceeded
        );
    });
}

#[test]
fn unknown_instruction() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let asset_id = create_and_issue_sample_asset(&alice);

        assert_eq!(
            InstructionStatuses::<TestStorage>::get(INST_ID),
            InstructionStatus::Unknown
        );
        assert_noop!(
            Settlement::reject_instruction_as_controller(alice.origin(), INST_ID, asset_id, None),
            Error::<TestStorage>::InvalidInstructionStatusForRejection
        );
    });
}

#[test]
fn already_rejected_instruction() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        let (asset_id, _) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);
        assert_ok!(Settlement::reject_instruction_as_controller(
            dave.origin(),
            INST_ID,
            asset_id,
            None
        ));

        assert_noop!(
            Settlement::reject_instruction_as_controller(dave.origin(), INST_ID, asset_id, None),
            Error::<TestStorage>::InvalidInstructionStatusForRejection
        );
    });
}

#[test]
fn already_executed_instruction() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        let (asset_id, _) = add_and_affirm_simple_instruction(
            alice,
            bob,
            dave,
            SettlementType::SettleOnAffirmation,
        );
        next_block();
        assert_eq!(
            InstructionStatuses::<TestStorage>::get(INST_ID),
            InstructionStatus::Success(System::block_number())
        );

        assert_noop!(
            Settlement::reject_instruction_as_controller(dave.origin(), INST_ID, asset_id, None),
            Error::<TestStorage>::InvalidInstructionStatusForRejection
        );
    });
}

#[test]
fn asset_not_in_instruction() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);
        let other_asset_id = create_and_issue_sample_asset(&dave);

        assert_noop!(
            Settlement::reject_instruction_as_controller(
                dave.origin(),
                INST_ID,
                other_asset_id,
                None
            ),
            Error::<TestStorage>::AssetNotInInstruction
        );
    });
}

#[test]
fn reject_pending_instruction() {
    ExtBuilder::default().build().execute_with(|| {
        System::set_block_number(1);

        let bob = User::new(Sr25519Keyring::Bob);
        let eve = User::new(Sr25519Keyring::Eve);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        // All affirmations were received, so the instruction is scheduled for the next block
        let (asset_id, nft_asset_id) = add_and_affirm_simple_instruction(
            alice,
            bob,
            dave,
            SettlementType::SettleOnAffirmation,
        );
        // Eve is not a party, and can only call `reject_instruction_as_controller`
        assert_ok!(ExternalAgents::create_group(
            dave.origin(),
            asset_id,
            settlement_permission("reject_instruction_as_controller"),
        ));
        add_agent(asset_id, dave, eve, AgentGroup::Custom(AGId(1)));
        assert_eq!(
            InstructionStatuses::<TestStorage>::get(INST_ID),
            InstructionStatus::Pending
        );
        assert_sender_locks(alice, asset_id, nft_asset_id, true);

        set_call_metadata();
        let post_info = Settlement::reject_instruction_as_controller(
            eve.origin(),
            INST_ID,
            asset_id,
            Some(AssetCount::new(1, 1, 0)),
        )
        .unwrap();

        assert_eq!(
            post_info.actual_weight,
            Some(
                <TestStorage as pallet_settlement::Config>::WeightInfo::base_reject_instruction_as_controller(1, 1, 0)
            )
        );
        assert_instruction_rejected(eve);
        assert_sender_locks(alice, asset_id, nft_asset_id, false);

        // The scheduled execution must have been cancelled
        let rejected_at = System::block_number();
        next_block();
        assert_eq!(
            InstructionStatuses::<TestStorage>::get(INST_ID),
            InstructionStatus::Rejected(rejected_at)
        );
        assert_eq!(BalanceOf::<TestStorage>::get(asset_id, alice.did), 1_000);
        assert_eq!(BalanceOf::<TestStorage>::get(asset_id, bob.did), 0);
    });
}

#[test]
fn reject_failed_instruction() {
    ExtBuilder::default().build().execute_with(|| {
        System::set_block_number(1);

        let bob = User::new(Sr25519Keyring::Bob);
        let eve = User::new(Sr25519Keyring::Eve);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        let (asset_id, nft_asset_id) = add_and_affirm_simple_instruction(
            alice,
            bob,
            dave,
            SettlementType::SettleOnAffirmation,
        );
        add_agent(asset_id, dave, eve, AgentGroup::Full);

        // Freezing the asset forces the execution to fail
        assert_ok!(Asset::freeze(dave.origin(), asset_id));
        next_block();
        assert_eq!(
            InstructionStatuses::<TestStorage>::get(INST_ID),
            InstructionStatus::Failed
        );
        assert_sender_locks(alice, asset_id, nft_asset_id, true);

        assert_ok!(Settlement::reject_instruction_as_controller(
            eve.origin(),
            INST_ID,
            asset_id,
            None
        ));

        assert_instruction_rejected(eve);
        assert_sender_locks(alice, asset_id, nft_asset_id, false);
    });
}

#[test]
fn reject_locked_instruction() {
    ExtBuilder::default().build().execute_with(|| {
        System::set_block_number(1);

        let bob = User::new(Sr25519Keyring::Bob);
        let eve = User::new(Sr25519Keyring::Eve);
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);

        let (asset_id, nft_asset_id) =
            add_and_affirm_simple_instruction(alice, bob, dave, SettlementType::SettleAfterLock);
        // Eve only controls the asset in the non-fungible leg
        add_agent(nft_asset_id, dave, eve, AgentGroup::Full);

        assert_ok!(Settlement::lock_instruction(
            dave.origin(),
            INST_ID,
            Weight::MAX
        ));
        assert_eq!(
            InstructionStatuses::<TestStorage>::get(INST_ID),
            InstructionStatus::LockedForExecution
        );
        assert_sender_locks(alice, asset_id, nft_asset_id, true);

        // The locking period has not expired and Eve is not a mediator
        assert_ok!(Settlement::reject_instruction_as_controller(
            eve.origin(),
            INST_ID,
            nft_asset_id,
            None
        ));

        assert_instruction_rejected(eve);
        assert_sender_locks(alice, asset_id, nft_asset_id, false);
    });
}

#[test]
fn reject_unaffirmed_instruction_with_off_chain_leg() {
    ExtBuilder::default().build().execute_with(|| {
        System::set_block_number(1);

        let bob = User::new(Sr25519Keyring::Bob);
        let alice = User::new(Sr25519Keyring::Alice);

        let asset_id = add_instruction_with_off_chain_leg(alice, bob);

        // Tokens locked by something else must not be released, since no leg has been affirmed
        let portfolio = PortfolioId::default_portfolio(alice.did);
        PortfolioLockedAssets::<TestStorage>::insert(&portfolio, asset_id, 1_000);

        assert_ok!(Settlement::reject_instruction_as_controller(
            alice.origin(),
            INST_ID,
            asset_id,
            Some(AssetCount::new(1, 0, 1))
        ));

        assert_instruction_rejected(alice);
        assert_eq!(
            PortfolioLockedAssets::<TestStorage>::get(&portfolio, asset_id),
            1_000
        );
    });
}
