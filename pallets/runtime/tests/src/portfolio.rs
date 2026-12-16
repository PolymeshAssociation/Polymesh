use frame_support::{assert_noop, assert_ok};
use sp_keyring::Sr25519Keyring;
use sp_std::collections::btree_set::BTreeSet;

use pallet_nft::Owner;
use pallet_portfolio::{
    AllowedCustodians, Event, NameToNumber, NextPortfolioNumber, PortfolioAssetBalances,
    PortfolioCustodian, PortfolioLockedAssets, PortfolioNFT, Portfolios, PortfoliosInCustody,
    PreApprovedPortfolios,
};
use pallet_settlement::VenueCounter;
use polymesh_primitives::asset::{AssetId, AssetType, NonFungibleType};
use polymesh_primitives::asset_metadata::{
    AssetMetadataKey, AssetMetadataLocalKey, AssetMetadataValue,
};
use polymesh_primitives::settlement::{AffirmationRequirement, Leg, SettlementType};
use polymesh_primitives::{
    AssetHolderKind, AuthorizationData, Fund, FundDescription, Memo, NFTCollectionKeys, NFTId,
    NFTMetadataAttribute, NFTs, PortfolioId, PortfolioKind, PortfolioName, PortfolioNumber,
    Signatory,
};
use polymesh_primitives::{
    ExtrinsicPermissions, PalletPermissions, Permissions, SubsetRestriction,
};

use super::asset_pallet::setup::{create_and_issue_sample_asset, ISSUE_AMOUNT};
use super::asset_test::max_len_bytes;
use super::nft::{create_nft_collection, mint_nft};
use super::storage::{add_secondary_key_with_perms, user_asset_holder_set};
use super::storage::{EventTest, System, TestStorage, User};
use super::ExtBuilder;

type Asset = pallet_asset::Pallet<TestStorage>;
type AssetError = pallet_asset::Error<TestStorage>;
type Error = pallet_portfolio::Error<TestStorage>;
type Identity = pallet_identity::Pallet<TestStorage>;
type IdentityError = pallet_identity::Error<TestStorage>;
type Origin = <TestStorage as frame_system::Config>::RuntimeOrigin;
type Portfolio = pallet_portfolio::Pallet<TestStorage>;
type Settlement = pallet_settlement::Pallet<TestStorage>;

fn create_portfolio() -> (User, PortfolioNumber) {
    let owner = User::new(Sr25519Keyring::Alice);
    let name = PortfolioName::from([42u8].to_vec());
    let num = NextPortfolioNumber::<TestStorage>::get(&owner.did);
    assert_eq!(num, PortfolioNumber(1));
    assert_ok!(Portfolio::create_portfolio(owner.origin(), name.clone()));
    assert_eq!(Portfolios::<TestStorage>::get(&owner.did, num), Some(name));
    (owner, num)
}

pub(crate) fn set_custodian_ok(
    current_custodian: User,
    new_custodian: User,
    portfolio_id: PortfolioId,
) {
    let auth_id = Identity::add_auth(
        current_custodian.did,
        Signatory::from(new_custodian.did),
        AuthorizationData::PortfolioCustody(portfolio_id),
        None,
    )
    .unwrap();
    assert_ok!(Portfolio::accept_portfolio_custody(
        new_custodian.origin(),
        auth_id
    ));
}

macro_rules! assert_owner_is_custodian {
    ($p:expr) => {{
        assert_eq!(PortfoliosInCustody::<TestStorage>::get($p.did, $p), false);
        assert_eq!(
            pallet_portfolio::PortfolioCustodian::<TestStorage>::contains_key(&$p),
            false
        );
    }};
}

#[test]
fn portfolio_name_too_long() {
    ExtBuilder::default().build().execute_with(|| {
        let owner = User::new(Sr25519Keyring::Alice);
        let id = NextPortfolioNumber::<TestStorage>::get(owner.did);
        let create = |name| Portfolio::create_portfolio(owner.origin(), name);
        let rename = |name| Portfolio::rename_portfolio(owner.origin(), id, name);
        assert_too_long!(create(max_len_bytes(1)));
        assert_ok!(create(max_len_bytes(0)));
        assert_too_long!(rename(max_len_bytes(1)));
        assert_ok!(rename(b"".into()));
        assert_ok!(rename(max_len_bytes(0)));
    });
}

#[test]
fn portfolio_name_taken() {
    ExtBuilder::default().build().execute_with(|| {
        let owner = User::new(Sr25519Keyring::Alice);
        let id = NextPortfolioNumber::<TestStorage>::get(owner.did);
        let create = |name: &str| Portfolio::create_portfolio(owner.origin(), name.into());
        let rename = |name: &str| Portfolio::rename_portfolio(owner.origin(), id, name.into());

        assert_ok!(create("foo"));
        assert_ok!(create("bar"));
        assert_noop!(create("foo"), Error::PortfolioNameAlreadyInUse);
        assert_noop!(rename("foo"), Error::PortfolioNameAlreadyInUse);
        assert_noop!(rename("bar"), Error::PortfolioNameAlreadyInUse);
    });
}

#[test]
fn can_create_rename_delete_portfolio() {
    ExtBuilder::default().build().execute_with(|| {
        let (owner, num) = create_portfolio();

        let name = || Portfolios::<TestStorage>::get(owner.did, num).unwrap();
        let num_of = |name| NameToNumber::<TestStorage>::get(owner.did, name);

        let first_name = name();
        assert_eq!(num_of(&first_name), Some(num));

        let new_name = PortfolioName::from([55u8].to_vec());
        assert_ok!(Portfolio::rename_portfolio(
            owner.origin(),
            num,
            new_name.clone()
        ));
        assert_eq!(
            NextPortfolioNumber::<TestStorage>::get(&owner.did),
            PortfolioNumber(2)
        );
        assert_eq!(name(), new_name);
        assert!(NameToNumber::<TestStorage>::contains_key(owner.did, name()));
        assert_ok!(Portfolio::delete_portfolio(owner.origin(), num));
    });
}

