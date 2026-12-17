// This file is part of the Polymesh distribution (https://github.com/PolymeshAssociation/Polymesh).
// Copyright (c) 2020 Polymesh Association

// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, version 3.

// This program is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with this program. If not, see <http://www.gnu.org/licenses/>.

//! Extrinsic types that check signatures against the signing-key registry and charge a
//! per-signature-scheme verification weight.
//!
//! # Signature check
//!
//! A signed extrinsic's signature is checked with
//! [`polymesh_signatures::MultiSignature::verify_with`], with the signer's registered key
//! (`pallet_identity::AccountSigningKeys`) as the key lookup:
//! - a post-quantum or hybrid signature may leave its key out (it comes from the registry);
//! - a classical signature is rejected for a post-quantum or hybrid account (marked id) and for
//!   a classical account upgraded to a hybrid key (review finding H1).  This costs one storage
//!   read per classical transaction, charged in the weight.
//!
//! # Weight
//!
//! `frame_system`'s `ExtrinsicBaseWeight` is one constant for every transaction and covers an
//! sr25519 signature check. Post-quantum signatures cost more to verify, and the check runs again
//! in block production and on every importing node, not only in the transaction pool. These
//! wrappers add the scheme's extra verification weight to the extrinsic's `DispatchInfo`
//! (as `extension_weight`), so it is counted in the block weight and charged as weight fee.
//!
//! The encoding, metadata and signed payload are unchanged: clients need no changes.

use frame_support::traits::Get;
use polymesh_signatures::DefaultPqVerifier;
use sp_core::crypto::AccountId32;
use sp_runtime::generic::ExtrinsicFormat;
use sp_runtime::traits::Lookup as LookupT;
use sp_runtime::transaction_validity::InvalidTransaction;

use codec::{Decode, DecodeWithMemTracking, Encode};
use core::fmt;
use frame_support::dispatch::{DispatchInfo, GetDispatchInfo};
use frame_support::traits::{InherentBuilder, SignedTransactionBuilder};
use frame_support::weights::constants::WEIGHT_REF_TIME_PER_MICROS;
use pallet_revive::evm::runtime::{EthExtra, UncheckedExtrinsic as ReviveUncheckedExtrinsic};
use polymesh_signatures::{MultiSignature, SchemeId};
use scale_info::{StaticTypeInfo, TypeInfo};
use sp_runtime::generic::{self, CheckedExtrinsic, Preamble};
use sp_runtime::traits::{
    Applyable, Checkable, DispatchInfoOf, Dispatchable, ExtrinsicCall, ExtrinsicLike,
    ExtrinsicMetadata, LazyExtrinsic, PostDispatchInfoOf, TransactionExtension, ValidateUnsigned,
};
use sp_runtime::transaction_validity::{
    TransactionSource, TransactionValidity, TransactionValidityError,
};
use sp_runtime::{OpaqueExtrinsic, Weight};

type CallOf<T> = <T as pallet_revive::Config>::RuntimeCall;
type AccountIdOf<T> = <T as frame_system::Config>::AccountId;

/// Extra weight to verify a signature, above the sr25519 check already in `ExtrinsicBaseWeight`.
pub trait SignatureWeight {
    /// The extra verification weight of this signature (zero for classical schemes).
    fn extra_verify_weight(&self) -> Weight;
}

/// Weight to verify one signature of `scheme` in the runtime.
///
/// PLACEHOLDERS until benchmarked on reference hardware (`benchmark pallet --pallet
/// pallet_signatures`). Taken from the PQ research benchmarks (Apple M3 Max), rounded up: the
/// classical schemes use host functions (sr25519: 30.5 µs native); the post-quantum ones run in
/// WASM: ML-DSA-65 88.0 µs and ML-DSA-87 144.6 µs (`libcrux-ml-dsa`), FN-DSA-512 20.8 µs
/// (`fn-dsa`).  Ed25519 and ECDSA have not been measured: they use sr25519's figure.
pub const fn verify_weight(scheme: SchemeId) -> Weight {
    let micros = match scheme {
        SchemeId::Ed25519 | SchemeId::Sr25519 | SchemeId::Ecdsa | SchemeId::Eth => 35,
        SchemeId::MlDsa65 => 90,
        SchemeId::MlDsa87 => 150,
        SchemeId::FnDsa512 => 25,
    };
    Weight::from_parts(WEIGHT_REF_TIME_PER_MICROS * micros, 0)
}

/// Extra verification weight of ML-DSA-65 above sr25519.
pub const ML_DSA_65_EXTRA_VERIFY_WEIGHT: Weight = pq_extra_verify_weight(SchemeId::MlDsa65);

