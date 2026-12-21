// This file is part of the Polymesh distribution (https://github.com/PolymeshAssociation/Polymesh).
// Copyright (c) 2023 Polymesh

//! # Confidential assets Pallet
//!
//! The Confidential Assets pallet provides sender, receiver, asset and value confidentiality.
//!
//! ## Overview
//!
//! These pallets call out to the [Polymesh DART library](https://github.com/PolymeshAssociation/polymesh-dart)
//! which implements the ZK-proofs for DART.
//!
//! ## Proof submission contexts
//!
//! Batched entry points bind every proof in the batch to the submission selected by the pallet;
//! there is no caller-supplied context and no fallback to an unbound context:
//!
//! - [`Call::batched_settlement`], [`Call::submit_batched_proofs`], and
//!   [`Call::execute_instant_settlement`] derive the context from the signing account id using
//!   [`non_relayer_batch_proof_context`].  This prevents another account from submitting the
//!   batch, or extracting one proof and submitting that instead.
//! - [`Call::relayer_submit_batched_proofs`] derives the context from the fee-payment proof's
//!   one-time nullifier, so every proof is also bound to that payment and to the relayer batch.
//!
//! Direct, non-batched extrinsics verify with no submission context.
//!

#![cfg_attr(not(feature = "std"), no_std)]
#![recursion_limit = "256"]

use codec::{Compact, Decode, DecodeWithMemTracking, Encode};
use frame_support::pallet_prelude::DispatchError;
use frame_support::{
    dispatch::{
        DispatchClass, DispatchErrorWithPostInfo, DispatchInfo, DispatchResult,
        DispatchResultWithPostInfo, Pays, PostDispatchInfo,
    },
    ensure,
    traits::{
        fungible::{Inspect, Mutate},
        tokens::Preservation::Expendable,
        Get, IsSubType,
    },
    weights::{Weight, WeightToFee},
    BoundedVec, PalletId,
};
use frame_system::pallet_prelude::*;
use polymesh_primitives::{
    erc20::{Name, Symbol, MAX_DECIMALS, MAX_NAME_LEN, MAX_SYMBOL_LEN},
    Balance, Claim, IdentityId, Scope,
};
use scale_info::TypeInfo;
use sp_runtime::traits::{
    AccountIdConversion, DispatchInfoOf, Dispatchable, PostDispatchInfoOf, TransactionExtension,
};
use sp_runtime::transaction_validity::{
    InvalidTransaction, TransactionSource, TransactionValidityError, ValidTransaction,
};
use sp_runtime::Saturating;
use sp_runtime::{BoundedBTreeMap, BoundedBTreeSet};
use sp_std::collections::btree_set::BTreeSet;
use sp_std::convert::From;
use sp_std::marker::PhantomData;
use sp_std::vec::Vec;

use polymesh_dart::key_distribution_proof::KeyDistributionProof;
use polymesh_dart::{
    relayer_batch_proof_context, AccountPublicKey, AccountRegistrationProof,
    AccountStateCommitment, AccountStateNullifier, AccountStateUpdate, AccountStateUpdateAction,
    AssetId as ConfidentialAssetId, AssetKeys, AssetKeysLookup, AssetMintingProof, AssetPkTLookup,
    AssetState, BatchedAccountAssetRegistrationProof, BatchedFeeAccountRegistrationProof,
    BatchedFeeAccountTopupProof, BatchedProof, BatchedProofs, BatchedSettlementProof, DartLimits,
    EncryptionKeyRegistrationProof, EncryptionPublicKey, Error as DartError,
    FeeAccountPaymentProof, FeeAccountStateCommitment, FeeAccountStateNullifier,
    FeeAccountStateUpdate, FeeAccountStateUpdateAction, FeePaymentWithBatchedProofs,
    InstantReceiverAffirmationProof, InstantSenderAffirmationProof, InstantSettlementProof,
    LeafIndex, LegEncrypted, LegId, LegRef, MediatorAffirmationProof, NodeLevel, PolymeshLimits,
    ProofHash, ReceiverAffirmationProof, ReceiverClaimProof, ReceiverRevertAffirmationProof,
    SenderAffirmationProof, SenderCounterUpdateProof, SenderRevertAffirmationProof,
    SettlementCounts, SettlementProof, SettlementRef, FEE_ASSET_ID,
};

#[cfg(feature = "host_workers")]
use polymesh_worker_common::WorkerVersion;
use polymesh_worker_common::{ProtocolVersion, WorkerSessionId};
#[cfg(feature = "host_workers")]
use polymesh_worker_extension::{
    native_polymesh_worker, BackendKind, WorkRequestConfig, WorkerSessionConfig,
};

#[cfg(feature = "host_workers")]
use polymesh_worker_protocol_dart_v1::PROTOCOL as DART_PROTOCOL;
use polymesh_worker_protocol_dart_v1::{UpdateAssetStateRequest, VerifyDartAssetRequest};

pub type BalanceOf<T> =
    <<T as Config>::Currency as Inspect<<T as frame_system::Config>::AccountId>>::Balance;

#[derive(Clone, Decode, Encode, Eq, PartialEq, TypeInfo)]
#[cfg_attr(feature = "std", derive(Debug))]
pub struct RelayerSubmitBatchedFeeInfo<FeeBalance = Balance> {
    /// Dispatch weight including transaction extensions, but excluding base extrinsic weight.
    pub weight: Weight,
    /// Transaction fee including base, length, and adjusted weight fees.
    pub fee: FeeBalance,
}

pub type AuditorKeys =
    BoundedBTreeSet<EncryptionPublicKey, <PolymeshLimits as DartLimits>::MaxAssetAuditors>;
pub type MediatorKeys = BoundedBTreeMap<
    AccountPublicKey,
    EncryptionPublicKey,
    <PolymeshLimits as DartLimits>::MaxAssetMediators,
>;

type PalletIdentity<T> = pallet_identity::Pallet<T>;

#[cfg(feature = "runtime-benchmarks")]
pub mod benchmarking;

#[cfg(feature = "testing")]
pub mod testing;

pub mod weights;

mod curve_tree;
pub use curve_tree::*;

mod settlement;
pub use settlement::*;

/// Pallet ID for Confidential Assets pallet.
///
/// This is used to hold the POLYX used in private fee payments.
pub const CONFIDENTIAL_ASSETS_FEE_ID: PalletId = PalletId(*b"pm/dartf");

/// Maximum number of blocks to sweep when pruning old curve tree roots.
///
/// This is to prevent the pruning process from taking too long in one block.
pub const MAX_ROOT_PRUNING_BLOCKS: u32 = 10;

/// Number of recent blocks to keep when pruning curve tree roots.
///
/// Avoid wasting time checking recent blocks, since the roots in those blocks will not be older than the maximum root age.
pub const RECENT_BLOCKS_TO_KEEP: u32 = 100;

/// Minimum worker host version required to use the worker for DART operations.
///
/// Hosts older than v8.2.0 report version 1 and do not validate the protocol version when loading
/// builtin modules.  They must always execute DART work in the runtime, because their builtin
/// DART v0.1.0 module would otherwise be used for v1.0.0 requests.
///
/// Keep in sync with `polymesh_worker::WORKER_VERSION`.
#[cfg(feature = "host_workers")]
const MIN_WORKER_VERSION: WorkerVersion = 2;

/// Fixed byte overhead of a signed `relayer_submit_batched_proofs` extrinsic (preamble, address,
/// signature, and transaction extensions), used by `relayer_submit_batched_fee_info` to estimate
/// the extrinsic's total length.
///
/// A real extrinsic's overhead varies with its account's nonce size, era, and signature scheme,
/// so this deliberately overestimates the common case; the excess just becomes extra commission
/// for the relayer, whereas underestimating it would make the estimated minimum fee payment
/// insufficient to cover the actual transaction fee.
pub const RELAYER_SUBMIT_BATCHED_PROOFS_EXTRINSIC_OVERHEAD: u32 = 128;

/// Builds the DART transcript context for a non-relayer batched proof submission.
///
/// Every proof in the batch is bound to the account that signs the extrinsic.  The pallet derives
/// the context from the actual signer, so another account cannot extract a proof from the batch
/// (or submit the whole batch) under its own origin.  This is the non-relayer counterpart to
/// `polymesh_dart::relayer_batch_proof_context`, which binds relayer batches to the one-time
/// fee-payment nullifier.
///
/// The relayer context uses tag `1` in the same domain; this uses tag `2` and the SCALE encoding
/// of the signing account id.
///
/// Clients generating proofs for `batched_settlement`, `submit_batched_proofs`, or
/// `execute_instant_settlement` must build them with this context for the account that will sign
/// the extrinsic.
pub fn non_relayer_batch_proof_context<AccountId: Encode>(account: &AccountId) -> Vec<u8> {
    (b"polymesh/dart/submission/v1".as_slice(), 2u8, account).encode()
}

#[cfg(feature = "testing")]
pub const ASSET_TREE_HEIGHT: NodeLevel = 4;
#[cfg(feature = "testing")]
pub const ACCOUNT_TREE_HEIGHT: NodeLevel = 5;
#[cfg(feature = "testing")]
pub const FEE_ACCOUNT_TREE_HEIGHT: NodeLevel = 5;

#[cfg(not(feature = "testing"))]
pub const ASSET_TREE_HEIGHT: NodeLevel = 1;
#[cfg(not(feature = "testing"))]
pub const ACCOUNT_TREE_HEIGHT: NodeLevel = 1;
#[cfg(not(feature = "testing"))]
pub const FEE_ACCOUNT_TREE_HEIGHT: NodeLevel = 1;

pub trait WeightInfo {
    fn generate_and_save_dart_params() -> Weight;

    fn session_overhead() -> Weight;
    fn curve_tree_min_update() -> Weight;
    fn root_pruning(r: u32) -> Weight;

    fn update_account_curve_tree_root(l: u32) -> Weight;
    fn update_fee_account_curve_tree_root(l: u32) -> Weight;

    fn register_fee_accounts(k: u32) -> Weight;
    fn topup_fee_accounts(k: u32) -> Weight;
    fn verify_fee_payment() -> Weight;

    fn register_accounts(k: u32) -> Weight;

    fn register_encryption_keys(k: u32) -> Weight;

    fn create_asset(key_count: u32) -> Weight;
    fn update_asset_keys(key_count: u32) -> Weight;
    fn set_asset_frozen() -> Weight;
    fn create_settlement(l: u32) -> Weight;
    fn mediator_affirmation() -> Weight;
    fn finalize_settlement(l: u32) -> Weight;

    // Account state transition weights.
    fn register_account_assets(p: u32) -> Weight;
    fn mint_asset() -> Weight;
    fn sender_affirmation() -> Weight;
    fn receiver_affirmation() -> Weight;
    fn instant_sender_affirmation() -> Weight;
    fn instant_receiver_affirmation() -> Weight;
    fn sender_update_counter() -> Weight;
    fn sender_revert_affirmation() -> Weight;
    fn receiver_revert_affirmation() -> Weight;
    fn receiver_claim() -> Weight;

    fn set_required_claim() -> Weight;
    fn remove_required_claim() -> Weight;

    fn distribute_encryption_key(r: u32) -> Weight;

    fn batched_settlement(counts: SettlementCounts) -> Weight {
        Self::create_settlement(counts.leg_count)
            .saturating_add(
                Self::sender_affirmation_with_leaf().saturating_mul(counts.sender_count),
            )
            .saturating_add(
                Self::receiver_affirmation_with_leaf().saturating_mul(counts.receiver_count),
            )
            .saturating_add(Self::mediator_affirmation().saturating_mul(counts.mediator_count))
    }

    /// A successful instant settlement is always finalized.
    fn execute_instant_settlement(counts: SettlementCounts) -> Weight {
        Self::create_settlement(counts.leg_count)
            .saturating_add(Self::finalize_settlement(counts.leg_count))
            .saturating_add(
                Self::instant_sender_affirmation_with_leaf().saturating_mul(counts.sender_count),
            )
            .saturating_add(
                Self::instant_receiver_affirmation_with_leaf()
                    .saturating_mul(counts.receiver_count),
            )
            .saturating_add(Self::mediator_affirmation().saturating_mul(counts.mediator_count))
    }

    /// Weight of a batched proof, excluding finalization of an existing settlement.
    fn batched_proof_base(proof: &BatchedProof<PolymeshLimits>) -> Weight {
        match proof {
            BatchedProof::CreateSettlement(proof) => {
                Self::create_settlement(proof.legs.len() as u32)
            }
            BatchedProof::SenderAffirmation(_) => Self::sender_affirmation_with_leaf(),
            BatchedProof::ReceiverAffirmation(_) => Self::receiver_affirmation_with_leaf(),
            BatchedProof::MediatorAffirmation(..) => Self::mediator_affirmation(),
            BatchedProof::SenderCounterUpdate(..) => Self::sender_update_counter_with_leaf(),
            BatchedProof::SenderRevertAffirmation(..) => {
                Self::sender_revert_affirmation_with_leaf()
            }
            BatchedProof::ReceiverRevertAffirmation(..) => {
                Self::receiver_revert_affirmation_with_leaf()
            }
            BatchedProof::ReceiverClaim(..) => Self::receiver_claim_with_leaf(),
            BatchedProof::ExecuteInstantSettlement(proof) => {
                Self::execute_instant_settlement(proof.count_leg_affirmations())
            }
            BatchedProof::InstantSenderAffirmation(..) => {
                Self::instant_sender_affirmation_with_leaf()
            }
            BatchedProof::InstantReceiverAffirmation(..) => {
                Self::instant_receiver_affirmation_with_leaf()
            }
        }
    }

    /// Worst-case weight of a batched proof, assuming it finalizes the settlement.
    ///
    /// Provided leg counts are verified before the proof is processed, `None` means `max_legs`.
    fn batched_proof(proof: &BatchedProof<PolymeshLimits>, max_legs: u32) -> Weight {
        let base = Self::batched_proof_base(proof);
        let legs = match proof {
            // Only a mediator reject can finalize.
            BatchedProof::MediatorAffirmation(proof, legs) if !proof.accept => legs,
            BatchedProof::SenderCounterUpdate(_, legs)
            | BatchedProof::SenderRevertAffirmation(_, legs)
            | BatchedProof::ReceiverRevertAffirmation(_, legs)
            | BatchedProof::ReceiverClaim(_, legs)
            | BatchedProof::InstantSenderAffirmation(_, legs)
            | BatchedProof::InstantReceiverAffirmation(_, legs) => legs,
            _ => return base,
        };
        let leg_count = legs.map_or(max_legs, u32::from).min(max_legs);
        base.saturating_add(Self::finalize_settlement(leg_count))
    }

    fn batched_proofs(batch: &BatchedProofs<PolymeshLimits>, max_legs: u32) -> Weight {
        batch.proofs.iter().fold(Weight::zero(), |weight, proof| {
            weight.saturating_add(Self::batched_proof(proof, max_legs))
        })
    }

    fn relayer_submit_batched_proofs(
        batch: &FeePaymentWithBatchedProofs<PolymeshLimits>,
        max_legs: u32,
    ) -> Weight {
        Self::relayer_batched_proofs(&batch.batched_proofs, max_legs)
    }

    fn relayer_batched_proofs(batch: &BatchedProofs<PolymeshLimits>, max_legs: u32) -> Weight {
        Self::verify_fee_payment_with_leaf().saturating_add(Self::batched_proofs(batch, max_legs))
    }

    fn on_init() -> Weight {
        Self::session_overhead().saturating_add(Self::on_finalize())
    }

    fn on_finalize() -> Weight {
        Self::update_account_curve_tree_root(0)
            .saturating_add(Self::update_fee_account_curve_tree_root(0))
            .saturating_add(Self::curve_tree_min_update())
    }

    fn insert_account_leaf(l: u32) -> Weight {
        Self::update_account_curve_tree_root(l)
            .saturating_sub(Self::update_account_curve_tree_root(0))
    }

    fn insert_fee_account_leaf(l: u32) -> Weight {
        Self::update_fee_account_curve_tree_root(l)
            .saturating_sub(Self::update_fee_account_curve_tree_root(0))
    }

    fn register_fee_accounts_with_leaf(k: u32) -> Weight {
        Self::register_fee_accounts(k).saturating_add(Self::insert_fee_account_leaf(k))
    }

    fn topup_fee_accounts_with_leaf(k: u32) -> Weight {
        Self::topup_fee_accounts(k).saturating_add(Self::insert_fee_account_leaf(k))
    }

    fn verify_fee_payment_with_leaf() -> Weight {
        Self::verify_fee_payment().saturating_add(Self::insert_fee_account_leaf(1))
    }

    fn register_account_assets_with_leaf(p: u32) -> Weight {
        Self::register_account_assets(p).saturating_add(Self::insert_account_leaf(p))
    }

    fn mint_asset_with_leaf() -> Weight {
        Self::mint_asset().saturating_add(Self::insert_account_leaf(1))
    }

    fn sender_affirmation_with_leaf() -> Weight {
        Self::sender_affirmation().saturating_add(Self::insert_account_leaf(1))
    }

    fn receiver_affirmation_with_leaf() -> Weight {
        Self::receiver_affirmation().saturating_add(Self::insert_account_leaf(1))
    }

    fn instant_sender_affirmation_with_leaf() -> Weight {
        Self::instant_sender_affirmation().saturating_add(Self::insert_account_leaf(1))
    }

    fn instant_receiver_affirmation_with_leaf() -> Weight {
        Self::instant_receiver_affirmation().saturating_add(Self::insert_account_leaf(1))
    }

    fn sender_update_counter_with_leaf() -> Weight {
        Self::sender_update_counter().saturating_add(Self::insert_account_leaf(1))
    }

    fn sender_revert_affirmation_with_leaf() -> Weight {
        Self::sender_revert_affirmation().saturating_add(Self::insert_account_leaf(1))
    }

    fn receiver_revert_affirmation_with_leaf() -> Weight {
        Self::receiver_revert_affirmation().saturating_add(Self::insert_account_leaf(1))
    }

    fn receiver_claim_with_leaf() -> Weight {
        Self::receiver_claim().saturating_add(Self::insert_account_leaf(1))
    }
}

/// Transaction extension that validates relayer-submitted fee payments before dispatch.
///
/// It checks the fee-payment nullifier, enforces the fee bounds, and provides a transaction-pool
/// tag for the fee nullifier.  It also sets `RelayerSubmitExtensionMarker` so the dispatch path can
/// require a top-level relayer call.
#[derive(Clone, Decode, DecodeWithMemTracking, Encode, Eq, PartialEq, TypeInfo)]
#[scale_info(skip_type_params(T))]
pub struct CheckRelayerSubmitBatchedProofs<T>(PhantomData<T>);

impl<T> Default for CheckRelayerSubmitBatchedProofs<T> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<T> CheckRelayerSubmitBatchedProofs<T> {
    pub fn new() -> Self {
        Self(PhantomData)
    }
}

impl<T: Config> sp_std::fmt::Debug for CheckRelayerSubmitBatchedProofs<T> {
    fn fmt(&self, f: &mut sp_std::fmt::Formatter) -> sp_std::fmt::Result {
        write!(f, "CheckRelayerSubmitBatchedProofs")
    }
}

impl<T: Config + Send + Sync> CheckRelayerSubmitBatchedProofs<T>
where
    T::RuntimeCall: IsSubType<Call<T>>,
{
    fn proof(call: &T::RuntimeCall) -> Option<&FeePaymentWithBatchedProofs<PolymeshLimits>> {
        match call.is_sub_type()? {
            Call::relayer_submit_batched_proofs { proof } => Some(proof),
            _ => None,
        }
    }

    fn check_fee_bounds(
        proof: &FeePaymentWithBatchedProofs<PolymeshLimits>,
        info: &DispatchInfoOf<T::RuntimeCall>,
        len: usize,
    ) -> Result<(), InvalidTransaction>
    where
        T::RuntimeCall: Dispatchable<Info = DispatchInfo>,
        BalanceOf<T>: Into<u128>,
    {
        let amount = Pallet::<T>::amount_to_balance(proof.fee_payment.amount)
            .map_err(|_| InvalidTransaction::Payment)?;
        let minimum_fee =
            pallet_transaction_payment::Pallet::<T>::compute_fee(len as u32, info, 0u32.into());
        let maximum_fee = minimum_fee.saturating_add(T::MaxRelayerCommission::get());
        if amount < minimum_fee || amount > maximum_fee {
            return Err(InvalidTransaction::Payment);
        }
        Ok(())
    }

    pub fn relayer_submit_batched_proofs_weight() -> Weight {
        T::DbWeight::get().reads(2)
    }
}

impl<T: Config + Send + Sync> TransactionExtension<T::RuntimeCall>
    for CheckRelayerSubmitBatchedProofs<T>