#[test]
fn can_delete_recreate_portfolio() {
    ExtBuilder::default().build().execute_with(|| {
        let (owner, num) = create_portfolio();

        let name = || Portfolios::<TestStorage>::get(owner.did, num).unwrap();
        let num_of = |name| NameToNumber::<TestStorage>::get(owner.did, name);

        let first_name = name();
        assert_eq!(num_of(&first_name), Some(num));

        assert_ok!(Portfolio::delete_portfolio(owner.origin(), num));
        assert_ok!(Portfolio::create_portfolio(owner.origin(), first_name));
    });
}

#[test]
fn cannot_delete_portfolio_with_asset() {
    ExtBuilder::default().build().execute_with(|| {
        System::set_block_number(1); // This is needed to enable events.

        let (owner, num) = create_portfolio();
        let asset_id = create_and_issue_sample_asset(&owner);
        let owner_default_portfolio = PortfolioId::default_portfolio(owner.did);
        let owner_user_portfolio = PortfolioId::user_portfolio(owner.did, num);

        // Move funds to new portfolio
        let move_amount = ISSUE_AMOUNT / 2;
        assert_ok!(Portfolio::move_portfolio_funds(
            owner.origin(),
            owner_default_portfolio.clone(),
            owner_user_portfolio.clone(),
            vec![Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: move_amount,
                },
                memo: None,
            }]
        ));
        assert_eq!(
            EventTest::Portfolio(Event::FundsMovedBetweenPortfolios(
                owner.did,
                owner_default_portfolio.clone(),
                owner_user_portfolio.clone(),
                FundDescription::Fungible {
                    asset_id,
                    amount: move_amount
                },
                None
            )),
            System::events().last().unwrap().event,
        );
        let ensure_balances = |default_portfolio_balance, user_portfolio_balance| {
            let default_portfolio = PortfolioId::new(owner.did, PortfolioKind::Default);
            let user_portfolio = PortfolioId::new(owner.did, PortfolioKind::User(num));
            assert_eq!(
                Portfolio::get_portfolio_balance(&default_portfolio, &asset_id),
                default_portfolio_balance
            );
            assert_eq!(
                Portfolio::get_portfolio_balance(&user_portfolio, &asset_id),
                user_portfolio_balance
            );
        };
        ensure_balances(ISSUE_AMOUNT - move_amount, move_amount);

        // Cannot delete portfolio as it's non-empty.
        let delete = || Portfolio::delete_portfolio(owner.origin(), num);
        assert_noop!(delete(), Error::PortfolioNotEmpty);
        ensure_balances(ISSUE_AMOUNT - move_amount, move_amount);

        // Remove remaining funds.
        assert_ok!(Portfolio::move_portfolio_funds(
            owner.origin(),
            owner_user_portfolio.clone(),
            owner_default_portfolio.clone(),
            vec![Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: move_amount,
                },
                memo: None,
            }]
        ));
        ensure_balances(ISSUE_AMOUNT, 0);

        // And now we can delete.
        assert_ok!(delete());
    });
}

#[test]
fn can_move_asset_from_portfolio() {
    ExtBuilder::default()
        .build()
        .execute_with(|| do_move_asset_from_portfolio(None));
}

#[test]
fn can_move_asset_from_portfolio_with_memo() {
    ExtBuilder::default()
        .build()
        .execute_with(|| do_move_asset_from_portfolio(Some(Memo::from("Test memo"))));
}

fn do_move_asset_from_portfolio(memo: Option<Memo>) {
    System::set_block_number(1); // This is needed to enable events.

    let (owner, num) = create_portfolio();
    let bob = User::new(Sr25519Keyring::Bob);
    let asset_id = create_and_issue_sample_asset(&owner);

    assert_eq!(
        Portfolio::get_portfolio_balance(
            &PortfolioId::new(owner.did, PortfolioKind::Default),
            &asset_id
        ),
        ISSUE_AMOUNT,
    );
    assert_eq!(
        Portfolio::get_portfolio_balance(
            &PortfolioId::new(owner.did, PortfolioKind::User(num)),
            &asset_id
        ),
        0,
    );

    let owner_default_portfolio = PortfolioId::default_portfolio(owner.did);
    let owner_user_portfolio = PortfolioId::user_portfolio(owner.did, num);

    // Attempt to move more than the total supply.
    assert_noop!(
        Portfolio::move_portfolio_funds(
            owner.origin(),
            owner_default_portfolio.clone(),
            owner_user_portfolio.clone(),
            vec![Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: ISSUE_AMOUNT * 2,
                },
                memo: memo.clone(),
            }]
        ),
        Error::InsufficientPortfolioBalance
    );

    // Attempt to move to the same portfolio.
    assert_noop!(
        Portfolio::move_portfolio_funds(
            owner.origin(),
            owner_default_portfolio.clone(),
            owner_default_portfolio.clone(),
            vec![Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: 1
                },
                memo: memo.clone(),
            }]
        ),
        Error::DestinationIsSamePortfolio
    );

    // Attempt to move to a non-existent portfolio.
    assert_noop!(
        Asset::ensure_valid_holdings(
            &owner_default_portfolio.clone().into(),
            &PortfolioId::user_portfolio(bob.did, PortfolioNumber(666)).into(),
            &asset_id,
            1,
            false,
        ),
        Error::PortfolioDoesNotExist
    );

    // Attempt to move by another identity.
    assert_noop!(
        Portfolio::move_portfolio_funds(
            bob.origin(),
            owner_default_portfolio.clone(),
            owner_user_portfolio.clone(),
            vec![Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: 1
                },
                memo: memo.clone(),
            }]
        ),
        Error::UnauthorizedCustodian
    );

    // Move an amount within bounds.
    let move_amount = ISSUE_AMOUNT / 2;
    assert_ok!(Portfolio::move_portfolio_funds(
        owner.origin(),
        owner_default_portfolio.clone(),
        owner_user_portfolio.clone(),
        vec![Fund {
            description: FundDescription::Fungible {
                asset_id,
                amount: move_amount,
            },
            memo: memo.clone(),
        }]
    ));
    assert_eq!(
        EventTest::Portfolio(Event::FundsMovedBetweenPortfolios(
            owner.did,
            owner_default_portfolio,
            owner_user_portfolio,
            FundDescription::Fungible {
                asset_id,
                amount: move_amount
            },
            memo.clone()
        )),
        System::events().last().unwrap().event,
    );
    assert_eq!(
        Portfolio::get_portfolio_balance(
            &PortfolioId::new(owner.did, PortfolioKind::Default),
            &asset_id
        ),
        ISSUE_AMOUNT - move_amount,
    );
    assert_eq!(
        Portfolio::get_portfolio_balance(
            &PortfolioId::new(owner.did, PortfolioKind::User(num)),
            &asset_id
        ),
        move_amount,
    );
}

