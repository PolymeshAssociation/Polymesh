use std::convert::TryInto;

use core::iter;
use frame_support::dispatch::{DispatchResult, GetDispatchInfo};
use frame_support::pallet_prelude::DispatchError;
use frame_support::weights::Weight;
use frame_support::{assert_noop, assert_ok};
use sp_arithmetic::Permill;
use sp_keyring::Sr25519Keyring;

use pallet_asset::checkpoint::{BalanceUpdates, CheckpointIdSequence, ScheduleIdSequence};
use pallet_asset::checkpoint::{SchedulePoints, ScheduleRefCount, Timestamps};
use pallet_asset::{Assets, BalanceOf};
use pallet_corporate_actions::ballot::{BallotMeta, BallotTimeRange, BallotVote};
use pallet_corporate_actions::ballot::{Metas, Motion, MotionNumChoices, Results};
use pallet_corporate_actions::ballot::{TimeRanges, Votes, WeightInfo as _, RCV};
use pallet_corporate_actions::distribution::WeightInfo as _;
use pallet_corporate_actions::distribution::{self, Distribution};
use pallet_corporate_actions::distribution::{Distributions, PER_SHARE_PRECISION};
use pallet_corporate_actions::TargetTreatment::{Exclude, Include};
use pallet_corporate_actions::{CACheckpoint, CADetails, DefaultWithholdingTax};
use pallet_corporate_actions::{CADocLink, CAId, CAKind, CorporateAction, DefaultTargetIdentities};
use pallet_corporate_actions::{DidWithholdingTax, LocalCAId, MaxDetailsLength, RecordDate};
use pallet_corporate_actions::{RecordDateSpec, TargetIdentities, TargetTreatment, Tax};
use polymesh_primitives::agent::AgentGroup;
use polymesh_primitives::asset::AssetId;
use polymesh_primitives::asset::CheckpointId;
use polymesh_primitives::checkpoint::{ScheduleCheckpoints, ScheduleId};
use polymesh_primitives::constants::currency::ONE_UNIT;
use polymesh_primitives::{AuthorizationData, Claim, ClaimType, Condition};
use polymesh_primitives::{ConditionType, CountryCode, Document};
use polymesh_primitives::{DocumentId, IdentityId, Moment, PortfolioId, PortfolioNumber};
use polymesh_primitives::{Scope, Signatory, TrustedFor, TrustedIssuer};

use super::asset_test::max_len_bytes;
use super::storage::{root, Balance, Checkpoint, MaxDidWhts, MaxTargetIds, TestStorage, User};
use super::ExtBuilder;
use crate::asset_pallet::setup::create_and_issue_sample_asset;
use crate::asset_test::{check_schedules, next_schedule_id, set_timestamp};

type System = frame_system::Pallet<TestStorage>;
type Origin = <TestStorage as frame_system::Config>::RuntimeOrigin;
type Asset = pallet_asset::Pallet<TestStorage>;
type AssetError = pallet_asset::Error<TestStorage>;
type ExternalAgents = pallet_external_agents::Pallet<TestStorage>;
type Timestamp = pallet_timestamp::Pallet<TestStorage>;
type Identity = pallet_identity::Pallet<TestStorage>;
type Authorizations = pallet_identity::Authorizations<TestStorage>;
type ComplianceManager = pallet_compliance_manager::Pallet<TestStorage>;
type CA = pallet_corporate_actions::Pallet<TestStorage>;
type Ballot = pallet_corporate_actions::ballot::Pallet<TestStorage>;
type Dist = distribution::Pallet<TestStorage>;
type Portfolio = pallet_portfolio::Pallet<TestStorage>;
type BaseError = pallet_base::Error<TestStorage>;
type Error = pallet_corporate_actions::Error<TestStorage>;
type BallotError = pallet_corporate_actions::ballot::Error<TestStorage>;
type DistError = distribution::Error<TestStorage>;
type PError = pallet_portfolio::Error<TestStorage>;
type CPError = pallet_asset::checkpoint::Error<TestStorage>;
type EAError = pallet_external_agents::Error<TestStorage>;
type Custodian = pallet_portfolio::PortfolioCustodian<TestStorage>;
type PortfolioAssetBalances = pallet_portfolio::PortfolioAssetBalances<TestStorage>;
type PortfolioLockedAssets = pallet_portfolio::PortfolioLockedAssets<TestStorage>;
type Settlement = pallet_settlement::Pallet<TestStorage>;

type Details = pallet_corporate_actions::Details<TestStorage>;
type CAIdSequence = pallet_corporate_actions::CAIdSequence<TestStorage>;
type CorporateActions = pallet_corporate_actions::CorporateActions<TestStorage>;

const DIDR: Sr25519Keyring = Sr25519Keyring::Eve;

const P0: Permill = Permill::zero();
const P25: Permill = Permill::from_percent(25);
const P50: Permill = Permill::from_percent(50);
const P75: Permill = Permill::from_percent(75);

#[track_caller]
fn test(logic: impl FnOnce(AssetId, [User; 3])) {
    ExtBuilder::default()
        .did_registrars(vec![DIDR.to_account_id()])
        .build()
        .execute_with(|| {
            System::set_block_number(1);

            // Create some users.
            let alice = User::new(Sr25519Keyring::Alice);
            let bob = User::new(Sr25519Keyring::Bob);
            let charlie = User::new(Sr25519Keyring::Charlie);

            // Create the asset.
            let asset_id = create_and_issue_sample_asset(&alice);

            // Execute the test.
            logic(asset_id, [alice, charlie, bob])
        });
}

#[track_caller]
fn currency_test(logic: impl FnOnce(AssetId, AssetId, [User; 3])) {
    test(|asset_id, users @ [owner, ..]| {
        set_schedule_complexity();

        // Create `currency` & add scope claims for it to `users`.
        let currency = create_and_issue_sample_asset(&owner);

        logic(asset_id, currency, users);
    });
}

fn transfer_amount(asset_id: &AssetId, from: User, to: User, amount: u128) {
    assert_ok!(crate::asset_test::transfer(*asset_id, from, to, amount));
}

const AMOUNT: u128 = 500;

fn transfer(asset_id: &AssetId, from: User, to: User) {
    transfer_amount(asset_id, from, to, AMOUNT);
}

fn add_caa_auth(asset_id: AssetId, from: User, to: User) -> u64 {
    let sig: Signatory<_> = to.did.into();
    let data = AuthorizationData::BecomeAgent(asset_id, AgentGroup::Full);
    assert_ok!(Identity::add_authorization(
        from.origin(),
        sig.clone(),
        data,
        None
    ));
    Authorizations::iter_prefix_values(sig)
        .next()
        .unwrap()
        .auth_id
}

fn transfer_caa(asset_id: AssetId, from: User, to: User) -> DispatchResult {
    let auth_id = add_caa_auth(asset_id, from, to);
    ExternalAgents::accept_become_agent(to.origin(), auth_id)?;
    ExternalAgents::abdicate(from.origin(), asset_id)?;
    Ok(())
}

type CAResult = Result<CorporateAction, DispatchError>;

fn get_ca(id: CAId) -> Option<CorporateAction> {
    CorporateActions::get(id.asset_id, id.local_id)
}

fn init_ca(
    owner: User,
    asset_id: AssetId,
    kind: CAKind,
    date: Option<RecordDateSpec>,
    details: String,
    targets: Option<TargetIdentities>,
    default_wht: Option<Tax>,
    wht: Option<Vec<(IdentityId, Tax)>>,
) -> CAResult {
    let id = next_ca_id(asset_id);
    let sig = owner.origin();
    let details = CADetails(details.as_bytes().to_vec());
    let now = Checkpoint::now_unix();
    CA::initiate_corporate_action(
        sig,
        asset_id,
        kind,
        now,
        date,
        details,
        targets,
        default_wht,
        wht,
    )?;
    Ok(get_ca(id).unwrap())
}

fn basic_ca(
    owner: User,
    asset_id: AssetId,
    targets: Option<TargetIdentities>,
    default_wht: Option<Tax>,
    wht: Option<Vec<(IdentityId, Tax)>>,
) -> CAResult {
    init_ca(
        owner,
        asset_id,
        CAKind::Other,
        None,
        <_>::default(),
        targets,
        default_wht,
        wht,
    )
}

fn dated_ca(owner: User, asset_id: AssetId, kind: CAKind, rd: Option<RecordDateSpec>) -> CAResult {
    init_ca(owner, asset_id, kind, rd, <_>::default(), None, None, None)
}

fn moment_ca(owner: User, asset_id: AssetId, kind: CAKind, rd: Option<Moment>) -> CAResult {
    dated_ca(owner, asset_id, kind, rd.map(RecordDateSpec::Scheduled))
}

fn set_schedule_complexity() {
    set_timestamp(1);
    assert_ok!(Checkpoint::set_schedules_max_complexity(root(), 1000));
}

fn next_ca_id(asset_id: AssetId) -> CAId {
    let local_id = CAIdSequence::get(asset_id);
    CAId { asset_id, local_id }
}

const T_RANGE: BallotTimeRange = BallotTimeRange {
    start: 3000,
    end: 4000,
};

#[derive(Clone, Eq, PartialEq, Default, Debug)]
struct BallotData {
    meta: Option<BallotMeta>,
    range: Option<BallotTimeRange>,
    choices: Vec<u16>,
    rcv: bool,
    results: Vec<Balance>,
    votes: Vec<(IdentityId, Vec<BallotVote>)>,
}

fn ballot_data(id: CAId) -> BallotData {
    BallotData {
        meta: Metas::<TestStorage>::get(id),
        range: TimeRanges::<TestStorage>::get(id),
        choices: MotionNumChoices::<TestStorage>::get(id),
        rcv: RCV::<TestStorage>::get(id),
        results: Results::<TestStorage>::get(id),
        votes: Votes::<TestStorage>::iter_prefix(id).collect(),
    }
}

fn assert_ballot(id: CAId, data: &BallotData) {
    assert_eq!(&ballot_data(id), data);
}

