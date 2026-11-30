use chrono::prelude::Utc;
use frame_support::traits::Currency;
use frame_support::weights::Weight;
use frame_support::{assert_noop, assert_ok};
use sp_std::prelude::*;

use pallet_compliance_manager::Call as ComplianceCall;
use pallet_compliance_manager::{AssetCompliances, Error as CMError, TrustedClaimIssuer};
use pallet_utility as utility;
use polymesh_primitives::agent::AgentGroup;
use polymesh_primitives::asset::AssetId;
use polymesh_primitives::compliance_manager::{ComplianceReport, ComplianceRequirement};
use polymesh_primitives::traits::ComplianceFnConfig;
use polymesh_primitives::{AuthorizationData, Claim, ClaimType, Condition, ConditionType};
use polymesh_primitives::{CountryCode, IdentityId, PortfolioId, Scope, Signatory, TargetIdentity};
use polymesh_primitives::{CustomClaimTypeId, TrustedFor, TrustedIssuer, WeightMeter};
use sp_keyring::Sr25519Keyring;

use super::asset_pallet::setup::create_and_issue_sample_asset;
use super::asset_test::set_timestamp;
use super::storage::{RuntimeCall, System, TestStorage, User, Utility};
use super::ExtBuilder;
use crate::asset_pallet::setup::ISSUE_AMOUNT;

type Identity = pallet_identity::Pallet<TestStorage>;
type IdError = pallet_identity::Error<TestStorage>;
type Balances = pallet_balances::Pallet<TestStorage>;
type Timestamp = pallet_timestamp::Pallet<TestStorage>;
type Asset = pallet_asset::Pallet<TestStorage>;
type ComplianceManager = pallet_compliance_manager::Pallet<TestStorage>;
type CDDGroup = pallet_group::Pallet<TestStorage, pallet_group::Instance2>;
type Moment = u64;
type Origin = <TestStorage as frame_system::Config>::RuntimeOrigin;
type ExternalAgents = pallet_external_agents::Pallet<TestStorage>;
type EAError = pallet_external_agents::Error<TestStorage>;

macro_rules! assert_invalid_transfer {
    ($asset_id:expr, $from:expr, $to:expr, $amount:expr) => {
        let mut weight_meter = WeightMeter::max_limit_no_minimum();
        assert!(Asset::validate_asset_transfer(
            $asset_id,
            &PortfolioId::default_portfolio($from).into(),
            &PortfolioId::default_portfolio($to).into(),
            $amount,
            false,
            &mut weight_meter
        )
        .is_err(),);
    };
}

macro_rules! assert_valid_transfer {
    ($asset_id:expr, $from:expr, $to:expr, $amount:expr) => {
        let mut weight_meter = WeightMeter::max_limit_no_minimum();
        assert_ok!(Asset::validate_asset_transfer(
            $asset_id,
            &PortfolioId::default_portfolio($from).into(),
            &PortfolioId::default_portfolio($to).into(),
            $amount,
            false,
            &mut weight_meter
        ),);
    };
}

macro_rules! assert_add_claim {
    ($signer:expr, $target:expr, $claim:expr, $expiry:expr) => {
        assert_ok!(Identity::add_claim($signer, $target, $claim, $expiry));
    };
}

fn get_latest_requirement_id(asset_id: AssetId) -> u32 {
    AssetCompliances::<TestStorage>::get(asset_id)
        .requirements
        .last()
        .map(|r| r.id)
        .unwrap_or(0)
}

#[test]
fn should_add_and_verify_compliance_requirement() {
    ExtBuilder::default()
        .build()
        .execute_with(should_add_and_verify_compliance_requirement_we);
}