where
    T::RuntimeCall: Dispatchable<Info = DispatchInfo> + IsSubType<Call<T>>,
    BalanceOf<T>: Send + Sync + Into<u128>,
{
    const IDENTIFIER: &'static str = "CheckRelayerSubmitBatchedProofs";
    type Implicit = ();
    type Val = ();
    type Pre = bool;

    fn weight(&self, call: &T::RuntimeCall) -> Weight {
        if Self::proof(call).is_some() {
            Self::relayer_submit_batched_proofs_weight()
        } else {
            Weight::zero()
        }
    }

    fn validate(
        &self,
        origin: <T::RuntimeCall as Dispatchable>::RuntimeOrigin,
        call: &T::RuntimeCall,
        info: &DispatchInfoOf<T::RuntimeCall>,
        len: usize,
        _: (),
        _implication: &impl Encode,
        _source: TransactionSource,
    ) -> Result<
        (
            ValidTransaction,
            Self::Val,
            <T::RuntimeCall as Dispatchable>::RuntimeOrigin,
        ),
        TransactionValidityError,
    > {
        let Some(proof) = Self::proof(call) else {
            return Ok((ValidTransaction::default(), (), origin));
        };

        if FeeAccountStateCommitmentNullifiers::<T>::contains_key(&proof.fee_payment.nullifier) {
            return Err(InvalidTransaction::Stale.into());
        }

        Self::check_fee_bounds(proof, info, len).map_err(TransactionValidityError::from)?;

        let relayer =
            frame_system::ensure_signed(origin.clone()).map_err(|_| InvalidTransaction::Call)?;
        let target = if proof.is_broadcast {
            None
        } else {
            Some(relayer.encode())
        };
        let batch_hash = proof.fee_payment_ctx(target.as_deref());

        let valid = ValidTransaction {
            provides: sp_std::vec![(
                b"confidential-assets-fee-nullifier",
                &proof.fee_payment.nullifier,
                batch_hash,
                target,
            )
                .encode(),],
            ..Default::default()
        };
        Ok((valid, (), origin))
    }

    fn prepare(
        self,
        _val: Self::Val,
        _origin: &<T::RuntimeCall as Dispatchable>::RuntimeOrigin,
        call: &T::RuntimeCall,
        info: &DispatchInfoOf<T::RuntimeCall>,
        len: usize,
    ) -> Result<Self::Pre, TransactionValidityError> {
        if let Some(proof) = Self::proof(call) {
            Self::check_fee_bounds(proof, info, len).map_err(TransactionValidityError::from)?;
            pallet::RelayerSubmitExtensionMarker::<T>::put(());
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn post_dispatch(
        pre: Self::Pre,
        _info: &DispatchInfoOf<T::RuntimeCall>,
        _post_info: &mut PostDispatchInfoOf<T::RuntimeCall>,
        _len: usize,
        _result: &DispatchResult,
    ) -> Result<(), TransactionValidityError> {
        if pre {
            pallet::RelayerSubmitExtensionMarker::<T>::kill();
        }
        Ok(())
    }
}

/// Confidential asset details.
#[derive(Clone, Encode, Decode, Debug, TypeInfo)]
#[scale_info(skip_type_params(T))]
pub struct AssetDetails<T: Config> {
    /// Total supply of the asset.
    pub total_supply: Balance,
    /// Asset's owner DID.
    pub owner_did: IdentityId,
    /// Asset data.
    pub data: BoundedVec<u8, T::MaxAssetDataLength>,
}

#[derive(
    Clone,
    Copy,
    Encode,
    Decode,
    DecodeWithMemTracking,
    Debug,
    TypeInfo,
    PartialEq,
    Eq
)]
pub enum FreezeOrigin {
    /// Freeze applied by the asset issuer.
    Issuer,
    /// Freeze applied by Root.
    Root,
}

/// Represents a settlement leg with a revealed asset ID and its mediators' affirmation keys.
///
/// This struct is used to store the asset ID and the corresponding mediators' affirmation keys for settlement legs where the asset ID is revealed.
#[derive(Clone, Encode, Decode, Debug, TypeInfo)]
pub struct LegMediatorKeys {
    /// The mediators' affirmation keys for this asset.
    pub mediators: BTreeSet<AccountPublicKey>,
}

/// Roles gated by a required identity claim.
#[derive(
    Copy,
    Clone,
    Encode,
    Decode,
    DecodeWithMemTracking,
    Debug,
    TypeInfo,
    PartialEq,
    Eq
)]
pub enum RoleKind {
    /// Creator of a confidential asset.
    AssetCreator,
    /// Auditor of a confidential asset.
    Auditor,
    /// Mediator of a confidential settlement.
    Mediator,
}

impl RoleKind {
    /// Custom scope of this role's default (genesis) KYC claim.
    pub fn default_claim_scope(&self) -> &'static [u8] {
        match self {
            RoleKind::AssetCreator => b"DART:AssetCreator",
            RoleKind::Auditor => b"DART:Auditor",
            RoleKind::Mediator => b"DART:Mediator",
        }
    }

    /// Default (genesis) claim for this role: `KnowYourCustomer(Custom(default_claim_scope))`.
    pub fn default_claim(&self) -> Claim {
        Claim::KnowYourCustomer(Scope::Custom(self.default_claim_scope().to_vec()))
    }
}

/// Required-claim spec for a gated role: the claim plus the bounded list of
/// trusted claim issuers. Only live (unexpired) claims equal to `claim` count.
#[derive(Clone, Encode, Decode, Debug, TypeInfo, PartialEq, Eq)]
#[scale_info(skip_type_params(T))]
pub struct RequiredClaim<T: Config> {
    /// The required claim (type, scope and value).
    pub claim: Claim,
    /// DIDs trusted to issue the required claim.
    pub trusted_issuers: BoundedVec<IdentityId, T::MaxTrustedClaimIssuers>,
}

pub use pallet::*;

#[frame_support::pallet]
pub mod pallet {
    use super::*;
    use frame_support::pallet_prelude::*;

    const STORAGE_VERSION: StorageVersion = StorageVersion::new(1);

    #[pallet::pallet]
    #[pallet::storage_version(STORAGE_VERSION)]
    #[pallet::without_storage_info]
    pub struct Pallet<T>(_);

    /// Configuration trait.
    #[pallet::config]
    pub trait Config:
        frame_system::Config
        + pallet_identity::Config
        + pallet_transaction_payment::Config
        + pallet_timestamp::Config
    {
        /// Confidential asset pallet weights.
        type WeightInfo: WeightInfo;

        /// Currency used for fee payments.
        type Currency: Mutate<Self::AccountId, Balance = <<Self as pallet_transaction_payment::Config>::WeightToFee as WeightToFee>::Balance>;

        /// Maximum total supply.
        #[pallet::constant]
        type MaxTotalSupply: Get<Balance>;

        /// Maximum fee a relayer may charge above the transaction fee.
        #[pallet::constant]
        type MaxRelayerCommission: Get<BalanceOf<Self>>;

        /// Maximum asset data length.
        #[pallet::constant]
        type MaxAssetDataLength: Get<u32>;

        /// The maximum number of keys in an account registration proof.
        #[pallet::constant]
        type MaxKeysPerRegProof: Get<u32>;

        /// The maximum number of proofs in a single batch.
        #[pallet::constant]
        type MaxBatchedProofs: Get<u32>;

        /// The maximum number of fee account registration proofs in a single transaction.
        #[pallet::constant]
        type MaxFeeAccountRegProofs: Get<u32>;

        /// The maximum number of fee account topup proofs in a single transaction.
        #[pallet::constant]
        type MaxFeeAccountTopupProofs: Get<u32>;

        /// The maximum number of account asset registration proofs in a single transaction.
        #[pallet::constant]
        type MaxAccountAssetRegProofs: Get<u32>;

        /// The maximum number of legs in a settlement.
        #[pallet::constant]
        type MaxSettlementLegs: Get<u32>;

        /// The maximum settlement memo length.
        #[pallet::constant]
        type MaxSettlementMemoLength: Get<u32>;

        /// The maximum number of asset auditors.
        #[pallet::constant]
        type MaxAssetAuditors: Get<u32>;

        /// The maximum number of asset mediators.
        #[pallet::constant]
        type MaxAssetMediators: Get<u32>;

        /// The maximum number of trusted claim issuers per gated action.
        #[pallet::constant]
        type MaxTrustedClaimIssuers: Get<u32>;

        /// The maximum number of recipients a shared encryption key can be distributed to.
        #[pallet::constant]
        type MaxSharedKeyRecipients: Get<u32>;

        /// The maximum number of asset encryption keys (mediators + auditors).
        #[pallet::constant]
        type MaxAssetEncryptionKeys: Get<u32>;

        /// The minimum time between curve tree root updates.
        ///
        /// If there have been no transactions that update a curve tree for this interval, a new
        /// root is recorded with a refreshed timestamp so provers can find a fresh root.
        #[pallet::constant]
        type MinCurveTreeRootUpdateInterval: Get<Self::Moment>;

        /// The maximum age of historical asset curve tree roots.
        #[pallet::constant]
        type MaxAssetCurveTreeRootAge: Get<Self::Moment>;

        /// The maximum age of historical account curve tree roots.
        #[pallet::constant]
        type MaxAccountCurveTreeRootAge: Get<Self::Moment>;

        /// The maximum age of historical fee account curve tree roots.
        #[pallet::constant]
        type MaxFeeAccountCurveTreeRootAge: Get<Self::Moment>;
    }

    #[pallet::event]
    #[pallet::generate_deposit(pub(super) fn deposit_event)]
    pub enum Event<T: Config> {
        /// A new Confidential account has been registered.
        AccountRegistered {
            /// Caller's identity.
            caller_did: IdentityId,
            /// Confidential account public key.
            account: AccountPublicKey,
            /// Confidential account encryption key.
            encryption_key: EncryptionPublicKey,
        },
        /// An encryption key has been registered.
        EncryptionKeyRegistered {
            /// Caller's identity.
            caller_did: IdentityId,
            /// Encryption key.
            encryption_key: EncryptionPublicKey,
        },
        /// A new Confidential asset has been created.
        AssetCreated {
            /// Caller's identity.
            caller_did: IdentityId,
            /// Asset ID.
            asset_id: ConfidentialAssetId,
            /// Mediators.
            mediators: MediatorKeys,
            /// Auditors.
            auditors: AuditorKeys,
            /// Asset name.
            name: Name,
            /// Asset symbol.
            symbol: Symbol,
            /// Asset decimals.
            decimals: u8,
            /// Extra asset metadata.
            data: BoundedVec<u8, T::MaxAssetDataLength>,
        },
        /// A Confidential asset has been updated.
        AssetUpdated {
            /// Caller's identity.
            caller_did: IdentityId,
            /// Asset ID.
            asset_id: ConfidentialAssetId,
            /// Mediators.
            mediators: MediatorKeys,
            /// Auditors.
            auditors: AuditorKeys,
        },
        /// Account asset registered.
        AccountAssetRegistered {
            /// Caller's identity.
            caller_did: IdentityId,
            /// Confidential account (public key)
            account: AccountPublicKey,
            /// Confidential asset ID.
            asset_id: ConfidentialAssetId,
        },
        /// Minted Confidential asset.
        AssetMinted {
            /// Caller's identity.
            caller_did: IdentityId,
            /// Confidential asset ID.
            asset_id: ConfidentialAssetId,
            /// Amount minted.
            amount: Balance,
            /// Total supply after minting.
            total_supply: Balance,
            /// Confidential account (public key)
            account: AccountPublicKey,
        },
        /// Fee account updated.
        ///
        /// This event is emitted for both registration and top-up of fee accounts.
        FeeAccountUpdated {
            /// Caller's identity.
            caller_did: IdentityId,
            /// Confidential account (public key)
            account: AccountPublicKey,
            /// Is registration (`true`) or top-up (`false`).
            is_registration: bool,
            /// Amount added to the fee account by this update.
            amount: BalanceOf<T>,
        },
        /// Settlement created.
        SettlementCreated {
            /// Settlement reference.
            settlement_ref: SettlementRef,
            /// Settlement memo.
            memo: BoundedVec<u8, <PolymeshLimits as DartLimits>::MaxSettlementMemoLength>,
            /// Asset CurveTree root_block.
            asset_root_block: BlockNumberFor<T>,
            /// Legs in the settlement.
            legs: BoundedVec<LegEncrypted, <PolymeshLimits as DartLimits>::MaxSettlementLegs>,
        },
        /// Sender has affirmed a leg.
        SenderAffirmed {
            /// Settlement Leg reference.
            leg_ref: LegRef,
        },
        /// Receiver has affirmed a leg.
        ReceiverAffirmed {
            /// Settlement Leg reference.
            leg_ref: LegRef,
        },
        /// Mediator has affirmed a leg.
        MediatorAffirmed {
            /// Settlement Leg reference.
            leg_ref: LegRef,
            /// Mediator key index.
            key_index: u8,
        },
        /// Mediator has rejected a leg.
        MediatorRejected {
            /// Settlement Leg reference.
            leg_ref: LegRef,
            /// Mediator key index.
            key_index: u8,
        },
        /// Sender updated counter.
        SenderCounterUpdated {
            /// Settlement Leg reference.
            leg_ref: LegRef,
        },
        /// Sender has reverted their affirmation for a leg.
        SenderAffirmationReverted {
            /// Settlement Leg reference.
            leg_ref: LegRef,
        },
        /// Receiver has reverted their affirmation for a leg.
        ReceiverAffirmationReverted {
            /// Settlement Leg reference.
            leg_ref: LegRef,
        },
        /// Receiver has claimed assets.
        ReceiverClaimed {
            /// Settlement Leg reference.
            leg_ref: LegRef,
        },
        /// Settlement status updated.
        SettlementStatusUpdated {
            /// Settlement reference.
            settlement_ref: SettlementRef,
            /// New status of the settlement.
            status: SettlementStatus,
        },
        /// Account curve tree leaf inserted.
        ///
        /// This curve tree is append-only, so we only store the new leaf.
        ///
        /// @deprecated Use event `AccountStateUpdated` instead.
        AccountStateLeafInserted {
            /// The new leaf index.
            leaf_index: LeafIndex,
            /// The new account state commitment.
            account_commitment: AccountStateCommitment,
        },
        /// Fee account curve tree leaf inserted.
        ///
        /// This curve tree is append-only, so we only store the new leaf.
        ///
        /// @deprecated Use event `FeeAccountStateUpdated` instead.
        FeeAccountStateLeafInserted {
            /// The new leaf index.
            leaf_index: LeafIndex,
            /// The new fee account state commitment.
            fee_account_commitment: FeeAccountStateCommitment,
        },
        /// An asset state leaf has been updated.
        ///
        /// This curve tree is mutable, so we can update existing leaves.
        AssetStateLeafUpdated {
            /// The new leaf index.
            leaf_index: LeafIndex,
            /// The new asset leaf.
            asset_leaf: AssetLeaf,
        },
        /// Asset curve tree root updated.
        AssetCurveTreeRootUpdated {
            /// The new root.
            root: TimestampedAssetTreeRoot<T>,
        },
        /// Account curve tree root updated.
        AccountCurveTreeRootUpdated {
            /// The new root.
            root: TimestampedAccountTreeRoot<T>,
        },
        /// Fee account curve tree root updated.
        FeeAccountCurveTreeRootUpdated {
            /// The new root.
            root: TimestampedFeeAccountTreeRoot<T>,
        },
        /// POLYX deposited into the fee account.
        FeeAccountDeposited {
            /// Sender account.
            sender: T::AccountId,
            /// Amount deposited.
            amount: BalanceOf<T>,
        },
        /// POLYX withdrawn from the fee account.
        FeeAccountWithdrawn {
            /// Receiver account.
            receiver: T::AccountId,
            /// Amount withdrawn.
            amount: BalanceOf<T>,
        },
        /// Relayer submitted batched proofs including fee payment.
        RelayerBatchedProofs {
            /// Relayer account.
            relayer: T::AccountId,
            /// Fee amount reimbursed to the relayer.
            amount: BalanceOf<T>,
            /// Fee-payment batch hash, committing to the ordered batch and target/broadcast mode.
            batch_hash: ProofHash,
            /// Result of processing the batched proofs.  A failed batch is reported here and does
            /// not revert the fee payment.
            batch_result: DispatchResult,
        },
        /// Required claim set for a gated role.
        RequiredClaimSet {
            /// Gated role.
            role: RoleKind,
            /// Required claim.
            claim: Claim,
            /// Trusted claim issuers.
            trusted_issuers: BoundedVec<IdentityId, T::MaxTrustedClaimIssuers>,
        },
        /// Required claim removed for a gated role (back to permissionless).
        RequiredClaimRemoved {
            /// Gated role.
            role: RoleKind,
        },
        /// An encryption key has been distributed (shared) to recipient encryption keys.
        ///
        /// Recipients decrypt the shared secret key from `proof`.
        EncryptionKeyDistributed {
            /// Caller's identity (owner of the shared key).
            caller_did: IdentityId,
            /// The shared encryption key.
            encryption_key: EncryptionPublicKey,
            /// Key distribution proof (contains the recipients and their ciphertexts).
            proof: KeyDistributionProof<PolymeshLimits>,
        },
        /// An asset has been frozen.
        AssetFrozen {
            /// Confidential asset ID.
            asset_id: ConfidentialAssetId,
            /// Whether the freeze was applied by the issuer or Root.
            freeze_origin: FreezeOrigin,
        },
        /// An asset has been unfrozen.
        AssetUnfrozen {
            /// Confidential asset ID.
            asset_id: ConfidentialAssetId,
            /// Whether the prior freeze was applied by the issuer or Root.
            unfreeze_origin: FreezeOrigin,
        },
        /// A new account state commitment has been added.
        ///
        /// This curve tree is append-only, so we only store the new leaf.
        AccountStateUpdated {
            /// The new leaf index.
            leaf_index: LeafIndex,
            /// The new account state commitment.
            account_commitment: AccountStateCommitment,
            /// The update action that led to this account state update.
            update_action: AccountStateUpdateAction,
        },
        /// A new fee account state commitment has been added.
        ///
        /// This curve tree is append-only, so we only store the new leaf.
        FeeAccountStateUpdated {
            /// The new leaf index.
            leaf_index: LeafIndex,
            /// The new fee account state commitment.
            fee_account_commitment: FeeAccountStateCommitment,
            /// The update action that led to this fee account state update.
            update_action: FeeAccountStateUpdateAction,
        },
    }

    #[pallet::error]
    pub enum Error<T> {
        /// Confidential account hasn't been registered yet.
        AccountMissing,
        /// Confidential account is already registered.
        AccountAlreadyCreated,
        /// Confidential account has already registered that asset.
        AccountAssetAlreadyRegistered,
        /// Encryption key is already registered.
        EncryptionKeyAlreadyRegistered,
        /// Confidential fee account hasn't been registered yet.
        FeeAccountMissing,
        /// Confidential fee account is already registered.
        FeeAccountAlreadyRegistered,
        /// Fee payment proof is invalid.
        InvalidFeePaymentProof,
        /// A relayer proof batch cannot be empty.
        EmptyBatchedProofs,
        /// The fee asset ID is invalid.
        InvalidFeeAssetId,
        /// The amount does not fit the pallet balance type.
        AmountOverflow,
        /// A DART proof or curve-tree operation failed.
        CurveTreeError,
        /// The curve-tree root is missing or older than the configured maximum age.
        CurveTreeRootNotFound,
        /// Leaf not found in the curve tree.
        LeafNotFound,
        /// Proof verification failed.
        InvalidProof,
        /// The asset state or asset keys are invalid.
        AssetStateInvalid,
        /// Confidential asset hasn't been registered yet.
        AssetMissing,
        /// The caller is not the owner of the Confidential account.
        NotAccountOwner,
        /// The caller is not the owner of the Confidential asset.
        NotAssetOwner,
        /// The asset total supply would exceed the maximum total supply.
        MaxTotalSupplyExceeded,
        /// The nullifier for this state update has already been used.
        NullifierAlreadyUsed,
        /// Encryption key for the Confidential account is missing.
        EncryptionKeyMissing,
        /// Settlement already exists.
        SettlementAlreadyExists,
        /// Settlement is missing legs.
        SettlementMissingLegs,
        /// Settlement has too many legs.
        SettlementTooManyLegs,
        /// A batched settlement proof contains invalid leg references.
        BatchedSettlementInvalidLegRefs,
        /// The party has already affirmed.
        AlreadyAffirmed,
        /// The party has already rejected.
        AlreadyRejected,
        /// The party has already finalized.
        AlreadyFinalized,
        /// The leg has more mediators than are supported.
        TooManyMediators,
        /// The mediator ID is not valid for this leg.
        WrongMediatorId,
        /// The settlement has no pending affirmations.
        NoPendingAffirmations,
        /// Settlement not found.
        SettlementNotFound,
        /// Leg not found in the settlement.
        LegNotFound,
        /// Settlement is not pending.
        SettlementNotPending,
        /// Settlement is not executed.
        SettlementNotExecuted,
        /// Settlement has been executed or finalized and can no longer be reverted.
        SettlementAlreadyExecuted,
        /// DART curve-tree parameters have not been initialized.
        CurveTreeParametersNotSet,
        /// No worker session is available for this call.
        NoCurrentWorkerSession,
        /// Confidential assets require at least one mediator or auditor.
        NoAuditorsOrMediators,
        /// The affirmation is not the last pending affirmation for the settlement.
        NotLastPendingAffirmation,
        /// Too many decimals for the asset.
        TooManyDecimals,
        /// Name too long for the asset.
        NameTooLong,
        /// Symbol too long for the asset.
        SymbolTooLong,
        /// Asset name must not be empty.
        InvalidAssetName,
        /// Invalid affirmation status transition.
        InvalidAffirmationStatusTransition,
        /// The leg's mediator keys are missing for a revealed asset ID.
        MissingLegMediators,
        /// Encryption key does not match the registered key for the account.
        EncryptionKeyMismatch,
        /// DID does not hold the required claim from a trusted issuer (or it expired).
        MissingRequiredClaim,
        /// Key distribution requires at least one recipient.
        NoKeyRecipients,
        /// Too many recipients for the shared encryption key.
        TooManySharedKeyRecipients,
        /// The shared encryption key hasn't been distributed to the mediator's encryption key.
        EncryptionKeyNotShared,
        /// A frozen asset cannot be used in a new settlement.
        AssetIsFrozen,
        /// Only Root may change a Root freeze.
        AssetFrozenByRoot,
        /// No more confidential asset IDs are available.
        AssetIdOverflow,
        /// A registration or proof batch exceeds its runtime-configured limit.
        TooManyProofs,
        /// Relayer proof submission is only permitted as the top-level call.
        RelayerCallMustBeTopLevel,
        /// The leg count provided with a batched proof doesn't match the settlement.
        SettlementLegCountMismatch,
    }

