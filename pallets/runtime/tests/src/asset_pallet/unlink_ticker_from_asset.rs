use frame_support::{assert_noop, assert_ok};
use sp_keyring::Sr25519Keyring;

use pallet_asset::{
    AssetIdTicker, TickerAssetId, TickerConfig, TickersOwnedByUser, UniqueTickerRegistration,
};
use polymesh_primitives::agent::AgentGroup;
use polymesh_primitives::{AuthorizationData, Signatory, Ticker};

use crate::asset_test::set_timestamp;
use crate::storage::User;
use crate::{ExtBuilder, TestStorage};

type Asset = pallet_asset::Pallet<TestStorage>;
type AssetError = pallet_asset::Error<TestStorage>;
type ExternalAgents = pallet_external_agents::Pallet<TestStorage>;
type ExternalAgentsError = pallet_external_agents::Error<TestStorage>;
type Identity = pallet_identity::Pallet<TestStorage>;

#[test]
fn unlink_ticker_from_asset_id_successfully() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let asset_id = Asset::generate_asset_id(alice.acc(), false);
        let ticker: Ticker = Ticker::from_slice_truncated(b"TICKER");

        assert_ok!(Asset::register_unique_ticker(alice.origin(), ticker,));

        assert_ok!(Asset::create_asset(
            alice.origin(),
            b"MyAsset".into(),
            true,
            Default::default(),
            Vec::new(),
            None,
        ));

        assert_ok!(Asset::link_ticker_to_asset_id(
            alice.origin(),
            ticker,
            asset_id
        ));

        assert_ok!(Asset::unlink_ticker_from_asset_id(
            alice.origin(),
            ticker,
            asset_id
        ));

        assert_eq!(TickerAssetId::<TestStorage>::get(ticker), None);
        assert_eq!(AssetIdTicker::<TestStorage>::get(asset_id), None);
        // Alice keeps the registration, with a fresh expiry.
        let ticker_registration = UniqueTickerRegistration::<TestStorage>::get(ticker).unwrap();
        assert_eq!(ticker_registration.owner, alice.did);
        let expected_expiry = TickerConfig::<TestStorage>::get()
            .registration_length
            .map(|x| pallet_timestamp::Pallet::<TestStorage>::get() + x);
        assert!(expected_expiry.is_some());
        assert_eq!(ticker_registration.expiry, expected_expiry);
        assert_eq!(
            TickersOwnedByUser::<TestStorage>::get(alice.did, ticker),
            true
        );
    });
}

#[test]
fn unlinked_ticker_cannot_be_taken_by_others_before_expiry() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let bob = User::new(Sr25519Keyring::Bob);
        let asset_id = Asset::generate_asset_id(alice.acc(), false);
        let ticker: Ticker = Ticker::from_slice_truncated(b"TICKER");

        assert_ok!(Asset::register_unique_ticker(alice.origin(), ticker));
        assert_ok!(Asset::create_asset(
            alice.origin(),
            b"MyAsset".into(),
            true,
            Default::default(),
            Vec::new(),
            None,
        ));
        assert_ok!(Asset::link_ticker_to_asset_id(
            alice.origin(),
            ticker,
            asset_id
        ));
        assert_ok!(Asset::unlink_ticker_from_asset_id(
            alice.origin(),
            ticker,
            asset_id
        ));

        assert_noop!(
            Asset::register_unique_ticker(bob.origin(), ticker),
            AssetError::TickerAlreadyRegistered
        );

        // Once the fresh registration expires, the ticker is free again.
        let expiry = UniqueTickerRegistration::<TestStorage>::get(ticker)
            .unwrap()
            .expiry
            .unwrap();
        set_timestamp(expiry + 1);
        assert_ok!(Asset::register_unique_ticker(bob.origin(), ticker));
        assert_eq!(
            UniqueTickerRegistration::<TestStorage>::get(ticker)
                .unwrap()
                .owner,
            bob.did
        );
    });
}