#[test]
fn only_caa_authorized() {
    test(|asset_id, [owner, caa, other]| {
        set_schedule_complexity();

        // Transfer some to Charlie & Bob.
        transfer(&asset_id, owner, caa);
        transfer(&asset_id, owner, other);

        let currency = create_and_issue_sample_asset(&owner);
        transfer(&currency, owner, caa);

        macro_rules! checks {
            ($user:expr, $assert:ident $(, $tail:expr)?) => {
                // Check for `set_default_targets`, ...
                let owner_set_targets = |treatment| {
                    let ids = TargetIdentities { treatment, identities: vec![] };
                    CA::set_default_targets($user.origin(), asset_id, ids)
                };
                $assert!(owner_set_targets(Include) $(, $tail)?);
                $assert!(owner_set_targets(Exclude) $(, $tail)?);
                // ...`set_default_withholding_tax`,
                $assert!(CA::set_default_withholding_tax(
                    $user.origin(),
                    asset_id,
                    Permill::zero(),
                ) $(, $tail)?);
                // ...`set_did_withholding_tax`,
                $assert!(CA::set_did_withholding_tax(
                    $user.origin(),
                    asset_id,
                    other.did,
                    None,
                ) $(, $tail)?);
                // ..., `initiate_corporate_action`,
                let record_date = Some(RecordDateSpec::Scheduled(2000));
                let mk_ca = |kind| dated_ca($user, asset_id, kind, record_date);
                let id = next_ca_id(asset_id);
                $assert!(mk_ca(CAKind::IssuerNotice) $(, $tail)?);
                // ..., `link_ca_doc`,
                $assert!(CA::link_ca_doc($user.origin(), id, vec![]) $(, $tail)?);
                // ..., `change_record_date`,
                $assert!(CA::change_record_date($user.origin(), id, record_date) $(, $tail)?);
                // ..., `attach_ballot`,
                let meta = BallotMeta::default();
                $assert!(Ballot::attach_ballot($user.origin(), id, T_RANGE, meta.clone(), false) $(, $tail)?);
                // ..., `change_end`,
                $assert!(Ballot::change_end($user.origin(), id, 5000) $(, $tail)?);
                // ..., `change_meta`,
                $assert!(Ballot::change_meta($user.origin(), id, meta) $(, $tail)?);
                // ..., `change_rcv`,
                $assert!(Ballot::change_rcv($user.origin(), id, true) $(, $tail)?);
                // ..., `remove_ballot`,
                $assert!(Ballot::remove_ballot($user.origin(), id) $(, $tail)?);
                // ..., `remove_ca`,
                $assert!(CA::remove_ca($user.origin(), id) $(, $tail)?);
                // ..., `distribute`,
                let id = next_ca_id(asset_id);
                $assert!(mk_ca(CAKind::UnpredictableBenefit) $(, $tail)?);
                $assert!(Dist::distribute($user.origin(), id, None, currency, 1, 1, 3000, None) $(, $tail)?);
                // ..., and `remove_distribution`.
                $assert!(Dist::remove_distribution($user.origin(), id) $(, $tail)?);
            };
        }
        // Ensures passing for owner, but not to-be-CAA (Bob) and other.
        let owner_can_do_it = || {
            checks!(owner, assert_ok);
            checks!(caa, assert_noop, EAError::UnauthorizedAgent);
            checks!(other, assert_noop, EAError::UnauthorizedAgent);
        };
        // Ensures passing for Bob (the CAA), not owner, and not other.
        let caa_can_do_it = || {
            checks!(caa, assert_ok);
            checks!(owner, assert_noop, EAError::UnauthorizedAgent);
            checks!(other, assert_noop, EAError::UnauthorizedAgent);
        };
        let transfer_caa = |from, to| {
            assert_ok!(transfer_caa(asset_id, from, to));
        };

        // We start with owner being CAA.
        owner_can_do_it();
        // Transfer CAA to Bob.
        transfer_caa(owner, caa);
        caa_can_do_it();
        // Demonstrate that CAA can be transferred back.
        transfer_caa(caa, owner);
        owner_can_do_it();
        // Transfer to Bob again.
        transfer_caa(owner, caa);
        caa_can_do_it();
    });
}

#[test]
fn only_owner_caa_invite() {
    test(|asset_id, [_, caa, other]| {
        let auth_id = add_caa_auth(asset_id, other, caa);
        assert_eq!(
            ExternalAgents::accept_become_agent(caa.origin(), auth_id),
            Err(EAError::UnauthorizedAgent.into())
        );
    });
}

#[test]
fn not_holder_works() {
    test(|asset_id, [owner, _, other]| {
        assert_ok!(CA::set_did_withholding_tax(
            owner.origin(),
            asset_id,
            other.did,
            None
        ));

        assert_ok!(CA::set_default_targets(
            owner.origin(),
            asset_id,
            TargetIdentities {
                treatment: Exclude,
                identities: vec![other.did],
            }
        ));
    });
}

#[test]
fn set_default_targets_limited() {
    test(|asset_id, [owner, ..]| {
        let mut ids = TargetIdentities {
            treatment: Exclude,
            identities: (0..=MaxTargetIds::get() as u128)
                .map(IdentityId::from)
                .collect(),
        };

        let set = |ids| CA::set_default_targets(owner.origin(), asset_id, ids);
        let ca = |ids| basic_ca(owner, asset_id, Some(ids), None, None);
        assert_noop!(set(ids.clone()), Error::TooManyTargetIds);
        assert_noop!(ca(ids.clone()), Error::TooManyTargetIds);
        ids.identities.pop();
        assert_ok!(set(ids.clone()));
        assert_ok!(ca(ids));
    });
}

#[test]
fn set_default_targets_works() {
    test(|asset_id, [owner, foo, bar]| {
        transfer(&asset_id, owner, foo);
        transfer(&asset_id, owner, bar);

        let set = |treatment, identities, expect_ids| {
            let ids = TargetIdentities {
                treatment,
                identities,
            };
            assert_ok!(CA::set_default_targets(owner.origin(), asset_id, ids));
            let ids = TargetIdentities {
                treatment,
                identities: expect_ids,
            };
            assert_eq!(DefaultTargetIdentities::<TestStorage>::get(asset_id), ids);
        };
        let expect = vec![foo.did, bar.did];
        set(Exclude, expect.clone(), expect.clone());
        set(Exclude, vec![bar.did, foo.did], expect.clone());
        set(Include, vec![foo.did, bar.did, foo.did], expect);
    });
}

#[test]
fn set_default_withholding_tax_works() {
    test(|asset_id, [owner, ..]| {
        assert_eq!(DefaultWithholdingTax::<TestStorage>::get(asset_id), P0);
        assert_ok!(CA::set_default_withholding_tax(
            owner.origin(),
            asset_id,
            P50
        ));
        assert_eq!(DefaultWithholdingTax::<TestStorage>::get(asset_id), P50);
    });
}

#[test]
fn set_did_withholding_tax_limited() {
    test(|asset_id, [owner, ..]| {
        let tax = Tax::one();
        let max = MaxDidWhts::get() as u128;
        let ids = (0..max).map(IdentityId::from);
        let next = IdentityId::from(max);
        let last = IdentityId::from(max - 1);

        // Test in CA creation.
        let mut whts = ids.clone().map(|did| (did, tax)).collect::<Vec<_>>();
        let ca = |whts| basic_ca(owner, asset_id, None, None, Some(whts));
        assert_ok!(ca(whts.clone()));
        whts.push((next, tax)); // Intentionally using `next` to test pre-dedup failure.
        assert_noop!(ca(whts), Error::TooManyDidTaxes);

        // Test in asset level defaults.
        let set = |did, tax| CA::set_did_withholding_tax(owner.origin(), asset_id, did, tax);
        for did in ids {
            assert_ok!(set(did, Some(tax)));
        }
        assert_noop!(set(next, Some(tax)), Error::TooManyDidTaxes);
        assert_ok!(set(last, Some(Tax::zero())));
        assert_ok!(set(last, None));
        assert_ok!(set(next, Some(tax)));
    });
}

#[test]
fn set_did_withholding_tax_works() {
    test(|asset_id, [owner, foo, bar]| {
        transfer(&asset_id, owner, foo);
        transfer(&asset_id, owner, bar);

        // We will insert bar first, but still expect foo first in results, as DIDs are sorted.
        assert!(foo.did < bar.did);

        let check = |user: User, tax, expect| {
            assert_ok!(CA::set_did_withholding_tax(
                owner.origin(),
                asset_id,
                user.did,
                tax
            ));
            assert_eq!(DidWithholdingTax::<TestStorage>::get(asset_id), expect);
        };
        check(bar, Some(P25), vec![(bar.did, P25)]);
        check(foo, Some(P75), vec![(foo.did, P75), (bar.did, P25)]);
        check(bar, Some(P50), vec![(foo.did, P75), (bar.did, P50)]);
        check(bar, None, vec![(foo.did, P75)]);
    });
}

#[test]
fn set_max_details_length_only_root() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice).origin();
        assert_noop!(
            CA::set_max_details_length(alice, 5),
            DispatchError::BadOrigin,
        );
        assert_ok!(CA::set_max_details_length(root(), 10));
        assert_eq!(MaxDetailsLength::<TestStorage>::get(), 10);
    });
}

#[test]
fn initiate_corporate_action_details() {
    test(|asset_id, [owner, ..]| {
        assert_ok!(CA::set_max_details_length(root(), 2));
        let init_ca = |details: &str| -> DispatchResult {
            let id = next_ca_id(asset_id);
            init_ca(
                owner,
                asset_id,
                CAKind::Other,
                None,
                details.to_owned(),
                None,
                None,
                None,
            )?;
            assert_eq!(details.as_bytes(), Details::get(id).as_slice());
            Ok(())
        };
        assert_ok!(init_ca("f"));
        assert_ok!(init_ca("fo"));
        assert_noop!(init_ca("foo"), Error::DetailsTooLong);
        assert_noop!(init_ca("❤️"), Error::DetailsTooLong);
    });
}

#[test]
fn initiate_corporate_action_local_id_overflow() {
    test(|asset_id, [owner, ..]| {
        CAIdSequence::insert(asset_id, LocalCAId(u32::MAX - 2));
        let init_ca = || dated_ca(owner, asset_id, CAKind::Other, None);
        assert_ok!(init_ca()); // -2; OK
        assert_ok!(init_ca()); // -1; OK
        assert_noop!(init_ca(), BaseError::CounterOverflow); // 0; Next overflows, so error already.
    });
}

#[test]
fn initiate_corporate_action_record_date() {
    test(|asset_id, [owner, foo, _]| {
        assert_ok!(Checkpoint::set_schedules_max_complexity(root(), 1));

        set_timestamp(0);

        let mut cp_id = CheckpointId(0);
        let mut schedule_id = ScheduleId(0);

        let mut check = |date| {
            let ca = moment_ca(owner, asset_id, CAKind::Other, date).unwrap();
            assert_eq!(date, ca.record_date.map(|x| x.date));
            if let (Some(date), Some(rd)) = (date, ca.record_date) {
                cp_id.0 += 1;
                schedule_id.0 += 1;

                assert_eq!(date, rd.date);
                match rd.checkpoint {
                    CACheckpoint::Scheduled(id, 0) => assert_eq!(schedule_id, id),
                    _ => panic!(),
                }

                set_timestamp(date);
                transfer(&asset_id, owner, foo);

                assert_eq!(
                    SchedulePoints::<TestStorage>::get(asset_id, schedule_id),
                    vec![cp_id]
                );
                assert_eq!(date, Timestamps::<TestStorage>::get(asset_id, cp_id));
            }
        };

        check(None);
        check(Some(50_000));
        check(Some(100_000));

        assert_eq!(
            CheckpointIdSequence::<TestStorage>::get(asset_id),
            CheckpointId(2)
        );
    });
}