fn should_add_and_verify_compliance_requirement_we() {
    // 0. Create accounts
    let root = Origin::from(frame_system::RawOrigin::Root);
    let owner = User::new(Sr25519Keyring::Alice);
    let token_rec = User::new(Sr25519Keyring::Charlie);
    let cdd = User::new(Sr25519Keyring::Eve);

    assert_ok!(CDDGroup::reset_members(root, vec![cdd.did]));
    // Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    Balances::make_free_balance_be(&owner.acc(), 1_000_000);

    let claim_issuer = User::new(Sr25519Keyring::Bob);
    Balances::make_free_balance_be(&claim_issuer.acc(), 1_000_000);
    let ferdie = User::new(Sr25519Keyring::Ferdie);

    let claim = Claim::Blocked(asset_id.into());
    assert_ok!(Identity::add_claim(
        claim_issuer.origin(),
        owner.did,
        claim.clone(),
        None,
    ));

    assert_ok!(Identity::add_claim(
        claim_issuer.origin(),
        token_rec.did,
        claim.clone(),
        None,
    ));

    let now = Utc::now();
    set_timestamp(now.timestamp() as u64);

    let sender_condition =
        Condition::from_dids(ConditionType::IsPresent(claim), &[claim_issuer.did]);

    let receiver_condition1 = Condition::from_dids(
        ConditionType::IsAbsent(Claim::KnowYourCustomer(owner.scope())),
        &[cdd.did],
    );

    let receiver_condition2 = Condition {
        condition_type: ConditionType::IsPresent(Claim::Accredited(owner.scope())),
        issuers: vec![
            claim_issuer.trusted_issuer_for(TrustedFor::Specific(vec![ClaimType::Accredited])),
            ferdie.trusted_issuer_for(TrustedFor::Specific(vec![
                ClaimType::Affiliate,
                ClaimType::BuyLockup,
            ])),
        ],
    };

    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![sender_condition.clone()],
        vec![receiver_condition1.clone(), receiver_condition2.clone()]
    ));

    assert_ok!(Identity::add_claim(
        claim_issuer.origin(),
        token_rec.did,
        Claim::Accredited(claim_issuer.scope()),
        None,
    ));

    //Transfer tokens to investor - fails wrong Accredited scope
    assert_invalid_transfer!(asset_id, owner.did, token_rec.did, ISSUE_AMOUNT);
    let get_result = || {
        ComplianceManager::compliance_report(
            &asset_id,
            &owner.did,
            &token_rec.did,
            &mut WeightMeter::max_limit_no_minimum(),
        )
        .unwrap()
    };
    let second_unpassed = |compliance_report: ComplianceReport| {
        assert!(!compliance_report.is_any_requirement_satisfied());
        assert_eq!(
            compliance_report
                .get_requirement(0)
                .unwrap()
                .is_requirement_satisfied(),
            false
        );
        assert_eq!(
            compliance_report
                .get_requirement(0)
                .unwrap()
                .get_sender_condition(0)
                .unwrap()
                .is_condition_satisfied(),
            true
        );
        assert_eq!(
            compliance_report
                .get_requirement(0)
                .unwrap()
                .get_receiver_condition(0)
                .unwrap()
                .is_condition_satisfied(),
            true
        );
        assert_eq!(
            compliance_report
                .get_requirement(0)
                .unwrap()
                .get_receiver_condition(1)
                .unwrap()
                .is_condition_satisfied(),
            false
        );
        assert_eq!(
            compliance_report
                .get_requirement(0)
                .unwrap()
                .get_sender_condition(0)
                .unwrap()
                .condition(),
            &sender_condition
        );
        assert_eq!(
            compliance_report
                .get_requirement(0)
                .unwrap()
                .get_receiver_condition(0)
                .unwrap()
                .condition(),
            &receiver_condition1
        );
        assert_eq!(
            compliance_report
                .get_requirement(0)
                .unwrap()
                .get_receiver_condition(1)
                .unwrap()
                .condition(),
            &receiver_condition2
        );
    };
    second_unpassed(get_result());

    // Ferdie isn't trusted for `Accredited`, so the claim isn't enough.
    assert_ok!(Identity::add_claim(
        ferdie.origin(),
        token_rec.did,
        Claim::Accredited(owner.scope()),
        None,
    ));
    assert_invalid_transfer!(asset_id, owner.did, token_rec.did, 10);
    second_unpassed(get_result());

    // Now we add a claim from a trusted issuer, so the transfer will be valid.
    assert_ok!(Identity::add_claim(
        claim_issuer.origin(),
        token_rec.did,
        Claim::Accredited(owner.scope()),
        None,
    ));
    assert_valid_transfer!(asset_id, owner.did, token_rec.did, 10);
    let compliance_report = get_result();
    assert!(compliance_report.is_any_requirement_satisfied());
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .is_requirement_satisfied(),
        true
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_sender_condition(0)
            .unwrap()
            .is_condition_satisfied(),
        true
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_receiver_condition(0)
            .unwrap()
            .is_condition_satisfied(),
        true
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_receiver_condition(1)
            .unwrap()
            .is_condition_satisfied(),
        true
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_sender_condition(0)
            .unwrap()
            .condition(),
        &sender_condition
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_receiver_condition(0)
            .unwrap()
            .condition(),
        &receiver_condition1
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_receiver_condition(1)
            .unwrap()
            .condition(),
        &receiver_condition2
    );

    assert_ok!(Identity::add_claim(
        cdd.origin(),
        token_rec.did,
        Claim::KnowYourCustomer(owner.scope()),
        None,
    ));

    assert_invalid_transfer!(asset_id, owner.did, token_rec.did, 10);
    let compliance_report = get_result();
    assert!(!compliance_report.is_any_requirement_satisfied());
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .is_requirement_satisfied(),
        false
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_sender_condition(0)
            .unwrap()
            .is_condition_satisfied(),
        true
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_receiver_condition(0)
            .unwrap()
            .is_condition_satisfied(),
        false
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_receiver_condition(1)
            .unwrap()
            .is_condition_satisfied(),
        true
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_sender_condition(0)
            .unwrap()
            .condition(),
        &sender_condition
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_receiver_condition(0)
            .unwrap()
            .condition(),
        &receiver_condition1
    );
    assert_eq!(
        compliance_report
            .get_requirement(0)
            .unwrap()
            .get_receiver_condition(1)
            .unwrap()
            .condition(),
        &receiver_condition2
    );

    let comp_req = ComplianceRequirement {
        sender_conditions: vec![sender_condition.clone()],
        receiver_conditions: vec![receiver_condition1.clone(), receiver_condition2.clone()],
        id: 1,
    };

    // Add two more compliance requirements.
    for _ in 0..2 {
        assert_ok!(ComplianceManager::add_compliance_requirement(
            owner.origin(),
            asset_id,
            comp_req.sender_conditions.clone(),
            comp_req.receiver_conditions.clone(),
        ));
    }
    assert_eq!(get_latest_requirement_id(asset_id), 3);
    assert_ok!(ComplianceManager::remove_compliance_requirement(
        owner.origin(),
        asset_id,
        1
    )); // OK; latest == 3
    assert_eq!(get_latest_requirement_id(asset_id), 3);

    // Try changing the removed compliance requirement.
    assert_noop!(
        ComplianceManager::change_compliance_requirement(owner.origin(), asset_id, comp_req),
        CMError::<TestStorage>::InvalidComplianceRequirementId
    ); // BAD OK; latest == 3, but 1 was just removed.

    assert_noop!(
        ComplianceManager::remove_compliance_requirement(owner.origin(), asset_id, 1),
        CMError::<TestStorage>::InvalidComplianceRequirementId
    ); // BAD OK; latest == 3, but 1 was just removed.
    assert_noop!(
        ComplianceManager::remove_compliance_requirement(owner.origin(), asset_id, 1),
        CMError::<TestStorage>::InvalidComplianceRequirementId
    );
    assert_eq!(get_latest_requirement_id(asset_id), 3);
}

#[test]
fn should_replace_asset_compliance() {
    ExtBuilder::default()
        .build()
        .execute_with(should_replace_asset_compliance_we);
}

fn should_replace_asset_compliance_we() {
    let owner = User::new(Sr25519Keyring::Alice);

    // Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    ComplianceManager::add_compliance_requirement(owner.origin(), asset_id, vec![], vec![])
        .unwrap();

    Balances::make_free_balance_be(&owner.acc(), 1_000_000);

    let asset_compliance = AssetCompliances::<TestStorage>::get(asset_id);
    assert_eq!(asset_compliance.requirements.len(), 1);

    // Create three requirements with different requirement IDs.
    let new_asset_compliance: Vec<ComplianceRequirement> =
        std::iter::repeat(|id: u32| ComplianceRequirement {
            sender_conditions: vec![],
            receiver_conditions: vec![],
            id,
        })
        .take(3)
        .enumerate()
        .map(|(n, f)| f(n as u32))
        .collect();

    assert_ok!(ComplianceManager::replace_asset_compliance(
        owner.origin(),
        asset_id,
        new_asset_compliance.clone(),
    ));

    let asset_compliance = AssetCompliances::<TestStorage>::get(asset_id);
    assert_eq!(asset_compliance.requirements, new_asset_compliance);
}

#[test]
fn test_dedup_replace_asset_compliance() {
    ExtBuilder::default()
        .build()
        .execute_with(test_dedup_replace_asset_compliance_we);
}

fn test_dedup_replace_asset_compliance_we() {
    let owner = User::new(Sr25519Keyring::Alice);

    // Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    ComplianceManager::add_compliance_requirement(owner.origin(), asset_id, vec![], vec![])
        .unwrap();

    Balances::make_free_balance_be(&owner.acc(), 1_000_000);

    let asset_compliance = AssetCompliances::<TestStorage>::get(asset_id);
    assert_eq!(asset_compliance.requirements.len(), 1);

    let make_req = |id: u32| ComplianceRequirement {
        sender_conditions: vec![],
        receiver_conditions: vec![],
        id,
    };

    // Replace should throw an error if there are duplicate requirement ids.
    assert_noop!(
        ComplianceManager::replace_asset_compliance(
            owner.origin(),
            asset_id,
            vec![make_req(1), make_req(2), make_req(2),],
        ),
        CMError::<TestStorage>::DuplicateComplianceRequirements
    );

    // Test with mixed duplicate ids.  To test sorting.
    assert_noop!(
        ComplianceManager::replace_asset_compliance(
            owner.origin(),
            asset_id,
            vec![make_req(2), make_req(1), make_req(2),],
        ),
        CMError::<TestStorage>::DuplicateComplianceRequirements
    );
}

#[test]
fn should_reset_asset_compliance() {
    ExtBuilder::default()
        .build()
        .execute_with(should_reset_asset_compliance_we);
}

