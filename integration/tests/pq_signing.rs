//! PQC POC: transactions signed with post-quantum keys, against a live node.
//!
//! Needs a node built from Polymesh branch `pqc-multisignature-poc`, whose runtime `Signature`
//! is `polymesh_signatures::MultiSignature` (polymesh-api branch `pqc-multisignature-poc`).
//! Older nodes reject these transactions: they cannot decode the post-quantum
//! `MultiSignature` variants (codec index 200+).  Needs `polymesh-api`'s `experimental_pqc`
//! feature.
#[cfg(feature = "current_release")]
mod pq_signing_tests {
    use anyhow::Result;

    use integration::*;
    use std::sync::Arc;

    use polymesh_api::client::signatures::{ml_dsa65, HybridPair};
    use polymesh_api::client::{
        AccountId, KeypairSigner, MultiPublicKey, MultiSignature, Signer, UpgradedPqPair,
    };
    use sp_core::Pair as _;
    use polymesh_api::types::polymesh_primitives::{
        authorization::AuthorizationData,
        secondary_key::{KeyRecord, Signatory},
    };

    async fn free_balance(tester: &PolymeshTester, who: AccountId) -> Result<u128> {
        Ok(tester.api.query().system().account(who).await?.data.free)
    }

    /// Signs with an inner signer, then flips one bit of the ML-DSA-65 signature.
    struct TamperingSigner(AccountSigner);

    #[async_trait::async_trait]
    impl Signer for TamperingSigner {
        fn account(&self) -> AccountId {
            self.0.account()
        }

        async fn sign(&self, msg: &[u8]) -> polymesh_api::client::Result<MultiSignature> {
            let mut sig = self.0.sign(msg).await?;
            if let MultiSignature::MlDsa65(s) = &mut sig {
                s.signature.0[0] ^= 1;
            }
            Ok(sig)
        }
    }

    /// An identity whose primary key is a post-quantum key sends and receives POLYX.
    #[tokio::test]
    #[test_log::test]
    async fn pq_primary_key_transfers_polyx() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut pq = tester.pq_user("PqPrimary").await?;
        let mut users = tester.users(&["PqPeer"]).await?;
        let peer = &mut users[0];

        assert!(pq.sign(b"check").await?.is_post_quantum());
        assert_eq!(
            tester.key_records(pq.account()).await?,
            Some(KeyRecord::PrimaryKey(pq.did.expect("did")))
        );