#[test]
fn unlink_ticker_from_asset_id_unauthorized_agent() {
    ExtBuilder::default().build().execute_with(|| {
        let dave = User::new(Sr25519Keyring::Dave);
        let alice = User::new(Sr25519Keyring::Alice);
        let asset_id = Asset::generate_asset_id(alice.acc(), false);
        let ticker: Ticker = Ticker::from_slice_truncated(b"TICKER");

        assert_ok!(Asset::register_unique_ticker(alice.origin(), ticker,));

        assert_ok!(Asset::create_asset(
            alice.origin(),
            b"MyAsset".into(),
            true,
            Default::default(),
            Vec::new(),
            None,
        ));

        assert_ok!(Asset::link_ticker_to_asset_id(
            alice.origin(),
            ticker,
            asset_id
        ));

        assert_noop!(
            Asset::unlink_ticker_from_asset_id(dave.origin(), ticker, asset_id),
            ExternalAgentsError::UnauthorizedAgent
        );
    });
}

#[test]
fn unlink_ticker_from_asset_id_ticker_registration_not_found() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let asset_id = Asset::generate_asset_id(alice.acc(), false);
        let ticker: Ticker = Ticker::from_slice_truncated(b"TICKER");
        let ticker_1: Ticker = Ticker::from_slice_truncated(b"TICKER1");

        assert_ok!(Asset::register_unique_ticker(alice.origin(), ticker,));

        assert_ok!(Asset::create_asset(
            alice.origin(),
            b"MyAsset".into(),
            true,
            Default::default(),
            Vec::new(),
            None,
        ));

        assert_ok!(Asset::link_ticker_to_asset_id(
            alice.origin(),
            ticker,
            asset_id
        ));

        assert_noop!(
            Asset::unlink_ticker_from_asset_id(alice.origin(), ticker_1, asset_id),
            AssetError::TickerRegistrationNotFound
        );
    });
}

#[test]
fn unlink_ticker_from_asset_id_ticker_not_registered_to_caller() {
    ExtBuilder::default().build().execute_with(|| {
        let bob = User::new(Sr25519Keyring::Bob);
        let alice = User::new(Sr25519Keyring::Alice);
        let asset_id = Asset::generate_asset_id(alice.acc(), false);
        let ticker: Ticker = Ticker::from_slice_truncated(b"TICKER");

        assert_ok!(Asset::register_unique_ticker(alice.origin(), ticker,));

        assert_ok!(Asset::create_asset(
            alice.origin(),
            b"MyAsset".into(),
            true,
            Default::default(),
            Vec::new(),
            None,
        ));

        assert_ok!(Asset::link_ticker_to_asset_id(
            alice.origin(),
            ticker,
            asset_id
        ));

        let auth_id = Identity::add_auth(
            alice.did,
            Signatory::from(bob.did),
            AuthorizationData::BecomeAgent(asset_id, AgentGroup::Full),
            None,
        )
        .unwrap();
        assert_ok!(ExternalAgents::accept_become_agent(bob.origin(), auth_id));

        assert_noop!(
            Asset::unlink_ticker_from_asset_id(bob.origin(), ticker, asset_id),
            AssetError::TickerNotRegisteredToCaller
        );
    });
}

#[test]
fn unlink_ticker_from_asset_id_ticker_not_linked() {
    ExtBuilder::default().build().execute_with(|| {
        let alice = User::new(Sr25519Keyring::Alice);
        let asset_id = Asset::generate_asset_id(alice.acc(), false);
        let ticker: Ticker = Ticker::from_slice_truncated(b"TICKER");
        let ticker_1: Ticker = Ticker::from_slice_truncated(b"TICKER1");

        assert_ok!(Asset::register_unique_ticker(alice.origin(), ticker,));
        assert_ok!(Asset::register_unique_ticker(alice.origin(), ticker_1,));

        assert_ok!(Asset::create_asset(
            alice.origin(),
            b"MyAsset".into(),
            true,
            Default::default(),
            Vec::new(),
            None,
        ));

        assert_ok!(Asset::link_ticker_to_asset_id(
            alice.origin(),
            ticker,
            asset_id
        ));

        assert_noop!(
            Asset::unlink_ticker_from_asset_id(alice.origin(), ticker_1, asset_id),
            AssetError::TickerIsNotLinkedToTheAsset
        );
    });
}