    impl<T: Config> From<DartError> for Error<T> {
        fn from(_error: DartError) -> Self {
            Self::CurveTreeError
        }
    }

    /// Cached DART parameters used by in-runtime proof verification.
    ///
    /// Regenerated on runtime upgrade when the cached protocol version is stale.
    #[pallet::storage]
    pub(crate) type CachedDartParameters<T: Config> = StorageValue<_, Vec<u8>, OptionQuery>;

    /// The DART protocol version that `CachedDartParameters` was generated with.
    ///
    /// Used to detect when the cached parameters are from an older DART protocol version and need
    /// to be regenerated.
    #[pallet::storage]
    pub type CachedDartParametersVersion<T: Config> = StorageValue<_, ProtocolVersion, OptionQuery>;

    /// Marks a relayer submission while its transaction extension is executing.
    ///
    /// Set by `CheckRelayerSubmitBatchedProofs::prepare` and cleared in `post_dispatch`. Dispatch
    /// requires this marker, which keeps the fee-checked relayer call from being invoked through
    /// another call path (for example nested inside `utility.batch`).
    #[pallet::storage]
    pub type RelayerSubmitExtensionMarker<T: Config> = StorageValue<_, (), OptionQuery>;

    /// Next Asset ID to be used for Confidential assets.
    #[pallet::storage]
    pub(crate) type NextAssetId<T: Config> = StorageValue<_, ConfidentialAssetId, ValueQuery>;

    /// Mapping of Confidential Asset ID to its details.
    #[pallet::storage]
    pub type Details<T: Config> =
        StorageMap<_, Twox64Concat, ConfidentialAssetId, AssetDetails<T>, OptionQuery>;

    /// Mapping of Confidential Asset ID to its auditor and mediator keys.
    #[pallet::storage]
    pub type Keys<T: Config> =
        StorageMap<_, Twox64Concat, ConfidentialAssetId, AssetKeys, OptionQuery>;

    /// Who froze the asset; no entry means unfrozen.
    #[pallet::storage]
    pub type AssetFrozen<T: Config> =
        StorageMap<_, Twox64Concat, ConfidentialAssetId, FreezeOrigin, OptionQuery>;

    /// A Confidential assets token name.
    #[pallet::storage]
    pub(super) type Names<T: Config> =
        StorageMap<_, Twox64Concat, ConfidentialAssetId, Name, OptionQuery>;

    /// A Confidential assets token symbol.
    #[pallet::storage]
    pub(super) type Symbols<T: Config> =
        StorageMap<_, Twox64Concat, ConfidentialAssetId, Symbol, OptionQuery>;

    /// A Confidential assets token decimals.
    #[pallet::storage]
    pub(super) type Decimals<T: Config> =
        StorageMap<_, Twox64Concat, ConfidentialAssetId, u8, OptionQuery>;

    /// Client-facing index of the confidential assets owned by each identity.
    #[pallet::storage]
    pub(super) type OwnerAssets<T: Config> = StorageNMap<
        _,
        (
            NMapKey<Twox64Concat, IdentityId>,
            NMapKey<Twox64Concat, ConfidentialAssetId>,
        ),
        (),
        OptionQuery,
    >;

    /// Encryption key to identity mapping.
    ///
    /// Used for Confidential account encryption keys and for auditor/mediator/shared keys.
    #[pallet::storage]
    pub(super) type EncryptionKeyDid<T: Config> =
        StorageMap<_, Twox64Concat, EncryptionPublicKey, IdentityId, OptionQuery>;

    /// Recipient encryption keys a shared encryption key has been distributed to.
    #[pallet::storage]
    pub(super) type SharedKeyRecipients<T: Config> = StorageMap<
        _,
        Twox64Concat,
        EncryptionPublicKey,
        BoundedBTreeSet<EncryptionPublicKey, T::MaxSharedKeyRecipients>,
        ValueQuery,
    >;

    /// Confidential asset account to identity mapping.
    #[pallet::storage]
    pub type AccountDid<T: Config> =
        StorageMap<_, Twox64Concat, AccountPublicKey, IdentityId, OptionQuery>;

    /// Mapping of identity to their Confidential asset accounts.
    #[pallet::storage]
    pub(super) type DidAccounts<T: Config> = StorageNMap<
        _,
        (
            NMapKey<Twox64Concat, IdentityId>,
            NMapKey<Twox64Concat, AccountPublicKey>,
        ),
        (),
        OptionQuery,
    >;

    /// Confidential fee account to identity mapping.
    #[pallet::storage]
    pub type FeeAccountDid<T: Config> =
        StorageMap<_, Twox64Concat, AccountPublicKey, IdentityId, OptionQuery>;

    /// Mapping of Confidential account public keys to their encryption keys.
    #[pallet::storage]
    pub(super) type AccountEncryptionKey<T: Config> =
        StorageMap<_, Twox64Concat, AccountPublicKey, EncryptionPublicKey, OptionQuery>;

    /// Mapping of Confidential encryption keys to their public keys.
    #[pallet::storage]
    pub(super) type EncryptionKeyAccount<T: Config> =
        StorageMap<_, Twox64Concat, EncryptionPublicKey, AccountPublicKey, OptionQuery>;

    /// Confidential account asset registrations.
    ///
    /// The chain must prevent the same account from registering the same asset multiple times.
    ///
    /// This is a double map where the first key is the account public key and the second key is the asset ID.
    #[pallet::storage]
    pub(super) type AccountAssetRegistrations<T: Config> = StorageNMap<
        _,
        (
            NMapKey<Twox64Concat, AccountPublicKey>,
            NMapKey<Twox64Concat, ConfidentialAssetId>,
        ),
        bool,
        ValueQuery,
    >;

    /// Leaf storage for Confidential assets curve tree.
    ///
    /// A counted map is used since we need to support updating the leaves in the tree.
    #[pallet::storage]
    pub type AssetLeaves<T: Config> =
        CountedStorageMap<_, Twox64Concat, LeafIndex, AssetLeaf, OptionQuery>;

    /// Inner node storage for Confidential assets curve tree.
    #[pallet::storage]
    pub(super) type AssetInnerNodes<T: Config> =
        StorageMap<_, Twox64Concat, AssetNodeLocation, AssetInnerNode, OptionQuery>;

    /// The current CurveTree Root for Confidential assets curve tree.
    #[pallet::storage]
    pub(super) type AssetCurveTreeCurrentRoot<T: Config> =
        StorageValue<_, TimestampedAssetTreeRoot<T>, OptionQuery>;

    /// The height of the assets curve tree.
    #[pallet::storage]
    pub(crate) type AssetCurveTreeHeight<T: Config> = StorageValue<_, NodeLevel, ValueQuery>;

    /// Historical Confidential asset curve tree roots, keyed by block number.
    ///
    /// Proofs select a root by block number; roots are accepted only while younger than
    /// `MaxAssetCurveTreeRootAge`.  Old roots are pruned incrementally in `on_initialize`.
    #[pallet::storage]
    pub(super) type AssetCurveTreeRoots<T: Config> =
        StorageMap<_, Identity, BlockNumberFor<T>, TimestampedAssetTreeRoot<T>, OptionQuery>;

    /// The timestamp of the last asset curve tree root update.
    ///
    /// Used to re-stamp inactive curve trees at `MinCurveTreeRootUpdateInterval`.
    #[pallet::storage]
    pub(crate) type AssetCurveTreeLastUpdate<T: Config> =
        StorageValue<_, CurveTreeTimestamp<T>, ValueQuery>;

    /// The block number of the last asset curve tree root pruned.
    ///
    /// For keeping track of the current pruning point of the asset curve tree roots.
    #[pallet::storage]
    pub(crate) type AssetCurveTreeLastPruned<T: Config> =
        StorageValue<_, BlockNumberFor<T>, ValueQuery>;

    /// Leaf storage for Confidential accounts curve tree.
    ///
    /// The leaves are immutable, so we use a simple storage map.
    #[pallet::storage]
    pub(super) type AccountLeaves<T: Config> =
        StorageMap<_, Twox64Concat, LeafIndex, AccountStateCommitment, OptionQuery>;

    /// Next leaf index for Confidential accounts curve tree.
    ///
    /// This is used to allocate new leaves in the tree.
    #[pallet::storage]
    pub(super) type NextAccountLeafIndex<T: Config> = StorageValue<_, LeafIndex, ValueQuery>;

    /// The last committed leaf index for Confidential accounts curve tree.
    ///
    /// This is used to do batched inserts into the tree.
    #[pallet::storage]
    pub(super) type LastCommittedAccountLeafIndex<T: Config> =
        StorageValue<_, LeafIndex, ValueQuery>;

    /// Inner node storage for Confidential accounts curve tree.
    #[pallet::storage]
    pub(super) type AccountInnerNodes<T: Config> =
        StorageMap<_, Twox64Concat, AccountNodeLocation, AccountInnerNode, OptionQuery>;

    /// The current CurveTree Root for Confidential accounts curve tree.
    #[pallet::storage]
    pub(super) type AccountCurveTreeCurrentRoot<T: Config> =
        StorageValue<_, TimestampedAccountTreeRoot<T>, OptionQuery>;

    /// The height of the accounts curve tree.
    #[pallet::storage]
    pub(crate) type AccountCurveTreeHeight<T: Config> = StorageValue<_, NodeLevel, ValueQuery>;

    /// Historical Confidential account curve tree roots, keyed by block number.
    ///
    /// Proofs select a root by block number; roots are accepted only while younger than
    /// `MaxAccountCurveTreeRootAge`.  Old roots are pruned incrementally in `on_initialize`.
    #[pallet::storage]
    pub(super) type AccountCurveTreeRoots<T: Config> =
        StorageMap<_, Identity, BlockNumberFor<T>, TimestampedAccountTreeRoot<T>, OptionQuery>;

    /// The timestamp of the last account curve tree root update.
    ///
    /// Used to re-stamp inactive curve trees at `MinCurveTreeRootUpdateInterval`.
    #[pallet::storage]
    pub(crate) type AccountCurveTreeLastUpdate<T: Config> =
        StorageValue<_, CurveTreeTimestamp<T>, ValueQuery>;

    /// The block number of the last account curve tree root pruned.
    ///
    /// For keeping track of the current pruning point of the account curve tree roots.
    #[pallet::storage]
    pub(crate) type AccountCurveTreeLastPruned<T: Config> =
        StorageValue<_, BlockNumberFor<T>, ValueQuery>;

    /// Nullifiers consumed by Confidential account state updates.
    ///
    /// This prevents replay of a state-consuming proof (mint, affirmation, counter update,
    /// claim, or revert) whose account state has already been spent.
    #[pallet::storage]
    pub(super) type AccountStateCommitmentNullifiers<T: Config> =
        StorageMap<_, Identity, AccountStateNullifier, (), OptionQuery>;

    /// Leaf storage for Confidential fee accounts curve tree.
    ///
    /// The leaves are immutable, so we use a simple storage map.
    #[pallet::storage]
    pub(super) type FeeAccountLeaves<T: Config> =
        StorageMap<_, Twox64Concat, LeafIndex, FeeAccountStateCommitment, OptionQuery>;

    /// Next leaf index for Confidential fee accounts curve tree.
    ///
    /// This is used to allocate new leaves in the tree.
    #[pallet::storage]
    pub(super) type NextFeeAccountLeafIndex<T: Config> = StorageValue<_, LeafIndex, ValueQuery>;

    /// The last committed leaf index for Confidential fee accounts curve tree.
    ///
    /// This is used to do batched inserts into the tree.
    #[pallet::storage]
    pub(super) type LastCommittedFeeAccountLeafIndex<T: Config> =
        StorageValue<_, LeafIndex, ValueQuery>;

    /// Inner node storage for Confidential fee accounts curve tree.
    #[pallet::storage]
    pub(super) type FeeAccountInnerNodes<T: Config> =
        StorageMap<_, Twox64Concat, FeeAccountNodeLocation, FeeAccountInnerNode, OptionQuery>;

    /// The current CurveTree Root for Confidential fee accounts curve tree.
    #[pallet::storage]
    pub(super) type FeeAccountCurveTreeCurrentRoot<T: Config> =
        StorageValue<_, TimestampedFeeAccountTreeRoot<T>, OptionQuery>;

    /// The height of the fee accounts curve tree.
    #[pallet::storage]
    pub(crate) type FeeAccountCurveTreeHeight<T: Config> = StorageValue<_, NodeLevel, ValueQuery>;

    /// Historical Confidential fee account curve tree roots, keyed by block number.
    ///
    /// Proofs select a root by block number; roots are accepted only while younger than
    /// `MaxFeeAccountCurveTreeRootAge`.  Old roots are pruned incrementally in `on_initialize`.
    #[pallet::storage]
    pub(super) type FeeAccountCurveTreeRoots<T: Config> =
        StorageMap<_, Identity, BlockNumberFor<T>, TimestampedFeeAccountTreeRoot<T>, OptionQuery>;

    /// The timestamp of the last fee account curve tree root update.
    ///
    /// Used to re-stamp inactive curve trees at `MinCurveTreeRootUpdateInterval`.
    #[pallet::storage]
    pub(crate) type FeeAccountCurveTreeLastUpdate<T: Config> =
        StorageValue<_, CurveTreeTimestamp<T>, ValueQuery>;

    /// The block number of the last fee account curve tree root pruned.
    ///
    /// For keeping track of the current pruning point of the fee account curve tree roots.
    #[pallet::storage]
    pub(crate) type FeeAccountCurveTreeLastPruned<T: Config> =
        StorageValue<_, BlockNumberFor<T>, ValueQuery>;

    /// Nullifiers consumed by Confidential fee account state updates.
    ///
    /// This prevents replay of a fee-account state update or fee payment whose committed state
    /// has already been spent.
    #[pallet::storage]
    pub(super) type FeeAccountStateCommitmentNullifiers<T: Config> =
        StorageMap<_, Identity, FeeAccountStateNullifier, (), OptionQuery>;

    /// The settlement status, keyed by settlement reference.
    #[pallet::storage]
    pub(crate) type SettlementState<T: Config> =
        StorageMap<_, Identity, SettlementRef, SettlementStatus, OptionQuery>;

    /// The settlement memo, keyed by settlement reference.
    #[pallet::storage]
    pub(crate) type SettlementMemo<T: Config> = StorageMap<
        _,
        Identity,
        SettlementRef,
        BoundedVec<u8, <PolymeshLimits as DartLimits>::MaxSettlementMemoLength>,
        OptionQuery,
    >;

    /// The encrypted settlement legs.
    ///
    /// This is a double map keyed by settlement reference and leg ID.
    #[pallet::storage]
    pub(crate) type SettlementLegs<T: Config> = StorageNMap<
        _,
        (NMapKey<Identity, SettlementRef>, NMapKey<Identity, LegId>),
        LegEncrypted,
        OptionQuery,
    >;

    /// The number of legs in each settlement, keyed by settlement reference.
    #[pallet::storage]
    pub(crate) type SettlementLegCount<T: Config> =
        StorageMap<_, Identity, SettlementRef, Compact<u32>, OptionQuery>;

    /// The number of pending affirmations for a settlement.
    /// This is used to track when a settlement can be executed.
    #[pallet::storage]
    pub(crate) type SettlementPendingAffirmations<T: Config> =
        StorageMap<_, Identity, SettlementRef, u32, ValueQuery>;

    /// The number of pending finalizations for a settlement.
    /// This is used to track when a settlement can be finalized and all storage can be cleaned up.
    #[pallet::storage]
    pub(crate) type SettlementPendingFinalizations<T: Config> =
        StorageMap<_, Identity, SettlementRef, u32, ValueQuery>;

    /// The affirmation status of each party in a settlement leg.
    /// This is a triple map where the first key is the settlement ID, the second key is the leg ID, and the third key is the party (sender, receiver, mediator).
    #[pallet::storage]
    pub(crate) type LegAffirmationStatus<T: Config> = StorageNMap<
        _,
        (
            NMapKey<Identity, SettlementRef>,
            NMapKey<Identity, LegId>,
            NMapKey<Identity, LegAffirmParty>,
        ),
        AffirmationStatus,
        OptionQuery,
    >;

    /// For settlement legs with revealed asset IDs, this keeps track of the mediators' affirmation keys.
    #[pallet::storage]
    pub(crate) type LegMediators<T: Config> = StorageNMap<
        _,
        (NMapKey<Identity, SettlementRef>, NMapKey<Identity, LegId>),
        LegMediatorKeys,
        OptionQuery,
    >;

    /// Required-claim spec for each gated role.
    ///
    /// `None` means the role is permissionless (preserves dev behavior).
    /// Mediators fall back to the auditor spec when no mediator spec is set.
    #[pallet::storage]
    pub(crate) type RequiredClaims<T: Config> =
        StorageMap<_, Twox64Concat, RoleKind, RequiredClaim<T>, OptionQuery>;

    /// The WorkerSessionId for the current block, started lazily on first use and cleared in
    /// `on_finalize`.
    #[pallet::storage]
    pub(crate) type CurrentWorkerSessionId<T: Config> =
        StorageValue<_, WorkerSessionId, OptionQuery>;

    #[pallet::genesis_config]
    #[derive(frame_support::DefaultNoBound)]
    pub struct GenesisConfig<T> {
        /// Trusted KYC claim issuer for all gated roles; `None` blocks all roles.
        pub trusted_issuer: Option<IdentityId>,
        #[serde(skip)]
        pub _config: sp_std::marker::PhantomData<T>,
    }

    #[pallet::genesis_build]
    impl<T: Config> BuildGenesisConfig for GenesisConfig<T> {
        fn build(&self) {
            Pallet::<T>::initialize_required_claims(self.trusted_issuer);
            // Initialize the curve tree heights.
            AssetCurveTreeHeight::<T>::put(ASSET_TREE_HEIGHT);
            AccountCurveTreeHeight::<T>::put(ACCOUNT_TREE_HEIGHT);
            FeeAccountCurveTreeHeight::<T>::put(FEE_ACCOUNT_TREE_HEIGHT);
        }
    }

    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        fn on_runtime_upgrade() -> Weight {
            let mut weight = Weight::zero();

            // DART protocol upgrades change the parameter serialization.  Regenerate the
            // cached parameters when they were generated by an older protocol version, so
            // runtime (fallback) verification can load them instead of using incompatible
            // bytes from the previous version.
            weight = weight.saturating_add(T::DbWeight::get().reads_writes(1, 0));
            match Self::generate_and_save_dart_params() {
                Some(true) | None => {
                    weight = weight
                        .saturating_add(<T as Config>::WeightInfo::generate_and_save_dart_params());
                }
                Some(false) => (),
            }

            if AssetCurveTreeHeight::<T>::get() == 0 {
                // We need to initialize the curve tree heights to the correct values.
                AssetCurveTreeHeight::<T>::put(ASSET_TREE_HEIGHT);
                AccountCurveTreeHeight::<T>::put(ACCOUNT_TREE_HEIGHT);
                FeeAccountCurveTreeHeight::<T>::put(FEE_ACCOUNT_TREE_HEIGHT);
                weight = weight.saturating_add(T::DbWeight::get().reads_writes(1, 3));

                // MAINNET: Block all roles without a spec, so no one can act before Root installs
                // the correct claim requirements (Mainnet safety).
                Pallet::<T>::initialize_required_claims(None);
                weight = weight.saturating_add(T::DbWeight::get().reads_writes(3, 3));
            } else {
                weight = weight.saturating_add(T::DbWeight::get().reads_writes(1, 0));
            }

            // If the curve-trees are empty initialize the last pruned block numbers to the current block number to prevent pruning old historical blocks.
            let block_number = frame_system::Pallet::<T>::block_number();
            if NextAssetId::<T>::get() == 0 {
                AssetCurveTreeLastPruned::<T>::put(block_number);
                weight = weight.saturating_add(T::DbWeight::get().reads_writes(0, 1));
            }
            if NextAccountLeafIndex::<T>::get() == 0 {
                AccountCurveTreeLastPruned::<T>::put(block_number);
                weight = weight.saturating_add(T::DbWeight::get().reads_writes(0, 1));
            }
            if NextFeeAccountLeafIndex::<T>::get() == 0 {
                FeeAccountCurveTreeLastPruned::<T>::put(block_number);
                weight = weight.saturating_add(T::DbWeight::get().reads_writes(0, 1));
            }
            weight = weight.saturating_add(T::DbWeight::get().reads_writes(3, 0));

            weight
        }

        fn on_initialize(_n: BlockNumberFor<T>) -> Weight {
            Self::init_block()
        }