const ALL_CA_KINDS: &[CAKind] = &[
    CAKind::PredictableBenefit,
    CAKind::UnpredictableBenefit,
    CAKind::IssuerNotice,
    CAKind::Reorganization,
    CAKind::Other,
];

#[test]
fn initiate_corporate_action_kind() {
    test(|asset_id, [owner, ..]| {
        for kind in ALL_CA_KINDS {
            assert_eq!(*kind, dated_ca(owner, asset_id, *kind, None).unwrap().kind);
        }
    });
}

#[test]
fn initiate_corporate_action_decl_date() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let ca = |decl, record| -> DispatchResult {
            let id = next_ca_id(asset_id);
            CA::initiate_corporate_action(
                owner.origin(),
                asset_id,
                CAKind::Other,
                decl,
                record,
                "".into(),
                None,
                None,
                None,
            )?;
            assert_eq!(get_ca(id).unwrap().decl_date, decl);
            Ok(())
        };

        // Now + no record date works.
        let now = Checkpoint::now_unix();
        assert_ok!(ca(now, None));

        // Now + 1 in the future => error.
        assert_noop!(ca(now + 1, None), Error::DeclDateInFuture);

        // decl date == now == record date
        assert_ok!(ca(now, Some(RecordDateSpec::Scheduled(now))));

        // decl date == now + 1 > record date => error
        assert_noop!(
            ca(now + 1, Some(RecordDateSpec::Scheduled(now))),
            Error::DeclDateInFuture
        );
    });
}

#[test]
fn initiate_corporate_action_default_tax() {
    test(|asset_id, [owner, ..]| {
        let ca = |dwt| {
            basic_ca(owner, asset_id, None, dwt, None)
                .unwrap()
                .default_withholding_tax
        };
        assert_ok!(CA::set_default_withholding_tax(
            owner.origin(),
            asset_id,
            P25
        ));
        assert_eq!(ca(None), P25);
        assert_eq!(ca(Some(P50)), P50);
    });
}

#[test]
fn initiate_corporate_action_did_tax() {
    test(|asset_id, [owner, foo, bar]| {
        let ca = |wt| {
            basic_ca(owner, asset_id, None, None, wt)
                .unwrap()
                .withholding_tax
        };

        let wts = vec![(foo.did, P25), (bar.did, P75)];
        for (did, wt) in wts.iter().copied() {
            assert_ok!(CA::set_did_withholding_tax(
                owner.origin(),
                asset_id,
                did,
                Some(wt)
            ));
        }
        assert_eq!(ca(None), wts);

        // Also ensure `foo` is sorted before `bar` despite providing `bar` first.
        assert!(foo.did < bar.did);
        assert_eq!(
            ca(Some(vec![(bar.did, P50), (foo.did, P0)])),
            vec![(foo.did, P0), (bar.did, P50)]
        );
    });
}

#[test]
#[should_panic]
fn initiate_corporate_action_did_tax_dupe() {
    test(|asset_id, [owner, foo, bar]| {
        let wt = Some(vec![(bar.did, P75), (foo.did, P0), (bar.did, P50)]);
        basic_ca(owner, asset_id, None, None, wt).unwrap();
    });
}

#[test]
fn initiate_corporate_action_targets() {
    test(|asset_id, [owner, foo, bar]| {
        let ca = |targets| {
            basic_ca(owner, asset_id, targets, None, None)
                .unwrap()
                .targets
        };
        let ids = |treatment, identities| TargetIdentities {
            treatment,
            identities,
        };

        let t1 = ids(Include, vec![foo.did]);
        assert_ok!(CA::set_default_targets(
            owner.origin(),
            asset_id,
            t1.clone()
        ));
        assert_eq!(ca(None), t1);

        assert_eq!(
            ca(Some(ids(Exclude, vec![bar.did, foo.did, bar.did]))),
            ids(Exclude, vec![foo.did, bar.did]),
        );
    });
}

fn add_doc(owner: User, asset_id: AssetId) {
    let doc = Document {
        name: b"foo".into(),
        uri: b"https://example.com".into(),
        content_hash: [1u8; 16][..].try_into().unwrap(),
        doc_type: None,
        filing_date: None,
    };
    assert_ok!(Asset::add_documents(owner.origin(), vec![doc], asset_id));
}

#[test]
fn link_ca_docs_works() {
    test(|asset_id, [owner, ..]| {
        let local_id = LocalCAId(0);
        let id = CAId { asset_id, local_id };

        let link = |docs| CA::link_ca_doc(owner.origin(), id, docs);
        let link_ok = |docs: Vec<_>| {
            assert_ok!(link(docs.clone()));
            assert_eq!(CADocLink::<TestStorage>::get(id), docs);
        };

        // Link to a CA that doesn't exist, and ensure failure.
        assert_noop!(link(vec![]), Error::NoSuchCA);

        // Make it exist, and check that linking to no docs works.
        basic_ca(owner, asset_id, None, None, None).unwrap();
        link_ok(vec![]);

        // Now link it to docs that don't exist, and ensure failure.
        let id0 = DocumentId(0);
        assert_noop!(link(vec![id0]), AssetError::NoSuchDoc);

        // Add the document.
        add_doc(owner, asset_id);

        // The document exists, but we add a second one that does not, so still expecting failure.
        assert_noop!(link(vec![id0, DocumentId(1)]), AssetError::NoSuchDoc);

        // Finally, we only link the document, and it all works out.
        link_ok(vec![id0]);
    });
}

#[test]
fn remove_ca_works() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let ca = |kind, rd| moment_ca(owner, asset_id, kind, rd).unwrap();
        let remove = |id| CA::remove_ca(owner.origin(), id);

        let assert_no_ca = |id: CAId| {
            assert_eq!(None, get_ca(id));
            assert_eq!(CADocLink::<TestStorage>::get(id), vec![]);
        };

        // Remove a CA that doesn't exist, and ensure failure.
        let id = next_ca_id(asset_id);
        assert_noop!(remove(id), Error::NoSuchCA);

        // Create a CA, remove it, and ensure its no longer there.
        ca(CAKind::Other, None);
        add_doc(owner, asset_id);
        let docs = vec![DocumentId(0)];
        assert_ok!(CA::link_ca_doc(owner.origin(), id, docs.clone()));
        assert_eq!(docs, CADocLink::<TestStorage>::get(id));
        assert_ok!(remove(id));
        assert_no_ca(id);

        // Create a ballot CA, which hasn't started.
        let time = BallotTimeRange {
            start: 3000,
            end: 4000,
        };
        let motion = Motion {
            title: "".into(),
            info_link: "".into(),
            choices: vec!["".into()],
        };
        let meta = BallotMeta {
            title: vec![].into(),
            motions: vec![motion],
        };
        let mk_ballot = || {
            set_timestamp(0);
            let id = next_ca_id(asset_id);
            ca(CAKind::IssuerNotice, Some(1000));
            assert_ballot(id, &<_>::default());
            assert_ok!(Ballot::attach_ballot(
                owner.origin(),
                id,
                time,
                meta.clone(),
                true,
            ));
            id
        };
        let id = mk_ballot();
        // Ensure the details are right.
        assert_ballot(
            id,
            &BallotData {
                meta: Some(meta.clone()),
                range: Some(time),
                choices: vec![1u16],
                rcv: true,
                ..<_>::default()
            },
        );
        // Sucessfully remove it. Edge condition `now == start - 1`.
        set_timestamp(3000 - 1);
        assert_ok!(remove(id));
        // And ensure all details were removed.
        assert_no_ca(id);
        assert_ballot(id, &<_>::default());

        // Create another ballot, move now => start date; try to remove, but fail.
        let id = mk_ballot();
        set_timestamp(3000); // now == start
        assert_noop!(remove(id), BallotError::VotingAlreadyStarted);
        set_timestamp(3001); // now == start + 1
        assert_noop!(remove(id), BallotError::VotingAlreadyStarted);

        // Create a distribution CA, which hasn't started.
        let currency = create_and_issue_sample_asset(&owner);
        let mk_dist = || {
            set_timestamp(0);
            let id = next_ca_id(asset_id);
            ca(CAKind::UnpredictableBenefit, Some(1000));
            assert_ok!(Dist::distribute(
                owner.origin(),
                id,
                None,
                currency,
                2,
                2,
                3000,
                None,
            ));
            id
        };
        let id = mk_dist();
        // Ensure the details are right.
        assert_eq!(
            Distributions::<TestStorage>::get(id),
            Some(Distribution {
                from: PortfolioId::default_portfolio(owner.did),
                currency,
                per_share: 2,
                amount: 2,
                remaining: 2,
                reclaimed: false,
                payment_at: 3000,
                expires_at: None,
            }),
        );
        // Sucessfully remove it. Edge condition `now == start - 1`.
        set_timestamp(3000 - 1);
        assert_ok!(remove(id));
        // And ensure all details were removed.
        assert_no_ca(id);
        assert_eq!(Distributions::<TestStorage>::get(id), None);
    });
}