#[test]
fn can_lock_unlock_assets() {
    ExtBuilder::default().build().execute_with(|| {
        let (owner, num) = create_portfolio();
        let asset_id = create_and_issue_sample_asset(&owner);
        assert_eq!(
            Portfolio::get_portfolio_balance(
                &PortfolioId::new(owner.did, PortfolioKind::Default),
                &asset_id
            ),
            ISSUE_AMOUNT,
        );

        let owner_default_portfolio = PortfolioId::default_portfolio(owner.did);
        let owner_user_portfolio = PortfolioId::user_portfolio(owner.did, num);

        // Lock half of the tokens
        let lock_amount = ISSUE_AMOUNT / 2;
        assert_ok!(Portfolio::lock_asset_balance(
            owner_default_portfolio.clone(),
            asset_id,
            lock_amount
        ));

        assert_eq!(
            Portfolio::get_portfolio_balance(
                &PortfolioId::new(owner.did, PortfolioKind::Default),
                &asset_id
            ),
            ISSUE_AMOUNT,
        );
        assert_eq!(
            PortfolioLockedAssets::<TestStorage>::get(&owner_default_portfolio, &asset_id),
            lock_amount,
        );

        assert_noop!(
            Portfolio::move_portfolio_funds(
                owner.origin(),
                owner_default_portfolio.clone(),
                owner_user_portfolio.clone(),
                vec![Fund {
                    description: FundDescription::Fungible {
                        asset_id,
                        amount: ISSUE_AMOUNT,
                    },
                    memo: None,
                }]
            ),
            Error::InsufficientPortfolioBalance
        );

        // Transfer for unlocked tokens succeeds
        assert_ok!(Portfolio::move_portfolio_funds(
            owner.origin(),
            owner_default_portfolio.clone(),
            owner_user_portfolio.clone(),
            vec![Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: lock_amount,
                },
                memo: None,
            }]
        ));
        assert_eq!(
            Portfolio::get_portfolio_balance(
                &PortfolioId::new(owner.did, PortfolioKind::Default),
                &asset_id
            ),
            ISSUE_AMOUNT - lock_amount,
        );
        assert_eq!(
            Portfolio::get_portfolio_balance(
                &PortfolioId::new(owner.did, PortfolioKind::User(num)),
                &asset_id
            ),
            lock_amount,
        );
        assert_eq!(
            PortfolioLockedAssets::<TestStorage>::get(&owner_default_portfolio, &asset_id),
            lock_amount,
        );

        // Transfer of any more tokens fails
        assert_noop!(
            Portfolio::move_portfolio_funds(
                owner.origin(),
                owner_default_portfolio.clone(),
                owner_user_portfolio.clone(),
                vec![Fund {
                    description: FundDescription::Fungible {
                        asset_id,
                        amount: 1
                    },
                    memo: None,
                }]
            ),
            Error::InsufficientPortfolioBalance
        );

        // Unlock tokens
        assert_ok!(Portfolio::unlock_asset_balance(
            owner_default_portfolio.clone(),
            asset_id,
            lock_amount
        ));

        assert_eq!(
            Portfolio::get_portfolio_balance(
                &PortfolioId::new(owner.did, PortfolioKind::Default),
                &asset_id
            ),
            ISSUE_AMOUNT - lock_amount,
        );
        assert_eq!(
            Portfolio::get_portfolio_balance(
                &PortfolioId::new(owner.did, PortfolioKind::User(num)),
                &asset_id
            ),
            lock_amount,
        );
        assert_eq!(
            PortfolioLockedAssets::<TestStorage>::get(&owner_default_portfolio, &asset_id),
            0,
        );

        // Transfer of all tokens succeeds since there is no lock anymore
        assert_ok!(Portfolio::move_portfolio_funds(
            owner.origin(),
            owner_default_portfolio.clone(),
            owner_user_portfolio.clone(),
            vec![Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: ISSUE_AMOUNT - lock_amount,
                },
                memo: None,
            }]
        ));
        assert_eq!(
            Portfolio::get_portfolio_balance(
                &PortfolioId::new(owner.did, PortfolioKind::Default),
                &asset_id
            ),
            0,
        );
        assert_eq!(
            Portfolio::get_portfolio_balance(
                &PortfolioId::new(owner.did, PortfolioKind::User(num)),
                &asset_id
            ),
            ISSUE_AMOUNT,
        );
        assert_eq!(
            PortfolioLockedAssets::<TestStorage>::get(owner_default_portfolio, &asset_id),
            0,
        );
    });
}