fn should_reset_asset_compliance_we() {
    let owner = User::new(Sr25519Keyring::Alice);

    // Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    ComplianceManager::add_compliance_requirement(owner.origin(), asset_id, vec![], vec![])
        .unwrap();

    Balances::make_free_balance_be(&owner.acc(), 1_000_000);

    let asset_compliance = AssetCompliances::<TestStorage>::get(asset_id);
    assert_eq!(asset_compliance.requirements.len(), 1);

    assert_ok!(ComplianceManager::reset_asset_compliance(
        owner.origin(),
        asset_id
    ));

    let asset_compliance_new = AssetCompliances::<TestStorage>::get(asset_id);
    assert_eq!(asset_compliance_new.requirements.len(), 0);
}

#[test]
fn pause_resume_asset_compliance() {
    ExtBuilder::default()
        .did_registrars(vec![Sr25519Keyring::Eve.to_account_id()])
        .build()
        .execute_with(pause_resume_asset_compliance_we);
}

fn pause_resume_asset_compliance_we() {
    // 0. Create accounts
    let owner = User::new(Sr25519Keyring::Alice);
    let receiver = User::new(Sr25519Keyring::Charlie);

    // 1. Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    Balances::make_free_balance_be(&owner.acc(), 1_000_000);

    let claim = Claim::Blocked(asset_id.into());
    assert_ok!(Identity::add_claim(
        receiver.origin(),
        receiver.did.clone(),
        claim.clone(),
        Some(99999999999999999u64),
    ));

    let now = Utc::now();
    set_timestamp(now.timestamp() as u64);

    // 4. Define conditions
    let receiver_conditions = vec![Condition::from_dids(
        ConditionType::IsAbsent(claim.clone()),
        &[receiver.did],
    )];

    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![],
        receiver_conditions
    ));

    // 5. Verify pause/resume mechanism.
    // 5.1. Transfer should be cancelled.
    assert_invalid_transfer!(asset_id, owner.did, receiver.did, 10);

    // 5.2. Pause asset compliance, and run the transaction.
    assert_ok!(ComplianceManager::pause_asset_compliance(
        owner.origin(),
        asset_id
    ));
    assert_valid_transfer!(asset_id, owner.did, receiver.did, 10);

    // 5.3. Resume asset compliance, and new transfer should fail again.
    assert_ok!(ComplianceManager::resume_asset_compliance(
        owner.origin(),
        asset_id
    ));
    assert_invalid_transfer!(asset_id, owner.did, receiver.did, 10);
}

#[test]
fn should_successfully_add_and_use_default_issuers() {
    ExtBuilder::default()
        .build()
        .execute_with(should_successfully_add_and_use_default_issuers_we);
}

fn should_successfully_add_and_use_default_issuers_we() {
    // 0. Create accounts
    let root = Origin::from(frame_system::RawOrigin::Root);
    let owner = User::new(Sr25519Keyring::Alice);
    let trusted_issuer = User::new(Sr25519Keyring::Charlie);
    let receiver = User::new(Sr25519Keyring::Dave);
    let eve = User::new(Sr25519Keyring::Eve);
    let ferdie = User::new(Sr25519Keyring::Ferdie);

    assert_ok!(CDDGroup::reset_members(root, vec![trusted_issuer.did]));

    // 1. Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    /*
    assert_ok!(Asset::remove_primary_issuance_agent(
        owner.origin(),
        asset_id
    ));
    */

    // Failed because trusted issuer identity not exist
    assert_noop!(
        ComplianceManager::add_default_trusted_claim_issuer(
            owner.origin(),
            asset_id,
            IdentityId::from(1).into()
        ),
        CMError::<TestStorage>::DidNotExist
    );

    let add_issuer = |ti| {
        assert_ok!(ComplianceManager::add_default_trusted_claim_issuer(
            owner.origin(),
            asset_id,
            ti
        ));
    };

    let trusted_issuers = vec![
        trusted_issuer.issuer(),
        eve.trusted_issuer_for(TrustedFor::Specific(vec![ClaimType::Affiliate])),
        ferdie.trusted_issuer_for(TrustedFor::Specific(vec![ClaimType::Accredited])),
    ];
    for ti in trusted_issuers.clone() {
        add_issuer(ti);
    }

    assert_eq!(TrustedClaimIssuer::<TestStorage>::get(asset_id).len(), 3);
    assert_eq!(
        TrustedClaimIssuer::<TestStorage>::get(asset_id),
        trusted_issuers
    );
    assert_ok!(Identity::add_claim(
        trusted_issuer.origin(),
        receiver.did.clone(),
        Claim::CustomerDueDiligence(Default::default()),
        Some(u64::MAX),
    ));

    let now = Utc::now();
    set_timestamp(now.timestamp() as u64);

    let claim_need_to_posses_1 = Claim::Affiliate(owner.scope());
    let claim_need_to_posses_2 = Claim::Accredited(owner.scope());
    let sender_condition: Condition =
        ConditionType::IsPresent(claim_need_to_posses_1.clone()).into();
    let receiver_condition1 = sender_condition.clone();
    let receiver_condition2 = ConditionType::IsPresent(claim_need_to_posses_2.clone()).into();
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![sender_condition],
        vec![receiver_condition1, receiver_condition2]
    ));

    let provide_affiliated_claim = |claim_for| {
        assert_ok!(Identity::add_claim(
            eve.origin(),
            claim_for,
            claim_need_to_posses_1.clone(),
            Some(u64::MAX),
        ));
    };

    let provide_accredited_claim = |claim_by| {
        assert_ok!(Identity::add_claim(
            claim_by,
            receiver.did,
            claim_need_to_posses_2.clone(),
            Some(u64::MAX),
        ));
    };

    provide_affiliated_claim(receiver.did);
    provide_affiliated_claim(owner.did);

    // fail when token owner doesn't has the valid claim
    assert_invalid_transfer!(asset_id, owner.did, receiver.did, 100);

    // Right claim, but Eve not trusted for this asset.
    provide_accredited_claim(eve.origin());

    assert_invalid_transfer!(asset_id, owner.did, receiver.did, 100);

    // Right claim, and Ferdie is trusted for this asset.
    provide_accredited_claim(ferdie.origin());

    assert_valid_transfer!(asset_id, owner.did, receiver.did, 100);
}

#[test]
fn should_modify_vector_of_trusted_issuer() {
    ExtBuilder::default()
        .build()
        .execute_with(should_modify_vector_of_trusted_issuer_we);
}

