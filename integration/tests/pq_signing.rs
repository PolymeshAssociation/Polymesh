//! PQC POC: transactions signed with post-quantum keys, against a live node.
//!
//! Needs a node built from Polymesh branch `pqc-multisignature-poc`, whose runtime `Signature`
//! is Substrate's `sp_runtime::pq::PqMultiSignature` (classical variants 0-3, ML-DSA-65 5,
//! ML-DSA-87 6, hybrid 9), with `frame_system`'s account-key registry
//! (`system.upgrade_account_key`, `system.register_account_key`).  Older nodes reject these
//! transactions.  Needs `polymesh-api`'s `experimental_pqc` feature.
#[cfg(feature = "current_release")]
mod pq_signing_tests {
    use anyhow::Result;

    use integration::*;

    use polymesh_api::client::{
        ml_dsa65, AccountId, HybridPair, KeypairSigner, MultiSignature, PqMultiSigner, Signer,
        UpgradedPqPair,
    };
    use polymesh_api::types::polymesh_primitives::{
        authorization::AuthorizationData,
        secondary_key::{KeyRecord, Signatory},
    };
    use sp_core::Pair as _;

    /// The deposit held for a registered account key (`AccountKeyDeposit` in the runtime).
    const ACCOUNT_KEY_DEPOSIT: u128 = 10 * ONE_POLYX;

    async fn free_balance(tester: &PolymeshTester, who: AccountId) -> Result<u128> {
        Ok(tester.api.query().system().account(who).await?.data.free)
    }

    async fn reserved_balance(tester: &PolymeshTester, who: AccountId) -> Result<u128> {
        Ok(tester
            .api
            .query()
            .system()
            .account(who)
            .await?
            .data
            .reserved)
    }

    async fn account_key(tester: &PolymeshTester, who: AccountId) -> Result<Option<PqMultiSigner>> {
        Ok(tester.api.query().system().account_keys(who).await?)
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

        assert!(pq.sign(b"check").await?.pq_crypto_id().is_some());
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

    /// A native post-quantum account registers its key (holding the deposit); after that its
    /// signatures can leave the key out.
    #[tokio::test]
    #[test_log::test]
    async fn native_pq_account_registers_its_key() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut pq = tester.pq_user("PqRegister").await?;
        let mut users = tester.users(&["PqRegisterPeer"]).await?;
        let peer = &users[0];
        let account = pq.account();
        let pair = <ml_dsa65::Pair as KeypairSigner>::from_string(
            &format!("//{}_PqRegister", tester.get_seed()),
            None,
        )?;
        let key = PqMultiSigner::from(pair.public());
        assert_eq!(KeypairSigner::account(&pair), account);
        assert_eq!(account_key(&tester, account).await?, None);
        let reserved = reserved_balance(&tester, account).await?;

        tester
            .api
            .call()
            .system()
            .register_account_key(key.clone())?
            .submit_and_watch(&mut pq)
            .await?
            .ok()
            .await?;
        assert_eq!(account_key(&tester, account).await?, Some(key));
        assert_eq!(
            reserved_balance(&tester, account).await?,
            reserved + ACCOUNT_KEY_DEPOSIT
        );

        // Signatures without the key (the chain takes it from its registry).
        let mut keyless = AccountSigner::new(UpgradedPqPair { pair, account });
        match keyless.sign(b"m").await? {
            MultiSignature::MlDsa65(s) => assert!(s.public.is_none()),
            other => panic!("expected ML-DSA-65, got {other:?}"),
        }
        tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut keyless)
            .await?
            .ok()
            .await?;
        users.clear();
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
    /// ML-DSA-65): it keeps its account id and identity, holds the deposit, signs with the
    /// hybrid key afterwards (the chain takes the key from its registry), and the chain rejects
    /// its classical signatures from then on.
    #[tokio::test]
    #[test_log::test]
    async fn classical_account_upgrades_to_hybrid_in_place() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut user = tester.user("PqUpgrade").await?;
        let mut users = tester.users(&["PqUpgradePeer"]).await?;
        let peer = &users[0];
        let did = user.did.expect("did");
        let account = user.account();

        // The same sr25519 key the tester derived for the user.
        let ec = <sp_core::sr25519::Pair as KeypairSigner>::from_string(
            &format!("//{}_PqUpgrade", tester.get_seed()),
            None,
        )?;
        let pq = <ml_dsa65::Pair as KeypairSigner>::from_string(
            &format!("//{}_PqUpgradePq", tester.get_seed()),
            None,
        )?;
        let pair = HybridPair::new(ec, pq);
        assert_eq!(KeypairSigner::account(&pair), account);
        let reserved = reserved_balance(&tester, account).await?;

        // 1. Upgrade: signed by the classical key, with a PQ proof of possession.
        tester
            .api
            .call()
            .system()
            .upgrade_account_key(pair.signer(), pair.upgrade_proof())?
            .submit_and_watch(&mut user)
            .await?
            .ok()
            .await?;
        assert_eq!(account_key(&tester, account).await?, Some(pair.signer()));
        assert_eq!(
            reserved_balance(&tester, account).await?,
            reserved + ACCOUNT_KEY_DEPOSIT
        );

        // 2. Classical signatures are rejected now.
        let res = tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut user)
            .await;
        assert!(
            res.is_err(),
            "classical signature after upgrade must be rejected"
        );

        // 3. The hybrid key signs for the same account and identity.
        assert!(matches!(
            KeypairSigner::sign(&pair, b"m"),
            MultiSignature::Hybrid(_)
        ));
        let mut hybrid = AccountSigner::new(pair);
        assert_eq!(hybrid.account(), account);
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
            tester.key_records(account).await?,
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

        let pq = <ml_dsa65::Pair as KeypairSigner>::from_string(
            &format!("//{}_PqUpgradeSinglePq", tester.get_seed()),
            None,
        )?;
        let upgraded = UpgradedPqPair { pair: pq, account };
        tester
            .api
            .call()
            .system()
            .upgrade_account_key(upgraded.signer(), upgraded.upgrade_proof())?
            .submit_and_watch(&mut user)
            .await?
            .ok()
            .await?;
        assert_eq!(
            account_key(&tester, account).await?,
            Some(upgraded.signer())
        );

        let res = tester
            .api
            .call()
            .balances()
            .transfer_with_memo(peer.account().into(), ONE_POLYX, None)?
            .submit_and_watch(&mut user)
            .await;
        assert!(
            res.is_err(),
            "classical signature after upgrade must be rejected"
        );

        let mut upgraded = AccountSigner::new(upgraded);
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