        // PQ -> sr25519.
        let peer_before = free_balance(&tester, peer.account()).await?;
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), 7 * ONE_POLYX, None)?
            .submit_and_watch(&mut pq)
            .await?
            .ok()
            .await?;
        assert_eq!(
            free_balance(&tester, peer.account()).await?,
            peer_before + 7 * ONE_POLYX
        );

        // sr25519 -> PQ, then a second PQ transaction (nonce handling).
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(pq.account().into(), 3 * ONE_POLYX, None)?
            .submit_and_watch(peer)
            .await?
            .ok()
            .await?;
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut pq)
            .await?
            .ok()
            .await?;
        Ok(())
    }

    /// A post-quantum key joins an existing identity as a secondary key using only
    /// transaction signing (`add_authorization` + `join_identity_as_key`), then uses it.
    #[tokio::test]
    #[test_log::test]
    async fn pq_key_joins_identity_as_secondary_key() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut users = tester.users(&["PqOwner"]).await?;
        let owner = &mut users[0];
        let mut sk =
            AccountSigner::from_string_ml_dsa65(&format!("//{}_PqSecondary", tester.get_seed()))?;

        // The new key needs POLYX to pay for `join_identity_as_key`.
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(sk.account().into(), 100 * ONE_POLYX, None)?
            .submit_and_watch(owner)
            .await?
            .ok()
            .await?;

        let mut res = tester
            .api
            .call()
            .identity()
            .add_authorization(
                Signatory::Account(sk.account()),
                AuthorizationData::JoinIdentity(PermissionsBuilder::whole().build()),
                None,
            )?
            .submit_and_watch(owner)
            .await?;
        res.ok().await?;
        let auth_id = get_auth_id(&mut res)
            .await?
            .expect("AuthorizationAdded event");

        // Accept with an ML-DSA-65 signed transaction.
        tester
            .api
            .call()
            .identity()
            .join_identity_as_key(auth_id)?
            .submit_and_watch(&mut sk)
            .await?
            .ok()
            .await?;
        assert_eq!(
            tester.key_records(sk.account()).await?,
            Some(KeyRecord::SecondaryKey(owner.did.expect("did")))
        );

        // The PQ secondary key can act for the identity.
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(owner.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut sk)
            .await?
            .ok()
            .await?;
        Ok(())
    }

    /// The node rejects a post-quantum transaction whose signature was altered.
    #[tokio::test]
    #[test_log::test]
    async fn tampered_pq_signature_is_rejected() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let pq = tester.pq_user("PqTamper").await?;
        let mut users = tester.users(&["PqTamperPeer"]).await?;
        let peer = &users[0];

        let mut bad = TamperingSigner(pq.primary_key.clone());
        let res = tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut bad)
            .await;
        assert!(res.is_err(), "tampered PQ signature must be rejected");
        users.clear();
        Ok(())
    }

    /// An identity rotates its primary key from sr25519 to ML-DSA-65 using only transaction
    /// signing: the sr25519 primary key adds a `RotatePrimaryKey` authorization for the
    /// post-quantum account, which accepts it with `accept_primary_key`.
    #[tokio::test]
    #[test_log::test]
    async fn rotate_primary_key_from_sr25519_to_ml_dsa65() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut users = tester.users(&["PqRotateOwner"]).await?;
        let owner = &mut users[0];
        let did = owner.did.expect("did");
        let old_key = owner.account();
        let mut pq =
            AccountSigner::from_string_ml_dsa65(&format!("//{}_PqRotateKey", tester.get_seed()))?;

        // The new key pays for `accept_primary_key`.
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(pq.account().into(), 100 * ONE_POLYX, None)?
            .submit_and_watch(owner)
            .await?
            .ok()
            .await?;

        // 1. The sr25519 primary key authorizes the rotation.
        let mut res = tester
            .api
            .call()
            .identity()
            .add_authorization(
                Signatory::Account(pq.account()),
                AuthorizationData::RotatePrimaryKey,
                None,
            )?
            .submit_and_watch(owner)
            .await?;
        res.ok().await?;
        let auth_id = get_auth_id(&mut res)
            .await?
            .expect("AuthorizationAdded event");

        // 2. The ML-DSA-65 key accepts it.
        tester
            .api
            .call()
            .identity()
            .accept_primary_key(auth_id)?
            .submit_and_watch(&mut pq)
            .await?
            .ok()
            .await?;
        assert_eq!(
            tester.key_records(pq.account()).await?,
            Some(KeyRecord::PrimaryKey(did))
        );
        assert_eq!(tester.key_records(old_key).await?, None);

        // The new primary key acts for the identity.
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(old_key.into(), ONE_POLYX, None)?
            .submit_and_watch(&mut pq)
            .await?
            .ok()
            .await?;
        users.clear();
        Ok(())
    }

    /// A classical (sr25519) account upgrades in place to a hybrid key (its own sr25519 key +
    /// ML-DSA-65): it keeps its account id and identity, signs with the hybrid key afterwards
    /// (the chain takes the key from its registry), and the chain rejects its classical
    /// signatures from then on.
    #[tokio::test]
    #[test_log::test]
    async fn classical_account_upgrades_to_hybrid_in_place() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut user = tester.user("PqUpgrade").await?;
        let mut users = tester.users(&["PqUpgradePeer"]).await?;
        let peer = &users[0];
        let did = user.did.expect("did");

        // The same sr25519 key the tester derived for the user.
        let ec = sp_core::sr25519::Pair::from_string(
            &format!("//{}_PqUpgrade", tester.get_seed()),
            None,
        )?;
        let pq = ml_dsa65::Pair::from_string(
            &format!("//{}_PqUpgradePq", tester.get_seed()),
            None,
        )?;
        let pair = HybridPair::new(Arc::new(ec), Arc::new(pq));
        assert_eq!(pair.account_id(), user.account());

        // 1. Register the hybrid key: signed by the classical key, with a PQ proof.
        tester
            .api
            .call()
            .identity()
            .register_signing_key(
                MultiPublicKey::from(pair.key().clone()),
                Some(pair.upgrade_proof()),
            )?
            .submit_and_watch(&mut user)
            .await?
            .ok()
            .await?;

        // 2. Classical signatures are rejected now.
        let res = tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut user)
            .await;
        assert!(res.is_err(), "classical signature after upgrade must be rejected");

        // 3. The hybrid key signs for the same account and identity.
        assert!(matches!(
            KeypairSigner::sign(&pair, b"m"),
            MultiSignature::Hybrid(_)
        ));
        let mut hybrid = AccountSigner::new(pair);
        assert_eq!(hybrid.account(), user.account());
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut hybrid)
            .await?
            .ok()
            .await?;
        assert_eq!(
            tester.key_records(user.account()).await?,
            Some(KeyRecord::PrimaryKey(did))
        );
        users.clear();
        Ok(())
    }

    /// A classical (sr25519) account upgrades in place to a single ML-DSA-65 key: same as the
    /// hybrid upgrade, but the classical key no longer signs at all.
    #[tokio::test]
    #[test_log::test]
    async fn classical_account_upgrades_to_single_pq_key_in_place() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut user = tester.user("PqUpgradeSingle").await?;
        let mut users = tester.users(&["PqUpgradeSinglePeer"]).await?;
        let peer = &users[0];
        let did = user.did.expect("did");
        let account = user.account();

        let pq = ml_dsa65::Pair::from_string(
            &format!("//{}_PqUpgradeSinglePq", tester.get_seed()),
            None,
        )?;
        tester
            .api
            .call()
            .identity()
            .register_signing_key(
                MultiPublicKey::from(sp_core::Pair::public(&pq)),
                Some(pq.upgrade_proof(&account.into())),
            )?
            .submit_and_watch(&mut user)
            .await?
            .ok()
            .await?;

        let res = tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut user)
            .await;
        assert!(res.is_err(), "classical signature after upgrade must be rejected");

        let mut upgraded = AccountSigner::new(UpgradedPqPair { pair: pq, account });
        assert_eq!(upgraded.account(), account);
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut upgraded)
            .await?
            .ok()
            .await?;
        assert_eq!(
            tester.key_records(account).await?,
            Some(KeyRecord::PrimaryKey(did))
        );
        users.clear();
        Ok(())
    }
}