#[test]
fn change_record_date_works() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let ca = |kind, rd| moment_ca(owner, asset_id, kind, rd).unwrap();
        let change = |id, date| CA::change_record_date(owner.origin(), id, date);
        let change_ok = |id, date, expect| {
            assert_ok!(change(id, date));
            assert_eq!(expect, get_ca(id).unwrap().record_date);
        };
        let assert_refs =
            |sh_id, count| assert_eq!(ScheduleRefCount::<TestStorage>::get(asset_id, sh_id), count);
        let assert_fresh =
            |sh_id| assert_eq!(ScheduleIdSequence::<TestStorage>::get(asset_id), sh_id);

        // Change for a CA that doesn't exist, and ensure failure.
        let id = next_ca_id(asset_id);
        assert_noop!(change(id, None), Error::NoSuchCA);

        let spec_ts = |ts| Some(RecordDateSpec::Scheduled(ts));
        let spec_cp = |id| Some(RecordDateSpec::Existing(CheckpointId(id)));
        let spec_sh = |id| Some(RecordDateSpec::ExistingSchedule(id));
        let rd_cp = |date, id| {
            let checkpoint = CACheckpoint::Existing(CheckpointId(id));
            Some(RecordDate { date, checkpoint })
        };
        let rd_ts = |date, id| {
            let checkpoint = CACheckpoint::Scheduled(id, 0);
            Some(RecordDate { date, checkpoint })
        };

        // Trigger `NoSuchCheckpointId`.
        ca(CAKind::Other, None);
        assert_noop!(change(id, spec_cp(42)), Error::NoSuchCheckpointId);

        // Successfully use a checkpoint which exists.
        assert_ok!(Checkpoint::create_checkpoint(owner.origin(), asset_id));
        change_ok(id, spec_cp(1), rd_cp(1, 1));

        // Trigger `NoSuchSchedule`.
        assert_noop!(change(id, spec_sh(ScheduleId(42))), CPError::NoSuchSchedule);

        // Successfully use a schedule which exists (the same one as before).
        let mk_schedule = |at, id| (id, ScheduleCheckpoints::new(at));
        let mut all_schedules = vec![];
        let mut change_ok_scheduled = || {
            let sh_id = next_schedule_id(asset_id);
            change_ok(id, spec_ts(1000), rd_ts(1000, sh_id));
            assert_fresh(sh_id);
            assert_refs(sh_id, 1);
            all_schedules.push(mk_schedule(1000, sh_id));
            check_schedules(asset_id, &all_schedules);
            change_ok(id, spec_sh(sh_id), rd_ts(1000, sh_id));
            sh_id
        };
        let sh_id1 = change_ok_scheduled();
        assert_eq!(ScheduleRefCount::<TestStorage>::get(asset_id, sh_id1), 1);

        // Then use a distinct existing ID.
        let sh_id2 = change_ok_scheduled();
        assert_refs(sh_id1, 0);
        assert_refs(sh_id2, 1);

        // Use a removable schedule. Should increment strong ref count.
        let sh_id3 = next_schedule_id(asset_id);
        assert_ok!(Checkpoint::create_schedule(
            owner.origin(),
            asset_id,
            2000.into()
        ));
        assert_fresh(sh_id3);
        assert_refs(sh_id3, 0);
        check_schedules(
            asset_id,
            &[
                mk_schedule(1000, sh_id1),
                mk_schedule(1000, sh_id2),
                mk_schedule(2000, sh_id3),
            ],
        );
        change_ok(id, spec_sh(sh_id3), rd_ts(2000, sh_id3));
        assert_refs(sh_id3, 1);

        // While at it, let's create a bunch of CAs and use the last schedule.
        for _ in 0..10 {
            let id = next_ca_id(asset_id);
            ca(CAKind::IssuerNotice, Some(1000));
            change_ok(id, spec_sh(sh_id3), rd_ts(2000, sh_id3));
        }
        assert_refs(sh_id3, 11);

        // No need to test `RecordDateSpec::Scheduled` branch beyond what we have here.
        // To do so would replicate tests in the checkpoint module.

        // Test ballot branch.
        let id = next_ca_id(asset_id);
        ca(CAKind::IssuerNotice, Some(1000));
        let time = BallotTimeRange {
            start: 5000,
            end: 7000,
        };
        let meta = BallotMeta::default();
        assert_ok!(Ballot::attach_ballot(owner.origin(), id, time, meta, true));
        let test_branch = |id, error: DispatchError| {
            let change_ok = |spec, expect| {
                change_ok(id, spec_ts(spec), rd_ts(expect, next_schedule_id(asset_id)))
            };
            set_timestamp(3000);
            change_ok(4999, 4999);
            set_timestamp(4999);
            change_ok(4999, 4999);
            change_ok(5000, 5000);
            set_timestamp(5001);
            assert_noop!(change(id, spec_ts(5001)), Error::RecordDateAfterStart); // 5001 < 5000
            assert_noop!(change(id, spec_ts(6000)), Error::RecordDateAfterStart); // 6000 < 5000
            set_timestamp(6000);
            assert_noop!(change(id, spec_cp(1)), error); // 6000 < 4000
            set_timestamp(6001);
            assert_noop!(change(id, spec_cp(1)), error); // 6001 < 4000
        };
        test_branch(id, BallotError::VotingAlreadyStarted.into());

        // Test distribution branch.
        set_timestamp(0);
        let id = next_ca_id(asset_id);
        ca(CAKind::PredictableBenefit, Some(1000));
        assert_ok!(Dist::distribute(
            owner.origin(),
            id,
            None,
            create_and_issue_sample_asset(&owner),
            1,
            2,
            5000,
            None,
        ));
        test_branch(id, DistError::DistributionStarted.into());
    });
}

#[test]
fn existing_schedule_ref_count() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let sh_id = next_schedule_id(asset_id);
        let spec = Some(RecordDateSpec::ExistingSchedule(sh_id));
        let assert_refs =
            |count| assert_eq!(ScheduleRefCount::<TestStorage>::get(asset_id, sh_id), count);
        let remove_ca = |id| CA::remove_ca(owner.origin(), id);
        let remove_sh = || Checkpoint::remove_schedule(owner.origin(), asset_id, sh_id);

        // No schedule yet, but count is 0 by default.
        assert_refs(0);

        // Schedule made, count still 0 as no CAs attached.
        assert_ok!(Checkpoint::create_schedule(
            owner.origin(),
            asset_id,
            1000.into()
        ));
        assert_refs(0);

        // Attach some CAs, bumping the count by that many.
        let mut ids = (0..5)
            .map(|_| {
                let ca_id = next_ca_id(asset_id);
                assert_ok!(dated_ca(owner, asset_id, CAKind::IssuerNotice, spec));
                ca_id
            })
            .collect::<Vec<_>>();
        assert_refs(5);

        // Remove all of them, except for one, with the count going back to 1.
        let stashed_id = ids.pop().unwrap();
        for id in ids {
            assert_ok!(remove_ca(id));
        }
        assert_refs(1);

        // Trying to remove the checkpoint, but we're blocked from doing so.
        assert_noop!(remove_sh(), CPError::ScheduleNotRemovable);

        // Remove the last one.. Ref count -> 0.
        assert_ok!(remove_ca(stashed_id));

        // Bow we're able to remove the schedule.
        assert_ok!(remove_sh());
    });
}

fn attach(owner: User, id: CAId, rcv: bool) -> DispatchResult {
    Ballot::attach_ballot(owner.origin(), id, T_RANGE, mk_meta(), rcv)
}

#[test]
fn attach_ballot_no_such_ca() {
    test(|asset_id, [owner, ..]| {
        let id = next_ca_id(asset_id);
        assert_noop!(attach(owner, id, true), Error::NoSuchCA);
    });
}

#[test]
fn attach_ballot_only_notice() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();
        let attach = |id| attach(owner, id, true);
        for &kind in ALL_CA_KINDS {
            let id = next_ca_id(asset_id);
            assert_ok!(moment_ca(owner, asset_id, kind, Some(1000)));
            if let CAKind::IssuerNotice = kind {
                assert_ok!(attach(id));
            } else {
                assert_noop!(attach(id), BallotError::CANotNotice);
            }
        }
    });
}

fn notice_ca(owner: User, asset_id: AssetId, rd: Option<Moment>) -> Result<CAId, DispatchError> {
    let id = next_ca_id(asset_id);
    moment_ca(owner, asset_id, CAKind::IssuerNotice, rd)?;
    Ok(id)
}

#[test]
fn attach_ballot_range_invariant() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();

        let mut data = BallotData {
            rcv: true,
            meta: Some(<_>::default()),
            ..BallotData::default()
        };

        let mut attach = |id, time| -> DispatchResult {
            data.range = Some(time);
            let meta = data.meta.clone().unwrap();
            Ballot::attach_ballot(owner.origin(), id, time, meta, data.rcv)?;
            assert_ballot(id, &data);
            Ok(())
        };
        let range = |start| BallotTimeRange { start, end: 6000 };

        assert_noop!(attach(id, range(6001)), BallotError::StartAfterEnd);

        set_timestamp(6001);
        assert_noop!(attach(id, range(6000)), BallotError::NowAfterEnd);

        set_timestamp(4000);
        assert_ok!(attach(id, range(6000)));

        let id = notice_ca(owner, asset_id, Some(5000)).unwrap();
        assert_noop!(attach(id, range(4999)), Error::RecordDateAfterStart);
        assert_ok!(attach(id, range(5000)));

        let id = notice_ca(owner, asset_id, None).unwrap();
        assert_noop!(attach(id, range(6000)), Error::NoRecordDate);
    });
}

#[test]
fn attach_ballot_already_exists() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();

        let attach = |id| Ballot::attach_ballot(owner.origin(), id, T_RANGE, mk_meta(), true);

        assert_ok!(attach(id));
        assert_noop!(attach(id), BallotError::AlreadyExists);
        assert_ok!(Ballot::remove_ballot(owner.origin(), id));
        assert_ok!(attach(id));
    });
}

fn overflowing_meta() -> BallotMeta {
    BallotMeta {
        title: "".into(),
        motions: vec![Motion {
            title: "".into(),
            info_link: "".into(),
            choices: iter::repeat("".into())
                // `u16::MAX` doesn't overflow, but +1 does.
                .take(1 + u16::MAX as usize)
                .collect(),
        }],
    }
}

#[test]
fn attach_ballot_num_choices_overflow_u16() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        // N.B. we do not test the total-choices-overflows-usize case since
        // that actually requires allocating an `usize` + 1 number of choices,
        // which is not reasonable as a test.

        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
        assert_noop!(
            Ballot::attach_ballot(owner.origin(), id, T_RANGE, overflowing_meta(), false),
            BallotError::NumberOfChoicesOverflow,
        );
    });
}

fn mk_meta() -> BallotMeta {
    let motion_a = Motion {
        title: "foo".into(),
        info_link: "www.acme.com".into(),
        choices: vec!["foo".into(), "bar".into(), "baz".into()],
    };
    let motion_b = Motion {
        title: "bar".into(),
        info_link: "www.emca.com".into(),
        choices: vec!["foo".into()],
    };
    BallotMeta {
        title: vec![].into(),
        motions: vec![motion_a, motion_b],
    }
}

fn init_bd(range: BallotTimeRange, meta: BallotMeta) -> BallotData {
    BallotData {
        meta: Some(meta),
        range: Some(range),
        ..<_>::default()
    }
}

#[test]
fn attach_ballot_works() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let mut data = init_bd(T_RANGE, mk_meta());
        data.choices = vec![3, 1];

        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
        assert_ok!(attach(owner, id, false));
        assert_ballot(id, &data);
    });
}