        fn on_finalize(_n: BlockNumberFor<T>) {
            Self::finalize_block();
        }
    }

    #[pallet::extra_constants]
    impl<T: Config> Pallet<T> {
        /// Get the Confidential Assets fee pallet id.
        pub fn pallet_fee_id() -> PalletId {
            CONFIDENTIAL_ASSETS_FEE_ID
        }

        /// Get the Confidential Assets fee account id.
        pub fn fee_account_id() -> T::AccountId {
            Self::pallet_fee_id().into_account_truncating()
        }
    }

    #[pallet::call]
    impl<T: Config> Pallet<T> {
        /// Register Confidential accounts and their encryption keys.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The account registration proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed or lacks call permissions.
        /// * `TooManyProofs` if the proof exceeds `MaxKeysPerRegProof`.
        /// * `AccountAlreadyCreated` if a Confidential account is already registered.
        /// * `EncryptionKeyAlreadyRegistered` if an encryption key is already registered.
        /// * `NotAccountOwner` if an account key is already registered to another identity as a fee
        ///   account.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(0)]
        #[pallet::weight(<T as Config>::WeightInfo::register_accounts(proof.len() as u32))]
        pub fn register_accounts(
            origin: OriginFor<T>,
            proof: AccountRegistrationProof<PolymeshLimits>,
        ) -> DispatchResult {
            let caller_did = PalletIdentity::<T>::ensure_perms(origin)?;
            ensure!(
                proof.len() <= T::MaxKeysPerRegProof::get() as usize,
                Error::<T>::TooManyProofs
            );

            // Ensure the accounts haven't already been registered.
            for account in &proof.accounts {
                if let Some(fee_account_did) = FeeAccountDid::<T>::get(&account.acct) {
                    ensure!(fee_account_did == caller_did, Error::<T>::NotAccountOwner);
                }
                // Ensure the dart account doesn't exist.
                ensure!(
                    !AccountDid::<T>::contains_key(&account.acct),
                    Error::<T>::AccountAlreadyCreated
                );
                // Ensure the encryption key doesn't exist.
                ensure!(
                    !EncryptionKeyDid::<T>::contains_key(&account.enc),
                    Error::<T>::EncryptionKeyAlreadyRegistered,
                );
                // Link the dart account to the caller's identity.
                AccountDid::<T>::insert(&account.acct, caller_did);
                // Link the caller's identity to the dart account.
                DidAccounts::<T>::insert((caller_did, &account.acct), ());
                // Link the encryption key to the caller's identity.
                EncryptionKeyDid::<T>::insert(&account.enc, caller_did);
                // Link the encryption key to the dart account.
                AccountEncryptionKey::<T>::insert(&account.acct, &account.enc);
                // Link the dart account to the encryption key.
                EncryptionKeyAccount::<T>::insert(&account.enc, &account.acct);

                Self::deposit_event(Event::<T>::AccountRegistered {
                    caller_did,
                    account: account.acct,
                    encryption_key: account.enc,
                });
            }

            // Verify the proof.
            Self::submit_and_wait(VerifyDartAssetRequest::AccountRegistration {
                did: caller_did.into(),
                proof,
            })?;

            Ok(())
        }

        /// Register encryption keys for auditors/mediators.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The auditor/mediator encryption registration proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed or lacks call permissions.
        /// * `TooManyProofs` if the proof exceeds `MaxKeysPerRegProof`.
        /// * `EncryptionKeyAlreadyRegistered` if an encryption key is already registered.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(1)]
        #[pallet::weight(<T as Config>::WeightInfo::register_encryption_keys(proof.len() as u32))]
        pub fn register_encryption_keys(
            origin: OriginFor<T>,
            proof: EncryptionKeyRegistrationProof<PolymeshLimits>,
        ) -> DispatchResult {
            let caller_did = PalletIdentity::<T>::ensure_perms(origin)?;
            ensure!(
                proof.len() <= T::MaxKeysPerRegProof::get() as usize,
                Error::<T>::TooManyProofs
            );

            for encryption_key in &proof.keys {
                Self::base_register_encryption_key(caller_did, *encryption_key)?;
            }

            // Verify the proof.
            Self::submit_and_wait(VerifyDartAssetRequest::EncryptionKeyRegistration {
                did: caller_did.into(),
                proof,
            })?;

            Ok(())
        }

        /// Create a new Confidential asset.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `name` - Asset name.
        /// * `symbol` - Asset symbol.
        /// * `decimals` - Asset decimals.
        /// * `mediators` - Mediator account and encryption keys.
        /// * `auditors` - Auditor encryption keys.
        /// * `data` - Extra asset metadata.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed or lacks call permissions.
        /// * `InvalidAssetName` if `name` is empty.
        /// * `NameTooLong` if `name` exceeds `MAX_NAME_LEN`.
        /// * `SymbolTooLong` if `symbol` exceeds `MAX_SYMBOL_LEN`.
        /// * `TooManyDecimals` if `decimals` exceeds `MAX_DECIMALS`.
        /// * `MissingRequiredClaim` if the caller lacks the asset-creator claim, or a selected
        ///   auditor/mediator lacks the required role claim.
        /// * `AccountMissing` if a mediator Confidential account is not registered.
        /// * `EncryptionKeyMissing` if an auditor/mediator encryption key is not registered.
        /// * `EncryptionKeyNotShared` if a mediator key was neither the account's own key nor
        ///   shared with it.
        /// * `NoAuditorsOrMediators` if neither auditors nor mediators are provided.
        /// * `AssetStateInvalid` if the asset keys or asset state cannot be built/committed.
        /// * `AssetIdOverflow` if no more asset IDs are available.
        #[pallet::call_index(2)]
        #[pallet::weight(<T as Config>::WeightInfo::create_asset(
            mediators.len().saturating_add(auditors.len()) as u32
        ))]
        pub fn create_asset(
            origin: OriginFor<T>,
            name: Name,
            symbol: Symbol,
            decimals: u8,
            mediators: MediatorKeys,
            auditors: AuditorKeys,
            data: BoundedVec<u8, T::MaxAssetDataLength>,
        ) -> DispatchResult {
            let issuer = PalletIdentity::<T>::ensure_perms(origin)?;

            Self::base_create_asset(issuer, name, symbol, decimals, mediators, auditors, data)?;
            Ok(())
        }

        /// Batch register multiple accounts and assets.
        ///
        /// This is used to initialize the first account state commitment of the Confidential asset for the Confidential account.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.  They must be the owner of the Confidential account.
        /// * `proof` - The Batched Account asset registration proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed or lacks call permissions.
        /// * `TooManyProofs` if the proof exceeds `MaxAccountAssetRegProofs`.
        /// * `AccountMissing` if the Confidential account is not registered.
        /// * `EncryptionKeyMissing` if the account's encryption key is missing.
        /// * `EncryptionKeyMismatch` if the proof key doesn't match the account's registered key.
        /// * `AssetMissing` if the Confidential asset is not registered.
        /// * `AccountAssetAlreadyRegistered` if the Confidential account has already registered the
        ///   Confidential asset.
        /// * `NotAccountOwner` if the caller is not the owner of the Confidential account.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(3)]
        #[pallet::weight(<T as Config>::WeightInfo::register_account_assets_with_leaf(proof.len() as u32))]
        pub fn register_account_assets(
            origin: OriginFor<T>,
            proof: BatchedAccountAssetRegistrationProof<PolymeshLimits>,
        ) -> DispatchResult {
            // Ensure the caller is allowed to make this call.
            let caller_did = PalletIdentity::<T>::ensure_perms(origin)?;
            ensure!(
                proof.len() <= T::MaxAccountAssetRegProofs::get() as usize,
                Error::<T>::TooManyProofs
            );

            let mut seen_account = BTreeSet::new();
            let mut seen_asset = BTreeSet::new();
            let mut registrations = Vec::with_capacity(proof.proofs.len());
            for p in &proof.proofs {
                if !seen_account.contains(&p.account) {
                    seen_account.insert(p.account.clone());
                    // Ensure the Confidential account is registered to the caller's identity.
                    let key_did = Self::ensure_dart_account_and_encryption_key_registered(
                        &p.account.acct,
                        &p.account.enc,
                    )?;
                    ensure!(key_did == caller_did, Error::<T>::NotAccountOwner);
                }
                if !seen_asset.contains(&p.asset_id) {
                    seen_asset.insert(p.asset_id);
                    // Ensure the Confidential asset exists.
                    Self::ensure_dart_asset_exists(p.asset_id)?;
                }

                // Ensure the Confidential account hasn't already registered the Confidential asset.
                ensure!(
                    !AccountAssetRegistrations::<T>::get((&p.account.acct, &p.asset_id)),
                    Error::<T>::AccountAssetAlreadyRegistered
                );
                AccountAssetRegistrations::<T>::insert((&p.account.acct, &p.asset_id), true);

                registrations.push((p.account, p.asset_id, p.counter, p.account_state_commitment));
            }

            // Verify the proof.
            // TODO: Support force-transfer/freeze keys (`pk_t`) once the pallet tracks them per asset.
            Self::submit_and_wait(VerifyDartAssetRequest::BatchedAccountAssetRegistration {
                did: caller_did.into(),
                asset_lookup: AssetPkTLookup::new(),
                proof,
            })?;

            // Process each registration.
            for (account, asset_id, counter, account_state_commitment) in registrations {
                // Insert the new account state commitment from the proof into the account curve tree.
                Self::insert_account_leaf(
                    account_state_commitment,
                    AccountStateUpdateAction::AccountAssetRegistration {
                        account: account.acct,
                        asset_id,
                        counter,
                    },
                )?;

                // Emit an event for the account asset registration.
                Self::deposit_event(Event::<T>::AccountAssetRegistered {
                    caller_did,
                    asset_id,
                    account: account.acct,
                });
            }

            Ok(())
        }

        /// Mint a Confidential asset.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call. They must be the owner of the Confidential asset and Confidential account.
        /// * `proof` - The minting proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed or lacks call permissions.
        /// * `AccountMissing` if the Confidential account is not registered.
        /// * `EncryptionKeyMissing` if the account's encryption key is missing.
        /// * `EncryptionKeyMismatch` if the proof encryption key doesn't match the account's key.
        /// * `NotAccountOwner` if the caller is not the owner of the Confidential account.
        /// * `AssetMissing` if the Confidential asset is not registered.
        /// * `NotAssetOwner` if the caller is not the owner of the Confidential asset.
        /// * `MaxTotalSupplyExceeded` if the new total supply would exceed the configured maximum.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(4)]
        #[pallet::weight(<T as Config>::WeightInfo::mint_asset_with_leaf())]
        pub fn mint_asset(
            origin: OriginFor<T>,
            proof: AssetMintingProof<PolymeshLimits>,
        ) -> DispatchResult {
            // Ensure the caller has the required permissions to mint the asset.
            let caller_did =
                Self::ensure_dart_account_permissions(origin, &proof.pk, &proof.pk_enc)?;

            // Ensure the caller is the owner of the Confidential asset.
            let mut asset_details = Self::ensure_dart_asset_owner(caller_did, proof.asset_id)?;

            // Update the total supply of the Confidential asset and ensure it does not exceed the maximum total supply.
            let amount = proof.amount as Balance;
            asset_details.total_supply = asset_details
                .total_supply
                .checked_add(amount)
                .ok_or(Error::<T>::MaxTotalSupplyExceeded)?;
            ensure!(
                asset_details.total_supply <= T::MaxTotalSupply::get(),
                Error::<T>::MaxTotalSupplyExceeded
            );

            let asset_id = proof.asset_id;
            let account = proof.pk;
            // Handle the account state update proof and verify the nullifier.
            Self::handle_account_state_update_proof(proof, |proof, root| {
                // Verify the proof.
                Self::submit_and_wait(VerifyDartAssetRequest::MintAsset {
                    did: caller_did.into(),
                    root,
                    proof,
                })
            })?;

            // Store the updated asset details.
            Details::<T>::insert(asset_id, &asset_details);

            // Emit an event for the asset minting.
            Self::deposit_event(Event::<T>::AssetMinted {
                caller_did,
                asset_id,
                amount,
                total_supply: asset_details.total_supply,
                account,
            });

            Ok(())
        }

        /// Create a new settlement.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The settlement proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `SettlementMissingLegs` if the settlement has no legs.
        /// * `SettlementTooManyLegs` if the settlement has more legs than the maximum allowed.
        /// * `SettlementAlreadyExists` if this settlement reference has already been created.
        /// * `AssetMissing` if a revealed asset or a leg's asset keys are missing.
        /// * `AssetIsFrozen` if a revealed asset is frozen.
        /// * `CurveTreeRootNotFound` if the asset curve-tree root is missing or expired.
        /// * `CurveTreeError` if a leg's mediator count cannot be derived.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(5)]
        #[pallet::weight(<T as Config>::WeightInfo::create_settlement(proof.legs.len() as u32))]
        pub fn create_settlement(
            origin: OriginFor<T>,
            proof: SettlementProof<PolymeshLimits>,
        ) -> DispatchResult {
            ensure_signed(origin)?;

            Self::base_create_settlement(proof, None)
        }

        /// Sender affirms a settlement leg.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The sender affirmation proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementNotPending` if the settlement is not pending.
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `AlreadyFinalized` if the sender has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the sender has already affirmed or the status
        ///   transition is otherwise invalid.
        /// * `NoPendingAffirmations` if the settlement's pending-affirmation counter is already
        ///   zero.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(6)]
        #[pallet::weight(<T as Config>::WeightInfo::sender_affirmation_with_leaf())]
        pub fn sender_affirmation(
            origin: OriginFor<T>,
            proof: SenderAffirmationProof<PolymeshLimits>,
        ) -> DispatchResult {
            ensure_signed(origin)?;

            Self::base_sender_affirmation(proof, None)
        }

        /// Receiver affirms a settlement leg.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The receiver affirmation proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementNotPending` if the settlement is not pending.
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `AlreadyFinalized` if the receiver has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the receiver has already affirmed or the
        ///   status transition is otherwise invalid.
        /// * `NoPendingAffirmations` if the settlement's pending-affirmation counter is already
        ///   zero.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(7)]
        #[pallet::weight(<T as Config>::WeightInfo::receiver_affirmation_with_leaf())]
        pub fn receiver_affirmation(
            origin: OriginFor<T>,
            proof: ReceiverAffirmationProof<PolymeshLimits>,
        ) -> DispatchResult {
            ensure_signed(origin)?;

            Self::base_receiver_affirmation(proof, None)
        }

        /// Mediator affirms a settlement leg.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The mediator affirmation proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementNotPending` if the settlement is not pending.
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `WrongMediatorId` if the mediator index is not valid for the leg.
        /// * `MissingLegMediators` if the revealed leg has no stored mediator keys.
        /// * `AlreadyAffirmed` if the mediator has already affirmed the leg.
        /// * `AlreadyRejected` if the mediator has already rejected the leg.
        /// * `AlreadyFinalized` if the mediator has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the requested status transition is invalid.
        /// * `NoPendingAffirmations` if the settlement's pending-affirmation counter is already
        ///   zero.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(8)]
        #[pallet::weight(
            <T as Config>::WeightInfo::mediator_affirmation().saturating_add(if proof.accept {
                Weight::zero()
            } else {
                Pallet::<T>::settlement_finalization_dispatch_weight(T::MaxSettlementLegs::get())
            })
        )]
        pub fn mediator_affirmation(
            origin: OriginFor<T>,
            proof: MediatorAffirmationProof<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            let base_weight = <T as Config>::WeightInfo::mediator_affirmation();
            // Only a reject can finalize the settlement.
            if proof.accept {
                Self::base_mediator_affirmation(proof, None)?;
                return Ok(Some(base_weight).into());
            }
            let settlement_ref = proof.leg_ref.settlement;
            let leg_count = Self::settlement_leg_count(settlement_ref);
            Self::base_mediator_affirmation(proof, None)?;
            Ok(Self::settlement_post_dispatch_info(
                settlement_ref,
                leg_count,
                base_weight,
            ))
        }

        /// Sender updates their counter after a settlement has been executed.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The sender update proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementNotExecuted` if the settlement has not been executed.
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `AlreadyFinalized` if the sender has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the leg is still pending or the status
        ///   transition is otherwise invalid.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(9)]
        #[pallet::weight(
            <T as Config>::WeightInfo::sender_update_counter_with_leaf()
                .saturating_add(Pallet::<T>::settlement_finalization_dispatch_weight(
                    T::MaxSettlementLegs::get(),
                ))
        )]
        pub fn sender_update_counter(
            origin: OriginFor<T>,
            proof: SenderCounterUpdateProof<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            let settlement_ref = proof.leg_ref.settlement;
            let leg_count = Self::settlement_leg_count(settlement_ref);
            Self::base_sender_update_counter(proof, None)?;
            Ok(Self::settlement_post_dispatch_info(
                settlement_ref,
                leg_count,
                <T as Config>::WeightInfo::sender_update_counter_with_leaf(),
            ))
        }

        /// Sender reverts their affirmation.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The sender revert affirmation proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementAlreadyExecuted` if the settlement is no longer pending or rejected: it has
        ///   been executed, or it has been finalized (including a rejected settlement whose
        ///   remaining parties have all finalized).
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `AlreadyFinalized` if the sender has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the sender has not affirmed the leg or the
        ///   status transition is otherwise invalid.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(10)]
        #[pallet::weight(
            <T as Config>::WeightInfo::sender_revert_affirmation_with_leaf()
                .saturating_add(Pallet::<T>::settlement_finalization_dispatch_weight(
                    T::MaxSettlementLegs::get(),
                ))
        )]
        pub fn sender_revert_affirmation(
            origin: OriginFor<T>,
            proof: SenderRevertAffirmationProof<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            let settlement_ref = proof.leg_ref.settlement;
            let leg_count = Self::settlement_leg_count(settlement_ref);
            Self::base_sender_revert_affirmation(proof, None)?;
            Ok(Self::settlement_post_dispatch_info(
                settlement_ref,
                leg_count,
                <T as Config>::WeightInfo::sender_revert_affirmation_with_leaf(),
            ))
        }

        /// Receiver reverts their affirmation.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The receiver revert affirmation proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementAlreadyExecuted` if the settlement is no longer pending or rejected: it has
        ///   been executed, or it has been finalized (including a rejected settlement whose
        ///   remaining parties have all finalized).
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `AlreadyFinalized` if the receiver has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the receiver has not affirmed the leg or the
        ///   status transition is otherwise invalid.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(11)]
        #[pallet::weight(
            <T as Config>::WeightInfo::receiver_revert_affirmation_with_leaf()
                .saturating_add(Pallet::<T>::settlement_finalization_dispatch_weight(
                    T::MaxSettlementLegs::get(),
                ))
        )]
        pub fn receiver_revert_affirmation(
            origin: OriginFor<T>,
            proof: ReceiverRevertAffirmationProof<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            let settlement_ref = proof.leg_ref.settlement;
            let leg_count = Self::settlement_leg_count(settlement_ref);
            Self::base_receiver_revert_affirmation(proof, None)?;
            Ok(Self::settlement_post_dispatch_info(
                settlement_ref,
                leg_count,
                <T as Config>::WeightInfo::receiver_revert_affirmation_with_leaf(),
            ))
        }

        /// Receiver claims their assets after a settlement has been executed.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The receiver claim proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementNotExecuted` if the settlement has not been executed.
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `AlreadyFinalized` if the receiver has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the receiver has not affirmed the leg or the
        ///   status transition is otherwise invalid.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(12)]
        #[pallet::weight(
            <T as Config>::WeightInfo::receiver_claim_with_leaf()
                .saturating_add(Pallet::<T>::settlement_finalization_dispatch_weight(
                    T::MaxSettlementLegs::get(),
                ))
        )]
        pub fn receiver_claim(
            origin: OriginFor<T>,
            proof: ReceiverClaimProof<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            let settlement_ref = proof.leg_ref.settlement;
            let leg_count = Self::settlement_leg_count(settlement_ref);
            Self::base_receiver_claim(proof, None)?;
            Ok(Self::settlement_post_dispatch_info(
                settlement_ref,
                leg_count,
                <T as Config>::WeightInfo::receiver_claim_with_leaf(),
            ))
        }

        /// Create a settlement with batched leg affirmations.
        ///
        /// All proofs in the batch are verified with a context derived from the signing account,
        /// so another account cannot extract and submit a subset of the batch.  Clients must
        /// generate the proofs with [`non_relayer_batch_proof_context`] for that account.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The settlement proof with batched leg affirmations.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `BatchedSettlementInvalidLegRefs` if an included affirmation references a different
        ///   settlement or leg.
        /// * `SettlementMissingLegs` if the settlement has no legs.
        /// * `SettlementTooManyLegs` if the settlement has more legs than the maximum allowed.
        /// * `SettlementAlreadyExists` if this settlement reference has already been created.
        /// * `AssetMissing` if a revealed asset or a leg's asset keys are missing.
        /// * `AssetIsFrozen` if a revealed asset is frozen.
        /// * `CurveTreeRootNotFound` if an asset or account curve-tree root is missing or expired.
        /// * `CurveTreeError` if a leg's mediator count cannot be derived.
        /// * `NullifierAlreadyUsed` if an included affirmation's account state nullifier has
        ///   already been used.
        /// * `SettlementNotPending`, `LegNotFound`, `AlreadyFinalized`,
        ///   `InvalidAffirmationStatusTransition`, or `NoPendingAffirmations` if an included
        ///   sender/receiver affirmation is invalid.
        /// * `InvalidProof` if the settlement or an included affirmation proof is invalid.
        #[pallet::call_index(13)]
        #[pallet::weight(<T as Config>::WeightInfo::batched_settlement(SettlementCounts {
            // Charge creation for every leg; `leg_affirmations` is optional and may be shorter.
            leg_count: proof.settlement.legs.len() as u32,
            ..proof.count_leg_affirmations()
        }))]
        pub fn batched_settlement(
            origin: OriginFor<T>,
            proof: BatchedSettlementProof<PolymeshLimits>,
        ) -> DispatchResult {
            let signer = ensure_signed(origin)?;
            let context = non_relayer_batch_proof_context(&signer);

            Self::base_batched_settlement(proof, Some(&context))
        }

        /// Batch register multiple fee accounts.
        ///
        /// This is used to register fee accounts for Confidential private fee payments.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The batched fee account registration proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed or lacks call permissions.
        /// * `TooManyProofs` if the proof exceeds `MaxFeeAccountRegProofs`.
        /// * `NotAccountOwner` if the account key is already registered to another identity as a
        ///   Confidential account.
        /// * `FeeAccountAlreadyRegistered` if a fee account is already registered.
        /// * `InvalidFeeAssetId` if the fee asset ID is invalid.
        /// * `AmountOverflow` if an amount does not fit the pallet balance type.
        /// * `InvalidProof` if the proof is invalid.
        /// * `InsufficientBalance` if the caller cannot fund the total fee-account deposit.
        #[pallet::call_index(14)]
        #[pallet::weight(<T as Config>::WeightInfo::register_fee_accounts_with_leaf(proof.len() as u32))]
        pub fn register_fee_accounts(
            origin: OriginFor<T>,
            proof: BatchedFeeAccountRegistrationProof<PolymeshLimits>,
        ) -> DispatchResult {
            let pallet_identity::PermissionedCallOriginData {
                sender,
                primary_did: caller_did,
                ..
            } = PalletIdentity::<T>::ensure_origin_call_permissions(origin)?;
            ensure!(
                proof.len() <= T::MaxFeeAccountRegProofs::get() as usize,
                Error::<T>::TooManyProofs
            );

            // Ensure the fee accounts haven't already been registered.
            let mut registrations = Vec::with_capacity(proof.proofs.len());
            for p in &proof.proofs {
                if let Some(account_did) = AccountDid::<T>::get(&p.account) {
                    ensure!(account_did == caller_did, Error::<T>::NotAccountOwner);
                }
                // Ensure the fee account doesn't exist.
                ensure!(
                    !FeeAccountDid::<T>::contains_key(&p.account),
                    Error::<T>::FeeAccountAlreadyRegistered
                );
                // Link the fee account to the caller's identity.
                FeeAccountDid::<T>::insert(&p.account, caller_did);

                // Ensure the fee asset id is valid.  Only one is supported now.
                ensure!(p.asset_id == FEE_ASSET_ID, Error::<T>::InvalidFeeAssetId);

                let amount = Self::amount_to_balance(p.amount)?;
                registrations.push((
                    p.account,
                    amount,
                    p.account_state_commitment,
                    p.update_action(),
                ));
            }

            // Deposit the total POLYX amount into the fee pool.
            let amount = Self::amount_to_balance(proof.total_amount(FEE_ASSET_ID))?;
            Self::fee_account_deposit(sender, amount)?;

            // Verify the proof.
            Self::submit_and_wait(VerifyDartAssetRequest::BatchedFeeAccountRegistration {
                did: caller_did.into(),
                proof,
            })?;

            // Process each registration.
            for (account, amount, account_state_commitment, update_action) in registrations {
                // Insert the new fee account state commitment from the proof into the fee account curve tree.
                Self::insert_fee_account_leaf(account_state_commitment, update_action)?;

                // Emit an event for the fee account registration.
                Self::deposit_event(Event::<T>::FeeAccountUpdated {
                    caller_did,
                    account,
                    is_registration: true,
                    amount,
                });
            }

            Ok(())
        }

        /// Top up a batch of fee accounts.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The batched fee account topup proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed or lacks call permissions.
        /// * `TooManyProofs` if the proof exceeds `MaxFeeAccountTopupProofs`.
        /// * `FeeAccountMissing` if a fee account is not registered.
        /// * `NotAccountOwner` if the caller does not own a fee account.
        /// * `InvalidFeeAssetId` if the fee asset ID is invalid.
        /// * `NullifierAlreadyUsed` if a nullifier is repeated in the batch or has already been
        ///   used on-chain.
        /// * `AmountOverflow` if an amount does not fit the pallet balance type.
        /// * `CurveTreeRootNotFound` if the fee-account curve-tree root is missing or expired.
        /// * `InvalidProof` if the proof is invalid.
        /// * `InsufficientBalance` if the caller cannot fund the total top-up.
        #[pallet::call_index(15)]
        #[pallet::weight(<T as Config>::WeightInfo::topup_fee_accounts_with_leaf(proof.len() as u32))]
        pub fn topup_fee_accounts(
            origin: OriginFor<T>,
            proof: BatchedFeeAccountTopupProof<PolymeshLimits>,
        ) -> DispatchResult {
            let pallet_identity::PermissionedCallOriginData {
                sender,
                primary_did: caller_did,
                ..
            } = PalletIdentity::<T>::ensure_origin_call_permissions(origin)?;
            ensure!(
                proof.len() <= T::MaxFeeAccountTopupProofs::get() as usize,
                Error::<T>::TooManyProofs
            );

            let mut seen_nullifier = BTreeSet::new();
            let mut topups = Vec::with_capacity(proof.proofs.len());
            for p in &proof.proofs {
                // Ensure the caller owns the fee account.
                let fee_account_did =
                    FeeAccountDid::<T>::get(&p.account).ok_or(Error::<T>::FeeAccountMissing)?;
                ensure!(fee_account_did == caller_did, Error::<T>::NotAccountOwner);
                // Ensure the fee asset id is valid.  Only one is supported now.
                ensure!(p.asset_id == FEE_ASSET_ID, Error::<T>::InvalidFeeAssetId);

                // Ensure the nullifier is unique.
                if seen_nullifier.contains(&p.nullifier) {
                    return Err(Error::<T>::NullifierAlreadyUsed.into());
                } else {
                    seen_nullifier.insert(p.nullifier);
                }
                // Ensure the nullifier is unique in storage.
                Self::ensure_fee_account_state_nullifier_unique(&p.nullifier)?;

                let amount = Self::amount_to_balance(p.amount)?;
                topups.push((
                    p.account,
                    amount,
                    p.updated_account_state_commitment,
                    p.update_action(),
                ));
            }

            // Deposit the total POLYX amount into the fee pool.
            let amount = Self::amount_to_balance(proof.total_amount(FEE_ASSET_ID))?;
            Self::fee_account_deposit(sender, amount)?;

            // Get the root block and curve tree root.
            let root_block: BlockNumberFor<T> = proof.root_block.into();
            let root = Self::get_fee_account_curve_tree_root(root_block)?;

            // Verify the proof.
            Self::submit_and_wait(VerifyDartAssetRequest::BatchedFeeAccountTopup {
                did: caller_did.into(),
                proof,
                root,
            })?;

            // Process each topup.
            for (account, amount, account_state_commitment, update_action) in topups {
                // Insert the new fee account state commitment from the proof into the fee account curve tree.
                Self::insert_fee_account_leaf(account_state_commitment, update_action)?;

                // Emit an event for the fee account topup.
                Self::deposit_event(Event::<T>::FeeAccountUpdated {
                    caller_did,
                    account,
                    is_registration: false,
                    amount,
                });
            }

            Ok(())
        }

        /// Submit a batch of proofs.
        ///
        /// All proofs in the batch are verified with a context derived from the signing account,
        /// so another account cannot extract and submit a subset of the batch.  Clients must
        /// generate the proofs with [`non_relayer_batch_proof_context`] for that account.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The batched proofs.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `TooManyProofs` if the batch exceeds `MaxBatchedProofs`.
        /// * `InvalidProof` if any included proof is invalid.
        /// * `SettlementMissingLegs`, `SettlementTooManyLegs`, `SettlementAlreadyExists`,
        ///   `AssetMissing`, `AssetIsFrozen`, `CurveTreeRootNotFound`, `CurveTreeError`, or
        ///   `BatchedSettlementInvalidLegRefs` for an included settlement or instant-settlement
        ///   proof.
        /// * `NullifierAlreadyUsed`, `SettlementNotFound`, `SettlementNotPending`,
        ///   `SettlementNotExecuted`, `SettlementAlreadyExecuted`, `NotLastPendingAffirmation`,
        ///   `LegNotFound`, `AlreadyAffirmed`, `AlreadyRejected`, `AlreadyFinalized`,
        ///   `InvalidAffirmationStatusTransition`, `NoPendingAffirmations`, `WrongMediatorId`,
        ///   `MissingLegMediators`, or `SettlementLegCountMismatch` for an included affirmation,
        ///   counter update, revert, claim, or instant affirmation proof.
        #[pallet::call_index(16)]
        #[pallet::weight(
            <T as Config>::WeightInfo::batched_proofs(&proof, T::MaxSettlementLegs::get())
        )]
        pub fn submit_batched_proofs(
            origin: OriginFor<T>,
            proof: BatchedProofs<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            let signer = ensure_signed(origin)?;
            ensure!(
                proof.len() <= T::MaxBatchedProofs::get() as usize,
                Error::<T>::TooManyProofs
            );

            let context = non_relayer_batch_proof_context(&signer);
            let actual_weight = Self::process_batched_proofs(proof, Some(&context))?;

            Ok(PostDispatchInfo {
                actual_weight: Some(actual_weight),
                pays_fee: Pays::Yes,
            })
        }

        /// Relayer submit a batch of proofs paid using a private fee payment.
        ///
        /// Users can use a Relayer service to submit their Confidential proofs for privacy (i.e., the origin is not the user).
        /// The Relayer is paid/reimbursed using a private fee payment from the user's Confidential fee account.
        ///
        /// Relayers can charge a commission fee on top of the transaction fee (i.e. `commission fee + transaction fee = fee amount`).
        ///
        /// Every proof in the batch is verified with a context derived from the fee payment's
        /// one-time nullifier.  The fee payment itself commits to the complete ordered batch and,
        /// unless broadcast, the submitting relayer.
        ///
        /// Relayers are responsible for checking the fee payment terms and the fee and batch proofs before submission.
        /// The signed extension checks whether the fee nullifier is already spent; a concurrent spend can still make
        /// that check stale before inclusion. Fee-payment roots are checked against the shorter relayer root-age limit
        /// during dispatch, so relayers should submit with enough time remaining for inclusion. If the batch proofs
        /// are invalid, the user is still responsible for paying the fee to the relayer.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.  This is the relayer.
        /// * `proof` - The fee payment proof and batched Confidential proofs.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NullifierAlreadyUsed` if the fee-payment nullifier has already been spent.
        /// * `RelayerCallMustBeTopLevel` if this call is nested or the signed extension did not run.
        /// * `TooManyProofs` if the batch exceeds `MaxBatchedProofs`.
        /// * `EmptyBatchedProofs` if the batch contains no proofs.
        /// * `AmountOverflow` if the fee amount does not fit the pallet balance type.
        /// * `InvalidFeeAssetId` if the fee asset ID is invalid.
        /// * `CurveTreeRootNotFound` if the fee-payment root is missing or too old.
        /// * `InvalidFeePaymentProof` if the fee payment proof is invalid.
        /// * `InsufficientBalance` if the fee pool cannot reimburse the relayer.
        ///
        /// Errors from processing the batched Confidential proofs do not fail this extrinsic.
        /// They are reported in the `RelayerBatchedProofs.batch_result` event after the fee payment
        /// has been verified and charged.
        #[pallet::call_index(17)]
        #[pallet::weight(<T as Config>::WeightInfo::relayer_submit_batched_proofs(
            &proof,
            T::MaxSettlementLegs::get(),
        ))]
        pub fn relayer_submit_batched_proofs(
            origin: OriginFor<T>,
            proof: FeePaymentWithBatchedProofs<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            let relayer = ensure_signed(origin)?;

            Self::base_relayer_submit_batched_proofs(relayer, proof)
        }

        /// Create and execute an instant settlement.
        ///
        /// All proofs in the instant settlement are verified with a context derived from the
        /// signing account, so another account cannot extract and submit a subset of the batch.
        /// Clients must generate the proofs with [`non_relayer_batch_proof_context`] for that
        /// account.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The settlement proof with batched leg affirmations.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `BatchedSettlementInvalidLegRefs` if the leg affirmations do not match the settlement
        ///   legs or a mediator rejected.
        /// * `SettlementMissingLegs` if the settlement has no legs.
        /// * `SettlementTooManyLegs` if the settlement has more legs than the maximum allowed.
        /// * `SettlementAlreadyExists` if this settlement reference has already been created.
        /// * `AssetMissing` if a revealed asset or a leg's asset keys are missing.
        /// * `AssetIsFrozen` if a revealed asset is frozen.
        /// * `CurveTreeRootNotFound` if an asset or account curve-tree root is missing or expired.
        /// * `CurveTreeError` if a leg's mediator count cannot be derived.
        /// * `NullifierAlreadyUsed` if an included affirmation's account state nullifier has
        ///   already been used.
        /// * `SettlementNotPending`, `LegNotFound`, `WrongMediatorId`, `MissingLegMediators`,
        ///   `AlreadyAffirmed`, `AlreadyRejected`, `AlreadyFinalized`,
        ///   `InvalidAffirmationStatusTransition`, or `NoPendingAffirmations` if an included
        ///   affirmation is invalid.
        /// * `SettlementNotExecuted` if the settlement did not finalize successfully.
        /// * `InvalidProof` if the settlement or an included affirmation proof is invalid.
        #[pallet::call_index(18)]
        #[pallet::weight(<T as Config>::WeightInfo::execute_instant_settlement(proof.count_leg_affirmations()))]
        pub fn execute_instant_settlement(
            origin: OriginFor<T>,
            proof: InstantSettlementProof<PolymeshLimits>,
        ) -> DispatchResult {
            let signer = ensure_signed(origin)?;
            let context = non_relayer_batch_proof_context(&signer);

            Self::base_execute_instant_settlement(proof, Some(&context))
        }

        /// Sender affirms a settlement leg as the last pending affirmation.
        ///
        /// This can only be used when the sender affirmation is the last pending affirmation for the settlement.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The instant sender affirmation proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NotLastPendingAffirmation` if this is not the settlement's last pending affirmation.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementNotPending` if the settlement is not pending.
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `AlreadyFinalized` if the sender has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the sender has already affirmed or the status
        ///   transition is otherwise invalid.
        /// * `NoPendingAffirmations` if the settlement's pending-affirmation counter is already
        ///   zero.
        /// * `SettlementNotExecuted` if the settlement did not execute after the affirmation.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(19)]
        #[pallet::weight(
            <T as Config>::WeightInfo::instant_sender_affirmation_with_leaf()
                .saturating_add(Pallet::<T>::settlement_finalization_dispatch_weight(
                    T::MaxSettlementLegs::get(),
                ))
        )]
        pub fn instant_sender_affirmation(
            origin: OriginFor<T>,
            proof: InstantSenderAffirmationProof<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            let settlement_ref = proof.leg_ref.settlement;
            let leg_count = Self::settlement_leg_count(settlement_ref);
            // Perform the base instant sender affirmation.
            Self::base_instant_sender_affirmation(proof, true, None)?;
            Ok(Self::settlement_post_dispatch_info(
                settlement_ref,
                leg_count,
                <T as Config>::WeightInfo::instant_sender_affirmation_with_leaf(),
            ))
        }

        /// Receiver affirms a settlement leg as the last pending affirmation.
        ///
        /// This can only be used when the receiver affirmation is the last pending affirmation for the settlement.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `proof` - The instant receiver affirmation proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `NotLastPendingAffirmation` if this is not the settlement's last pending affirmation.
        /// * `NullifierAlreadyUsed` if the account state nullifier has already been used.
        /// * `CurveTreeRootNotFound` if the account curve-tree root is missing or expired.
        /// * `SettlementNotFound` if the settlement is not found.
        /// * `SettlementNotPending` if the settlement is not pending.
        /// * `LegNotFound` if the leg is not found in the settlement.
        /// * `AlreadyFinalized` if the receiver has already finalized the leg.
        /// * `InvalidAffirmationStatusTransition` if the receiver has already affirmed or the
        ///   status transition is otherwise invalid.
        /// * `NoPendingAffirmations` if the settlement's pending-affirmation counter is already
        ///   zero.
        /// * `SettlementNotExecuted` if the settlement did not execute after the affirmation.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(20)]
        #[pallet::weight(
            <T as Config>::WeightInfo::instant_receiver_affirmation_with_leaf()
                .saturating_add(Pallet::<T>::settlement_finalization_dispatch_weight(
                    T::MaxSettlementLegs::get(),
                ))
        )]
        pub fn instant_receiver_affirmation(
            origin: OriginFor<T>,
            proof: InstantReceiverAffirmationProof<PolymeshLimits>,
        ) -> DispatchResultWithPostInfo {
            ensure_signed(origin)?;
            let settlement_ref = proof.leg_ref.settlement;
            let leg_count = Self::settlement_leg_count(settlement_ref);
            // Perform the base instant receiver affirmation.
            Self::base_instant_receiver_affirmation(proof, true, None)?;
            Ok(Self::settlement_post_dispatch_info(
                settlement_ref,
                leg_count,
                <T as Config>::WeightInfo::instant_receiver_affirmation_with_leaf(),
            ))
        }

        /// Set the required claim for a gated role (Root only).
        ///
        /// While a spec is set, a DID acting in that role must hold a live
        /// (unexpired) claim equal to `claim` from one of `trusted_issuers`.
        /// An empty issuer list blocks the role entirely (deny-all); remove the spec
        /// (see `remove_required_claim`) to restore permissionless behavior.
        /// Mediators fall back to the auditor spec when no mediator spec is set.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call (must be Root).
        /// * `role` - The gated role.
        /// * `claim` - The required claim (type, scope and value).
        /// * `trusted_issuers` - DIDs trusted to issue the required claim.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't Root.
        #[pallet::call_index(21)]
        #[pallet::weight(<T as Config>::WeightInfo::set_required_claim())]
        pub fn set_required_claim(
            origin: OriginFor<T>,
            role: RoleKind,
            claim: Claim,
            trusted_issuers: BoundedVec<IdentityId, T::MaxTrustedClaimIssuers>,
        ) -> DispatchResult {
            ensure_root(origin)?;

            Self::base_set_required_claim(role, claim, trusted_issuers)
        }

        /// Remove the required claim for a gated role (Root only).
        ///
        /// The role becomes permissionless again (mediators keep falling back to the
        /// auditor spec while that one is set).
        ///
        /// # Arguments
        /// * `origin` - The origin of the call (must be Root).
        /// * `role` - The gated role.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't Root.
        #[pallet::call_index(22)]
        #[pallet::weight(<T as Config>::WeightInfo::remove_required_claim())]
        pub fn remove_required_claim(origin: OriginFor<T>, role: RoleKind) -> DispatchResult {
            ensure_root(origin)?;

            RequiredClaims::<T>::remove(role);
            Self::deposit_event(Event::<T>::RequiredClaimRemoved { role });
            Ok(())
        }

        /// Register a new shared encryption key and distribute it to registered encryption keys.
        ///
        /// The shared key is linked to the caller's DID (normally the asset issuer). It can then
        /// be used as an asset auditor key, or as a mediator key by the owner of a Confidential
        /// account whose encryption key it was distributed to.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call (must meet the auditor requirements).
        /// * `proof` - The key distribution proof.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed.
        /// * `MissingRequiredClaim` if the caller doesn't meet the auditor requirements, or a
        ///   recipient's DID doesn't meet the auditor requirements.
        /// * `EncryptionKeyAlreadyRegistered` if the shared key is already registered.
        /// * `EncryptionKeyMissing` if a recipient key isn't registered.
        /// * `NoKeyRecipients` if the proof has no recipients.
        /// * `TooManySharedKeyRecipients` if the proof exceeds `MaxSharedKeyRecipients`.
        /// * `InvalidProof` if the proof is invalid.
        #[pallet::call_index(23)]
        #[pallet::weight(<T as Config>::WeightInfo::distribute_encryption_key(proof.recipient_pks.len() as u32))]
        pub fn distribute_encryption_key(
            origin: OriginFor<T>,
            proof: KeyDistributionProof<PolymeshLimits>,
        ) -> DispatchResult {
            let caller_did = PalletIdentity::<T>::ensure_perms(origin)?;

            Self::base_distribute_encryption_key(caller_did, proof)
        }

        /// Update the auditor and mediator encryption keys for an asset.
        ///
        /// The asset owner must retain the required live claims for every selected auditor and
        /// mediator. Existing settlements keep their creation-time encrypted legs and mediator set.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call.
        /// * `asset_id` - Confidential asset ID.
        /// * `mediators` - New mediator account and encryption keys.
        /// * `auditors` - New auditor encryption keys.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't signed or lacks call permissions.
        /// * `AssetMissing` if the Confidential asset is not registered.
        /// * `NotAssetOwner` if the caller is not the owner of the Confidential asset.
        /// * `AccountMissing` if a mediator Confidential account is not registered.
        /// * `EncryptionKeyMissing` if an auditor/mediator encryption key is not registered.
        /// * `EncryptionKeyNotShared` if a mediator key was neither the account's own key nor
        ///   shared with it.
        /// * `MissingRequiredClaim` if a selected auditor/mediator lacks the required role claim.
        /// * `NoAuditorsOrMediators` if neither auditors nor mediators are provided.
        /// * `AssetStateInvalid` if the asset keys or asset state cannot be built/committed.
        #[pallet::call_index(24)]
        #[pallet::weight(<T as Config>::WeightInfo::update_asset_keys(
            mediators.len().saturating_add(auditors.len()) as u32
        ))]
        pub fn update_asset_keys(
            origin: OriginFor<T>,
            asset_id: ConfidentialAssetId,
            mediators: MediatorKeys,
            auditors: AuditorKeys,
        ) -> DispatchResult {
            let caller_did = PalletIdentity::<T>::ensure_perms(origin)?;

            Self::base_update_asset_keys(caller_did, asset_id, mediators, auditors)
        }

        /// Set the freeze state as the issuer or Root. Only Root may change a Root freeze.
        ///
        /// # Arguments
        /// * `origin` - The origin of the call (asset issuer or Root).
        /// * `asset_id` - Confidential asset ID.
        /// * `frozen` - Whether the asset should be frozen.
        ///
        /// # Errors
        /// * `BadOrigin` if `origin` isn't Root, signed, or permitted to act for the asset owner.
        /// * `AssetMissing` if the Confidential asset is not registered.
        /// * `NotAssetOwner` if a signed caller is not the owner of the Confidential asset.
        /// * `AssetFrozenByRoot` if a non-Root caller tries to change or clear a Root freeze.
        /// * `AssetStateInvalid` if the updated asset state cannot be committed.
        #[pallet::call_index(25)]
        #[pallet::weight(<T as Config>::WeightInfo::set_asset_frozen())]
        pub fn set_asset_frozen(
            origin: OriginFor<T>,
            asset_id: ConfidentialAssetId,
            frozen: bool,
        ) -> DispatchResult {
            let caller_did = Self::asset_freeze_caller(origin)?;
            Self::base_set_asset_frozen(caller_did, asset_id, frozen)
        }
    }
}

