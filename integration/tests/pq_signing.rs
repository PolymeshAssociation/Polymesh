//! PQC POC: transactions signed with post-quantum (ML-DSA-65) keys, against a live node.
//!
//! Needs a node built from Polymesh branch `pqc-user-keys-poc`, whose runtime `Signature` is
//! `polymesh_signatures::MultiSignature` (polymesh-api branch `polymesh-signatures`).  Older
//! nodes reject these transactions: they cannot decode `MultiSignature` variant 200.
#[cfg(feature = "current_release")]
mod pq_signing_tests {
    use anyhow::Result;

    use integration::*;
    use polymesh_api::client::{AccountId, MultiSignature, Signer};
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
}