#[test]
fn change_end_works() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        assert_noop!(
            Ballot::change_end(owner.origin(), next_ca_id(asset_id), 0),
            BallotError::NoSuchBallot,
        );

        let range = BallotTimeRange {
            start: 2000,
            end: 4000,
        };

        let mut data = init_bd(range, <_>::default());

        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
        assert_ok!(Ballot::attach_ballot(
            owner.origin(),
            id,
            range,
            <_>::default(),
            false
        ));
        assert_ballot(id, &data);

        let mut change = |end| -> DispatchResult {
            Ballot::change_end(owner.origin(), id, end)?;
            data.range = Some(BallotTimeRange { end, ..range });
            assert_ballot(id, &data);
            Ok(())
        };

        set_timestamp(1999);
        assert_ok!(change(5000)); // Not started yet, OK.
        assert_ok!(change(2000)); // start == end, OK.
        assert_noop!(change(1999), BallotError::StartAfterEnd); // end is before start; bad!
        set_timestamp(2000);
        assert_noop!(change(5000), BallotError::VotingAlreadyStarted);
    });
}

#[test]
fn change_rcv_works() {
    test(|asset_id, [owner, ..]| {
        for &rcv in &[true, false] {
            set_schedule_complexity();

            let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
            let change = |rcv| Ballot::change_rcv(owner.origin(), id, rcv);
            assert_noop!(change(rcv), BallotError::NoSuchBallot);
            assert_ballot(id, &<_>::default());

            let range = BallotTimeRange {
                start: 3000,
                end: 5000,
            };
            let mut data = init_bd(range, <_>::default());
            data.rcv = rcv;

            assert_ok!(Ballot::attach_ballot(
                owner.origin(),
                id,
                range,
                <_>::default(),
                data.rcv
            ));
            assert_ballot(id, &data);

            set_timestamp(2999);
            data.rcv ^= true;
            assert_ok!(change(data.rcv));
            assert_ballot(id, &data);

            set_timestamp(3000);
            assert_noop!(change(!data.rcv), BallotError::VotingAlreadyStarted);
            assert_ballot(id, &data);
        }
    });
}

#[test]
fn change_meta_works() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
        let change = |meta| Ballot::change_meta(owner.origin(), id, meta);

        // Changing an undefined ballot => error.
        assert_noop!(change(<_>::default()), BallotError::NoSuchBallot);

        // Create a ballot.
        let range = BallotTimeRange {
            start: 4000,
            end: 6000,
        };
        let mut data = init_bd(range, <_>::default());

        assert_ok!(Ballot::attach_ballot(
            owner.origin(),
            id,
            range,
            <_>::default(),
            data.rcv,
        ));
        assert_ballot(id, &data);

        // Changing meta works as expected.
        set_timestamp(3999);
        assert_ok!(change(mk_meta()));
        data.meta = Some(mk_meta());
        data.choices = vec![3, 1];
        assert_ballot(id, &data);

        // Test various "too long" aspects.
        assert_too_long!(change(BallotMeta {
            title: max_len_bytes(1),
            ..<_>::default()
        }));
        assert_too_long!(change(BallotMeta {
            motions: vec![Motion {
                title: max_len_bytes(1),
                ..<_>::default()
            }],
            ..<_>::default()
        }));
        assert_too_long!(change(BallotMeta {
            motions: vec![Motion {
                info_link: max_len_bytes(1),
                ..<_>::default()
            }],
            ..<_>::default()
        }));
        assert_too_long!(change(BallotMeta {
            motions: vec![Motion {
                choices: vec![max_len_bytes(1)],
                ..<_>::default()
            }],
            ..<_>::default()
        }));

        // Too many choices => error.
        assert_noop!(
            change(overflowing_meta()),
            BallotError::NumberOfChoicesOverflow,
        );

        // Set now := start; so voting has already started => error.
        set_timestamp(4000);
        assert_noop!(change(mk_meta()), BallotError::VotingAlreadyStarted);
        assert_ballot(id, &data);
    });
}

#[test]
fn remove_ballot_works() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
        let remove = || Ballot::remove_ballot(owner.origin(), id);

        assert_noop!(remove(), BallotError::NoSuchBallot);

        let range = BallotTimeRange {
            start: 5000,
            end: 6000,
        };
        let data = init_bd(range, <_>::default());

        assert_ok!(Ballot::attach_ballot(
            owner.origin(),
            id,
            range,
            <_>::default(),
            data.rcv,
        ));
        assert_ballot(id, &data);

        set_timestamp(5000);
        assert_noop!(remove(), BallotError::VotingAlreadyStarted);
        assert_ballot(id, &data);

        set_timestamp(4999);
        assert_ok!(remove());
        assert_ballot(id, &<_>::default());

        assert_noop!(remove(), BallotError::NoSuchBallot);
    });
}

#[test]
fn vote_no_such_ballot() {
    test(|asset_id, [.., voter]| {
        assert_noop!(
            Ballot::vote(voter.origin(), next_ca_id(asset_id), vec![]),
            BallotError::NoSuchBallot,
        );
    });
}

#[test]
fn vote_wrong_dates() {
    test(|asset_id, [owner, _, voter]| {
        set_schedule_complexity();

        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
        let range = BallotTimeRange {
            start: 6000,
            end: 9000,
        };
        assert_ok!(Ballot::attach_ballot(
            owner.origin(),
            id,
            range,
            <_>::default(),
            false,
        ));

        let vote = || Ballot::vote(voter.origin(), id, vec![]);

        set_timestamp(range.start - 1);
        assert_noop!(vote(), BallotError::VotingNotStarted);
        set_timestamp(range.end + 1);
        assert_noop!(vote(), BallotError::VotingAlreadyEnded);
        set_timestamp(range.start);
        assert_ok!(vote());
        set_timestamp(range.end);
        assert_ok!(vote());
    });
}

fn test_not_targeted(
    ca: impl Fn() -> CAId,
    foo: User,
    bar: User,
    action: impl Fn(CAId) -> DispatchResult,
) {
    let change_targets = |id: CAId, treatment, identities| {
        let targets = TargetIdentities {
            treatment,
            identities,
        };
        CorporateActions::mutate(id.asset_id, id.local_id, |ca| {
            ca.as_mut().unwrap().targets = targets
        })
    };

    let id = ca();
    change_targets(id, TargetTreatment::Exclude, vec![foo.did]);
    assert_noop!(action(id), Error::NotTargetedByCA);

    let id = ca();
    change_targets(id, TargetTreatment::Include, vec![bar.did]);
    assert_noop!(action(id), Error::NotTargetedByCA);

    let id = ca();
    change_targets(id, TargetTreatment::Include, vec![foo.did]);
    assert_ok!(action(id));

    let id = ca();
    change_targets(id, TargetTreatment::Exclude, vec![bar.did]);
    assert_ok!(action(id));
}

#[test]
fn vote_not_targeted() {
    test(|asset_id, [owner, other, voter]| {
        set_schedule_complexity();
        let ca = || {
            set_timestamp(1);
            let id = notice_ca(owner, asset_id, Some(1)).unwrap();
            assert_ok!(attach(owner, id, false));
            set_timestamp(T_RANGE.start);
            id
        };
        let vote = |id| {
            Ballot::vote(voter.origin(), id, votes(&[0, 0, 0, 0]))
                .map(|_| ())
                .map_err(|e| e.error)
        };
        test_not_targeted(ca, voter, other, vote);
    });
}

#[test]
fn vote_wrong_count() {
    test(|asset_id, [owner, _, voter]| {
        set_schedule_complexity();

        let id = notice_ca(owner, asset_id, Some(1)).unwrap();
        assert_ok!(attach(owner, id, false));
        set_timestamp(T_RANGE.start);

        let vote = |count| {
            let votes = iter::repeat(BallotVote::default()).take(count).collect();
            Ballot::vote(voter.origin(), id, votes)
        };

        for &count in &[0, 3, 5, 10] {
            assert_noop!(vote(count), BallotError::WrongVoteCount);
        }

        assert_ok!(vote(4));
    });
}

fn fallbacks(fs: &[Option<u16>]) -> Vec<BallotVote> {
    fs.iter()
        .copied()
        .map(|fallback| BallotVote { power: 0, fallback })
        .collect()
}

fn votes(vs: &[Balance]) -> Vec<BallotVote> {
    vs.iter()
        .copied()
        .map(|power| BallotVote {
            power,
            fallback: None,
        })
        .collect()
}

#[test]
fn vote_rcv_not_allowed() {
    test(|asset_id, [owner, _, voter]| {
        set_schedule_complexity();

        let id = notice_ca(owner, asset_id, Some(1)).unwrap();
        assert_ok!(attach(owner, id, false));
        set_timestamp(T_RANGE.start);

        assert_noop!(
            Ballot::vote(voter.origin(), id, fallbacks(&[None, None, Some(42), None])),
            BallotError::RCVNotAllowed,
        );
    });
}

#[test]
fn vote_rcv_fallback_pointers() {
    test(|asset_id, [owner, _, voter]| {
        set_schedule_complexity();

        let id = notice_ca(owner, asset_id, Some(1)).unwrap();
        assert_ok!(attach(owner, id, true));
        set_timestamp(T_RANGE.start);

        let vote = |fs| Ballot::vote(voter.origin(), id, fallbacks(fs));

        // Self cycle, 0 -> 0 in choice 1.
        assert_noop!(
            vote(&[None, None, None, Some(0)]),
            BallotError::RCVSelfCycle,
        );

        // Self cycle, 1 -> 1 in choice 0.
        assert_noop!(
            vote(&[None, Some(1), None, None]),
            BallotError::RCVSelfCycle,
        );

        // Dangling fallback, 1 (choice 0) -> 1 (choice 1).
        assert_noop!(
            vote(&[None, Some(3), None, None]),
            BallotError::NoSuchRCVFallback,
        );

        // Dangling fallback, 1 (choice 0) -> Non-existent choice.
        assert_noop!(
            vote(&[None, Some(4), None, None]),
            BallotError::NoSuchRCVFallback,
        );

        // OK fallbacks. Graph is:
        //
        //     0 -> 2
        //     ^     \
        //      \    v
        //       --- 1
        //
        let fs = &[Some(2), Some(0), Some(1), None];
        let data = ballot_data(id);
        assert_ok!(vote(fs));
        assert_ballot(
            id,
            &BallotData {
                votes: vec![(voter.did, fallbacks(fs))],
                results: vec![0, 0, 0, 0],
                ..data
            },
        );
    });
}