fn should_modify_vector_of_trusted_issuer_we() {
    // 0. Create accounts
    let root = Origin::from(frame_system::RawOrigin::Root);
    let owner = User::new(Sr25519Keyring::Alice);
    let trusted_issuer_1 = User::new(Sr25519Keyring::Charlie);
    let trusted_issuer_2 = User::new(Sr25519Keyring::Ferdie);
    let receiver = User::new(Sr25519Keyring::Dave);

    // Providing a random DID to root but in real world Root should posses a DID
    assert_ok!(CDDGroup::reset_members(
        root,
        vec![trusted_issuer_1.did, trusted_issuer_2.did]
    ));

    // 1. Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    assert_ok!(ComplianceManager::add_default_trusted_claim_issuer(
        owner.origin(),
        asset_id,
        trusted_issuer_1.issuer()
    ));

    assert_ok!(ComplianceManager::add_default_trusted_claim_issuer(
        owner.origin(),
        asset_id,
        trusted_issuer_2.issuer()
    ));

    assert_eq!(TrustedClaimIssuer::<TestStorage>::get(asset_id).len(), 2);
    assert_eq!(
        TrustedClaimIssuer::<TestStorage>::get(asset_id),
        vec![trusted_issuer_1.issuer(), trusted_issuer_2.issuer()]
    );

    let accredited_claim = Claim::Accredited(Scope::Custom(vec![b't']));

    let provide_claim = |claim_for, claim_by, claim| {
        assert_ok!(Identity::add_claim(claim_for, claim_by, claim, None,));
    };

    // adding claim by trusted issuer 1
    provide_claim(
        trusted_issuer_1.origin(),
        receiver.did,
        accredited_claim.clone(),
    );

    // adding claim by trusted issuer 1
    let claim = Claim::Blocked(asset_id.into());
    provide_claim(trusted_issuer_1.origin(), receiver.did, claim.clone());

    // adding claim by trusted issuer 2
    provide_claim(
        trusted_issuer_2.origin(),
        owner.did,
        accredited_claim.clone(),
    );

    let now = Utc::now();
    set_timestamp(now.timestamp() as u64);

    let create_condition = |claim| -> Condition {
        Condition {
            issuers: vec![],
            condition_type: ConditionType::IsPresent(claim),
        }
    };

    let sender_condition = create_condition(accredited_claim.clone());

    let receiver_condition_1 = sender_condition.clone();

    let receiver_condition_2 = create_condition(claim.clone());

    let x = vec![sender_condition.clone()];
    let y = vec![receiver_condition_1, receiver_condition_2];

    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        x,
        y
    ));

    assert_valid_transfer!(asset_id, owner.did, receiver.did, 10);

    // Remove the trusted issuer 1 from the list
    assert_ok!(ComplianceManager::remove_default_trusted_claim_issuer(
        owner.origin(),
        asset_id,
        trusted_issuer_1.did
    ));

    assert_eq!(TrustedClaimIssuer::<TestStorage>::get(asset_id).len(), 1);
    assert_eq!(
        TrustedClaimIssuer::<TestStorage>::get(asset_id),
        vec![trusted_issuer_2.issuer()]
    );

    // Transfer should fail as issuer doesn't exist anymore but the compliance data still exist
    assert_invalid_transfer!(asset_id, owner.did, receiver.did, 500);

    // Change the compliance requirement to all the transfer happen again

    let receiver_condition_1 = Condition::from_dids(
        ConditionType::IsPresent(accredited_claim.clone()),
        &[trusted_issuer_1.did],
    );

    let receiver_condition_2 = Condition::from_dids(
        ConditionType::IsPresent(claim.clone()),
        &[trusted_issuer_1.did],
    );

    let x = vec![sender_condition];
    let y = vec![receiver_condition_1, receiver_condition_2];

    let compliance_requirement = ComplianceRequirement {
        sender_conditions: x.clone(),
        receiver_conditions: y.clone(),
        id: 1,
    };

    // Failed because sender is not an agent of the asset_id
    assert_noop!(
        ComplianceManager::change_compliance_requirement(
            receiver.origin(),
            asset_id,
            compliance_requirement.clone()
        ),
        EAError::UnauthorizedAgent
    );

    let compliance_requirement_failure = ComplianceRequirement {
        sender_conditions: x,
        receiver_conditions: y,
        id: 5,
    };

    // Failed because passed id is not valid
    assert_noop!(
        ComplianceManager::change_compliance_requirement(
            owner.origin(),
            asset_id,
            compliance_requirement_failure.clone()
        ),
        CMError::<TestStorage>::InvalidComplianceRequirementId
    );

    // Should successfully change the compliance requirement
    assert_ok!(ComplianceManager::change_compliance_requirement(
        owner.origin(),
        asset_id,
        compliance_requirement
    ));

    // Now the transfer should pass
    assert_valid_transfer!(asset_id, owner.did, receiver.did, 500);
}

#[test]
fn jurisdiction_asset_compliance() {
    ExtBuilder::default()
        .did_registrars(vec![Sr25519Keyring::Eve.to_account_id()])
        .build()
        .execute_with(jurisdiction_asset_compliance_we);
}
fn jurisdiction_asset_compliance_we() {
    // 0. Create accounts
    let owner = User::new(Sr25519Keyring::Alice);
    let cdd = User::new(Sr25519Keyring::Bob);
    let user = User::new(Sr25519Keyring::Charlie);

    // 1. Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    // 2. Set up compliance requirements for Asset transfer.
    let scope = Scope::from(IdentityId::from(0));
    let receiver_conditions = vec![
        Condition::from_dids(
            ConditionType::IsAnyOf(vec![
                Claim::Jurisdiction(CountryCode::CA, scope.clone()),
                Claim::Jurisdiction(CountryCode::ES, scope.clone()),
            ]),
            &[cdd.did],
        ),
        Condition::from_dids(
            ConditionType::IsAbsent(Claim::Blocked(scope.clone())),
            &[owner.did],
        ),
    ];
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![],
        receiver_conditions
    ));
    // 3. Validate behaviour.
    // 3.1. Invalid transfer because missing jurisdiction.
    assert_invalid_transfer!(asset_id, owner.did, user.did, 10);
    // 3.2. Add jurisdiction and transfer will be OK.
    assert_ok!(Identity::add_claim(
        cdd.origin(),
        user.did,
        Claim::Jurisdiction(CountryCode::CA, scope.clone()),
        None
    ));
    assert_valid_transfer!(asset_id, owner.did, user.did, 10);
    // 3.3. Add user to Blocked
    assert_ok!(Identity::add_claim(
        owner.origin(),
        user.did,
        Claim::Blocked(scope.clone()),
        None,
    ));
    assert_invalid_transfer!(asset_id, owner.did, user.did, 10);
}

#[test]
fn scope_asset_compliance() {
    ExtBuilder::default()
        .did_registrars(vec![Sr25519Keyring::Eve.to_account_id()])
        .build()
        .execute_with(scope_asset_compliance_we);
}
fn scope_asset_compliance_we() {
    // 0. Create accounts
    let owner = User::new(Sr25519Keyring::Alice);
    let cdd = User::new(Sr25519Keyring::Bob);
    let user = User::new(Sr25519Keyring::Charlie);

    // 1. Create a token.
    let asset_id = create_and_issue_sample_asset(&owner);

    // 2. Set up compliance requirements for Asset transfer.
    let scope = Scope::Asset(asset_id);
    let receiver_conditions = vec![Condition::from_dids(
        ConditionType::IsPresent(Claim::Affiliate(scope.clone())),
        &[cdd.did],
    )];
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![],
        receiver_conditions
    ));
    // 3. Validate behaviour.
    // 3.1. Invalid transfer because missing jurisdiction.
    assert_invalid_transfer!(asset_id, owner.did, user.did, 10);
    // 3.2. Add jurisdiction and transfer will be OK.
    assert_ok!(Identity::add_claim(
        cdd.origin(),
        user.did,
        Claim::Affiliate(scope.clone()),
        None
    ));
    assert_valid_transfer!(asset_id, owner.did, user.did, 10);
}