#[test]
fn can_take_custody_of_portfolios() {
    ExtBuilder::default().build().execute_with(|| {
        let (owner, num) = create_portfolio();
        let bob = User::new(Sr25519Keyring::Bob);

        let owner_default_portfolio = PortfolioId::default_portfolio(owner.did);
        let owner_user_portfolio = PortfolioId::user_portfolio(owner.did, num);

        let has_custody =
            |u: User| PortfoliosInCustody::<TestStorage>::get(u.did, &owner_user_portfolio);

        // Custody of all portfolios is with the owner identity by default
        assert_ok!(Portfolio::ensure_portfolio_custody(
            &owner_default_portfolio,
            owner.did
        ));
        assert_ok!(Portfolio::ensure_portfolio_custody(
            &owner_user_portfolio,
            owner.did
        ));
        assert_eq!(
            PortfolioCustodian::<TestStorage>::get(&owner_default_portfolio),
            None
        );
        assert_eq!(
            PortfolioCustodian::<TestStorage>::get(&owner_user_portfolio),
            None
        );
        assert!(!has_custody(bob));

        // Bob can not issue authorization for custody transfer of a portfolio they don't have custody of
        let add_auth = |from: User, target: User| {
            let auth = AuthorizationData::PortfolioCustody(owner_user_portfolio.clone());
            Identity::add_auth(from.did, Signatory::from(target.did), auth, None).unwrap()
        };

        let auth_id = add_auth(bob, bob);
        assert_eq!(
            Portfolio::accept_portfolio_custody(bob.origin(), auth_id),
            Err(IdentityError::Unauthorized.into())
        );

        // Can not accept an invalid auth
        assert_noop!(
            Portfolio::accept_portfolio_custody(bob.origin(), auth_id + 1),
            IdentityError::InvalidAuthorization
        );

        // Can accept a valid custody transfer auth
        let auth_id = add_auth(owner, bob);
        assert_ok!(Portfolio::accept_portfolio_custody(bob.origin(), auth_id));

        assert_ok!(Portfolio::ensure_portfolio_custody(
            &owner_default_portfolio,
            owner.did
        ));
        assert_ok!(Portfolio::ensure_portfolio_custody(
            &owner_user_portfolio,
            bob.did
        ));
        assert_noop!(
            Portfolio::ensure_portfolio_custody(&owner_user_portfolio, owner.did),
            Error::UnauthorizedCustodian
        );
        assert_eq!(
            PortfolioCustodian::<TestStorage>::get(&owner_default_portfolio),
            None
        );
        assert_eq!(
            PortfolioCustodian::<TestStorage>::get(&owner_user_portfolio),
            Some(bob.did)
        );
        assert!(has_custody(bob));

        // Owner can not issue authorization for custody transfer of a portfolio they don't have custody of
        let auth_id = add_auth(owner, owner);
        assert_eq!(
            Portfolio::accept_portfolio_custody(owner.origin(), auth_id),
            Err(IdentityError::Unauthorized.into())
        );

        // Bob transfers portfolio custody back to Alice.
        set_custodian_ok(bob, owner, owner_user_portfolio.clone());
        // The mapping is removed which means the owner is the custodian.
        assert_owner_is_custodian!(&owner_user_portfolio);
    });
}

#[test]
fn quit_portfolio_custody() {
    ExtBuilder::default().build().execute_with(|| {
        let (alice, num) = create_portfolio();
        let bob = User::new(Sr25519Keyring::Bob);
        let user_portfolio = PortfolioId::user_portfolio(alice.did, num);

        assert_noop!(
            Portfolio::quit_portfolio_custody(bob.origin(), user_portfolio.clone()),
            Error::UnauthorizedCustodian
        );
        set_custodian_ok(alice, bob, user_portfolio.clone());
        assert_ok!(Portfolio::quit_portfolio_custody(
            bob.origin(),
            user_portfolio.clone()
        ));
        // The mapping is removed which means the owner is the custodian.
        assert_owner_is_custodian!(&user_portfolio);
    });
}

/// A portfolio can only be deleted if it is empty.
#[test]
fn delete_portfolio_with_nfts() {
    ExtBuilder::default().build().execute_with(|| {
        // First we need to create a collection and mint one NFT
        let alice: User = User::new(Sr25519Keyring::Alice);
        Portfolio::create_portfolio(
            alice.clone().origin(),
            PortfolioName(b"MyPortfolio".to_vec()),
        )
        .unwrap();
        let collection_keys: NFTCollectionKeys =
            vec![AssetMetadataKey::Local(AssetMetadataLocalKey(1))].into();
        let asset_id = create_nft_collection(
            alice.clone(),
            AssetType::NonFungible(NonFungibleType::Derivative),
            collection_keys,
        );
        let nfts_metadata: Vec<NFTMetadataAttribute> = vec![NFTMetadataAttribute {
            key: AssetMetadataKey::Local(AssetMetadataLocalKey(1)),
            value: AssetMetadataValue(b"test".to_vec()),
        }];
        mint_nft(
            alice.clone(),
            asset_id,
            nfts_metadata,
            AssetHolderKind::UserPortfolio(PortfolioNumber(1)),
        );

        assert_noop!(
            Portfolio::delete_portfolio(alice.origin(), PortfolioNumber(1)),
            Error::PortfolioNotEmpty
        );
    });
}

