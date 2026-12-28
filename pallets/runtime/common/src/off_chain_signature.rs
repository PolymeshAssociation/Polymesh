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

//! The runtime's off-chain signature type: `sp_runtime::MultiSignature`, but never accepted
//! for an account that may not use classical signatures.
//!
//! Off-chain signatures (relayer, settlement receipts, STO receipts) are classical: for
//! sr25519/ed25519 the account id is the public key.  So a native post-quantum account (marked
//! id) and a classical account upgraded to a post-quantum or hybrid key (registered in
//! `pallet_identity::AccountSigningKeys`) must not be able to authorize anything with one
//! (review finding H1).  This wrapper adds that check to `Verify`, so every pallet using
//! `OffChainSignature` gets it.
//!
//! Encodes, decodes and describes itself (`TypeInfo`) exactly like `sp_runtime::MultiSignature`:
//! clients and metadata are unchanged.

use codec::{Decode, DecodeWithMemTracking, Encode, EncodeLike, Input, Output};
use core::fmt;
use core::marker::PhantomData;
use scale_info::TypeInfo;
use sp_core::{crypto::AccountId32, ecdsa, ed25519, sr25519};
use sp_runtime::traits::{Lazy, Verify};

/// See the module docs.  `R` is the runtime.
pub struct OffChainSignature<R>(pub sp_runtime::MultiSignature, PhantomData<fn() -> R>);

impl<R> OffChainSignature<R> {
    /// Wrap a signature.
    pub fn new(signature: sp_runtime::MultiSignature) -> Self {
        Self(signature, PhantomData)
    }
}

impl<R> Verify for OffChainSignature<R>
where
    R: pallet_identity::Config<AccountId = AccountId32>,
{
    type Signer = sp_runtime::MultiSigner;

    fn verify<L: Lazy<[u8]>>(&self, msg: L, signer: &AccountId32) -> bool {
        pallet_identity::Pallet::<R>::classical_signature_allowed(signer)
            && self.0.verify(msg, signer)
    }
}

impl<R> From<sp_runtime::MultiSignature> for OffChainSignature<R> {
    fn from(x: sp_runtime::MultiSignature) -> Self {
        Self::new(x)
    }
}

impl<R> From<sr25519::Signature> for OffChainSignature<R> {
    fn from(x: sr25519::Signature) -> Self {
        Self::new(x.into())
    }
}

impl<R> From<ed25519::Signature> for OffChainSignature<R> {
    fn from(x: ed25519::Signature) -> Self {
        Self::new(x.into())
    }
}

impl<R> From<ecdsa::Signature> for OffChainSignature<R> {
    fn from(x: ecdsa::Signature) -> Self {
        Self::new(x.into())
    }
}

impl<R> Clone for OffChainSignature<R> {
    fn clone(&self) -> Self {
        Self::new(self.0.clone())
    }
}

impl<R> PartialEq for OffChainSignature<R> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<R> Eq for OffChainSignature<R> {}

impl<R> fmt::Debug for OffChainSignature<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<R> Encode for OffChainSignature<R> {
    fn size_hint(&self) -> usize {
        self.0.size_hint()
    }

    fn encode_to<T: Output + ?Sized>(&self, dest: &mut T) {
        self.0.encode_to(dest)
    }
}

impl<R> EncodeLike for OffChainSignature<R> {}

impl<R> Decode for OffChainSignature<R> {
    fn decode<I: Input>(input: &mut I) -> Result<Self, codec::Error> {
        Ok(Self::new(sp_runtime::MultiSignature::decode(input)?))
    }
}

impl<R> DecodeWithMemTracking for OffChainSignature<R> {}

impl<R: 'static> TypeInfo for OffChainSignature<R> {
    type Identity = sp_runtime::MultiSignature;

    fn type_info() -> scale_info::Type {
        sp_runtime::MultiSignature::type_info()
    }
}