#[test]
fn ensure_custom_scopes_limited() {
    ExtBuilder::default().build().execute_with(|| {
        let owner = User::new(Sr25519Keyring::Alice);
        let asset_id = create_and_issue_sample_asset(&owner);

        let fill = Condition::from_dids(
            ConditionType::IsIdentity(TargetIdentity::ExternalAgent),
            &[],
        );
        let data = |n| [b'1'].repeat(n);
        let cond = |data| {
            let scope = Scope::Custom(data);
            let ct = ConditionType::IsPresent(Claim::Affiliate(scope));
            Condition::from_dids(ct, &[])
        };
        let conds = |n| vec![fill.clone(), fill.clone(), cond(data(n)), fill.clone()];
        let req_s = |n| ComplianceRequirement {
            sender_conditions: conds(n),
            receiver_conditions: vec![],
            id: 0,
        };
        let req_r = |n| ComplianceRequirement {
            sender_conditions: vec![],
            receiver_conditions: conds(n),
            id: 0,
        };

        let add =
            |s, r| ComplianceManager::add_compliance_requirement(owner.origin(), asset_id, s, r);

        let replace =
            |cr| ComplianceManager::replace_asset_compliance(owner.origin(), asset_id, vec![cr]);

        let change =
            |cr| ComplianceManager::change_compliance_requirement(owner.origin(), asset_id, cr);

        // Adding:
        // Check <= 32.
        assert_ok!(add(conds(31), vec![]));
        assert_ok!(add(vec![], conds(31)));
        assert_ok!(add(conds(32), vec![]));
        assert_ok!(add(vec![], conds(32)));
        // Check 33.
        assert_noop!(add(conds(33), vec![]), IdError::CustomScopeTooLong);
        assert_noop!(add(vec![], conds(33)), IdError::CustomScopeTooLong);

        // Replacing:
        // Check <= 32.
        assert_ok!(replace(req_s(31)));
        assert_ok!(replace(req_r(31)));
        assert_ok!(replace(req_s(32)));
        assert_ok!(replace(req_r(32)));
        // Check 33.
        assert_noop!(replace(req_s(33)), IdError::CustomScopeTooLong);
        assert_noop!(replace(req_r(33)), IdError::CustomScopeTooLong);

        // Changing:
        // Check <= 32.
        assert_ok!(change(req_s(31)));
        assert_ok!(change(req_r(31)));
        assert_ok!(change(req_s(32)));
        assert_ok!(change(req_r(32)));
        // Check 33.
        assert_noop!(change(req_s(33)), IdError::CustomScopeTooLong);
        assert_noop!(change(req_r(33)), IdError::CustomScopeTooLong);
    });
}

#[test]
fn cm_test_case_9() {
    ExtBuilder::default()
        .did_registrars(vec![Sr25519Keyring::One.to_account_id()])
        .build()
        .execute_with(cm_test_case_9_we);
}
/// Is any of: KYC’d, Affiliate, Accredited, Exempted
fn cm_test_case_9_we() {
    // 0. Create accounts
    let owner = User::new(Sr25519Keyring::Alice);
    let issuer = User::new(Sr25519Keyring::Bob);

    // 1. Create a token.
    let asset_id = create_and_issue_sample_asset(&owner);
    // 2. Set up compliance requirements for Asset transfer.
    let scope = Scope::Asset(asset_id);
    let receiver_conditions = vec![Condition::from_dids(
        ConditionType::IsAnyOf(vec![
            Claim::KnowYourCustomer(scope.clone()),
            Claim::Affiliate(scope.clone()),
            Claim::Accredited(scope.clone()),
            Claim::Exempted(scope.clone()),
        ]),
        &[issuer.did],
    )];
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![],
        receiver_conditions
    ));

    // 3. Validate behaviour.
    let charlie = User::new(Sr25519Keyring::Charlie);
    let dave = User::new(Sr25519Keyring::Dave);
    let eve = User::new(Sr25519Keyring::Eve);
    let ferdie = User::new(Sr25519Keyring::Ferdie);

    let get_compliance_report = |user: User, claim| {
        assert_ok!(Identity::add_claim(issuer.origin(), user.did, claim, None));
        assert_valid_transfer!(asset_id, owner.did, user.did, 100);
        ComplianceManager::compliance_report(
            &asset_id,
            &owner.did,
            &user.did,
            &mut WeightMeter::max_limit_no_minimum(),
        )
        .unwrap()
    };

    // 3.1. Charlie has a 'KnowYourCustomer' Claim.
    let compliance_report = get_compliance_report(charlie, Claim::KnowYourCustomer(scope.clone()));
    assert!(compliance_report.is_any_requirement_satisfied());
    assert!(compliance_report
        .get_requirement(0)
        .unwrap()
        .is_requirement_satisfied());
    assert!(compliance_report
        .get_requirement(0)
        .unwrap()
        .get_receiver_condition(0)
        .unwrap()
        .is_condition_satisfied());

    // 3.2. Dave has a 'Affiliate' Claim
    let compliance_report = get_compliance_report(dave, Claim::Affiliate(scope.clone()));
    assert!(compliance_report.is_any_requirement_satisfied());
    assert!(compliance_report
        .get_requirement(0)
        .unwrap()
        .is_requirement_satisfied());
    assert!(compliance_report
        .get_requirement(0)
        .unwrap()
        .get_receiver_condition(0)
        .unwrap()
        .is_condition_satisfied());

    // 3.3. Eve has a 'Exempted' Claim
    let compliance_report = get_compliance_report(eve, Claim::Exempted(scope.clone()));
    assert!(compliance_report.is_any_requirement_satisfied());
    assert!(compliance_report
        .get_requirement(0)
        .unwrap()
        .get_receiver_condition(0)
        .unwrap()
        .is_condition_satisfied());

    // 3.4 Ferdie has none of the required claims
    assert_invalid_transfer!(asset_id, owner.did, ferdie.did, 100);
    let compliance_report = ComplianceManager::compliance_report(
        &asset_id,
        &owner.did,
        &ferdie.did,
        &mut WeightMeter::max_limit_no_minimum(),
    )
    .unwrap();
    assert!(!compliance_report.is_any_requirement_satisfied());
    assert!(!compliance_report
        .get_requirement(0)
        .unwrap()
        .is_requirement_satisfied());
    assert!(!compliance_report
        .get_requirement(0)
        .unwrap()
        .get_receiver_condition(0)
        .unwrap()
        .is_condition_satisfied());
}

#[test]
fn cm_test_case_11() {
    ExtBuilder::default()
        .did_registrars(vec![Sr25519Keyring::Ferdie.to_account_id()])
        .build()
        .execute_with(cm_test_case_11_we);
}