impl<T: Config> Pallet<T> {
    fn settlement_leg_count(settlement_ref: SettlementRef) -> u32 {
        SettlementLegCount::<T>::get(settlement_ref)
            .map(|count| count.0)
            .unwrap_or_default()
    }

    /// Verify the provided leg count, read before the proof can finalize (and prune) the settlement.
    fn finalizing_leg_count(
        settlement_ref: SettlementRef,
        legs: Option<u8>,
    ) -> Result<(SettlementRef, u32), DispatchError> {
        let leg_count = Self::settlement_leg_count(settlement_ref);
        if let Some(legs) = legs {
            ensure!(
                u32::from(legs) == leg_count,
                Error::<T>::SettlementLegCountMismatch
            );
        }
        Ok((settlement_ref, leg_count))
    }

    pub fn settlement_finalization_dispatch_weight(leg_count: u32) -> Weight {
        <T as Config>::WeightInfo::finalize_settlement(leg_count)
            .saturating_add(T::DbWeight::get().reads(2))
    }

    /// Actual finalization weight, `leg_count` must be read before the settlement is finalized.
    fn settlement_finalization_actual_weight(
        settlement_ref: SettlementRef,
        leg_count: u32,
    ) -> Weight {
        if SettlementState::<T>::get(settlement_ref) == Some(SettlementStatus::Finalized) {
            <T as Config>::WeightInfo::finalize_settlement(leg_count)
        } else {
            Weight::zero()
        }
    }