#[test]
fn vote_works() {
    test(|asset_id, [owner, other, voter]| {
        set_schedule_complexity();

        // Total asset balance voter == AMOUNT.
        transfer(&asset_id, owner, voter);
        transfer(&asset_id, owner, other);
        assert_eq!(BalanceOf::<TestStorage>::get(&asset_id, voter.did), AMOUNT);

        let id = notice_ca(owner, asset_id, Some(1)).unwrap();
        assert_ok!(attach(owner, id, false));
        set_timestamp(T_RANGE.start);

        let vote = |vs| Ballot::vote(voter.origin(), id, votes(vs));

        let data = ballot_data(id);
        let noop = |vs| {
            assert_noop!(vote(vs), BallotError::InsufficientVotes);
            assert_ballot(id, &data);
        };
        noop(&[AMOUNT + 1; 4]);
        noop(&[AMOUNT; 4]);
        noop(&[AMOUNT - 1, AMOUNT - 1, AMOUNT - 1, AMOUNT]);
        noop(&[AMOUNT - 1; 4]);
        noop(&[AMOUNT - 1, AMOUNT - 1, AMOUNT - 1, 0]);
        assert!(200 + 300 + 1 > AMOUNT);
        noop(&[200, 300, 1, 0]);

        let ok = |vs| {
            assert_ok!(vote(vs));
            assert_ballot(
                id,
                &BallotData {
                    votes: vec![(voter.did, votes(vs))],
                    results: vs.into(),
                    ..data.clone()
                },
            )
        };

        ok(&[200, 300, 0, 0]);
        ok(&[200, 250, 50, 0]);
        ok(&[200, 300, 0, AMOUNT]);
        let vs1 = &[200, 250, 50, AMOUNT];
        ok(vs1);

        let vs2 = &[AMOUNT, 0, 0, AMOUNT / 2];
        assert_ok!(Ballot::vote(other.origin(), id, votes(vs2)));
        assert_ballot(
            id,
            &BallotData {
                votes: vec![(other.did, votes(vs2)), (voter.did, votes(vs1))],
                results: vs1.iter().zip(vs2).map(|(a, b)| a + b).collect(),
                ..data.clone()
            },
        )
    });
}

fn vote_cp_test(mk_ca: impl FnOnce(AssetId, User) -> CAId) {
    test(|asset_id, [owner, other, voter]| {
        set_schedule_complexity();

        // Transfer 500 ==> voter.
        transfer(&asset_id, owner, voter);

        let id = mk_ca(asset_id, owner);

        // Transfer 500 <== other. N.B. this is after the CP was made.
        set_timestamp(3000);
        transfer(&asset_id, voter, other);

        let time = BallotTimeRange {
            start: 4000,
            end: 6000,
        };
        assert_ok!(Ballot::attach_ballot(
            owner.origin(),
            id,
            time,
            mk_meta(),
            false,
        ));

        let vote = |user: User, vs| Ballot::vote(user.origin(), id, votes(vs));

        set_timestamp(4000);
        let data = ballot_data(id);
        assert_noop!(vote(other, &[1, 0, 0, 0]), BallotError::InsufficientVotes);
        assert_ballot(id, &data);

        assert_ok!(vote(voter, &[AMOUNT, 0, 0, AMOUNT]));
    });
}

#[test]
fn vote_existing_checkpoint() {
    vote_cp_test(|asset_id, owner| {
        assert_ok!(Checkpoint::create_checkpoint(owner.origin(), asset_id));
        let rd = Some(RecordDateSpec::Existing(
            CheckpointIdSequence::<TestStorage>::get(asset_id),
        ));
        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
        assert_ok!(CA::change_record_date(owner.origin(), id, rd));
        id
    });
}

#[test]
fn vote_scheduled_checkpoint() {
    vote_cp_test(|asset_id, owner| notice_ca(owner, asset_id, Some(2000)).unwrap());
}

fn dist_ca(owner: User, asset_id: AssetId, rd: Option<Moment>) -> Result<CAId, DispatchError> {
    let id = next_ca_id(asset_id);
    moment_ca(owner, asset_id, CAKind::UnpredictableBenefit, rd)?;
    Ok(id)
}

#[test]
fn dist_distribute_works() {
    test(|asset_id, [owner, other, _]| {
        set_schedule_complexity();

        let currency = create_and_issue_sample_asset(&owner);

        // Test no CA at id.
        let id = next_ca_id(asset_id);
        assert_noop!(
            Dist::distribute(owner.origin(), id, None, currency, 1, 1, 1, None),
            Error::NoSuchCA
        );

        let id1 = dist_ca(owner, asset_id, Some(1)).unwrap();

        set_timestamp(2);
        let id2 = dist_ca(owner, asset_id, Some(2)).unwrap();

        // Test same-asset.
        let id3 = dist_ca(owner, asset_id, Some(2)).unwrap();
        assert_ok!(Dist::distribute(
            owner.origin(),
            id3,
            None,
            asset_id,
            1,
            1,
            5,
            None
        ));

        // Test expiry.
        for &(pay, expiry) in &[(5, 5), (6, 5)] {
            assert_noop!(
                Dist::distribute(owner.origin(), id2, None, currency, 1, 1, pay, Some(expiry)),
                DistError::ExpiryBeforePayment
            );
        }
        set_timestamp(5);

        // Test `amount == 0`.
        assert_noop!(
            Dist::distribute(owner.origin(), id2, None, currency, 1, 0, 5, Some(6)),
            DistError::DistributionAmountIsZero
        );
        // Test `per_share == 0`.
        assert_noop!(
            Dist::distribute(owner.origin(), id2, None, currency, 0, 1, 5, Some(6)),
            DistError::DistributionPerShareIsZero
        );

        assert_ok!(Dist::distribute(
            owner.origin(),
            id2,
            None,
            currency,
            1,
            1,
            5,
            Some(6)
        ));

        // Distribution already exists.
        assert_noop!(
            Dist::distribute(owner.origin(), id2, None, currency, 1, 1, 5, None),
            DistError::AlreadyExists
        );

        // Start before now.
        assert_ok!(Dist::distribute(
            owner.origin(),
            id1,
            None,
            currency,
            1,
            1,
            4,
            None
        ));

        // Portfolio doesn't exist.
        let id = dist_ca(owner, asset_id, Some(5)).unwrap();
        let num = PortfolioNumber(42);
        assert_noop!(
            Dist::distribute(owner.origin(), id, Some(num), currency, 1, 1, 5, None),
            PError::PortfolioDoesNotExist
        );

        // No custody over portfolio.
        let custody =
            |who: User| Custodian::insert(PortfolioId::default_portfolio(owner.did), who.did);
        let dist = |id| Dist::distribute(owner.origin(), id, None, currency, 1, 1, 6, None);
        custody(other);
        assert_noop!(dist(id), PError::UnauthorizedCustodian);
        custody(owner);

        // Only benefits, no other kinds.
        for &kind in ALL_CA_KINDS {
            let id = next_ca_id(asset_id);
            assert_ok!(moment_ca(owner, asset_id, kind, Some(5)));
            if kind.is_benefit() {
                assert_ok!(dist(id));
            } else {
                assert_noop!(dist(id), DistError::CANotBenefit);
            }
        }

        // No record date.
        let id = dist_ca(owner, asset_id, None).unwrap();
        assert_noop!(dist(id), Error::NoRecordDate);

        // Record date after start.
        let dist =
            |id, start| Dist::distribute(owner.origin(), id, None, currency, 1, 1, start, None);
        let id = dist_ca(owner, asset_id, Some(5000)).unwrap();
        assert_noop!(dist(id, 4999), Error::RecordDateAfterStart);
        assert_ok!(dist(id, 5000));

        // Test sufficient currency balance.
        assert_ok!(transfer_caa(asset_id, owner, other));
        transfer(&currency, owner, other);
        let id = dist_ca(other, asset_id, Some(5)).unwrap();
        let dist =
            |amount| Dist::distribute(other.origin(), id, None, currency, 3, amount, 5, Some(13));
        assert_noop!(dist(AMOUNT + 1), PError::InsufficientPortfolioBalance);
        assert_ok!(dist(AMOUNT));
        assert_eq!(
            Distributions::<TestStorage>::get(id),
            Some(Distribution {
                from: PortfolioId::default_portfolio(other.did),
                currency,
                per_share: 3,
                amount: AMOUNT,
                remaining: AMOUNT,
                reclaimed: false,
                payment_at: 5,
                expires_at: Some(13),
            })
        )
    });
}

#[test]
fn dist_remove_works() {
    test(|asset_id, [owner, ..]| {
        set_schedule_complexity();

        let remove = |id| Dist::remove_distribution(owner.origin(), id);

        // Test no dist at id.
        let id = next_ca_id(asset_id);
        assert_noop!(remove(id), DistError::NoSuchDistribution);

        // Already started.
        let id = dist_ca(owner, asset_id, Some(1)).unwrap();
        assert_ok!(Dist::distribute(
            owner.origin(),
            id,
            None,
            create_and_issue_sample_asset(&owner),
            1,
            1,
            5,
            Some(6)
        ));
        set_timestamp(5);
        assert_noop!(remove(id), DistError::DistributionStarted);

        // Not started, and can remove.
        set_timestamp(4);
        assert_ok!(remove(id));
        assert_eq!(Distributions::<TestStorage>::get(id), None);
    });
}

#[test]
fn dist_reclaim_works() {
    test(|asset_id, [owner, other, charlie]| {
        set_schedule_complexity();

        let currency = create_and_issue_sample_asset(&owner);

        let reclaim = |id, who: User| Dist::reclaim(who.origin(), id);

        // Test no dist at id.
        let id = next_ca_id(asset_id);
        assert_noop!(reclaim(id, owner), DistError::NoSuchDistribution);

        // Dist creator different from CAA.
        transfer(&currency, owner, other);
        transfer(&currency, owner, charlie);
        let id = dist_ca(owner, asset_id, Some(1)).unwrap();
        assert_ok!(transfer_caa(asset_id, owner, other));
        assert_ok!(Dist::distribute(
            other.origin(),
            id,
            None,
            currency,
            1,
            AMOUNT,
            5,
            Some(6)
        ));

        // Not expired yet.
        set_timestamp(5);
        assert_noop!(reclaim(id, other), DistError::NotExpired);

        // Test successful behavior.
        set_timestamp(6);
        let pid = PortfolioId::default_portfolio(other.did);

        // No custody over portfolio.
        let custody =
            |who: User| Custodian::insert(PortfolioId::default_portfolio(other.did), who.did);
        custody(owner);
        assert_noop!(reclaim(id, other), PError::UnauthorizedCustodian);

        custody(charlie);
        assert_noop!(reclaim(id, charlie), EAError::UnauthorizedAgent);
        custody(owner);
        assert_ok!(transfer_caa(asset_id, other, charlie));
        assert_noop!(reclaim(id, charlie), PError::UnauthorizedCustodian);
        assert_ok!(transfer_caa(asset_id, charlie, other));
        custody(other);

        let ensure = |x| Portfolio::ensure_sufficient_balance(&pid, &currency, x);
        assert_noop!(ensure(1), PError::InsufficientPortfolioBalance);
        let dist = Distributions::<TestStorage>::get(id).unwrap();
        assert_ok!(reclaim(id, other));
        assert_ok!(ensure(AMOUNT));
        assert_noop!(ensure(AMOUNT + 1), PError::InsufficientPortfolioBalance);
        assert_eq!(
            Distributions::<TestStorage>::get(id).unwrap(),
            Distribution {
                reclaimed: true,
                remaining: 0,
                ..dist
            }
        );

        // Now that we have reclaimed, we cannot do so again.
        assert_noop!(reclaim(id, other), DistError::AlreadyReclaimed);
    });
}

