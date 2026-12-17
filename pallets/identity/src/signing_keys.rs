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

//! Post-quantum signing keys: the account -> key registry and the in-place upgrade of
//! classical accounts.  Experimental (PQC proof of concept).
//!
//! Design: `docs/plans/pqc-poc-review-plan.md` (decision D12).

use codec::{Decode, Encode};
use frame_support::dispatch::DispatchResult;
use frame_support::traits::Get;
use frame_support::weights::constants::WEIGHT_REF_TIME_PER_MICROS;
use frame_support::weights::Weight;
use frame_support::{ensure, fail};
use polymesh_primitives::protocol_fee::{ChargeProtocolFee, ProtocolOp};
use polymesh_signatures::{
    is_pq_account_id, DefaultPqVerifier, EcPublicKey, MultiPublicKey, PqSignature,
};
use sp_core::crypto::AccountId32;
use sp_runtime::traits::IdentifyAccount;

use crate::{AccountSigningKeys, Config, Error, Event, Pallet};

impl<T: Config> Pallet<T> {
    /// Weight of `register_signing_key`.
    ///
    /// PLACEHOLDER until benchmarked: the slowest proof check (ML-DSA-87, ~150 µs in WASM),
    /// hashing a key of up to ~2.7 KB, the protocol fee and the storage write, rounded up.
    pub fn register_signing_key_weight() -> Weight {
        Weight::from_parts(WEIGHT_REF_TIME_PER_MICROS * 400, 8_000)
            .saturating_add(T::DbWeight::get().reads_writes(4, 3))
    }

    fn account_id32(who: &T::AccountId) -> Option<AccountId32> {
        let encoded = who.encode();
        if encoded.len() != 32 {
            return None;
        }
        AccountId32::decode(&mut &encoded[..]).ok()
    }

    /// The registered signing key of `who`, if any.
    pub fn signing_key(who: &T::AccountId) -> Option<MultiPublicKey> {
        AccountSigningKeys::<T>::get(who)
    }

    /// May a classical (EC-only) signature be accepted for `who`?
    ///
    /// No for a post-quantum or hybrid account (its id carries the marker), and no for a
    /// classical account upgraded to a registered key.  Every place that verifies a classical
    /// signature for an account must check this (transaction signatures do it through the
    /// registry lookup; off-chain signatures through the runtime's `OffChainSignature`).
    pub fn classical_signature_allowed(who: &T::AccountId) -> bool {
        let marked = Self::account_id32(who).is_some_and(|id| is_pq_account_id(&id));
        !marked && !AccountSigningKeys::<T>::contains_key(who)
    }

    pub(crate) fn base_register_signing_key(
        caller: T::AccountId,
        key: MultiPublicKey,
        proof: Option<PqSignature>,
    ) -> DispatchResult {
        let id = Self::account_id32(&caller).ok_or(Error::<T>::InvalidAccountKey)?;
        let scheme = key.pq_scheme().ok_or(Error::<T>::NotPostQuantumKey)?;
        ensure!(!key.is_degenerate(), Error::<T>::DegenerateSigningKey);

        if is_pq_account_id(&id) {
            // A post-quantum or hybrid account: the key must be its own.
            ensure!(
                key.clone().into_account() == id,
                Error::<T>::SigningKeyNotForAccount
            );
        } else {
            // A classical account: in-place upgrade to a hybrid key.
            let MultiPublicKey::Hybrid(hybrid) = &key else {
                fail!(Error::<T>::UpgradeRequiresHybridKey);
            };
            // TODO: Ethereum-style accounts (the `pallet-revive` path).
            ensure!(
                !matches!(hybrid.ec, EcPublicKey::Eth(_)),
                Error::<T>::UnsupportedUpgradeKey
            );
            ensure!(
                hybrid.ec.account_id() == id,
                Error::<T>::SigningKeyNotForAccount
            );
            let proof = proof.ok_or(Error::<T>::InvalidSigningKeyProof)?;
            ensure!(
                hybrid.verify_upgrade_proof(&id, &proof, &DefaultPqVerifier),
                Error::<T>::InvalidSigningKeyProof
            );
        }

        T::ProtocolFee::charge_fee(ProtocolOp::IdentityRegisterSigningKey)?;
        AccountSigningKeys::<T>::insert(&caller, key);
        Self::deposit_event(Event::SigningKeyRegistered(caller, scheme));
        Ok(())
    }
}