/// A portfolio can only be deleted if it is empty (i.e no locked nfts).
#[test]
fn delete_portfolio_with_locked_nfts() {
    ExtBuilder::default().build().execute_with(|| {
        // First we need to create a collection, mint one NFT and lock it
        let alice: User = User::new(Sr25519Keyring::Alice);
        let bob = User::new(Sr25519Keyring::Bob);
        Portfolio::create_portfolio(
            alice.clone().origin(),
            PortfolioName(b"MyPortfolio".to_vec()),
        )
        .unwrap();
        let collection_keys: NFTCollectionKeys =
            vec![AssetMetadataKey::Local(AssetMetadataLocalKey(1))].into();
        let asset_id = create_nft_collection(
            alice.clone(),
            AssetType::NonFungible(NonFungibleType::Derivative),
            collection_keys,
        );
        let nfts_metadata: Vec<NFTMetadataAttribute> = vec![NFTMetadataAttribute {
            key: AssetMetadataKey::Local(AssetMetadataLocalKey(1)),
            value: AssetMetadataValue(b"test".to_vec()),
        }];
        mint_nft(
            alice.clone(),
            asset_id,
            nfts_metadata,
            AssetHolderKind::UserPortfolio(PortfolioNumber(1)),
        );
        let venue_id = VenueCounter::<TestStorage>::get();
        assert_ok!(Settlement::create_venue(
            alice.origin(),
            Default::default(),
            BTreeSet::from([alice.acc()]),
            Default::default()
        ));
        // Locks the NFT - Adds and affirms the instruction
        let nfts = NFTs::new_unverified(asset_id, vec![NFTId(1)]);
        let legs: Vec<Leg> = vec![Leg::NonFungible {
            sender: PortfolioId::user_portfolio(alice.did, PortfolioNumber(1)).into(),
            receiver: PortfolioId::default_portfolio(bob.did).into(),
            nfts,
        }];
        assert_ok!(Settlement::add_and_affirm_instruction(
            alice.origin(),
            Some(venue_id),
            SettlementType::SettleOnAffirmation,
            None,
            None,
            legs,
            user_asset_holder_set(alice.did, PortfolioNumber(1)),
            Some(Memo::default()),
        ));

        assert_noop!(
            Portfolio::delete_portfolio(alice.origin(), PortfolioNumber(1)),
            Error::PortfolioNotEmpty
        );
    });
}

/// NFTs can only be moved if the sender portfolio contains the NFTs.
#[test]
fn move_nft_not_in_portfolio() {
    ExtBuilder::default().build().execute_with(|| {
        // First we need to create a collection, mint one NFT, and create one portfolio
        let alice: User = User::new(Sr25519Keyring::Alice);
        let alice_default_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::Default,
        };
        let alice_custom_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::User(PortfolioNumber(1)),
        };
        let collection_keys: NFTCollectionKeys =
            vec![AssetMetadataKey::Local(AssetMetadataLocalKey(1))].into();
        let asset_id = create_nft_collection(
            alice.clone(),
            AssetType::NonFungible(NonFungibleType::Derivative),
            collection_keys,
        );
        let nfts_metadata: Vec<NFTMetadataAttribute> = vec![NFTMetadataAttribute {
            key: AssetMetadataKey::Local(AssetMetadataLocalKey(1)),
            value: AssetMetadataValue(b"test".to_vec()),
        }];
        mint_nft(
            alice.clone(),
            asset_id,
            nfts_metadata.clone(),
            AssetHolderKind::DefaultPortfolio,
        );
        Portfolio::create_portfolio(alice.origin(), PortfolioName(b"MyOwnPortfolio".to_vec()))
            .unwrap();
        // Attempts to move the NFT
        let nfts = NFTs::new_unverified(asset_id, vec![NFTId(1)]);
        let funds = vec![Fund {
            description: FundDescription::NonFungible(nfts),
            memo: None,
        }];
        assert_noop!(
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_custom_portfolio,
                alice_default_portfolio,
                funds
            ),
            Error::InvalidTransferNFTNotOwned
        );
    });
}

/// Successfully move the funds.
#[test]
fn move_portfolio_nfts() {
    ExtBuilder::default().build().execute_with(|| {
        // First we need to create a collection, mint two NFTs, and create one portfolio
        let alice: User = User::new(Sr25519Keyring::Alice);
        let alice_default_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::Default,
        };
        let alice_custom_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::User(PortfolioNumber(1)),
        };
        let collection_keys: NFTCollectionKeys =
            vec![AssetMetadataKey::Local(AssetMetadataLocalKey(1))].into();
        let asset_id = create_nft_collection(
            alice.clone(),
            AssetType::NonFungible(NonFungibleType::Derivative),
            collection_keys,
        );
        let nfts_metadata: Vec<NFTMetadataAttribute> = vec![NFTMetadataAttribute {
            key: AssetMetadataKey::Local(AssetMetadataLocalKey(1)),
            value: AssetMetadataValue(b"test".to_vec()),
        }];
        mint_nft(
            alice.clone(),
            asset_id,
            nfts_metadata.clone(),
            AssetHolderKind::DefaultPortfolio,
        );
        mint_nft(
            alice.clone(),
            asset_id,
            nfts_metadata,
            AssetHolderKind::DefaultPortfolio,
        );
        Portfolio::create_portfolio(alice.origin(), PortfolioName(b"MyOwnPortfolio".to_vec()))
            .unwrap();
        // Moves the NFT
        let nft_fund = |ids: Vec<NFTId>| Fund {
            description: FundDescription::NonFungible(NFTs::new_unverified(asset_id, ids)),
            memo: None,
        };

        // A repeated id is rejected.
        assert_noop!(
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_default_portfolio.clone(),
                alice_custom_portfolio.clone(),
                vec![nft_fund(vec![NFTId(1), NFTId(2), NFTId(1)])],
            ),
            Error::DuplicateNFTId
        );
        // So is the same NFT asset in two funds.
        assert_noop!(
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_default_portfolio.clone(),
                alice_custom_portfolio.clone(),
                vec![nft_fund(vec![NFTId(1)]), nft_fund(vec![NFTId(2)])],
            ),
            Error::NoDuplicateAssetsAllowed
        );

        let funds = vec![nft_fund(vec![NFTId(1), NFTId(2)])];
        assert_ok!(Portfolio::move_portfolio_funds(
            alice.origin(),
            alice_default_portfolio.clone(),
            alice_custom_portfolio.clone(),
            funds,
        ));
        assert_eq!(
            PortfolioNFT::<TestStorage>::get((&alice_default_portfolio, asset_id, NFTId(1))),
            false
        );
        assert_eq!(
            PortfolioNFT::<TestStorage>::get((&alice_default_portfolio, asset_id, NFTId(2))),
            false
        );
        assert_eq!(
            PortfolioNFT::<TestStorage>::get((&alice_custom_portfolio, asset_id, NFTId(1))),
            true
        );
        assert_eq!(
            PortfolioNFT::<TestStorage>::get((&alice_custom_portfolio, asset_id, NFTId(2))),
            true
        );
        assert_eq!(
            Owner::<TestStorage>::get(asset_id, NFTId(1)),
            Some(alice_custom_portfolio.clone().into())
        );
        assert_eq!(
            Owner::<TestStorage>::get(asset_id, NFTId(2)),
            Some(alice_custom_portfolio.into())
        );
    });
}