/// Extra verification weight of one `scheme` signature above sr25519 (zero for schemes that
/// cost no more).
pub const fn pq_extra_verify_weight(scheme: SchemeId) -> Weight {
    verify_weight(scheme).saturating_sub(verify_weight(SchemeId::Sr25519))
}

/// All signature checks (one, or two for a hybrid signature, whose RFC 10073 message hashing
/// is small next to them) minus the sr25519 check already in `ExtrinsicBaseWeight`.
impl SignatureWeight for MultiSignature {
    fn extra_verify_weight(&self) -> Weight {
        self.signature_schemes()
            .into_iter()
            .fold(Weight::zero(), |w, s| w.saturating_add(verify_weight(s)))
            .saturating_sub(verify_weight(SchemeId::Sr25519))
    }
}

/// Extra weight of an unchecked extrinsic's signature check (zero if not signed): the
/// scheme's extra verification weight plus one read of the signer's registered key.
fn preamble_extra_weight<
    Config: frame_system::Config,
    Address,
    Signature: SignatureWeight,
    Extension,
>(
    preamble: &Preamble<Address, Signature, Extension>,
) -> Weight {
    match preamble {
        Preamble::Signed(_, signature, _) => signature
            .extra_verify_weight()
            .saturating_add(Config::DbWeight::get().reads(1)),
        Preamble::Bare(_) | Preamble::General(_, _) => Weight::zero(),
    }
}

/// Wraps `pallet_revive`'s [`ReviveUncheckedExtrinsic`] (itself a wrapper of
/// [`generic::UncheckedExtrinsic`]) to add the signature scheme's verification weight.
///
/// Encodes, decodes and describes itself (`TypeInfo`) exactly like the wrapped type.
#[derive(Encode, Decode, DecodeWithMemTracking, Clone, PartialEq, Eq)]
pub struct UncheckedExtrinsic<Address, Signature, E: EthExtra>(
    pub ReviveUncheckedExtrinsic<Address, Signature, E>,
);

impl<Address, Signature, E: EthExtra> fmt::Debug for UncheckedExtrinsic<Address, Signature, E>
where
    ReviveUncheckedExtrinsic<Address, Signature, E>: fmt::Debug,
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

type GenericUxt<Address, Signature, E> = generic::UncheckedExtrinsic<
    Address,
    CallOf<<E as EthExtra>::Config>,
    Signature,
    <E as EthExtra>::Extension,
>;

impl<Address, Signature, E: EthExtra> UncheckedExtrinsic<Address, Signature, E> {
    /// The wrapped generic extrinsic.
    pub fn inner(&self) -> &GenericUxt<Address, Signature, E> {
        &self.0 .0
    }
}

impl<Address, Signature, E: EthExtra> TypeInfo for UncheckedExtrinsic<Address, Signature, E>
where
    Address: StaticTypeInfo,
    Signature: StaticTypeInfo,
    E::Extension: StaticTypeInfo,
{
    type Identity = GenericUxt<Address, Signature, E>;
    fn type_info() -> scale_info::Type {
        GenericUxt::<Address, Signature, E>::type_info()
    }
}

impl<Address, Signature, E: EthExtra> From<GenericUxt<Address, Signature, E>>
    for UncheckedExtrinsic<Address, Signature, E>
{
    fn from(utx: GenericUxt<Address, Signature, E>) -> Self {
        Self(utx.into())
    }
}

impl<Address: TypeInfo, Signature: TypeInfo, E: EthExtra> ExtrinsicLike
    for UncheckedExtrinsic<Address, Signature, E>
{
    fn is_bare(&self) -> bool {
        ExtrinsicLike::is_bare(&self.0)
    }
}

impl<Address, Signature, E: EthExtra> ExtrinsicMetadata
    for UncheckedExtrinsic<Address, Signature, E>
{
    const VERSIONS: &'static [u8] =
        <ReviveUncheckedExtrinsic<Address, Signature, E> as ExtrinsicMetadata>::VERSIONS;
    type TransactionExtensions = E::Extension;
}

impl<Address: TypeInfo, Signature: TypeInfo, E: EthExtra> ExtrinsicCall
    for UncheckedExtrinsic<Address, Signature, E>
{
    type Call = CallOf<E::Config>;

    fn call(&self) -> &Self::Call {
        self.0.call()
    }

    fn into_call(self) -> Self::Call {
        self.0.into_call()
    }
}