// Is any of: KYC’d, Affiliate, Accredited, Exempted, is none of: Jurisdiction=x, y, z,
fn cm_test_case_11_we() {
    // 0. Create accounts
    let owner = User::new(Sr25519Keyring::Alice);
    let issuer = User::new(Sr25519Keyring::Bob);

    // 1. Create a token.
    let asset_id = create_and_issue_sample_asset(&owner);
    // 2. Set up compliance requirements for Asset transfer.
    let scope = Scope::Asset(asset_id);
    let receiver_conditions = vec![
        Condition::from_dids(
            ConditionType::IsAnyOf(vec![
                Claim::KnowYourCustomer(scope.clone()),
                Claim::Affiliate(scope.clone()),
                Claim::Accredited(scope.clone()),
                Claim::Exempted(scope.clone()),
            ]),
            &[issuer.did],
        ),
        Condition::from_dids(
            ConditionType::IsNoneOf(vec![
                Claim::Jurisdiction(CountryCode::US, scope.clone()),
                Claim::Jurisdiction(CountryCode::KP, scope.clone()),
            ]),
            &[issuer.did],
        ),
    ];
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![],
        receiver_conditions
    ));

    // 3. Validate behaviour.
    let charlie = User::new(Sr25519Keyring::Charlie);
    let dave = User::new(Sr25519Keyring::Dave);
    let eve = User::new(Sr25519Keyring::Eve);

    // 3.1. Charlie has a 'KnowYourCustomer' Claim.
    assert_ok!(Identity::add_claim(
        issuer.origin(),
        charlie.did,
        Claim::KnowYourCustomer(scope.clone()),
        None
    ));
    assert_valid_transfer!(asset_id, owner.did, charlie.did, 100);

    // 3.2. Dave has a 'Affiliate' Claim but he is from USA
    assert_ok!(Identity::add_claim(
        issuer.origin(),
        dave.did,
        Claim::Affiliate(scope.clone()),
        None
    ));
    assert_ok!(Identity::add_claim(
        issuer.origin(),
        dave.did,
        Claim::Jurisdiction(CountryCode::US, scope.clone()),
        None
    ));

    assert_invalid_transfer!(asset_id, owner.did, dave.did, 100);

    // 3.3. Eve has a 'Exempted' Claim
    assert_ok!(Identity::add_claim(
        issuer.origin(),
        eve.did,
        Claim::Exempted(scope.clone()),
        None
    ));
    assert_ok!(Identity::add_claim(
        issuer.origin(),
        eve.did,
        Claim::Jurisdiction(CountryCode::GB, scope.clone()),
        None
    ));

    assert_valid_transfer!(asset_id, owner.did, eve.did, 100);
}

#[test]
fn cm_test_case_13() {
    ExtBuilder::default()
        .did_registrars(vec![Sr25519Keyring::Ferdie.to_account_id()])
        .build()
        .execute_with(cm_test_case_13_we);
}

// Must be KYC’d, is any of: Affiliate, Exempted, Accredited, is none of: Jurisdiction=x, y, z, etc.
fn cm_test_case_13_we() {
    // 0. Create accounts
    let owner = User::new(Sr25519Keyring::Alice);
    let issuer = User::new(Sr25519Keyring::Bob);

    // 1. Create a token.
    let asset_id = create_and_issue_sample_asset(&owner);
    // 2. Set up compliance requirements for Asset transfer.
    let scope = Scope::Asset(asset_id);
    let receiver_conditions = vec![
        Condition::from_dids(
            ConditionType::IsPresent(Claim::KnowYourCustomer(scope.clone())),
            &[issuer.did],
        ),
        Condition::from_dids(
            ConditionType::IsAnyOf(vec![
                Claim::Affiliate(scope.clone()),
                Claim::Accredited(scope.clone()),
                Claim::Exempted(scope.clone()),
            ]),
            &[issuer.did],
        ),
        Condition::from_dids(
            ConditionType::IsNoneOf(vec![
                Claim::Jurisdiction(CountryCode::US, scope.clone()),
                Claim::Jurisdiction(CountryCode::KP, scope.clone()),
            ]),
            &[issuer.did],
        ),
    ];
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![],
        receiver_conditions
    ));

    // 3. Validate behaviour.
    let charlie = User::new(Sr25519Keyring::Charlie);
    let dave = User::new(Sr25519Keyring::Dave);
    let eve = User::new(Sr25519Keyring::Eve);

    // 3.1. Charlie has a 'KnowYourCustomer' Claim BUT he does not have any of { 'Affiliate',
    //   'Accredited', 'Exempted'}.
    assert_ok!(Identity::add_claim(
        issuer.origin(),
        charlie.did,
        Claim::KnowYourCustomer(scope.clone()),
        None
    ));

    assert_invalid_transfer!(asset_id, owner.did, charlie.did, 100);
    // 3.2. Dave has a 'Affiliate' Claim but he is from USA

    assert_add_claim!(
        issuer.origin(),
        dave.did,
        Claim::Exempted(scope.clone()),
        None
    );
    assert_add_claim!(
        issuer.origin(),
        dave.did,
        Claim::KnowYourCustomer(scope.clone()),
        None
    );
    assert_add_claim!(
        issuer.origin(),
        dave.did,
        Claim::Jurisdiction(CountryCode::US, scope.clone()),
        None
    );

    assert_invalid_transfer!(asset_id, owner.did, dave.did, 100);

    // 3.3. Eve has a 'Exempted' Claim
    assert_add_claim!(
        issuer.origin(),
        eve.did,
        Claim::Exempted(scope.clone()),
        None
    );
    assert_add_claim!(
        issuer.origin(),
        eve.did,
        Claim::KnowYourCustomer(scope.clone()),
        None
    );
    assert_add_claim!(
        issuer.origin(),
        eve.did,
        Claim::Jurisdiction(CountryCode::GB, scope.clone()),
        None
    );

    assert_valid_transfer!(asset_id, owner.did, eve.did, 100);
}

#[test]
fn can_verify_restriction_with_primary_issuance_agent() {
    ExtBuilder::default()
        .did_registrars(vec![Sr25519Keyring::Eve.to_account_id()])
        .build()
        .execute_with(can_verify_restriction_with_primary_issuance_agent_we);
}

fn can_verify_restriction_with_primary_issuance_agent_we() {
    let owner = User::new(Sr25519Keyring::Alice);
    let issuer = User::new(Sr25519Keyring::Bob);
    let other = User::new(Sr25519Keyring::Charlie);

    // 1. Create a token.
    let asset_id = create_and_issue_sample_asset(&owner);

    let auth_id = Identity::add_auth(
        owner.did,
        Signatory::from(issuer.did),
        AuthorizationData::BecomeAgent(asset_id, AgentGroup::Full),
        None,
    )
    .unwrap();
    assert_ok!(ExternalAgents::accept_become_agent(
        issuer.origin(),
        auth_id
    ));

    // No compliance requirement is present, compliance should pass
    let mut weight_meter = WeightMeter::max_limit_no_minimum();
    assert_ok!(
        ComplianceManager::is_compliant(&asset_id, issuer.did, other.did, &mut weight_meter),
        true
    );

    let conditions = |ident: TargetIdentity| {
        vec![Condition {
            condition_type: ConditionType::IsIdentity(ident),
            issuers: vec![],
        }]
    };

    // Add compliance requirement that requires sender to be primary issuance agent (dynamic)
    // and receiver to be a specific other id.
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        conditions(TargetIdentity::ExternalAgent),
        conditions(TargetIdentity::Specific(other.did)),
    ));

    let verify = |from: User, to: User, weight_meter: &mut WeightMeter| {
        ComplianceManager::is_compliant(&asset_id, from.did, to.did, weight_meter)
    };

    // From primary issuance agent to the random guy should succeed
    assert_ok!(verify(issuer, other, &mut weight_meter), true);

    // From primary issuance agent to owner should fail
    assert_ok!(verify(issuer, owner, &mut weight_meter), false);

    // From random guy to primary issuance agent should fail
    assert_ok!(verify(other, issuer, &mut weight_meter), false);
}