#[test]
fn move_more_funds() {
    ExtBuilder::default().build().execute_with(|| {
        let alice: User = User::new(Sr25519Keyring::Alice);
        let alice_default_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::Default,
        };
        let alice_custom_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::User(PortfolioNumber(1)),
        };
        let asset_id = create_and_issue_sample_asset(&alice);
        assert_eq!(
            PortfolioAssetBalances::<TestStorage>::get(&alice_default_portfolio, &asset_id),
            1_000_000_000
        );
        assert_ok!(Portfolio::create_portfolio(
            alice.origin(),
            PortfolioName(b"MyOwnPortfolio".to_vec())
        ));

        let funds = vec![
            Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: 1_000_000_000,
                },
                memo: None,
            },
            Fund {
                description: FundDescription::Fungible {
                    asset_id,
                    amount: 1_000_000_000,
                },
                memo: None,
            },
        ];
        assert_noop!(
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_default_portfolio,
                alice_custom_portfolio,
                funds,
            ),
            Error::NoDuplicateAssetsAllowed
        );
    });
}

#[test]
fn empty_fungible_move() {
    ExtBuilder::default().build().execute_with(|| {
        let alice: User = User::new(Sr25519Keyring::Alice);
        let alice_default_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::Default,
        };
        let alice_custom_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::User(PortfolioNumber(1)),
        };
        let asset_id = create_and_issue_sample_asset(&alice);
        assert_ok!(Portfolio::create_portfolio(
            alice.origin(),
            PortfolioName(b"MyOwnPortfolio".to_vec())
        ));

        let funds = vec![Fund {
            description: FundDescription::Fungible {
                asset_id,
                amount: 0,
            },
            memo: None,
        }];
        assert_noop!(
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_default_portfolio,
                alice_custom_portfolio,
                funds,
            ),
            Error::EmptyTransfer
        );
    });
}

#[test]
fn move_portfolio_funds_limits() {
    ExtBuilder::default().build().execute_with(|| {
        let alice: User = User::new(Sr25519Keyring::Alice);
        let alice_default_portfolio = PortfolioId::default_portfolio(alice.did);
        let alice_custom_portfolio = PortfolioId::user_portfolio(alice.did, PortfolioNumber(1));
        assert_ok!(Portfolio::create_portfolio(
            alice.origin(),
            PortfolioName(b"MyOwnPortfolio".to_vec())
        ));
        let move_funds = |funds: Vec<Fund>| {
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_default_portfolio.clone(),
                alice_custom_portfolio.clone(),
                funds,
            )
        };

        // More NFTs than `MaxNumberOfNFTsMoves`.
        let max_nfts = <TestStorage as pallet_portfolio::Config>::MaxNumberOfNFTsMoves::get();
        let ids = (1..=max_nfts as u64 + 1).map(NFTId).collect();
        let funds = vec![Fund {
            description: FundDescription::NonFungible(NFTs::new_unverified(
                AssetId::new([0; 16]),
                ids,
            )),
            memo: None,
        }];
        assert_noop!(move_funds(funds), Error::MaxNumberOfMovesExceeded);

        // More fungible funds than `MaxNumberOfFungibleMoves`.
        let max_fungible =
            <TestStorage as pallet_portfolio::Config>::MaxNumberOfFungibleMoves::get();
        let funds = (0..=max_fungible as u8)
            .map(|i| Fund {
                description: FundDescription::Fungible {
                    asset_id: AssetId::new([i; 16]),
                    amount: 1,
                },
                memo: None,
            })
            .collect();
        assert_noop!(move_funds(funds), Error::MaxNumberOfMovesExceeded);
    });
}

#[test]
fn empty_nft_move() {
    ExtBuilder::default().build().execute_with(|| {
        let alice: User = User::new(Sr25519Keyring::Alice);
        let alice_default_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::Default,
        };
        let alice_custom_portfolio = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::User(PortfolioNumber(1)),
        };
        let asset_id = create_and_issue_sample_asset(&alice);
        assert_ok!(Portfolio::create_portfolio(
            alice.origin(),
            PortfolioName(b"MyOwnPortfolio".to_vec())
        ));

        let funds = vec![Fund {
            description: FundDescription::NonFungible(NFTs::new_unverified(asset_id, Vec::new())),
            memo: None,
        }];
        assert_noop!(
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_default_portfolio,
                alice_custom_portfolio,
                funds,
            ),
            Error::EmptyTransfer
        );
    });
}