type CheckedOf<E> =
    CheckedExtrinsic<AccountId32, CallOf<<E as EthExtra>::Config>, <E as EthExtra>::Extension>;

/// Check a signed extrinsic like `generic::UncheckedExtrinsic::check`, but verify the signature
/// with the signer's registered key (see the module docs).
fn check_signed<Address, E, Lookup>(
    uxt: GenericUxt<Address, MultiSignature, E>,
    lookup: &Lookup,
) -> Result<CheckedOf<E>, TransactionValidityError>
where
    E: EthExtra,
    E::Config: pallet_identity::Config<AccountId = AccountId32>,
    Lookup: LookupT<Source = Address, Target = AccountId32>,
    CallOf<E::Config>: Encode,
    E::Extension: TransactionExtension<CallOf<E::Config>>,
{
    let generic::UncheckedExtrinsic {
        preamble,
        function,
        encoded_call,
    } = uxt;
    let Preamble::Signed(address, signature, tx_ext) = preamble else {
        return Err(InvalidTransaction::BadProof.into());
    };
    let signed = lookup.lookup(address)?;
    // The signed payload, as `generic::SignedPayload` encodes it: the call (its original bytes
    // if decoded), the extension and its implicit data, hashed if longer than 256 bytes.
    let implicit = tx_ext.implicit()?;
    let mut payload = encoded_call.unwrap_or_else(|| function.encode());
    tx_ext.encode_to(&mut payload);
    implicit.encode_to(&mut payload);
    let keys = |who: &AccountId32| pallet_identity::AccountSigningKeys::<E::Config>::get(who);
    let valid = if payload.len() > 256 {
        signature.verify_with(
            &sp_io::hashing::blake2_256(&payload)[..],
            &signed,
            keys,
            &DefaultPqVerifier,
        )
    } else {
        signature.verify_with(&payload[..], &signed, keys, &DefaultPqVerifier)
    };
    if !valid {
        return Err(InvalidTransaction::BadProof.into());
    }
    Ok(CheckedExtrinsic {
        format: ExtrinsicFormat::Signed(signed, tx_ext),
        function,
    })
}

impl<Address, E, Lookup> Checkable<Lookup> for UncheckedExtrinsic<Address, MultiSignature, E>
where
    E: EthExtra,
    E::Config: pallet_identity::Config<AccountId = AccountId32>,
    Lookup: LookupT<Source = Address, Target = AccountId32>,
    CallOf<E::Config>: Encode,
    E::Extension: TransactionExtension<CallOf<E::Config>>,
    ReviveUncheckedExtrinsic<Address, MultiSignature, E>: Checkable<
        Lookup,
        Checked = CheckedExtrinsic<AccountIdOf<E::Config>, CallOf<E::Config>, E::Extension>,
    >,
{
    type Checked =
        WeightedCheckedExtrinsic<AccountIdOf<E::Config>, CallOf<E::Config>, E::Extension>;

    fn check(self, lookup: &Lookup) -> Result<Self::Checked, TransactionValidityError> {
        // Read the scheme before `check` consumes the signature.
        let extra_weight = preamble_extra_weight::<E::Config, _, _, _>(&self.inner().preamble);
        let inner = if matches!(self.inner().preamble, Preamble::Signed(..)) {
            // Signed extrinsics never take `pallet_revive`'s `eth_transact` path.
            check_signed::<Address, E, Lookup>(self.0 .0, lookup)?
        } else {
            self.0.check(lookup)?
        };
        Ok(WeightedCheckedExtrinsic {
            inner,
            extra_weight,
        })
    }

    #[cfg(feature = "try-runtime")]
    fn unchecked_into_checked_i_know_what_i_am_doing(
        self,
        lookup: &Lookup,
    ) -> Result<Self::Checked, TransactionValidityError> {
        let extra_weight = preamble_extra_weight::<E::Config, _, _, _>(&self.inner().preamble);
        let inner = self
            .0
            .unchecked_into_checked_i_know_what_i_am_doing(lookup)?;
        Ok(WeightedCheckedExtrinsic {
            inner,
            extra_weight,
        })
    }
}

/// Used by RPCs such as `payment_queryInfo`, which do not check the signature: it must report
/// the same weight as the checked extrinsic.
impl<Address, Signature: SignatureWeight, E: EthExtra> GetDispatchInfo
    for UncheckedExtrinsic<Address, Signature, E>
{
    fn get_dispatch_info(&self) -> DispatchInfo {
        let mut info = self.0.get_dispatch_info();
        info.extension_weight = info
            .extension_weight
            .saturating_add(preamble_extra_weight::<E::Config, _, _, _>(
                &self.inner().preamble,
            ));
        info
    }
}