#[test]
fn dist_claim_misc_bad() {
    test(|asset_id, [owner, claimant, _]| {
        set_schedule_complexity();

        // Important for the end. A scope claim exists for `asset_id`, but *not* for `BETA`.
        transfer(&asset_id, owner, claimant);

        let id = dist_ca(owner, asset_id, Some(1)).unwrap();

        let noop = |err: DispatchError| {
            assert_noop!(Dist::claim(claimant.origin(), id), err);
            assert_noop!(Dist::push_benefit(owner.origin(), id, claimant.did), err);
        };

        // Dist doesn't exist yet.
        noop(DistError::NoSuchDistribution.into());

        let asset_id2 = create_and_issue_sample_asset(&owner);
        // Now it does.
        assert_ok!(Dist::distribute(
            owner.origin(),
            id,
            None,
            asset_id2,
            1,
            1,
            5,
            Some(6)
        ));

        // Resume compliance to cause transfer failure.
        assert_ok!(ComplianceManager::resume_asset_compliance(
            owner.origin(),
            asset_id2
        ));
        assert_ok!(ComplianceManager::reset_asset_compliance(
            owner.origin(),
            asset_id2
        ));
        let dave = User::new(Sr25519Keyring::Dave);
        assert_ok!(ComplianceManager::add_compliance_requirement(
            owner.origin(),
            asset_id2,
            Vec::new(),
            vec![Condition {
                condition_type: ConditionType::IsPresent(Claim::Jurisdiction(
                    CountryCode::BR,
                    Scope::Identity(claimant.did)
                )),
                issuers: vec![TrustedIssuer {
                    issuer: dave.did,
                    trusted_for: TrustedFor::Specific(vec![ClaimType::Jurisdiction])
                }]
            }],
        ));

        // But it hasn't started yet.
        set_timestamp(4);
        noop(DistError::CannotClaimBeforeStart.into());

        // And now it has already expired.
        set_timestamp(6);
        noop(DistError::CannotClaimAfterExpiry.into());

        // Travel back in time. Now dist is active, but compliance rules not met, so transfer fails.
        set_timestamp(5);
        noop(AssetError::InvalidTransferComplianceFailure.into());
    });
}

#[test]
fn dist_claim_not_targeted() {
    currency_test(|asset_id, currency, [owner, foo, bar]| {
        let ca = || {
            let id = dist_ca(owner, asset_id, Some(1)).unwrap();
            assert_ok!(Dist::distribute(
                owner.origin(),
                id,
                None,
                currency,
                1,
                1,
                1,
                None,
            ));
            id
        };
        test_not_targeted(ca, foo, bar, |id| {
            Dist::claim(foo.origin(), id)
                .map(|_| ())
                .map_err(|e| e.error)
        });
    });
}

#[test]
fn dist_claim_works() {
    currency_test(|asset_id, currency, [owner, foo, bar]| {
        let baz = User::new(Sr25519Keyring::Dave);

        // Transfer 500 to `foo`, 1000 to `bar`, and `500` to `baz`.
        transfer(&asset_id, owner, foo);
        transfer_amount(&asset_id, owner, bar, AMOUNT * 2);
        transfer(&asset_id, owner, baz);

        // Create the dist.
        let id = dist_ca(owner, asset_id, Some(1)).unwrap();
        let amount = 200_000;
        let per_share = 101 * PER_SHARE_PRECISION;
        assert_ok!(Dist::distribute(
            owner.origin(),
            id,
            None,
            currency,
            per_share,
            amount,
            5,
            None,
        ));
        set_timestamp(5);

        // Alter taxes, using both default and DID-specific taxes.
        CorporateActions::mutate(asset_id, id.local_id, |ca| {
            let ca = ca.as_mut().unwrap();
            ca.default_withholding_tax = P25;
            ca.withholding_tax = vec![(bar.did, Tax::from_rational(1u32, 3u32))];
        });

        // Ensures that holder cannot claim or be pushed to again.
        let already = |user: User| {
            assert_noop!(Dist::claim(user.origin(), id), DistError::HolderAlreadyPaid);
            assert_noop!(
                Dist::push_benefit(owner.origin(), id, user.did),
                DistError::HolderAlreadyPaid
            );
        };

        // `foo` claims with 25% tax.
        assert_ok!(Dist::claim(foo.origin(), id));
        already(foo);
        let benefit_foo = AMOUNT * per_share / PER_SHARE_PRECISION;
        let post_tax_foo = benefit_foo - benefit_foo * 1 / 4;
        assert_eq!(
            BalanceOf::<TestStorage>::get(&currency, foo.did),
            post_tax_foo
        );
        let assert_rem = |removed| {
            assert_eq!(
                Distributions::<TestStorage>::get(id).unwrap().remaining,
                amount - removed
            )
        };
        assert_rem(benefit_foo);

        // `bar` is pushed to with 1/3 tax.
        assert_ok!(Dist::push_benefit(owner.origin(), id, bar.did));
        already(bar);
        let benefit_bar = AMOUNT * 2 * per_share / PER_SHARE_PRECISION;
        let post_tax_bar = benefit_bar * 2 / 3; // Using 1/3 tax to test rounding.
        assert_eq!(
            BalanceOf::<TestStorage>::get(&currency, bar.did),
            post_tax_bar
        );
        assert_rem(benefit_foo + benefit_bar);

        // Owner should have some free currency balance due to withheld taxes.
        let pid = PortfolioId::default_portfolio(owner.did);
        let wht = benefit_foo - post_tax_foo + benefit_bar - post_tax_bar;
        let rem = Asset::total_supply(&asset_id) - amount + wht;
        assert_ok!(Portfolio::ensure_sufficient_balance(&pid, &currency, rem));
        assert_noop!(
            Portfolio::ensure_sufficient_balance(&pid, &currency, rem + 1),
            PError::InsufficientPortfolioBalance,
        );

        // No funds left. Baz wants 101 per share but pool provided cannot satisfy that.
        assert_noop!(
            Dist::claim(baz.origin(), id),
            DistError::InsufficientRemainingAmount
        );
    });
}

/// Restrictions on `currency` enforced only by settlement must not be bypassable via distributions.
fn dist_currency_restricted_test(
    restrict: impl Fn(AssetId, User),
    unrestrict: impl Fn(AssetId, User),
) {
    currency_test(|asset_id, currency, [owner, foo, _]| {
        transfer(&asset_id, owner, foo);

        // Cannot create a distribution in a restricted currency.
        restrict(currency, owner);
        let id = dist_ca(owner, asset_id, Some(1)).unwrap();
        let distribute = || Dist::distribute(owner.origin(), id, None, currency, 1, 1_000, 5, None);
        assert_noop!(distribute(), DistError::CurrencyHasTransferRestrictions);

        // Restricting the currency after creation blocks claims and pushes.
        unrestrict(currency, owner);
        assert_ok!(distribute());
        restrict(currency, owner);
        set_timestamp(5);
        assert_noop!(
            Dist::claim(foo.origin(), id),
            DistError::CurrencyHasTransferRestrictions
        );
        assert_noop!(
            Dist::push_benefit(owner.origin(), id, foo.did),
            DistError::CurrencyHasTransferRestrictions
        );

        // Lifting the restriction allows payout again.
        unrestrict(currency, owner);
        assert_ok!(Dist::claim(foo.origin(), id));
    });
}

#[test]
fn dist_currency_mandatory_mediators() {
    let mediator = || IdentityId::from(42u128);
    dist_currency_restricted_test(
        |currency, owner| {
            assert_ok!(Asset::add_mandatory_mediators(
                owner.origin(),
                currency,
                std::collections::BTreeSet::from([mediator()])
                    .try_into()
                    .unwrap()
            ));
        },
        |currency, owner| {
            assert_ok!(Asset::remove_mandatory_mediators(
                owner.origin(),
                currency,
                std::collections::BTreeSet::from([mediator()])
                    .try_into()
                    .unwrap()
            ));
        },
    );
}

#[test]
fn dist_currency_venue_filtering() {
    dist_currency_restricted_test(
        |currency, owner| {
            assert_ok!(Settlement::set_venue_filtering(
                owner.origin(),
                currency,
                true
            ));
        },
        |currency, owner| {
            assert_ok!(Settlement::set_venue_filtering(
                owner.origin(),
                currency,
                false
            ));
        },
    );
}