#[test]
fn pre_approve_portfolio() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let alice_default_portfolio = PortfolioId::default_portfolio(alice.did);
        let alice_user_porfolio = PortfolioId::user_portfolio(alice.did, PortfolioNumber(1));
        Portfolio::create_portfolio(alice.origin(), b"AliceUserPortfolio".into()).unwrap();

        let asset_id = AssetId::new([0; 16]);

        // Alice opts in to mandatory receiver affirmation so pre-approval is exercised.
        assert_ok!(Settlement::set_mandatory_receiver_affirmation(
            alice.origin(),
            AffirmationRequirement::Required
        ));

        Portfolio::pre_approve_portfolio(alice.origin(), asset_id, alice_default_portfolio.clone())
            .unwrap();

        assert!(PreApprovedPortfolios::<TestStorage>::get(
            &alice_default_portfolio,
            asset_id
        ));
        assert!(!PreApprovedPortfolios::<TestStorage>::get(
            &alice_user_porfolio,
            asset_id
        ));
        assert!(!Portfolio::skip_portfolio_affirmation(
            &alice_user_porfolio,
            &asset_id
        ));
        assert!(Portfolio::skip_portfolio_affirmation(
            &alice_default_portfolio,
            &asset_id
        ));
    });
}

#[test]
fn delete_portfolio_clears_pre_approvals() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let alice_user_porfolio = PortfolioId::user_portfolio(alice.did, PortfolioNumber(1));
        Portfolio::create_portfolio(alice.origin(), b"AliceUserPortfolio".into()).unwrap();

        let asset_a = AssetId::new([0; 16]);
        let asset_b = AssetId::new([1; 16]);
        for asset_id in [asset_a, asset_b] {
            assert_ok!(Portfolio::pre_approve_portfolio(
                alice.origin(),
                asset_id,
                alice_user_porfolio.clone()
            ));
        }
        assert_eq!(
            PreApprovedPortfolios::<TestStorage>::iter_prefix(&alice_user_porfolio).count(),
            2
        );

        assert_ok!(Portfolio::delete_portfolio(
            alice.origin(),
            PortfolioNumber(1)
        ));

        assert_eq!(
            PreApprovedPortfolios::<TestStorage>::iter_prefix(&alice_user_porfolio).count(),
            0
        );
    });
}

#[test]
fn remove_portfolio_pre_approval() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let alice_default_portfolio = PortfolioId::default_portfolio(alice.did);
        let alice_user_porfolio = PortfolioId::user_portfolio(alice.did, PortfolioNumber(1));
        Portfolio::create_portfolio(alice.origin(), b"AliceUserPortfolio".into()).unwrap();

        let asset_id = AssetId::new([0; 16]);

        // Alice opts in to mandatory receiver affirmation so pre-approval is exercised.
        assert_ok!(Settlement::set_mandatory_receiver_affirmation(
            alice.origin(),
            AffirmationRequirement::Required
        ));

        Portfolio::pre_approve_portfolio(alice.origin(), asset_id, alice_default_portfolio.clone())
            .unwrap();
        Portfolio::remove_portfolio_pre_approval(
            alice.origin(),
            asset_id,
            alice_default_portfolio.clone(),
        )
        .unwrap();

        assert!(!PreApprovedPortfolios::<TestStorage>::get(
            &alice_default_portfolio,
            asset_id
        ));
        assert!(!PreApprovedPortfolios::<TestStorage>::get(
            &alice_user_porfolio,
            asset_id
        ));
        assert!(!Portfolio::skip_portfolio_affirmation(
            &alice_user_porfolio,
            &asset_id
        ));
        assert!(!Portfolio::skip_portfolio_affirmation(
            &alice_default_portfolio,
            &asset_id
        ));
    });
}

#[test]
fn unauthorized_custodian_pre_approval() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let bob = User::new(Sr25519Keyring::Bob);
        let eve = User::new(Sr25519Keyring::Eve);
        let alice_user_porfolio = PortfolioId::user_portfolio(alice.did, PortfolioNumber(1));
        Portfolio::create_portfolio(alice.origin(), b"AliceUserPortfolio".into()).unwrap();

        let asset_id = AssetId::new([0; 16]);
        assert_noop!(
            Portfolio::pre_approve_portfolio(bob.origin(), asset_id, alice_user_porfolio.clone()),
            Error::UnauthorizedCustodian
        );

        set_custodian_ok(alice, bob, alice_user_porfolio.clone());

        assert_noop!(
            Portfolio::pre_approve_portfolio(eve.origin(), asset_id, alice_user_porfolio.clone()),
            Error::UnauthorizedCustodian
        );

        assert_ok!(Portfolio::pre_approve_portfolio(
            bob.origin(),
            asset_id,
            alice_user_porfolio
        ),);
    });
}

#[test]
fn create_custody_portfolio_missing_owners_permission() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let alice = User::new(Sr25519Keyring::Alice);
        let portfolio_name = PortfolioName("AliceOwnsBobControls".as_bytes().to_vec());

        assert_noop!(
            Portfolio::create_custody_portfolio(bob.origin(), alice.did, portfolio_name),
            Error::MissingOwnersPermission
        );
        assert_eq!(
            AllowedCustodians::<TestStorage>::get(alice.did, bob.did),
            false
        );
    });
}

#[test]
fn create_custody_portfolio() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let alice = User::new(Sr25519Keyring::Alice);
        let portfolio_number = PortfolioNumber(1);
        let portfolio_name = PortfolioName("AliceOwnsBobControls".as_bytes().to_vec());
        let portfolio_id = PortfolioId {
            did: alice.did,
            kind: PortfolioKind::User(portfolio_number),
        };

        assert_ok!(Portfolio::allow_identity_to_create_portfolios(
            alice.origin(),
            bob.did
        ));
        // Asserts storage has been updated
        assert_eq!(
            AllowedCustodians::<TestStorage>::get(alice.did, bob.did),
            true
        );

        assert_ok!(Portfolio::create_custody_portfolio(
            bob.origin(),
            alice.did,
            portfolio_name.clone()
        ));
        // Asserts storage has been updated
        assert_eq!(
            Portfolios::<TestStorage>::get(alice.did, portfolio_number),
            Some(portfolio_name)
        );
        assert_eq!(
            PortfolioCustodian::<TestStorage>::get(portfolio_id),
            Some(bob.did)
        );
    });
}

