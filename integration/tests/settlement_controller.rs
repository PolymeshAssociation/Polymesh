//! Settlement controllers: instruction rejection by an agent of one of its assets.
#[cfg(feature = "current_release")]
mod settlement_controller_tests {
    use std::collections::BTreeSet;

    use anyhow::Result;

    use integration::*;
    use polymesh_api::client::ExtrinsicResult;
    use polymesh_api::types::polymesh_primitives::{
        asset::AssetHolder,
        identity_id::{PortfolioId, PortfolioKind},
        settlement::{AssetCount, InstructionId, InstructionStatus, Leg, SettlementType},
    };

    fn holder(user: &User) -> AssetHolder {
        AssetHolder::Portfolio(PortfolioId {
            did: user.did.expect("did"),
            kind: PortfolioKind::Default,
        })
    }

    /// Creates an asset controlled by `controller`, and a pending instruction transferring it from
    /// `sender` to `receiver`. The `controller` is not a party of the instruction.
    async fn setup_pending_instruction(
        tester: &PolymeshTester,
        controller: &mut User,
        sender: &mut User,
        receiver: &User,
        asset_name: &str,
    ) -> Result<(AssetId, InstructionId)> {
        let mut helper =
            AssetHelper::new(&tester.api, controller, asset_name, 10_000, BTreeSet::new()).await?;
        helper.fund_investors(&mut [&mut *sender], 1_000).await?;

        // `SettleManual` keeps the instruction pending after all parties have affirmed it.
        let mut res = tester
            .api
            .call()
            .settlement()
            .add_and_affirm_instruction(
                None,
                SettlementType::SettleManual(0),
                None,
                None,
                vec![Leg::Fungible {
                    sender: holder(sender),
                    receiver: holder(receiver),
                    asset_id: helper.asset_id,
                    amount: 100,
                }],
                BTreeSet::from([holder(sender)]),
                None,
            )?
            .submit_and_watch(sender)
            .await?;
        res.ok().await?;
        let inst_id = get_instruction_id(&mut res).await?.expect("instruction id");

        let status = instruction_status(tester, inst_id).await?;
        assert!(
            matches!(status, InstructionStatus::Pending),
            "instruction must start as Pending, got {status:?}"
        );

        Ok((helper.asset_id, inst_id))
    }

    async fn instruction_status(
        tester: &PolymeshTester,
        inst_id: InstructionId,
    ) -> Result<InstructionStatus<u32>> {
        Ok(tester
            .api
            .query()
            .settlement()
            .instruction_statuses(inst_id)
            .await?)
    }

    /// An asset controller can reject an instruction it is not a party of.
    #[tokio::test]
    #[test_log::test]
    async fn controller_rejects_instruction() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut users = tester
            .users(&["SCROwner", "SCRSender", "SCRReceiver"])
            .await?
            .into_iter();
        let mut owner = users.next().unwrap();
        let mut sender = users.next().unwrap();
        let receiver = users.next().unwrap();

        let (asset_id, inst_id) =
            setup_pending_instruction(&tester, &mut owner, &mut sender, &receiver, "SCREJECT")
                .await?;

        tester
            .api
            .call()
            .settlement()
            .reject_instruction_as_controller(
                inst_id,
                asset_id,
                Some(AssetCount {
                    fungible: 1,
                    non_fungible: 0,
                    off_chain: 0,
                }),
            )?
            .submit_and_watch(&mut owner)
            .await?
            .ok()
            .await?;

        let status = instruction_status(&tester, inst_id).await?;
        assert!(
            matches!(status, InstructionStatus::Rejected(_)),
            "controller rejection must move the instruction to Rejected, got {status:?}"
        );

        Ok(())
    }

    /// A party of the instruction that is not an agent of the asset can't reject it as a controller.
    #[tokio::test]
    #[test_log::test]
    async fn non_controller_cannot_reject_instruction() -> Result<()> {
        let mut tester = PolymeshTester::new().await?;
        let mut users = tester
            .users(&["SCNOwner", "SCNSender", "SCNReceiver"])
            .await?
            .into_iter();
        let mut owner = users.next().unwrap();
        let mut sender = users.next().unwrap();
        let receiver = users.next().unwrap();

        let (asset_id, inst_id) =
            setup_pending_instruction(&tester, &mut owner, &mut sender, &receiver, "SCNOTCTRL")
                .await?;

        let mut res = tester
            .api
            .call()
            .settlement()
            .reject_instruction_as_controller(inst_id, asset_id, None)?
            .submit_and_watch(&mut sender)
            .await?;
        match res.extrinsic_result().await? {
            Some(ExtrinsicResult::Failed(_, err)) => assert!(
                format!("{err:?}").contains("UnauthorizedAgent"),
                "expected UnauthorizedAgent, got {err:?}"
            ),
            _ => panic!("a non-controller must not be able to reject the instruction"),
        }

        let status = instruction_status(&tester, inst_id).await?;
        assert!(
            matches!(status, InstructionStatus::Pending),
            "a failed rejection must leave the instruction Pending, got {status:?}"
        );

        Ok(())
    }
}