    fn settlement_post_dispatch_info(
        settlement_ref: SettlementRef,
        leg_count: u32,
        base_weight: Weight,
    ) -> PostDispatchInfo {
        PostDispatchInfo {
            actual_weight: Some(
                base_weight
                    .saturating_add(T::DbWeight::get().reads(2))
                    .saturating_add(Self::settlement_finalization_actual_weight(
                        settlement_ref,
                        leg_count,
                    )),
            ),
            pays_fee: Pays::Yes,
        }
    }

    fn asset_freeze_caller(origin: OriginFor<T>) -> Result<Option<IdentityId>, DispatchError> {
        if ensure_root(origin.clone()).is_ok() {
            Ok(None)
        } else {
            Ok(Some(PalletIdentity::<T>::ensure_perms(origin)?))
        }
    }

    fn asset_freeze_origin(
        caller_did: Option<IdentityId>,
        asset_id: ConfidentialAssetId,
    ) -> Result<FreezeOrigin, DispatchError> {
        match caller_did {
            Some(did) => {
                Self::ensure_dart_asset_owner(did, asset_id)?;
                Ok(FreezeOrigin::Issuer)
            }
            None => {
                Self::ensure_dart_asset_exists(asset_id)?;
                Ok(FreezeOrigin::Root)
            }
        }
    }

    pub fn base_set_asset_frozen(
        caller_did: Option<IdentityId>,
        asset_id: ConfidentialAssetId,
        frozen: bool,
    ) -> DispatchResult {
        let freeze_origin = Self::asset_freeze_origin(caller_did, asset_id)?;
        let current = AssetFrozen::<T>::get(asset_id);
        ensure!(
            current != Some(FreezeOrigin::Root) || freeze_origin == FreezeOrigin::Root,
            Error::<T>::AssetFrozenByRoot
        );
        let next = if frozen { Some(freeze_origin) } else { None };
        if current == next {
            return Ok(());
        }
        let keys = Keys::<T>::get(asset_id).ok_or(Error::<T>::AssetMissing)?;
        AssetFrozen::<T>::set(asset_id, next);
        Self::recommit_asset_leaf(AssetState {
            asset_id,
            frozen,
            keys,
        })?;
        if frozen {
            Self::deposit_event(Event::<T>::AssetFrozen {
                asset_id,
                freeze_origin,
            });
        } else {
            Self::deposit_event(Event::<T>::AssetUnfrozen {
                asset_id,
                unfreeze_origin: freeze_origin,
            });
        }
        Ok(())
    }

    /// Set the required claim for a gated role.
    ///
    /// An empty issuer list blocks the role entirely (deny-all) until replaced.
    pub fn base_set_required_claim(
        role: RoleKind,
        claim: Claim,
        trusted_issuers: BoundedVec<IdentityId, T::MaxTrustedClaimIssuers>,
    ) -> DispatchResult {
        RequiredClaims::<T>::insert(
            role,
            RequiredClaim {
                claim: claim.clone(),
                trusted_issuers: trusted_issuers.clone(),
            },
        );
        Self::deposit_event(Event::<T>::RequiredClaimSet {
            role,
            claim,
            trusted_issuers,
        });
        Ok(())
    }

    /// Register a new shared encryption key for the caller and distribute it to the proof's
    /// recipient encryption keys.
    pub fn base_distribute_encryption_key(
        caller_did: IdentityId,
        proof: KeyDistributionProof<PolymeshLimits>,
    ) -> DispatchResult {
        let encryption_key = proof.public_key;
        let recipient_keys = &proof.recipient_pks;
        ensure!(!recipient_keys.is_empty(), Error::<T>::NoKeyRecipients);

        Self::ensure_role_claim(caller_did, RoleKind::Auditor)?;
        ensure!(
            !EncryptionKeyDid::<T>::contains_key(&encryption_key),
            Error::<T>::EncryptionKeyAlreadyRegistered
        );

        let mut recipients = BoundedBTreeSet::<_, T::MaxSharedKeyRecipients>::new();
        for recipient in recipient_keys {
            recipients
                .try_insert(*recipient)
                .map_err(|_| Error::<T>::TooManySharedKeyRecipients)?;
            let recipient_did = Self::ensure_encryption_key_registered(recipient)?;
            Self::ensure_role_claim(recipient_did, RoleKind::Auditor)?;
        }

        // The proof shows knowledge of the shared secret key, bound to the caller's DID.
        Self::submit_and_wait(VerifyDartAssetRequest::KeyDistribution {
            did: caller_did.into(),
            proof: proof.clone(),
        })?;

        Self::base_register_encryption_key(caller_did, encryption_key)?;
        SharedKeyRecipients::<T>::insert(&encryption_key, recipients);
        Self::deposit_event(Event::<T>::EncryptionKeyDistributed {
            caller_did,
            encryption_key,
            proof,
        });
        Ok(())
    }

    /// Register an encryption key to a DID and emit its registration event.
    fn base_register_encryption_key(
        did: IdentityId,
        encryption_key: EncryptionPublicKey,
    ) -> DispatchResult {
        ensure!(
            !EncryptionKeyDid::<T>::contains_key(&encryption_key),
            Error::<T>::EncryptionKeyAlreadyRegistered
        );
        EncryptionKeyDid::<T>::insert(&encryption_key, did);
        Self::deposit_event(Event::<T>::EncryptionKeyRegistered {
            caller_did: did,
            encryption_key,
        });
        Ok(())
    }

    /// Default spec: the role's default claim from `trusted_issuer`, or deny-all when `None`.
    fn default_required_claim(
        role: RoleKind,
        trusted_issuer: Option<IdentityId>,
    ) -> RequiredClaim<T> {
        let mut trusted_issuers = BoundedVec::new();
        if let Some(issuer) = trusted_issuer {
            // `MaxTrustedClaimIssuers` of zero leaves the role blocked.
            let _ = trusted_issuers.try_push(issuer);
        }
        RequiredClaim {
            claim: role.default_claim(),
            trusted_issuers,
        }
    }

    /// Install the default spec for every role without one.
    ///
    /// With no `trusted_issuer` all roles start blocked, so no one can act before Root
    /// installs the correct claim requirements (Mainnet safety).
    /// Root changes the spec per role via `set_required_claim`.
    pub(crate) fn initialize_required_claims(trusted_issuer: Option<IdentityId>) {
        for role in [
            RoleKind::AssetCreator,
            RoleKind::Auditor,
            RoleKind::Mediator,
        ] {
            if !RequiredClaims::<T>::contains_key(role) {
                RequiredClaims::<T>::insert(
                    role,
                    Self::default_required_claim(role, trusted_issuer),
                );
            }
        }
    }

    /// Resolve the effective claim spec for a role.
    ///
    /// Mediators fall back to the auditor spec when no mediator spec is set, so one
    /// spec can cover both auditors and mediators. Returns `None` when the role is
    /// permissionless.
    fn required_claim_for(role: RoleKind) -> Option<RequiredClaim<T>> {
        RequiredClaims::<T>::get(role).or_else(|| match role {
            RoleKind::Mediator => RequiredClaims::<T>::get(RoleKind::Auditor),
            _ => None,
        })
    }

    /// Ensure `did` holds a live (unexpired) claim equal to the one required for `role`
    /// from one of the role's trusted issuers.
    /// No-op while no spec applies (the role is permissionless).
    pub fn ensure_role_claim(did: IdentityId, role: RoleKind) -> Result<(), Error<T>> {
        if let Some(spec) = Self::required_claim_for(role) {
            let claim_type = spec.claim.claim_type();
            let scope = spec.claim.as_scope().cloned();
            let has_claim = spec.trusted_issuers.iter().any(|issuer| {
                PalletIdentity::<T>::fetch_claim(did, claim_type, *issuer, scope.clone())
                    .is_some_and(|id_claim| id_claim.claim == spec.claim)
            });
            ensure!(has_claim, Error::<T>::MissingRequiredClaim);
        }
        Ok(())
    }

    /// Create a new Confidential asset.
    pub fn base_create_asset(
        owner_did: IdentityId,
        name: Name,
        symbol: Symbol,
        decimals: u8,
        mediators: MediatorKeys,
        auditors: AuditorKeys,
        data: BoundedVec<u8, T::MaxAssetDataLength>,
    ) -> Result<ConfidentialAssetId, DispatchError> {
        // Ensure the name is valid.
        ensure!(!name.is_empty(), Error::<T>::InvalidAssetName);
        ensure!(name.len() <= MAX_NAME_LEN, Error::<T>::NameTooLong);
        // Ensure the symbol is valid.
        ensure!(symbol.len() <= MAX_SYMBOL_LEN, Error::<T>::SymbolTooLong);

        // Ensure `decimals` is valid.
        ensure!(decimals <= MAX_DECIMALS, Error::<T>::TooManyDecimals);

        // Ensure the owner meets the asset-creator requirements (if gated).
        Self::ensure_role_claim(owner_did, RoleKind::AssetCreator)?;

        // Ensure the auditor or mediator is registered.
        Self::ensure_mediators_registered(&mediators)?;
        Self::ensure_auditors_registered(&auditors)?;

        // Allocate a new asset ID.
        let asset_id = NextAssetId::<T>::get();
        // Increment the next asset ID for the next call.
        NextAssetId::<T>::put(asset_id.checked_add(1).ok_or(Error::<T>::AssetIdOverflow)?);

        // Create the asset details.
        let asset_detail = AssetDetails {
            total_supply: 0,
            owner_did,
            data: data.clone(),
        };
        // Store the asset details.
        Details::<T>::insert(asset_id, asset_detail);

        // Store the asset name.
        Names::<T>::insert(asset_id, &name);
        // Store the asset symbol.
        Symbols::<T>::insert(asset_id, &symbol);
        // Store the asset decimals.
        Decimals::<T>::insert(asset_id, decimals);

        // Add the asset ID to the owner's list of assets.
        OwnerAssets::<T>::insert((owner_did, asset_id), ());

        // Insert the asset state into the asset curve tree.
        Self::update_asset_leaf(owner_did, asset_id, &mediators, &auditors, true)?;

        // Emit the event for asset creation.
        Self::deposit_event(Event::<T>::AssetCreated {
            caller_did: owner_did,
            asset_id,
            mediators,
            auditors,
            name,
            symbol,
            decimals,
            data,
        });

        Ok(asset_id)
    }

    /// Update the keys for an existing asset after checking its owner and selected key roles.
    pub fn base_update_asset_keys(
        caller_did: IdentityId,
        asset_id: ConfidentialAssetId,
        mediators: MediatorKeys,
        auditors: AuditorKeys,
    ) -> DispatchResult {
        // Ensure the caller is the owner of the asset before updating keys.
        Self::ensure_dart_asset_owner(caller_did, asset_id)?;

        // Ensure that the new mediator and auditor keys are registered before updating the asset leaf.
        Self::ensure_mediators_registered(&mediators)?;
        Self::ensure_auditors_registered(&auditors)?;

        // Update the asset leaf with the new mediator and auditor keys.
        Self::update_asset_leaf(caller_did, asset_id, &mediators, &auditors, false)
    }

    /// Create a settlement from a settlement proof.
    ///
    /// The proof is verified with `ctx`; direct calls pass `None`, while batched entry points pass
    /// their derived submission context.
    pub fn base_create_settlement(
        proof: SettlementProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let settlement_ref = proof.settlement_ref();
        #[cfg(not(feature = "runtime-benchmarks"))]
        {
            // Ensure the settlement has at least one leg.
            ensure!(proof.legs.len() > 0, Error::<T>::SettlementMissingLegs);
        }
        ensure!(
            proof.legs.len() <= T::MaxSettlementLegs::get() as usize,
            Error::<T>::SettlementTooManyLegs
        );

        // Ensure that the settlement does not exist.  This also prevents replay of the same settlement proof.
        ensure!(
            !SettlementState::<T>::contains_key(settlement_ref),
            Error::<T>::SettlementAlreadyExists
        );

        // Handle revealed asset ids.
        let asset_lookup = Self::get_asset_keys_lookup(proof.revealed_asset_ids())?;

        // Get details of the settlement.
        let memo = proof.memo.clone();
        let proof_legs = proof.legs.clone();
        let root_block: BlockNumberFor<T> = proof.root_block.into();

        // Verify the settlement proof.
        let root = Self::get_asset_curve_tree_root(root_block)?;
        Self::submit_and_wait(VerifyDartAssetRequest::CreateSettlement {
            ctx: ctx.cloned(),
            root,
            asset_lookup: asset_lookup.clone(),
            proof,
        })?;

        // Set the settlement state to pending.
        SettlementState::<T>::insert(settlement_ref, SettlementStatus::Pending);

        // Initialize all affirmation statuses to Pending.
        let mut pending_affirmations = 0;
        for (leg_idx, leg) in proof_legs.iter().enumerate() {
            let leg_idx = leg_idx as LegId;
            let mediators = if let Some(asset_id) = leg.revealed_asset_id() {
                // When the asset ID is revealed, we need to save the mediator affirmation keys for the leg.
                let asset_keys = asset_lookup
                    .assets
                    .get(&asset_id)
                    .ok_or(Error::<T>::AssetMissing)?;
                LegMediators::<T>::insert(
                    (settlement_ref, leg_idx),
                    LegMediatorKeys {
                        mediators: asset_keys.mediators.clone(),
                    },
                );
                asset_keys.mediators.len() as u32
            } else {
                leg.mediator_count(&asset_lookup)
                    .map_err(Error::<T>::from)? as u32
            };

            pending_affirmations = pending_affirmations
                .saturating_add(2)
                .saturating_add(mediators); // Sender + Receiver + Mediators
            LegAffirmationStatus::<T>::insert(
                (settlement_ref, leg_idx, LegAffirmParty::Sender),
                AffirmationStatus::Pending,
            );
            LegAffirmationStatus::<T>::insert(
                (settlement_ref, leg_idx, LegAffirmParty::Receiver),
                AffirmationStatus::Pending,
            );
            for idx in 0..mediators {
                LegAffirmationStatus::<T>::insert(
                    (settlement_ref, leg_idx, LegAffirmParty::Mediator(idx as u8)),
                    AffirmationStatus::Pending,
                );
            }
        }
        // Store the number of pending affirmations for the settlement.
        SettlementPendingAffirmations::<T>::insert(settlement_ref, pending_affirmations);

        // Store the settlement memo.
        SettlementMemo::<T>::insert(settlement_ref, &memo);

        // Store the number of legs for the settlement.
        let leg_count = Compact(proof_legs.len() as u32);
        SettlementLegCount::<T>::insert(settlement_ref, leg_count);

        // Store the settlement legs.
        let mut legs = BoundedVec::new();
        for (leg_id, leg) in proof_legs.into_iter().enumerate() {
            let leg_id = leg_id as LegId;
            legs.force_push(leg.leg_enc().clone());

            SettlementLegs::<T>::insert((settlement_ref, leg_id), leg.leg_enc());
        }

        // Emit an event for the settlement creation.
        Self::deposit_event(Event::<T>::SettlementCreated {
            settlement_ref,
            asset_root_block: root_block,
            memo,
            legs,
        });

        Ok(())
    }

    /// Create a settlement with batched leg affirmations.
    ///
    /// The settlement proof and every included sender/receiver affirmation are verified with
    /// `ctx`, which the entry point derives from its submission mode.
    pub fn base_batched_settlement(
        proof: BatchedSettlementProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        // Ensure that the all the leg affirmations have the same settlement reference.
        ensure!(
            proof.check_leg_references(),
            Error::<T>::BatchedSettlementInvalidLegRefs
        );

        // Create the settlement with the provided proof.
        Self::base_create_settlement(proof.settlement, ctx)?;

        // Handle the leg affirmations in the proof.
        for leg_affirmation in proof.leg_affirmations {
            if let Some(sender_proof) = leg_affirmation.sender {
                Self::base_sender_affirmation(sender_proof, ctx)?;
            }
            if let Some(receiver_proof) = leg_affirmation.receiver {
                Self::base_receiver_affirmation(receiver_proof, ctx)?;
            }
        }

        Ok(())
    }

    /// Create, affirm, and finalize an instant settlement.
    ///
    /// The settlement proof, all mediator affirmations, and every instant sender/receiver
    /// affirmation are verified with `ctx`, which the entry point derives from its submission
    /// mode.
    pub fn base_execute_instant_settlement(
        proof: InstantSettlementProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        // Handle revealed asset ids, needed to check mediator affirmations in leg references.
        let asset_lookup = Self::get_asset_keys_lookup(proof.settlement.revealed_asset_ids())?;

        // Ensure that the all the leg affirmations have the same settlement reference.
        ensure!(
            proof.check_leg_references(&asset_lookup),
            Error::<T>::BatchedSettlementInvalidLegRefs
        );
        let settlement_ref = proof.settlement.settlement_ref();

        // Create the settlement with the provided proof.
        Self::base_create_settlement(proof.settlement, ctx)?;

        // Handle the leg affirmations in the proof.
        for leg_affirmation in proof.leg_affirmations {
            // Process mediator affirmations first.
            for mediator in leg_affirmation.mediators {
                Self::base_mediator_affirmation(mediator, ctx)?;
            }
            Self::base_instant_sender_affirmation(leg_affirmation.sender, false, ctx)?;
            Self::base_instant_receiver_affirmation(leg_affirmation.receiver, false, ctx)?;
        }

        // Ensure that the settlement has executed and finalized.
        Self::ensure_settlement_finalized(settlement_ref)?;

        Ok(())
    }

    /// Verify a sender affirmation and insert the updated account leaf.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    pub fn base_sender_affirmation(
        proof: SenderAffirmationProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        // Handle the account state update proof and verify the nullifier.
        Self::handle_account_state_update_proof(proof, |proof, root| {
            // Create an update settlement status instance.
            let update_settlement = UpdateSettlementStatus::<T>::new(proof.leg_ref)?;

            // Verify the sender affirmation proof and update the settlement and leg status.
            update_settlement.sender_affirmation(proof, root, ctx)
        })?;

        // Emit an event for the sender affirmation.
        Self::deposit_event(Event::<T>::SenderAffirmed { leg_ref });