#[test]
fn should_limit_compliance_requirement_complexity() {
    ExtBuilder::default()
        .build()
        .execute_with(should_limit_compliance_requirements_complexity_we);
}

fn should_limit_compliance_requirements_complexity_we() {
    let owner = User::new(Sr25519Keyring::Alice);

    // 1. Create & mint token
    let asset_id = create_and_issue_sample_asset(&owner);

    let scope = Scope::Asset(asset_id);
    Balances::make_free_balance_be(&owner.acc(), 1_000_000);

    let ty = ConditionType::IsPresent(Claim::KnowYourCustomer(scope.clone()));
    let conditions_with_issuer = vec![Condition::from_dids(ty.clone(), &[owner.did]); 30];

    let conditions_without_issuers = vec![Condition::from_dids(ty, &[]); 15];

    // Complexity = 30*1 + 30*1 = 60
    assert_noop!(
        ComplianceManager::add_compliance_requirement(
            owner.origin(),
            asset_id,
            conditions_with_issuer.clone(),
            conditions_with_issuer.clone()
        ),
        CMError::<TestStorage>::ComplianceRequirementTooComplex
    );

    // Complexity = 30*1 + 15*0 = 30
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        conditions_with_issuer.clone(),
        conditions_without_issuers,
    ));

    // Complexity = 30*1 + 15*1 = 45
    assert_ok!(ComplianceManager::add_default_trusted_claim_issuer(
        owner.origin(),
        asset_id,
        owner.issuer(),
    ));

    // Complexity = 30*1 + 15*2 = 60
    let other = User::new(Sr25519Keyring::Bob);
    assert_noop!(
        ComplianceManager::add_default_trusted_claim_issuer(
            owner.origin(),
            asset_id,
            other.issuer(),
        ),
        CMError::<TestStorage>::ComplianceRequirementTooComplex
    );

    let asset_compliance = AssetCompliances::<TestStorage>::get(asset_id);
    assert_eq!(asset_compliance.requirements.len(), 1);
}

#[test]
fn check_new_return_type_of_rpc() {
    ExtBuilder::default().build().execute_with(|| {
        // 0. Create accounts
        let owner = User::new(Sr25519Keyring::Alice);
        let receiver = User::new(Sr25519Keyring::Charlie);

        // 1. Create & mint token
        let asset_id = create_and_issue_sample_asset(&owner);

        Balances::make_free_balance_be(&owner.acc(), 1_000_000);

        ComplianceManager::add_compliance_requirement(owner.origin(), asset_id, vec![], vec![])
            .unwrap();

        // Transfer should be valid as there are no restrictions.
        assert_valid_transfer!(asset_id, owner.did, receiver.did, 100);
    });
}

#[test]
fn force_batch_cannot_store_compliance_with_empty_claims() {
    type MaxLen = <TestStorage as pallet_base::Config>::MaxLen;
    type MaxConditionComplexity =
        <TestStorage as pallet_compliance_manager::Config>::MaxConditionComplexity;

    const CONDITIONS_PER_SIDE: usize = 10;
    const BATCHED_CALLS: usize = 10;

    ExtBuilder::default().build().execute_with(|| {
        System::set_block_number(1);
        let alice = User::new(Sr25519Keyring::Alice).balance(1_000_000);
        let asset_id = create_and_issue_sample_asset(&alice);

        let issuers: Vec<TrustedIssuer> = (0..MaxLen::get() as u128)
            .map(|i| IdentityId::from(i + 1_000).into())
            .collect();
        let condition = |condition_type| Condition {
            condition_type,
            issuers: issuers.clone(),
        };
        let any_of_empty = condition(ConditionType::IsAnyOf(vec![]));
        let none_of_empty = condition(ConditionType::IsNoneOf(vec![]));
        let any_of_one = condition(ConditionType::IsAnyOf(vec![Claim::Accredited(
            alice.scope(),
        )]));

        // Issuers are always accounted for, even if the claim list is empty.
        assert_eq!(any_of_empty.complexity(0), MaxLen::get());
        assert_eq!(none_of_empty.complexity(0), MaxLen::get());
        assert!(any_of_one.complexity(0) > MaxConditionComplexity::get());

        let add_call = |condition: &Condition| {
            let conditions = vec![condition.clone(); CONDITIONS_PER_SIDE];
            RuntimeCall::ComplianceManager(ComplianceCall::add_compliance_requirement {
                asset_id,
                sender_conditions: conditions.clone(),
                receiver_conditions: conditions,
            })
        };

        // Empty claim lists are rejected.
        for condition in [&any_of_empty, &none_of_empty] {
            assert_ok!(Utility::force_batch(
                alice.origin(),
                vec![add_call(condition); BATCHED_CALLS]
            ));
            System::assert_last_event(utility::Event::BatchCompletedWithErrors.into());
            System::assert_has_event(
                utility::Event::ItemFailed {
                    error: CMError::<TestStorage>::EmptyClaimsInCondition.into(),
                }
                .into(),
            );
        }

        // Non-empty claim lists with many issuers exceed the complexity limit.
        assert_ok!(Utility::force_batch(
            alice.origin(),
            vec![add_call(&any_of_one); BATCHED_CALLS]
        ));
        System::assert_last_event(utility::Event::BatchCompletedWithErrors.into());
        assert!(AssetCompliances::<TestStorage>::get(asset_id)
            .requirements
            .is_empty());

        // `change_compliance_requirement` and `replace_asset_compliance` also reject empty claims.
        let valid = Condition {
            condition_type: ConditionType::IsPresent(Claim::Accredited(alice.scope())),
            issuers: vec![],
        };
        assert_ok!(ComplianceManager::add_compliance_requirement(
            alice.origin(),
            asset_id,
            vec![valid],
            vec![],
        ));
        let empty_req = ComplianceRequirement {
            sender_conditions: vec![any_of_empty.clone()],
            receiver_conditions: vec![],
            id: 1,
        };
        assert_noop!(
            ComplianceManager::change_compliance_requirement(
                alice.origin(),
                asset_id,
                empty_req.clone()
            ),
            CMError::<TestStorage>::EmptyClaimsInCondition
        );
        assert_noop!(
            ComplianceManager::replace_asset_compliance(alice.origin(), asset_id, vec![empty_req]),
            CMError::<TestStorage>::EmptyClaimsInCondition
        );
    });
}

fn should_limit_number_of_trusted_issuers() {
    ExtBuilder::default()
        .build()
        .execute_with(should_limit_number_of_trusted_issuers_we);
}