#[test]
fn dist_claim_rounding_indivisible() {
    currency_test(|asset_id, currency, [owner, foo, bar]| {
        let baz = User::new(Sr25519Keyring::Dave);

        // Make `currency` indivisible.
        // This the crucial aspect different about this test.
        Assets::<TestStorage>::mutate(currency, |t| {
            if let Some(t) = t {
                t.divisible = false;
            }
        });

        // Endow shares to holders.
        let endow = |to, units| transfer_amount(&asset_id, owner, to, units * ONE_UNIT);
        endow(foo, 3);
        endow(bar, 2);
        endow(baz, 1);

        // Create the dist.
        let id = dist_ca(owner, asset_id, Some(1)).unwrap();
        let amount = 4 * ONE_UNIT;
        let per_share = PER_SHARE_PRECISION / 2;
        assert_ok!(Dist::distribute(
            owner.origin(),
            id,
            None,
            currency,
            per_share,
            amount,
            5,
            None,
        ));
        set_timestamp(5);

        let benefit = |x| x * per_share / PER_SHARE_PRECISION;
        let rounded = |x| x / ONE_UNIT * ONE_UNIT;
        let assert_rem = |removed| {
            assert_eq!(
                Distributions::<TestStorage>::get(id).unwrap().remaining,
                amount - removed
            )
        };
        let balance = |u: User| BalanceOf::<TestStorage>::get(&currency, u.did);

        // `foo` claims. 3 / 2 units are rounded down to 1.
        assert_ok!(Dist::claim(foo.origin(), id));
        let benefit_foo = benefit(3 * ONE_UNIT);
        assert_eq!(balance(foo), rounded(benefit_foo));
        assert_rem(benefit_foo);

        // `bar` "claims". 2 / 2 units are rounded down to 1.
        assert_ok!(Dist::push_benefit(owner.origin(), id, bar.did));
        let benefit_bar = benefit(2 * ONE_UNIT);
        assert_eq!(balance(bar), rounded(benefit_bar));
        assert_rem(benefit_foo + benefit_bar);

        // `baz` claims. 1 / 2 units are rounded down to 0.
        assert_ok!(Dist::claim(baz.origin(), id));
        let benefit_baz = benefit(1 * ONE_UNIT);
        assert_eq!(balance(baz), rounded(benefit_baz));
        assert_rem(benefit_foo + benefit_bar + benefit_baz);
    });
}

#[test]
fn dist_claim_no_remaining() {
    currency_test(|asset_id, currency, [owner, foo, bar]| {
        // Transfer 500 to `foo` & `bar`.
        transfer(&asset_id, owner, foo);
        transfer(&asset_id, owner, bar);

        let mk_dist = |amount| {
            let id = dist_ca(owner, asset_id, Some(1)).unwrap();
            assert_ok!(Dist::distribute(
                owner.origin(),
                id,
                None,
                currency,
                1_000_000,
                amount,
                5,
                None,
            ));
            id
        };

        // We create two dists.
        // One has sufficient tokens but we'll claim from the other.
        // Previously, this would cause `remaining -= benefit` underflow.
        mk_dist(1_000_000);
        let id = mk_dist(1);

        set_timestamp(5);
        assert_noop!(
            Dist::claim(foo.origin(), id),
            DistError::InsufficientRemainingAmount
        );
        assert_noop!(
            Dist::push_benefit(owner.origin(), id, bar.did),
            DistError::InsufficientRemainingAmount
        );
    });
}

#[test]
fn dist_distributor_benefit_unlocked() {
    currency_test(|asset_id, currency, [owner, foo, _]| {
        // `owner` is both distributor and holder of `asset_id`.
        transfer(&asset_id, owner, foo);
        let owner_shares = Asset::total_supply(&asset_id) - AMOUNT;
        // Two dists are funded from the same currency supply.
        let dist_amount = Asset::total_supply(&currency) / 2;

        let mk_dist = || {
            let id = dist_ca(owner, asset_id, Some(1)).unwrap();
            assert_ok!(Dist::distribute(
                owner.origin(),
                id,
                None,
                currency,
                PER_SHARE_PRECISION / 1_000,
                dist_amount,
                5,
                None,
            ));
            id
        };
        let id_claim = mk_dist();
        let id_push = mk_dist();
        set_timestamp(5);

        let pid = PortfolioId::default_portfolio(owner.did);
        let free = || {
            let total = PortfolioAssetBalances::get(&pid, &currency);
            total - PortfolioLockedAssets::get(&pid, &currency)
        };
        let free_before = free();
        let owner_benefit = owner_shares / 1_000;

        // Distributor claims its own benefit: unlocked in place.
        assert_ok!(Dist::claim(owner.origin(), id_claim));
        assert_noop!(
            Dist::claim(owner.origin(), id_claim),
            DistError::HolderAlreadyPaid
        );
        assert_eq!(free(), free_before + owner_benefit);
        assert_eq!(
            Distributions::<TestStorage>::get(id_claim)
                .unwrap()
                .remaining,
            dist_amount - owner_benefit
        );

        // Same through `push_benefit`.
        assert_ok!(Dist::push_benefit(owner.origin(), id_push, owner.did));
        assert_noop!(
            Dist::push_benefit(owner.origin(), id_push, owner.did),
            DistError::HolderAlreadyPaid
        );
        assert_eq!(free(), free_before + 2 * owner_benefit);
    });
}

fn dist_claim_cp_test(mk_ca: impl FnOnce(AssetId, User) -> CAId) {
    currency_test(|asset_id, currency, [owner, other, claimant]| {
        // Owner ==[500]==> Voter.
        transfer(&asset_id, owner, claimant);

        let id = mk_ca(asset_id, owner);

        // Voter ==[500]==> Other. N.B. this is after the CP was made.
        set_timestamp(3000);
        transfer(&asset_id, claimant, other);

        // Create the distribution.
        let amount = 200_000;
        let per_share = 5 * PER_SHARE_PRECISION;
        assert_ok!(Dist::distribute(
            owner.origin(),
            id,
            None,
            currency,
            per_share,
            amount,
            4000,
            None,
        ));

        // Claim the distribution.
        set_timestamp(4000);
        assert_ok!(Dist::claim(claimant.origin(), id));
        assert_ok!(Dist::push_benefit(owner.origin(), id, other.did));

        // Check the balances; tax is 0%.
        assert_eq!(
            BalanceOf::<TestStorage>::get(&currency, claimant.did),
            AMOUNT * per_share / PER_SHARE_PRECISION
        );
        assert_eq!(BalanceOf::<TestStorage>::get(&currency, other.did), 0);
    });
}

/// Gives `holder` a balance recorded at checkpoint 1 and a `BalanceUpdates` history of `updates`
/// entries, followed by `unrelated` checkpoints where `holder`'s balance doesn't change.
fn grow_balance_updates(
    asset_id: AssetId,
    owner: User,
    holder: User,
    updates: u32,
    unrelated: u32,
) -> Option<RecordDateSpec> {
    transfer(&asset_id, owner, holder);
    for _ in 0..updates {
        assert_ok!(Checkpoint::create_checkpoint(owner.origin(), asset_id));
        transfer_amount(&asset_id, owner, holder, 1);
    }
    for _ in 0..unrelated {
        assert_ok!(Checkpoint::create_checkpoint(owner.origin(), asset_id));
    }
    assert_eq!(
        BalanceUpdates::<TestStorage>::get(asset_id, holder.did).len(),
        updates as usize,
    );
    assert_eq!(
        Asset::get_balance_at(asset_id, holder.did, CheckpointId(1)),
        AMOUNT,
    );
    Some(RecordDateSpec::Existing(CheckpointId(1)))
}

#[test]
fn vote_prices_balance_updates() {
    const UPDATES: u32 = 3;
    const UNRELATED: u32 = 5;
    test(|asset_id, [owner, _, voter]| {
        set_schedule_complexity();

        let rd = grow_balance_updates(asset_id, owner, voter, UPDATES, UNRELATED);
        let id = notice_ca(owner, asset_id, Some(1000)).unwrap();
        assert_ok!(CA::change_record_date(owner.origin(), id, rd));
        assert_ok!(attach(owner, id, false));
        set_timestamp(T_RANGE.start);

        let votes = votes(&[0, 0, 0, 0]);
        let base = <TestStorage as pallet_corporate_actions::Config>::BallotWeightInfo::vote(
            votes.len() as u32,
            MaxTargetIds::get(),
        );

        // The declared weight covers a history as long as the number of checkpoints.
        let call = pallet_corporate_actions::ballot::Call::<TestStorage>::vote {
            ca_id: id,
            votes: votes.clone(),
        };
        assert_eq!(
            call.get_dispatch_info().call_weight,
            base.saturating_add(Checkpoint::balance_at_weight(UPDATES + UNRELATED)),
        );

        // Only the voter's actual history is charged.
        let post_info = Ballot::vote(voter.origin(), id, votes).unwrap();
        assert_eq!(
            post_info.actual_weight,
            Some(base.saturating_add(Checkpoint::balance_at_weight(UPDATES))),
        );
    });
}

#[test]
fn dist_claim_prices_balance_updates() {
    const UPDATES: u32 = 3;
    const UNRELATED: u32 = 5;
    currency_test(|asset_id, currency, [owner, other, holder]| {
        let rd = grow_balance_updates(asset_id, owner, holder, UPDATES, UNRELATED);
        let id = dist_ca(owner, asset_id, Some(1000)).unwrap();
        assert_ok!(CA::change_record_date(owner.origin(), id, rd));
        assert_ok!(Dist::distribute(
            owner.origin(),
            id,
            None,
            currency,
            5 * PER_SHARE_PRECISION,
            200_000,
            4000,
            None,
        ));
        set_timestamp(4000);

        let base = <TestStorage as pallet_corporate_actions::Config>::DistWeightInfo::claim(
            MaxTargetIds::get(),
            MaxDidWhts::get(),
        );
        let max_read = Checkpoint::balance_at_weight(UPDATES + UNRELATED);
        let actual_read = Checkpoint::balance_at_weight(UPDATES);

        // The declared weight covers a history as long as the number of checkpoints.
        let call = distribution::Call::<TestStorage>::claim { ca_id: id };
        let declared: Weight = call.get_dispatch_info().call_weight;
        assert!(declared.all_gte(base.saturating_add(max_read)));

        // Only the holder's actual history is charged.
        let actual = Dist::claim(holder.origin(), id)
            .unwrap()
            .actual_weight
            .unwrap();
        assert!(actual.all_gte(base.saturating_add(actual_read)));
        assert!(actual.ref_time() < declared.ref_time());

        // `other` has no history at all, and still pays for the read.
        let push_base =
            <TestStorage as pallet_corporate_actions::Config>::DistWeightInfo::push_benefit(
                MaxTargetIds::get(),
                MaxDidWhts::get(),
            );
        let actual = Dist::push_benefit(owner.origin(), id, other.did)
            .unwrap()
            .actual_weight
            .unwrap();
        assert!(actual.all_gte(push_base.saturating_add(Checkpoint::balance_at_weight(0))));
    });
}

#[test]
fn dist_claim_existing_checkpoint() {
    dist_claim_cp_test(|asset_id, owner| {
        assert_ok!(Checkpoint::create_checkpoint(owner.origin(), asset_id));
        let rd = Some(RecordDateSpec::Existing(
            CheckpointIdSequence::<TestStorage>::get(asset_id),
        ));
        let id = dist_ca(owner, asset_id, Some(1000)).unwrap();
        assert_ok!(CA::change_record_date(owner.origin(), id, rd));
        id
    });
}

#[test]
fn dist_claim_scheduled_checkpoint() {
    dist_claim_cp_test(|asset_id, owner| dist_ca(owner, asset_id, Some(2000)).unwrap());
}