impl<Address: Encode, Signature: Encode, E: EthExtra> serde::Serialize
    for UncheckedExtrinsic<Address, Signature, E>
{
    fn serialize<S>(&self, seq: S) -> Result<S::Ok, S::Error>
    where
        S: ::serde::Serializer,
    {
        serde::Serialize::serialize(&self.0, seq)
    }
}

impl<'a, Address: Decode, Signature: Decode, E: EthExtra> serde::Deserialize<'a>
    for UncheckedExtrinsic<Address, Signature, E>
{
    fn deserialize<D>(de: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'a>,
    {
        Ok(Self(
            <ReviveUncheckedExtrinsic<Address, Signature, E> as serde::Deserialize>::deserialize(
                de,
            )?,
        ))
    }
}

impl<Address, Signature, E: EthExtra> SignedTransactionBuilder
    for UncheckedExtrinsic<Address, Signature, E>
where
    Address: TypeInfo,
    Signature: TypeInfo,
    E::Extension: TypeInfo,
{
    type Address = Address;
    type Signature = Signature;
    type Extension = E::Extension;

    fn new_signed_transaction(
        call: Self::Call,
        signed: Address,
        signature: Signature,
        tx_ext: E::Extension,
    ) -> Self {
        generic::UncheckedExtrinsic::new_signed(call, signed, signature, tx_ext).into()
    }
}

impl<Address, Signature, E: EthExtra> InherentBuilder for UncheckedExtrinsic<Address, Signature, E>
where
    Address: TypeInfo,
    Signature: TypeInfo,
    E::Extension: TypeInfo,
{
    fn new_inherent(call: Self::Call) -> Self {
        generic::UncheckedExtrinsic::new_bare(call).into()
    }
}

impl<Address, Signature, E: EthExtra> From<UncheckedExtrinsic<Address, Signature, E>>
    for OpaqueExtrinsic
where
    Address: Encode,
    Signature: Encode,
    E::Extension: Encode,
{
    fn from(extrinsic: UncheckedExtrinsic<Address, Signature, E>) -> Self {
        extrinsic.0.into()
    }
}

impl<Address, Signature, E: EthExtra> LazyExtrinsic for UncheckedExtrinsic<Address, Signature, E>
where
    ReviveUncheckedExtrinsic<Address, Signature, E>: LazyExtrinsic,
{
    fn decode_unprefixed(data: &[u8]) -> Result<Self, codec::Error> {
        Ok(Self(LazyExtrinsic::decode_unprefixed(data)?))
    }
}

/// A checked extrinsic plus the extra verification weight of the signature it was checked with.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct WeightedCheckedExtrinsic<AccountId, Call, Extension> {
    /// The checked extrinsic.
    pub inner: CheckedExtrinsic<AccountId, Call, Extension>,
    /// Extra signature verification weight (see [`SignatureWeight`]).
    pub extra_weight: Weight,
}

impl<AccountId, Call, Extension> GetDispatchInfo
    for WeightedCheckedExtrinsic<AccountId, Call, Extension>
where
    Call: GetDispatchInfo + Dispatchable,
    Extension: TransactionExtension<Call>,
{
    fn get_dispatch_info(&self) -> DispatchInfo {
        let mut info = self.inner.get_dispatch_info();
        // `extension_weight` is added to the post-dispatch actual weight in full
        // (`PostDispatchInfo::set_extension_weight`), so a call's weight refund does not refund it.
        info.extension_weight = info.extension_weight.saturating_add(self.extra_weight);
        info
    }
}

impl<AccountId, Call, Extension> Applyable for WeightedCheckedExtrinsic<AccountId, Call, Extension>
where
    CheckedExtrinsic<AccountId, Call, Extension>: Applyable<Call = Call>,
    Call: Dispatchable,
{
    type Call = Call;

    fn validate<V: ValidateUnsigned<Call = Self::Call>>(
        &self,
        source: TransactionSource,
        info: &DispatchInfoOf<Self::Call>,
        len: usize,
    ) -> TransactionValidity {
        self.inner.validate::<V>(source, info, len)
    }

    fn apply<V: ValidateUnsigned<Call = Self::Call>>(
        self,
        info: &DispatchInfoOf<Self::Call>,
        len: usize,
    ) -> sp_runtime::ApplyExtrinsicResultWithInfo<PostDispatchInfoOf<Self::Call>> {
        self.inner.apply::<V>(info, len)
    }
}