        Ok(())
    }

    /// Verify a receiver affirmation and insert the updated account leaf.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    pub fn base_receiver_affirmation(
        proof: ReceiverAffirmationProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        // Handle the account state update proof and verify the nullifier.
        Self::handle_account_state_update_proof(proof, |proof, root| {
            // Create an update settlement status instance.
            let update_settlement = UpdateSettlementStatus::<T>::new(proof.leg_ref)?;

            // Verify the receiver affirmation proof and update the settlement and leg status.
            update_settlement.receiver_affirmation(proof, root, ctx)
        })?;

        // Emit an event for the receiver affirmation.
        Self::deposit_event(Event::<T>::ReceiverAffirmed { leg_ref });

        Ok(())
    }

    /// Verify an instant sender affirmation and insert the updated account leaf.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    /// When `normal_settlement` is true, this must be the settlement's last pending affirmation.
    pub fn base_instant_sender_affirmation(
        proof: InstantSenderAffirmationProof<PolymeshLimits>,
        normal_settlement: bool,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        let settlement_ref = leg_ref.settlement_ref();

        // If this is a normal settlement, ensure this is the last pending affirmation.
        if normal_settlement {
            // Ensure the sender affirmation is the last pending affirmation for the settlement.
            Self::ensure_last_pending_affirmation(settlement_ref, 1)?;
        }

        // Handle the account state update proof and verify the nullifier.
        Self::handle_account_state_update_proof(proof, |proof, root| {
            // Create an update settlement status instance.
            let update_settlement = UpdateSettlementStatus::<T>::new(proof.leg_ref)?;

            // Verify the instant sender affirmation proof and update the settlement and leg status.
            update_settlement.instant_sender_affirmation(proof, root, ctx)
        })?;

        // If this is a normal settlement, ensure the settlement has executed.
        if normal_settlement {
            // Ensure the settlement executed after the instant sender affirmation.
            Self::ensure_settlement_executed(settlement_ref)?;
        }

        // Emit an event for the sender affirmation.
        Self::deposit_event(Event::<T>::SenderAffirmed { leg_ref });
        Self::deposit_event(Event::<T>::SenderCounterUpdated { leg_ref });

        Ok(())
    }

    /// Verify an instant receiver affirmation and insert the updated account leaf.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    /// When `normal_settlement` is true, this must be the settlement's last pending affirmation.
    pub fn base_instant_receiver_affirmation(
        proof: InstantReceiverAffirmationProof<PolymeshLimits>,
        normal_settlement: bool,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        let settlement_ref = leg_ref.settlement_ref();

        // For normal settlements, ensure this is the last pending affirmation.
        if normal_settlement {
            // Ensure the receiver affirmation is the last pending affirmation for the settlement.
            Self::ensure_last_pending_affirmation(settlement_ref, 1)?;
        }

        // Handle the account state update proof and verify the nullifier.
        Self::handle_account_state_update_proof(proof, |proof, root| {
            // Create an update settlement status instance.
            let update_settlement = UpdateSettlementStatus::<T>::new(proof.leg_ref)?;

            // Verify the instant receiver affirmation proof and update the settlement and leg status.
            update_settlement.instant_receiver_affirmation(proof, root, ctx)
        })?;

        // For normal settlements, ensure the settlement has executed.
        if normal_settlement {
            // Ensure the settlement executed after the instant receiver affirmation.
            // A trustee settlement whose other parties are all finalized also finalizes here.
            Self::ensure_settlement_executed_or_finalized(settlement_ref)?;
        }

        // Emit an event for the receiver affirmation.
        Self::deposit_event(Event::<T>::ReceiverAffirmed { leg_ref });
        Self::deposit_event(Event::<T>::ReceiverClaimed { leg_ref });

        Ok(())
    }

    /// Ensure that the settlement has the expected number of pending affirmations.
    pub fn ensure_last_pending_affirmation(
        settlement_ref: SettlementRef,
        expected_pending: u32,
    ) -> Result<(), DispatchError> {
        let pending_affirmations = SettlementPendingAffirmations::<T>::get(settlement_ref);
        ensure!(
            pending_affirmations == expected_pending,
            Error::<T>::NotLastPendingAffirmation
        );
        Ok(())
    }

    /// Ensure that the settlement has been finalized.
    pub fn ensure_settlement_finalized(settlement_ref: SettlementRef) -> Result<(), DispatchError> {
        let settlement_status =
            SettlementState::<T>::get(settlement_ref).ok_or(Error::<T>::SettlementNotFound)?;
        ensure!(
            settlement_status == SettlementStatus::Finalized,
            Error::<T>::SettlementNotExecuted
        );
        Ok(())
    }

    /// Ensure that the settlement has been executed.
    pub fn ensure_settlement_executed(settlement_ref: SettlementRef) -> Result<(), DispatchError> {
        let settlement_status =
            SettlementState::<T>::get(settlement_ref).ok_or(Error::<T>::SettlementNotFound)?;
        ensure!(
            settlement_status == SettlementStatus::Executed,
            Error::<T>::SettlementNotExecuted
        );
        Ok(())
    }

    /// Ensure that the settlement has been executed or finalized.
    pub fn ensure_settlement_executed_or_finalized(
        settlement_ref: SettlementRef,
    ) -> Result<(), DispatchError> {
        let settlement_status =
            SettlementState::<T>::get(settlement_ref).ok_or(Error::<T>::SettlementNotFound)?;
        ensure!(
            matches!(
                settlement_status,
                SettlementStatus::Executed | SettlementStatus::Finalized
            ),
            Error::<T>::SettlementNotExecuted
        );
        Ok(())
    }

    /// Verify a mediator affirmation.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    pub fn base_mediator_affirmation(
        proof: MediatorAffirmationProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        let accept = proof.accept;
        let key_index = proof.key_index;
        // Create an update settlement status instance.
        let update_settlement = UpdateSettlementStatus::<T>::new(leg_ref)?;

        // Verify the mediator affirmation proof and update the settlement and leg status.
        update_settlement.mediator_affirmation(proof, ctx)?;

        // Emit an event for the mediator affirmation.
        if accept {
            Self::deposit_event(Event::<T>::MediatorAffirmed { leg_ref, key_index });
        } else {
            Self::deposit_event(Event::<T>::MediatorRejected { leg_ref, key_index });
        }

        Ok(())
    }

    /// Verify a sender counter update and insert the updated account leaf.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    pub fn base_sender_update_counter(
        proof: SenderCounterUpdateProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        // Handle the account state update proof and verify the nullifier.
        Self::handle_account_state_update_proof(proof, |proof, root| {
            // Create an update settlement status instance.
            let update_settlement = UpdateSettlementStatus::<T>::new(proof.leg_ref)?;

            // Verify the sender update proof and update the settlement and leg status.
            update_settlement.sender_counter_update(proof, root, ctx)
        })?;

        // Emit an event for the sender update counter.
        Self::deposit_event(Event::<T>::SenderCounterUpdated { leg_ref });

        Ok(())
    }

    /// Verify a sender revert affirmation and insert the updated account leaf.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    pub fn base_sender_revert_affirmation(
        proof: SenderRevertAffirmationProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        // Handle the account state update proof and verify the nullifier.
        Self::handle_account_state_update_proof(proof, |proof, root| {
            // Create an update settlement status instance.
            let update_settlement = UpdateSettlementStatus::<T>::new(proof.leg_ref)?;

            // Verify the sender revert affirmation proof and update the settlement and leg status.
            update_settlement.sender_revert_affirmation(proof, root, ctx)
        })?;

        // Emit an event for the sender revert affirmation.
        Self::deposit_event(Event::<T>::SenderAffirmationReverted { leg_ref });

        Ok(())
    }

    /// Verify a receiver revert affirmation and insert the updated account leaf.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    pub fn base_receiver_revert_affirmation(
        proof: ReceiverRevertAffirmationProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        // Handle the account state update proof and verify the nullifier.
        Self::handle_account_state_update_proof(proof, |proof, root| {
            // Create an update settlement status instance.
            let update_settlement = UpdateSettlementStatus::<T>::new(proof.leg_ref)?;

            // Verify the receiver revert affirmation proof and update the settlement and leg status.
            update_settlement.receiver_revert_affirmation(proof, root, ctx)
        })?;

        // Emit an event for the receiver revert affirmation.
        Self::deposit_event(Event::<T>::ReceiverAffirmationReverted { leg_ref });

        Ok(())
    }

    /// Verify a receiver claim and insert the updated account leaf.
    ///
    /// The proof is verified with the submission context `ctx` selected by the entry point.
    pub fn base_receiver_claim(
        proof: ReceiverClaimProof<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> DispatchResult {
        let leg_ref = proof.leg_ref;
        // Handle the account state update proof and verify the nullifier.
        Self::handle_account_state_update_proof(proof, |proof, root| {
            // Create an update settlement status instance.
            let update_settlement = UpdateSettlementStatus::<T>::new(proof.leg_ref)?;

            // Verify the receiver claim proof and update the settlement and leg status.
            update_settlement.receiver_claim(proof, root, ctx)
        })?;

        // Emit an event for the receiver claim.
        Self::deposit_event(Event::<T>::ReceiverClaimed { leg_ref });

        Ok(())
    }

    /// Verify a relayer fee payment and process its batched proofs atomically.
    ///
    /// The batch proofs are verified with a context derived from the fee payment's one-time
    /// nullifier.  The payment and its reimbursement persist even when the batch fails.
    pub fn base_relayer_submit_batched_proofs(
        relayer: T::AccountId,
        proof: FeePaymentWithBatchedProofs<PolymeshLimits>,
    ) -> DispatchResultWithPostInfo {
        // The fee-payment nullifier is checked first: if it was already burnt by a competing
        // transaction (for example another batch spending the same fee state), the proof is
        // never verified, so only charge for this cheap storage lookup.
        if FeeAccountStateCommitmentNullifiers::<T>::contains_key(&proof.fee_payment.nullifier) {
            return Err(DispatchErrorWithPostInfo {
                post_info: Some(T::DbWeight::get().reads(1)).into(),
                error: Error::<T>::NullifierAlreadyUsed.into(),
            });
        }

        ensure!(
            pallet::RelayerSubmitExtensionMarker::<T>::exists(),
            Error::<T>::RelayerCallMustBeTopLevel
        );

        ensure!(
            proof.batched_proofs.len() <= T::MaxBatchedProofs::get() as usize,
            Error::<T>::TooManyProofs
        );

        #[cfg(not(feature = "runtime-benchmarks"))]
        {
            // Ensure the batched proofs is not empty.
            ensure!(
                !proof.batched_proofs.proofs.is_empty(),
                Error::<T>::EmptyBatchedProofs
            );
        }

        // Verify the fee payment proof.
        let target = if proof.is_broadcast {
            // If the proof is broadcast, anyone can submit it and receive the fee.
            None
        } else {
            // Otherwise, only the relayer who submits the proof can receive the fee.
            Some(relayer.encode())
        };
        let batch_hash = proof.fee_payment_ctx(target.as_deref());
        let context = relayer_batch_proof_context(&proof.fee_payment.nullifier);
        let ctx = Some(&context);
        let verify_res = Self::verify_fee_payment(relayer.clone(), batch_hash, proof.fee_payment);

        // If the fee payment verification fails, return an error but still charge the relayer
        // for the verification cost.
        let amount = match verify_res {
            Ok(amount) => amount,
            Err(error) => {
                return Err(DispatchErrorWithPostInfo {
                    post_info: Some(<T as Config>::WeightInfo::verify_fee_payment_with_leaf())
                        .into(),
                    error,
                });
            }
        };

        // Process the batched Confidential proofs.  The proofs are processed inside of a transaction so that
        // if any proof fails, the entire batch is reverted (but the relayer is still paid).
        let batch_result = Self::process_batched_proofs_atomic(proof.batched_proofs, ctx);
        // A failed batch is charged the full declared weight.
        let actual_weight = batch_result.as_ref().ok().map(|weight| {
            <T as Config>::WeightInfo::verify_fee_payment_with_leaf().saturating_add(*weight)
        });

        // Emit an event for the relayer batched proofs submission.
        Self::deposit_event(Event::<T>::RelayerBatchedProofs {
            relayer,
            batch_hash,
            amount,
            batch_result: batch_result.map(|_| ()),
        });

        Ok(actual_weight.into())
    }

    pub fn relayer_submit_batched_fee_info(
        batch: &BatchedProofs<PolymeshLimits>,
        extension_weight: Weight,
    ) -> RelayerSubmitBatchedFeeInfo<BalanceOf<T>>
    where
        T::RuntimeCall: Dispatchable<Info = DispatchInfo>,
    {
        let dispatch_info = DispatchInfo {
            call_weight: <T as Config>::WeightInfo::relayer_batched_proofs(
                batch,
                T::MaxSettlementLegs::get(),
            ),
            extension_weight,
            class: DispatchClass::Normal,
            pays_fee: Pays::Yes,
        };
        let call_len = Self::estimate_relayer_submit_batched_len(batch);
        let len_bytes = Compact(call_len).encoded_size() as u32;
        let len = RELAYER_SUBMIT_BATCHED_PROOFS_EXTRINSIC_OVERHEAD
            .saturating_add(call_len)
            .saturating_add(len_bytes);
        RelayerSubmitBatchedFeeInfo {
            weight: dispatch_info.total_weight(),
            fee: pallet_transaction_payment::Pallet::<T>::compute_fee(
                len,
                &dispatch_info,
                0u32.into(),
            ),
        }
    }

    /// Estimates the SCALE-encoded length of the `relayer_submit_batched_proofs` call itself
    /// (excluding the extrinsic preamble, address, signature, and transaction extensions).
    ///
    /// The fee payment proof isn't available yet at this point (its size depends on the fee
    /// amount, which is what we're trying to determine), so its length is estimated from the
    /// current fee account curve tree height.
    pub fn estimate_relayer_submit_batched_len(batch: &BatchedProofs<PolymeshLimits>) -> u32 {
        // `estimate_encoded_size` requires a positive height; an empty tree still needs one level
        // for the fee account's own registration/topup proof.
        let height = FeeAccountCurveTreeHeight::<T>::get().max(1);
        let fee_payment_proof_len =
            FeeAccountPaymentProof::<PolymeshLimits>::estimate_encoded_size(height);
        // +1 for `FeePaymentWithBatchedProofs::is_broadcast`, which isn't part of the payment proof.
        batch.encoded_size() as u32 + fee_payment_proof_len as u32 + 1
    }

    /// Verify a fee payment proof and withdraw the payment to the relayer.
    ///
    /// `batch_hash` commits to the complete ordered proof batch and the target/broadcast mode.
    /// Fee-account state that is spent here cannot be reused for another payment.
    pub fn verify_fee_payment(
        relayer: T::AccountId,
        batch_hash: ProofHash,
        proof: FeeAccountPaymentProof<PolymeshLimits>,
    ) -> Result<BalanceOf<T>, DispatchError> {
        let account_state_commitment = proof.updated_account_state_commitment;
        let update_action = proof.update_action();
        let amount = Self::amount_to_balance(proof.amount)?;

        // Ensure the fee asset id is valid.  Only one is supported now.
        ensure!(
            proof.asset_id == FEE_ASSET_ID,
            Error::<T>::InvalidFeeAssetId
        );

        // Get the root block and curve tree root.
        let root_block: BlockNumberFor<T> = proof.root_block.into();
        let root = Self::get_fee_account_curve_tree_root(root_block)?;

        // Verify the proof.
        Self::submit_and_wait(VerifyDartAssetRequest::FeeAccountPayment {
            ctx: batch_hash,
            root,
            proof,
        })
        .map_err(|_| Error::<T>::InvalidFeePaymentProof)?;

        // Insert the new fee account state commitment from the proof into the fee account curve tree.
        Self::insert_fee_account_leaf(account_state_commitment, update_action)?;

        // Withdraw the fee amount from the fee pool.
        Self::fee_account_withdraw(relayer.clone(), amount)?;

        Ok(amount)
    }

    /// Process a batch of proofs inside a transaction.
    ///
    /// Uses the same `ctx` semantics as [`Self::process_batched_proofs`], but rolls back every
    /// storage change if any proof fails.
    pub fn process_batched_proofs_atomic(
        proof: BatchedProofs<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> Result<Weight, DispatchError> {
        use frame_support::storage::TransactionOutcome;
        frame_support::storage::with_transaction(|| {
            let res = Self::process_batched_proofs(proof, ctx);
            if res.is_ok() {
                TransactionOutcome::Commit(res)
            } else {
                TransactionOutcome::Rollback(res)
            }
        })
    }

    /// Process a batch of proofs, this should be called inside a transaction.
    ///
    /// `ctx` is forwarded to every proof verifier; callers must supply the context for their
    /// submission mode.  There is no fallback to an unbound context.
    ///
    /// Returns the actual weight used.
    pub fn process_batched_proofs(
        proof: BatchedProofs<PolymeshLimits>,
        ctx: Option<&Vec<u8>>,
    ) -> Result<Weight, DispatchError> {
        let mut weight = Weight::zero();
        for proof in proof.proofs {
            weight = weight.saturating_add(<T as Config>::WeightInfo::batched_proof_base(&proof));
            let finalizing = match proof {
                BatchedProof::CreateSettlement(p) => {
                    Self::base_create_settlement(p, ctx)?;
                    None
                }
                BatchedProof::SenderAffirmation(p) => {
                    Self::base_sender_affirmation(p, ctx)?;
                    None
                }
                BatchedProof::ReceiverAffirmation(p) => {
                    Self::base_receiver_affirmation(p, ctx)?;
                    None
                }
                BatchedProof::MediatorAffirmation(p, legs) => {
                    // Only a mediator reject can finalize.
                    let finalizing = if p.accept {
                        None
                    } else {
                        Some(Self::finalizing_leg_count(p.leg_ref.settlement, legs)?)
                    };
                    Self::base_mediator_affirmation(p, ctx)?;
                    finalizing
                }
                BatchedProof::SenderCounterUpdate(p, legs) => {
                    let finalizing = Self::finalizing_leg_count(p.leg_ref.settlement, legs)?;
                    Self::base_sender_update_counter(p, ctx)?;
                    Some(finalizing)
                }
                BatchedProof::SenderRevertAffirmation(p, legs) => {
                    let finalizing = Self::finalizing_leg_count(p.leg_ref.settlement, legs)?;
                    Self::base_sender_revert_affirmation(p, ctx)?;
                    Some(finalizing)
                }
                BatchedProof::ReceiverRevertAffirmation(p, legs) => {
                    let finalizing = Self::finalizing_leg_count(p.leg_ref.settlement, legs)?;
                    Self::base_receiver_revert_affirmation(p, ctx)?;
                    Some(finalizing)
                }
                BatchedProof::ReceiverClaim(p, legs) => {
                    let finalizing = Self::finalizing_leg_count(p.leg_ref.settlement, legs)?;
                    Self::base_receiver_claim(p, ctx)?;
                    Some(finalizing)
                }
                BatchedProof::ExecuteInstantSettlement(p) => {
                    Self::base_execute_instant_settlement(p, ctx)?;
                    None
                }
                BatchedProof::InstantSenderAffirmation(p, legs) => {
                    let finalizing = Self::finalizing_leg_count(p.leg_ref.settlement, legs)?;
                    Self::base_instant_sender_affirmation(p, true, ctx)?;
                    Some(finalizing)
                }
                BatchedProof::InstantReceiverAffirmation(p, legs) => {
                    let finalizing = Self::finalizing_leg_count(p.leg_ref.settlement, legs)?;
                    Self::base_instant_receiver_affirmation(p, true, ctx)?;
                    Some(finalizing)
                }
            };

            // Check if the settlement was finalized and add its weight contribution.
            if let Some((settlement_ref, leg_count)) = finalizing {
                weight = weight.saturating_add(Self::settlement_finalization_actual_weight(
                    settlement_ref,
                    leg_count,
                ));
            }
        }
        Ok(weight)
    }

    /// Handle account state update proof verification and insertion.
    pub fn handle_account_state_update_proof<P: AccountStateUpdate>(
        proof: P,
        verify: impl FnOnce(P, AccountTreeRoot) -> DispatchResult,
    ) -> DispatchResult {
        let nullifier = proof.nullifier();
        let update_action = proof.update_action();
        let account_commitment = proof.account_state_commitment();
        // Ensure the nullifier is unique.
        Self::ensure_account_state_nullifier_unique(&nullifier)?;

        // Verify the account state update proof.
        let root_block: BlockNumberFor<T> = proof.root_block().into();
        let root = Self::get_account_curve_tree_root(root_block)?;
        verify(proof, root)?;

        // Insert the update account state commitment into the account curve tree.
        Self::insert_account_leaf(account_commitment, update_action)?;

        Ok(())
    }

    /// Get the asset curve tree interface.
    pub fn get_asset_curve_tree() -> Result<AssetCurveTree<T>, Error<T>> {
        Ok(AssetCurveTree::<T>::new(ASSET_TREE_HEIGHT)?)
    }

    /// Get the account curve tree interface.
    pub fn get_account_curve_tree() -> Result<AccountCurveTree<T>, Error<T>> {
        Ok(AccountCurveTree::<T>::new(ACCOUNT_TREE_HEIGHT)?)
    }

    /// Get the fee account curve tree interface.
    pub fn get_fee_account_curve_tree() -> Result<FeeAccountCurveTree<T>, Error<T>> {
        Ok(FeeAccountCurveTree::<T>::new(FEE_ACCOUNT_TREE_HEIGHT)?)
    }

    /// Update the asset leaf in the asset curve tree.
    fn update_asset_leaf(
        caller_did: IdentityId,
        asset_id: ConfidentialAssetId,
        mediators: &MediatorKeys,
        auditors: &AuditorKeys,
        is_create: bool,
    ) -> DispatchResult {
        // Require at least one auditor/mediator.
        ensure!(
            (mediators.len().saturating_add(auditors.len())) > 0,
            Error::<T>::NoAuditorsOrMediators
        );

        // Create the Asset keys.
        let keys = AssetKeys::new_bounded::<PolymeshLimits>(mediators, auditors)
            .map_err(|_| Error::<T>::AssetStateInvalid)?;
        Keys::<T>::insert(asset_id, &keys);

        // Create the Asset State.
        let asset_state = AssetState {
            asset_id,
            frozen: AssetFrozen::<T>::get(asset_id).is_some(),
            keys,
        };
        Self::recommit_asset_leaf(asset_state)?;

        // Emit an event for the asset state update.
        if !is_create {
            // Only emit the AssetUpdated event for updates, not for the initial creation.
            Self::deposit_event(Event::<T>::AssetUpdated {
                caller_did,
                asset_id,
                auditors: auditors.clone(),
                mediators: mediators.clone(),
            });
        }
        Ok(())
    }

    fn recommit_asset_leaf(asset_state: AssetState) -> DispatchResult {
        let leaf_index = asset_state.asset_id.into();
        let req = UpdateAssetStateRequest::new(asset_state);
        let resp = if Self::use_host_worker() {
            req.update(Self::session_id()?)
                .map_err(|_| Error::<T>::AssetStateInvalid)?
        } else {
            Self::ensure_dart_params_loaded();
            req.do_update().map_err(|_| Error::<T>::AssetStateInvalid)?
        };

        let asset_leaf = resp.asset_leaf();
        Self::get_asset_curve_tree()?.update_leaf(leaf_index, asset_leaf)?;
        Self::deposit_event(Event::<T>::AssetStateLeafUpdated {
            leaf_index,
            asset_leaf,
        });
        Ok(())
    }

    /// Insert a new account state commitment into the account curve tree.
    fn insert_account_leaf(
        account_commitment: AccountStateCommitment,
        update_action: AccountStateUpdateAction,
    ) -> Result<(), Error<T>> {
        if let Some(nullifier) = update_action.nullifier() {
            // Burn the nullifier for the old account commitment to ensure it cannot be used again.
            AccountStateCommitmentNullifiers::<T>::try_mutate(nullifier, |maybe_val| {
                if maybe_val.is_some() {
                    return Err(Error::<T>::NullifierAlreadyUsed);
                }
                *maybe_val = Some(());
                Ok(())
            })?;
        }

        // Insert the new account leaf.
        let leaf_index = Self::next_account_leaf_index();
        AccountLeaves::<T>::set(leaf_index, Some(account_commitment));

        // Emit an event for the account curve tree update.
        Self::deposit_event(Event::<T>::AccountStateLeafInserted {
            leaf_index,
            account_commitment,
        });
        Self::deposit_event(Event::<T>::AccountStateUpdated {
            leaf_index,
            account_commitment,
            update_action,
        });

        Ok(())
    }

    /// Insert a new fee account state commitment into the fee account curve tree.
    fn insert_fee_account_leaf(
        fee_account_commitment: FeeAccountStateCommitment,
        update_action: FeeAccountStateUpdateAction,
    ) -> Result<(), Error<T>> {
        if let Some(nullifier) = update_action.nullifier() {
            // Burn the nullifier for the old fee account commitment to ensure it cannot be used again.
            FeeAccountStateCommitmentNullifiers::<T>::try_mutate(nullifier, |maybe_val| {
                if maybe_val.is_some() {
                    return Err(Error::<T>::NullifierAlreadyUsed);
                }
                *maybe_val = Some(());
                Ok(())
            })?;
        }

        // Insert the new fee account leaf.
        let leaf_index = Self::next_fee_account_leaf_index();
        FeeAccountLeaves::<T>::set(leaf_index, Some(fee_account_commitment));

        // Emit an event for the fee account curve tree update.
        Self::deposit_event(Event::<T>::FeeAccountStateLeafInserted {
            leaf_index,
            fee_account_commitment,
        });
        Self::deposit_event(Event::<T>::FeeAccountStateUpdated {
            leaf_index,
            fee_account_commitment,
            update_action,
        });
        Ok(())
    }

    /// Get the next account leaf index.
    pub fn next_account_leaf_index() -> LeafIndex {
        let leaf_index = NextAccountLeafIndex::<T>::get();
        // Increment the next leaf index for the next call.
        NextAccountLeafIndex::<T>::put(leaf_index.saturating_add(1));
        leaf_index
    }

    /// Get the next fee account leaf index.
    pub fn next_fee_account_leaf_index() -> LeafIndex {
        let leaf_index = NextFeeAccountLeafIndex::<T>::get();
        // Increment the next leaf index for the next call.
        NextFeeAccountLeafIndex::<T>::put(leaf_index.saturating_add(1));
        leaf_index
    }

    /// Ensure account state nullifier is unique.
    pub fn ensure_account_state_nullifier_unique(
        nullifier: &AccountStateNullifier,
    ) -> Result<(), Error<T>> {
        // Ensure the nullifier is not already used.
        ensure!(
            !AccountStateCommitmentNullifiers::<T>::contains_key(nullifier),
            Error::<T>::NullifierAlreadyUsed
        );
        Ok(())
    }

    /// Ensure fee account state nullifier is unique.
    pub fn ensure_fee_account_state_nullifier_unique(
        nullifier: &FeeAccountStateNullifier,
    ) -> Result<(), Error<T>> {
        // Ensure the nullifier is not already used.
        ensure!(
            !FeeAccountStateCommitmentNullifiers::<T>::contains_key(nullifier),
            Error::<T>::NullifierAlreadyUsed
        );
        Ok(())
    }

    /// Ensure Confidential account is registered and linked to the given encryption key.
    pub fn ensure_dart_account_and_encryption_key_registered(
        account: &AccountPublicKey,
        encryption: &EncryptionPublicKey,
    ) -> Result<IdentityId, Error<T>> {
        let identity_id = Self::ensure_dart_account_registered(account)?;
        let account_encryption =
            AccountEncryptionKey::<T>::get(account).ok_or(Error::<T>::EncryptionKeyMissing)?;
        ensure!(
            account_encryption == *encryption,
            Error::<T>::EncryptionKeyMismatch
        );
        Ok(identity_id)
    }

    /// Ensure Confidential account is registered.
    pub fn ensure_dart_account_registered(
        account: &AccountPublicKey,
    ) -> Result<IdentityId, Error<T>> {
        AccountDid::<T>::get(account).ok_or(Error::<T>::AccountMissing)
    }

    /// Ensure the caller's identity is the owner of the Confidential account.
    pub fn ensure_dart_account_owner(
        caller_did: IdentityId,
        account: &AccountPublicKey,
    ) -> Result<(), DispatchError> {
        let owner_did = Self::ensure_dart_account_registered(account)?;
        ensure!(owner_did == caller_did, Error::<T>::NotAccountOwner);
        Ok(())
    }

    /// Ensure the caller's identity is the owner of the Confidential asset.
    pub fn ensure_dart_asset_owner(
        caller_did: IdentityId,
        asset_id: ConfidentialAssetId,
    ) -> Result<AssetDetails<T>, DispatchError> {
        // Ensure the Confidential asset exists.
        let asset_detail = Self::ensure_dart_asset_exists(asset_id)?;
        // Ensure the caller's identity is the owner of the Confidential asset.
        ensure!(
            asset_detail.owner_did == caller_did,
            Error::<T>::NotAssetOwner
        );
        Ok(asset_detail)
    }

    /// Ensure the caller owns the Confidential account and its registered encryption key.
    pub fn ensure_dart_account_permissions(
        origin: OriginFor<T>,
        account: &AccountPublicKey,
        encryption: &EncryptionPublicKey,
    ) -> Result<IdentityId, DispatchError> {
        // Ensure the caller is allowed to make this call.
        let caller_did = PalletIdentity::<T>::ensure_perms(origin)?;
        // Ensure the account and encryption key are registered together to the caller's identity.
        let account_did =
            Self::ensure_dart_account_and_encryption_key_registered(account, encryption)?;
        ensure!(account_did == caller_did, Error::<T>::NotAccountOwner);
        // Return the caller's identity.
        Ok(caller_did)
    }

    /// Ensure that the Confidential asset exists.
    pub fn ensure_dart_asset_exists(
        asset_id: ConfidentialAssetId,
    ) -> Result<AssetDetails<T>, Error<T>> {
        Details::<T>::get(asset_id).ok_or(Error::<T>::AssetMissing)
    }

    pub fn get_asset_keys_lookup(
        asset_ids: BTreeSet<ConfidentialAssetId>,
    ) -> Result<AssetKeysLookup, Error<T>> {
        let mut asset_lookup = AssetKeysLookup::new();
        for asset_id in asset_ids {
            let keys = Keys::<T>::get(asset_id).ok_or(Error::<T>::AssetMissing)?;
            let asset_state = AssetState {
                asset_id,
                frozen: AssetFrozen::<T>::get(asset_id).is_some(),
                keys,
            };
            ensure!(!asset_state.frozen, Error::<T>::AssetIsFrozen);
            asset_lookup.add(asset_state);
        }
        Ok(asset_lookup)
    }

    /// Ensure encryption key is registered.
    pub fn ensure_encryption_key_registered(
        encryption_key: &EncryptionPublicKey,
    ) -> Result<IdentityId, Error<T>> {
        EncryptionKeyDid::<T>::get(encryption_key).ok_or(Error::<T>::EncryptionKeyMissing)
    }

    /// Ensure auditor encryption public keys are registered and meet the auditor requirements.
    ///
    /// Shared keys are linked to their creator's DID like any other registered encryption key.
    pub fn ensure_auditors_registered(keys: &AuditorKeys) -> Result<(), Error<T>> {
        for key in keys {
            let did = Self::ensure_encryption_key_registered(key)?;
            Self::ensure_role_claim(did, RoleKind::Auditor)?;
        }
        Ok(())
    }

    /// Ensure mediator encryption public keys are registered and meet the mediator requirements.
    ///
    /// The mediator's encryption key is either the account's own encryption key or a shared
    /// key that was distributed to the account's own encryption key.
    pub fn ensure_mediators_registered(keys: &MediatorKeys) -> Result<(), Error<T>> {
        for (acct, enc) in keys {
            let did = Self::ensure_dart_account_registered(acct)?;
            let account_enc =
                AccountEncryptionKey::<T>::get(acct).ok_or(Error::<T>::EncryptionKeyMissing)?;
            if account_enc != *enc {
                ensure!(
                    SharedKeyRecipients::<T>::get(enc).contains(&account_enc),
                    Error::<T>::EncryptionKeyNotShared
                );
            }
            Self::ensure_role_claim(did, RoleKind::Mediator)?;
        }
        Ok(())
    }

    /// Ensure that there are new curve tree roots produced at a minimum interval.
    ///
    /// This help make the root pruning easier, since we don't have to worry about the inactive period to be larger than the pruning interval.
    pub fn curve_tree_min_update() {
        let min_update_interval = T::MinCurveTreeRootUpdateInterval::get();
        let now = CurveTreeTimestamp::new();

        // Asset curve tree.
        {
            // Check curve trees for minimum update interval.
            let last_update = AssetCurveTreeLastUpdate::<T>::get();
            if last_update.needs_update(now.timestamp, min_update_interval) {
                // Get the current root to update it's timestamp in storage.
                if let Some(mut root) = AssetCurveTreeCurrentRoot::<T>::get() {
                    root.timestamp = now.clone();

                    // Store asset curve tree root in storage with the new timestamp.
                    Self::store_asset_curve_tree_root(root);
                }
            }
        }

        // Account curve tree.
        {
            // Check curve trees for minimum update interval.
            let last_update = AccountCurveTreeLastUpdate::<T>::get();
            if last_update.needs_update(now.timestamp, min_update_interval) {
                // Get the current root to update it's timestamp in storage.
                if let Some(mut root) = AccountCurveTreeCurrentRoot::<T>::get() {
                    root.timestamp = now.clone();

                    // Store account curve tree root in storage with the new timestamp.
                    Self::store_account_curve_tree_root(root);
                }
            }
        }

        // Fee account curve tree.
        {
            // Check curve trees for minimum update interval.
            let last_update = FeeAccountCurveTreeLastUpdate::<T>::get();
            if last_update.needs_update(now.timestamp, min_update_interval) {
                // Get the current root to update it's timestamp in storage.
                if let Some(mut root) = FeeAccountCurveTreeCurrentRoot::<T>::get() {
                    root.timestamp = now;

                    // Store fee account curve tree root in storage with the new timestamp.
                    Self::store_fee_account_curve_tree_root(root);
                }
            }
        }
    }

    fn root_pruning<Root>(
        now: T::Moment,
        stop_at: BlockNumberFor<T>,
        max_root_age: T::Moment,
        get_last_pruned_block: impl Fn() -> BlockNumberFor<T>,
        update_last_pruned_block: impl Fn(BlockNumberFor<T>),
        get_root: impl Fn(BlockNumberFor<T>) -> Option<TimestampedTreeRoot<T, Root>>,
        remove_root: impl Fn(BlockNumberFor<T>),
    ) -> Weight {
        // Prune old curve tree roots that have expired based on the maximum root age.
        let mut last_pruned_block = get_last_pruned_block();
        let mut update_last_pruned = false;
        let mut pruned_count = 0;
        let mut scanned_blocks = 0;
        for _ in 0..MAX_ROOT_PRUNING_BLOCKS {
            let block_number = last_pruned_block.saturating_add(1u32.into());
            if block_number >= stop_at {
                // Don't prune roots for recent blocks.
                break;
            }
            scanned_blocks += 1;
            // Get the next curve tree root block number to prune.
            if let Some(root) = get_root(block_number) {
                // If the next prune root has expired based on the maximum root age, prune it.
                if root.is_valid(now, max_root_age) {
                    // If the root has not expired, stop pruning.
                    break;
                } else {
                    pruned_count += 1;
                    remove_root(block_number);
                }
            }
            // Either no root exists for the block or the root has expired and has been removed, in both cases we can update the last pruned block number.
            last_pruned_block = block_number;
            update_last_pruned = true;
        }
        // Update the last pruned block number in storage.
        if update_last_pruned {
            update_last_pruned_block(last_pruned_block);
        }

        let mut weight = <T as Config>::WeightInfo::root_pruning(pruned_count);
        let extra_reads = scanned_blocks.saturating_sub(pruned_count);
        if extra_reads > 0 {
            // Make sure to cover the extra reads for blocks that don't have a root or has a valid root.
            weight = weight.saturating_add(T::DbWeight::get().reads_writes(extra_reads as u64, 0));
        }
        weight
    }

    // Asset curve tree root pruning.
    fn asset_curve_tree_pruning(now: T::Moment, stop_at: BlockNumberFor<T>) -> Weight {
        Self::root_pruning(
            now,
            stop_at,
            T::MaxAssetCurveTreeRootAge::get(),
            AssetCurveTreeLastPruned::<T>::get,
            AssetCurveTreeLastPruned::<T>::put,
            AssetCurveTreeRoots::<T>::get,
            AssetCurveTreeRoots::<T>::remove,
        )
    }

    // Account curve tree root pruning.
    fn account_curve_tree_pruning(now: T::Moment, stop_at: BlockNumberFor<T>) -> Weight {
        Self::root_pruning(
            now,
            stop_at,
            T::MaxAccountCurveTreeRootAge::get(),
            AccountCurveTreeLastPruned::<T>::get,
            AccountCurveTreeLastPruned::<T>::put,
            AccountCurveTreeRoots::<T>::get,
            AccountCurveTreeRoots::<T>::remove,
        )
    }

    // Fee account curve tree root pruning.
    fn fee_account_curve_tree_pruning(now: T::Moment, stop_at: BlockNumberFor<T>) -> Weight {
        Self::root_pruning(
            now,
            stop_at,
            T::MaxFeeAccountCurveTreeRootAge::get(),
            FeeAccountCurveTreeLastPruned::<T>::get,
            FeeAccountCurveTreeLastPruned::<T>::put,
            FeeAccountCurveTreeRoots::<T>::get,
            FeeAccountCurveTreeRoots::<T>::remove,
        )
    }

    /// Pruning historical curve tree roots to prevent storage bloat.
    pub fn curve_tree_pruning(now: T::Moment) -> Weight {
        let mut weight = Weight::zero();

        // Don't try pruning from recent blocks.
        let stop_at =
            frame_system::Pallet::<T>::block_number().saturating_sub(RECENT_BLOCKS_TO_KEEP.into());

        // Asset curve tree root pruning.
        weight = weight.saturating_add(Self::asset_curve_tree_pruning(now, stop_at));
        // Account curve tree root pruning.
        weight = weight.saturating_add(Self::account_curve_tree_pruning(now, stop_at));
        // Fee account curve tree root pruning.
        weight = weight.saturating_add(Self::fee_account_curve_tree_pruning(now, stop_at));

        weight
    }

    pub fn update_account_curve_tree_root() {
        let result = Self::get_account_curve_tree()
            .and_then(|mut tree| tree.commit_leaves_to_tree().map(|_| ()));
        if let Err(error) = result {
            log::error!("Failed to commit account curve tree at block finalization: {error:?}");
        }
    }

    pub fn update_fee_account_curve_tree_root() {
        let result = Self::get_fee_account_curve_tree()
            .and_then(|mut tree| tree.commit_leaves_to_tree().map(|_| ()));
        if let Err(error) = result {
            log::error!("Failed to commit fee account curve tree at block finalization: {error:?}");
        }
    }

    fn generate_and_save_dart_params() -> Option<bool> {
        let protocol_version = polymesh_worker_protocol_dart_v1::PROTOCOL.version;
        if CachedDartParametersVersion::<T>::get() == Some(protocol_version) {
            // The DART parameters were already cached by the current protocol version.
            return Some(false);
        }
        log::info!(
            "Regenerating cached DART parameters for protocol version {:?}",
            protocol_version
        );
        match polymesh_worker_protocol_dart_v1::save_context() {
            Ok(ctx) => {
                CachedDartParameters::<T>::put(ctx);
                CachedDartParametersVersion::<T>::put(protocol_version);
                Some(true)
            }
            Err(error) => {
                log::error!("Failed to generate DART parameters: {error:?}");
                None
            }
        }
    }

    pub fn init_block() -> Weight {
        // Register the fallback hook up front, so curve tree updates that run without starting a
        // worker session also load the cached DART parameters before falling back to the runtime.
        #[cfg(feature = "host_workers")]
        polymesh_worker_protocol_dart_v1::set_runtime_fallback_hook(
            Pallet::<T>::ensure_dart_params_loaded,
        );

        // Prune old curve tree roots.
        let now = pallet_timestamp::Pallet::<T>::get();
        let prune_weight = Self::curve_tree_pruning(now);

        // `on_init` includes `session_overhead` for the lazily started worker session.
        <T as Config>::WeightInfo::on_init().saturating_add(prune_weight)
    }

    pub fn finalize_block() {
        Self::update_account_curve_tree_root();
        Self::update_fee_account_curve_tree_root();

        // Manage historical curve tree roots.
        Self::curve_tree_min_update();

        Self::end_session();
    }

    pub fn end_session() {
        #[cfg(feature = "host_workers")]
        if let Some(session_id) = CurrentWorkerSessionId::<T>::take() {
            native_polymesh_worker::end_session(session_id);
        }
    }

    /// Returns true when the host worker is new enough to execute DART work.
    ///
    /// Hosts older than v8.2.0 report a worker version below `MIN_WORKER_VERSION`.  Their builtin
    /// module lookup ignores the protocol version and would use the DART v0.1.0 module for a
    /// v1.0.0 request, so they must execute DART work in the runtime instead.
    pub(crate) fn use_host_worker() -> bool {
        #[cfg(feature = "host_workers")]
        {
            let worker_version = native_polymesh_worker::worker_version();
            if worker_version < MIN_WORKER_VERSION {
                log::debug!(
                    "Worker version {} is older than required version {}; using runtime verification.",
                    worker_version,
                    MIN_WORKER_VERSION
                );
                return false;
            }
            true
        }
        #[cfg(not(feature = "host_workers"))]
        {
            false
        }
    }

    pub fn submit_and_wait(req: VerifyDartAssetRequest) -> DispatchResult {
        if Self::use_host_worker() {
            req.submit_and_wait(Self::session_id()?)
                .map_err(|_| Error::<T>::InvalidProof)?;
        } else {
            Self::ensure_dart_params_loaded();
            req.do_verify().map_err(|_| Error::<T>::InvalidProof)?;
        }
        Ok(())
    }

    /// Load the DART parameters used by in-runtime verification from `CachedDartParameters`,
    /// if they are not already loaded.
    ///
    /// Installed as the worker fallback hook (see `set_runtime_fallback_hook`), so that the
    /// runtime re-execution of a request whose host execution failed uses the parameters saved
    /// to storage instead of regenerating them.  It is a no-op when the parameters are already
    /// loaded or unavailable (fresh chains), in which case the verifier regenerates them lazily
    /// as before.
    fn ensure_dart_params_loaded() {
        if !polymesh_dart::init::check_params_loaded() {
            if let Some(params) = CachedDartParameters::<T>::get() {
                if let Err(error) = polymesh_dart::init::load_params(&params) {
                    log::error!("Failed to load cached DART parameters: {error:?}");
                    // Drop any partially loaded parameters, so the verifier regenerates the
                    // current protocol's parameters lazily.
                    polymesh_dart::init::unload_params();
                }
            }
        }
    }

    /// The worker session for the current block, started lazily on first use.
    ///
    /// Nodes drop sessions at the end of the runtime call; `end_session` also ends it for older
    /// nodes that keep sessions in a global table.
    pub fn session_id() -> Result<WorkerSessionId, DispatchError> {
        #[cfg(feature = "host_workers")]
        {
            // Register the fallback hook, so that a fallback to runtime verification loads the
            // DART parameters from storage instead of regenerating them.  The hook is stored in
            // the protocol crate's globals, which are scoped to the runtime call.
            polymesh_worker_protocol_dart_v1::set_runtime_fallback_hook(
                Pallet::<T>::ensure_dart_params_loaded,
            );

            if let Some(session_id) = CurrentWorkerSessionId::<T>::get() {
                return Ok(session_id);
            }
            let config = WorkerSessionConfig {
                work: WorkRequestConfig {
                    use_cache: true,
                    use_thread_pool: false,
                },
                backends: BackendKind::all_mask(),
            }
            .to_flags_and_backends();

            let session_id =
                native_polymesh_worker::start_session(config, DART_PROTOCOL.to_number());
            CurrentWorkerSessionId::<T>::put(session_id);
            Ok(session_id)
        }
        #[cfg(not(feature = "host_workers"))]
        Err(Error::<T>::NoCurrentWorkerSession.into())
    }

    /// Transfer funds to the fee account.
    pub fn fee_account_deposit(
        sender: T::AccountId,
        amount: BalanceOf<T>,
    ) -> Result<BalanceOf<T>, DispatchError> {
        // Transfer the amount to the fee account.
        T::Currency::transfer(&sender, &Self::fee_account_id(), amount, Expendable)?;

        // Emit an event for the fee account deposit.
        Self::deposit_event(Event::<T>::FeeAccountDeposited { sender, amount });

        Ok(amount)
    }

    /// Withdraw funds from the fee account.
    pub fn fee_account_withdraw(
        receiver: T::AccountId,
        amount: BalanceOf<T>,
    ) -> Result<(), DispatchError> {
        // Transfer the amount from the fee account.
        T::Currency::transfer(&Self::fee_account_id(), &receiver, amount, Expendable)?;

        // Emit an event for the fee account withdrawal.
        Self::deposit_event(Event::<T>::FeeAccountWithdrawn { receiver, amount });

        Ok(())
    }

    pub fn amount_to_balance(amount: u64) -> Result<BalanceOf<T>, DispatchError> {
        amount
            .try_into()
            .map_err(|_| DispatchError::from(Error::<T>::AmountOverflow))
    }
}