fn should_limit_number_of_trusted_issuers_we() {
    let max_issuers =
        <TestStorage as pallet_compliance_manager::Config>::MaximumNumberOfTrustedIssuers::get();
    let owner = User::new(Sr25519Keyring::Alice);
    let asset_id = create_and_issue_sample_asset(&owner);

    // Condition level issuers.
    let ty = ConditionType::IsPresent(Claim::KnowYourCustomer(Scope::Asset(asset_id)));
    let issuers = (0..=max_issuers as u128)
        .map(IdentityId::from)
        .collect::<Vec<_>>();
    let max_condition = Condition::from_dids(ty.clone(), &issuers[..max_issuers as usize]);
    let over_condition = Condition::from_dids(ty, &issuers);

    assert_noop!(
        ComplianceManager::add_compliance_requirement(
            owner.origin(),
            asset_id,
            vec![over_condition.clone()],
            vec![],
        ),
        CMError::<TestStorage>::TooManyTrustedIssuers
    );
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![max_condition.clone()],
        vec![],
    ));
    let id = AssetCompliances::<TestStorage>::get(asset_id).requirements[0].id;
    let over_req = ComplianceRequirement {
        sender_conditions: vec![],
        receiver_conditions: vec![over_condition],
        id,
    };
    assert_noop!(
        ComplianceManager::change_compliance_requirement(
            owner.origin(),
            asset_id,
            over_req.clone()
        ),
        CMError::<TestStorage>::TooManyTrustedIssuers
    );
    assert_noop!(
        ComplianceManager::replace_asset_compliance(owner.origin(), asset_id, vec![over_req]),
        CMError::<TestStorage>::TooManyTrustedIssuers
    );
    assert_ok!(ComplianceManager::reset_asset_compliance(
        owner.origin(),
        asset_id
    ));

    // Default trusted issuers.
    let rings = [
        Sr25519Keyring::Alice,
        Sr25519Keyring::Bob,
        Sr25519Keyring::Charlie,
        Sr25519Keyring::Dave,
        Sr25519Keyring::Eve,
        Sr25519Keyring::Ferdie,
        Sr25519Keyring::One,
        Sr25519Keyring::Two,
    ];
    assert_eq!(rings.len(), max_issuers as usize);
    let users = rings
        .iter()
        .map(|ring| match *ring {
            Sr25519Keyring::Alice => owner,
            ring => User::new(ring),
        })
        .collect::<Vec<_>>();
    for user in &users {
        assert_ok!(ComplianceManager::add_default_trusted_claim_issuer(
            owner.origin(),
            asset_id,
            user.issuer(),
        ));
    }
    assert_noop!(
        ComplianceManager::add_default_trusted_claim_issuer(
            owner.origin(),
            asset_id,
            owner.trusted_issuer_for(TrustedFor::Specific(vec![ClaimType::Accredited])),
        ),
        CMError::<TestStorage>::TooManyTrustedIssuers
    );
    assert_eq!(
        TrustedClaimIssuer::<TestStorage>::get(asset_id).len(),
        max_issuers as usize
    );
}

#[test]
fn should_limit_number_of_trusted_issuer_claim_types() {
    ExtBuilder::default()
        .build()
        .execute_with(should_limit_number_of_trusted_issuer_claim_types_we);
}

fn should_limit_number_of_trusted_issuer_claim_types_we() {
    let max_claim_types =
        <TestStorage as pallet_compliance_manager::Config>::MaxTrustedIssuerClaimTypes::get();
    let owner = User::new(Sr25519Keyring::Alice);
    let asset_id = create_and_issue_sample_asset(&owner);

    let claim_types = |len: u32| {
        TrustedFor::Specific(
            (1..=len)
                .map(|i| ClaimType::Custom(CustomClaimTypeId(i)))
                .collect(),
        )
    };
    let max_issuer = owner.trusted_issuer_for(claim_types(max_claim_types));
    let over_issuer = owner.trusted_issuer_for(claim_types(max_claim_types + 1));

    // Condition level issuers.
    let ty = ConditionType::IsPresent(Claim::KnowYourCustomer(Scope::Asset(asset_id)));
    let condition = |issuer: &TrustedIssuer| Condition::new(ty.clone(), vec![issuer.clone()]);
    assert_noop!(
        ComplianceManager::add_compliance_requirement(
            owner.origin(),
            asset_id,
            vec![condition(&over_issuer)],
            vec![],
        ),
        CMError::<TestStorage>::TooManyTrustedIssuerClaimTypes
    );
    assert_ok!(ComplianceManager::add_compliance_requirement(
        owner.origin(),
        asset_id,
        vec![condition(&max_issuer)],
        vec![],
    ));
    let id = AssetCompliances::<TestStorage>::get(asset_id).requirements[0].id;
    let over_req = ComplianceRequirement {
        sender_conditions: vec![condition(&over_issuer)],
        receiver_conditions: vec![],
        id,
    };
    assert_noop!(
        ComplianceManager::change_compliance_requirement(
            owner.origin(),
            asset_id,
            over_req.clone()
        ),
        CMError::<TestStorage>::TooManyTrustedIssuerClaimTypes
    );
    assert_noop!(
        ComplianceManager::replace_asset_compliance(owner.origin(), asset_id, vec![over_req]),
        CMError::<TestStorage>::TooManyTrustedIssuerClaimTypes
    );

    // Default trusted issuers.
    assert_noop!(
        ComplianceManager::add_default_trusted_claim_issuer(owner.origin(), asset_id, over_issuer),
        CMError::<TestStorage>::TooManyTrustedIssuerClaimTypes
    );
    assert_ok!(ComplianceManager::add_default_trusted_claim_issuer(
        owner.origin(),
        asset_id,
        max_issuer
    ));
}

/// The ERC-7943 precompiles give the compliance walk a meter bounded by the
/// `*_max_metered_weight` functions, so the heaviest compliance the chain accepts must fit in it.
#[test]
fn max_metered_weight_covers_max_complexity() {
    ExtBuilder::default().build().execute_with(|| {
        let owner = User::new(Sr25519Keyring::Alice);
        let issuer = User::new(Sr25519Keyring::Bob);
        let receiver = User::new(Sr25519Keyring::Charlie);
        let asset_id = create_and_issue_sample_asset(&owner);
        let scope = Scope::Asset(asset_id);

        // Every condition relies on the default issuer, the heaviest charge per unit of complexity
        let ty = ConditionType::IsPresent(Claim::KnowYourCustomer(scope.clone()));
        let max_complexity =
            <TestStorage as pallet_compliance_manager::Config>::MaxConditionComplexity::get();
        let conditions = vec![Condition::from_dids(ty, &[]); max_complexity as usize];
        assert_ok!(ComplianceManager::add_default_trusted_claim_issuer(
            owner.origin(),
            asset_id,
            issuer.issuer(),
        ));
        assert_ok!(ComplianceManager::add_compliance_requirement(
            owner.origin(),
            asset_id,
            conditions,
            vec![]
        ));
        // The sender has the claim, so all conditions are evaluated
        assert_add_claim!(
            issuer.origin(),
            owner.did,
            Claim::KnowYourCustomer(scope),
            None
        );

        let sender = PortfolioId::default_portfolio(owner.did).into();
        let receiver = PortfolioId::default_portfolio(receiver.did).into();

        let mut weight_meter = WeightMeter::from_limit_unchecked(
            Weight::zero(),
            Asset::transfer_is_allowed_for_holder_max_metered_weight(),
        );
        assert!(Asset::transfer_is_allowed_for_holder(
            &sender,
            &asset_id,
            true,
            &mut weight_meter
        ));
        assert!(!weight_meter.limit_exceeded());

        let mut weight_meter = WeightMeter::from_limit_unchecked(
            Weight::zero(),
            Asset::asset_transfer_report_max_metered_weight(),
        );
        let errors = Asset::asset_transfer_report(
            &sender,
            &receiver,
            &asset_id,
            1,
            false,
            &mut weight_meter,
        );
        assert!(errors.is_empty(), "{errors:?}");
        assert!(!weight_meter.limit_exceeded());
    });
}