#[test]
fn create_custody_portfolio_revoke_permission() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let alice = User::new(Sr25519Keyring::Alice);
        let portfolio_name = PortfolioName("AliceOwnsBobControls".as_bytes().to_vec());

        assert_ok!(Portfolio::allow_identity_to_create_portfolios(
            alice.origin(),
            bob.did
        ));
        assert_ok!(Portfolio::create_custody_portfolio(
            bob.origin(),
            alice.did,
            portfolio_name.clone()
        ));
        assert_ok!(Portfolio::revoke_create_portfolios_permission(
            alice.origin(),
            bob.did
        ));
        // Asserts storage has been updated
        assert_eq!(
            AllowedCustodians::<TestStorage>::get(alice.did, bob.did),
            false
        );

        assert_noop!(
            Portfolio::create_custody_portfolio(bob.origin(), alice.did, portfolio_name),
            Error::MissingOwnersPermission
        );
    });
}

#[test]
fn allow_identity_to_create_portfolios_not_allowed() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);

        assert_noop!(
            Portfolio::allow_identity_to_create_portfolios(alice.origin(), alice.did),
            Error::SelfAdditionNotAllowed
        );
    });
}

#[test]
fn assign_custody_of_default_portfolio() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let alice = User::new(Sr25519Keyring::Alice);
        let portfolio_id = PortfolioId::new(alice.did, PortfolioKind::Default);

        let auth_id = Identity::add_auth(
            alice.did,
            Signatory::from(bob.did),
            AuthorizationData::PortfolioCustody(portfolio_id),
            None,
        )
        .unwrap();

        assert_noop!(
            Portfolio::accept_portfolio_custody(bob.origin(), auth_id),
            Error::DefaultPortfoliosCannotHaveCustodians
        );
    });
}

/// A pending custody authorization can't be accepted after the portfolio has been deleted.
#[test]
fn accept_custody_of_deleted_portfolio() {
    ExtBuilder::default().build().execute_with(|| {
        let (owner, num) = create_portfolio();
        let bob = User::new(Sr25519Keyring::Bob);
        let portfolio_id = PortfolioId::user_portfolio(owner.did, num);

        let auth_id = Identity::add_auth(
            owner.did,
            Signatory::from(bob.did),
            AuthorizationData::PortfolioCustody(portfolio_id.clone()),
            None,
        )
        .unwrap();
        assert_ok!(Portfolio::delete_portfolio(owner.origin(), num));

        assert_noop!(
            Portfolio::accept_portfolio_custody(bob.origin(), auth_id),
            Error::PortfolioDoesNotExist
        );
        assert_eq!(PortfolioCustodian::<TestStorage>::get(&portfolio_id), None);
        assert!(!PortfoliosInCustody::<TestStorage>::get(
            &bob.did,
            &portfolio_id
        ));
    });
}

#[test]
fn move_funds_from_frozen_portfolio() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let asset_id = create_and_issue_sample_asset(&alice);
        let alice_default_portfolio = PortfolioId::default_portfolio(alice.did);
        let alice_user_portfolio = PortfolioId::user_portfolio(alice.did, PortfolioNumber(1));
        Portfolio::create_portfolio(alice.origin(), b"AliceUserPortfolio".into()).unwrap();

        assert_ok!(Asset::set_holder_frozen(
            alice.origin(),
            alice_default_portfolio.clone().into(),
            asset_id,
            true,
        ));

        assert_noop!(
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_default_portfolio,
                alice_user_portfolio,
                vec![Fund {
                    description: FundDescription::Fungible {
                        asset_id,
                        amount: 100,
                    },
                    memo: None,
                }]
            ),
            Error::PortfolioIsFrozen
        );
    });
}

#[test]
fn move_after_partial_freeze() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let asset_id = create_and_issue_sample_asset(&alice);
        let alice_default_portfolio = PortfolioId::default_portfolio(alice.did);
        let alice_user_portfolio = PortfolioId::user_portfolio(alice.did, PortfolioNumber(1));
        Portfolio::create_portfolio(alice.origin(), b"AliceUserPortfolio".into()).unwrap();

        assert_ok!(Asset::freeze_partial_tokens(
            alice.origin(),
            asset_id,
            alice_default_portfolio.clone().into(),
            ISSUE_AMOUNT - 200,
        ));

        assert_noop!(
            Portfolio::move_portfolio_funds(
                alice.origin(),
                alice_default_portfolio,
                alice_user_portfolio,
                vec![Fund {
                    description: FundDescription::Fungible {
                        asset_id,
                        amount: 201,
                    },
                    memo: None,
                }]
            ),
            Error::InsufficientPortfolioBalance
        );
    });
}

#[test]
fn restricted_secondary_key_cannot_quit_unscoped_portfolio_custody() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let charlie = User::new_with(bob.did, Sr25519Keyring::Charlie);
        let (alice, alice_portfolio_num) = create_portfolio();
        let alice_portfolio = PortfolioId::user_portfolio(alice.did, alice_portfolio_num);

        // Alice gives custody of her portfolio to bob.
        set_custodian_ok(alice, bob, alice_portfolio.clone());

        // Charlie is added as a restricted secondary key for Bob's custodian account.
        let mut permissions = Permissions::empty();
        permissions.extrinsic = ExtrinsicPermissions::these([PalletPermissions::new(
            "Portfolio".into(),
            SubsetRestriction::elems(["quit_portfolio_custody".into()]),
        )]);
        add_secondary_key_with_perms(bob.did, charlie.acc(), permissions);

        pallet_permissions::StoreCallMetadata::<TestStorage>::set_call_metadata(
            "Portfolio".into(),
            "quit_portfolio_custody".into(),
        );
        assert_noop!(
            Portfolio::quit_portfolio_custody(charlie.origin(), alice_portfolio),
            Error::SecondaryKeyNotAuthorizedForPortfolio
        );
    });
}
