// This file is part of the Polymesh distribution (https://github.com/PolymeshAssociation/Polymesh).
// Copyright (c) 2026 Polymesh Association

// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, version 3.

// This program is distributed in the hope that it will be useful, but
// WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU
// General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with this program. If not, see <http://www.gnu.org/licenses/>.

//! Benchmarks for transaction signature verification, one per signature scheme.
//!
//! Each benchmark runs [`MultiSignature::verify`] as `Checkable::check` does for a signed
//! transaction: the public key is in the signature, so the measured time includes hashing it into
//! the account id.  The message is 256 bytes, the longest signed payload (longer payloads are
//! signed as their 32-byte blake2 hash).
//!
//! The results set [`crate::extrinsic::verify_weight`] (sr25519 is the baseline already in
//! `ExtrinsicBaseWeight`) and [`crate::extrinsic::THRESHOLD_OVERHEAD_WEIGHT`] (a threshold
//! benchmark minus its member signatures).

use alloc::{sync::Arc, vec, vec::Vec};
use codec::{Decode, Encode};
use core::marker::PhantomData;
use frame_benchmarking::v2::*;
use pallet_identity::benchmarking::UserBuilder;
use pallet_identity::Config;
use polymesh_primitives::crypto::native_schnorrkel;
use polymesh_signatures::{
    fn_dsa512, ml_dsa65, ml_dsa87, LeafPublicKey, LeafSignature, LeafSigner, MultiSignature,
    ThresholdPair,
};
use sp_core::crypto::{AccountId32, Pair as _};
use sp_core::sr25519;

/// Signature verification is not a FRAME pallet; this type only anchors the benchmarks.
pub struct Pallet<T: Config>(PhantomData<T>);

/// The longest signed payload.
const MESSAGE_LEN: usize = 256;

fn message() -> Vec<u8> {
    vec![0x5a; MESSAGE_LEN]
}

/// An sr25519 key signing through the `native_schnorrkel` host function (benchmarks only).
struct Sr25519Signer {
    public: sr25519::Public,
    secret: [u8; 64],
}

impl Sr25519Signer {
    fn new<T: Config>(name: &'static str) -> Self {
        let user = UserBuilder::<T>::default().build(name);
        let account = AccountId32::decode(&mut &user.account().encode()[..])
            .expect("the runtime's account id is 32 bytes");
        Self {
            public: sr25519::Public::from_raw(account.into()),
            secret: user.secret.as_ref().expect("built with a key").to_bytes(),
        }
    }

    fn sign(&self, message: &[u8]) -> sr25519::Signature {
        native_schnorrkel::sign(&self.secret, message).expect("valid secret key")
    }
}

impl LeafSigner for Sr25519Signer {
    fn leaf_public(&self) -> LeafPublicKey {
        self.public.into()
    }

    fn sign_leaf(&self, message: &[u8]) -> LeafSignature {
        self.sign(message).into()
    }
}

fn seed(n: u8) -> [u8; 32] {
    [n; 32]
}

/// Verify as a signed transaction does, panicking if the signature is invalid.
fn check(signature: &MultiSignature, message: &[u8], signer: &AccountId32) {
    assert!(signature.verify(message, signer, ()));
}

#[benchmarks]
mod benchmarks {
    use super::*;

    #[benchmark]
    fn verify_sr25519() {
        let signer = Sr25519Signer::new::<T>("sr25519");
        let msg = message();
        let sig = MultiSignature::from(signer.sign(&msg));
        let who = AccountId32::from(signer.public);

        #[block]
        {
            check(&sig, &msg, &who);
        }
    }

    #[benchmark]
    fn verify_ml_dsa65() {
        let pair = ml_dsa65::Pair::from_seed(&seed(65));
        let msg = message();
        let sig = MultiSignature::from(pair.sign_with_key(&msg));
        let who = pair.account_id();

        #[block]
        {
            check(&sig, &msg, &who);
        }
    }

    #[benchmark]
    fn verify_ml_dsa87() {
        let pair = ml_dsa87::Pair::from_seed(&seed(87));
        let msg = message();
        let sig = MultiSignature::from(pair.sign_with_key(&msg));
        let who = pair.account_id();

        #[block]
        {
            check(&sig, &msg, &who);
        }
    }

    #[benchmark]
    fn verify_fn_dsa512() {
        let pair = fn_dsa512::Pair::from_seed(&seed(51));
        let msg = message();
        let sig = MultiSignature::from(pair.sign_with_key(&msg));
        let who = pair.account_id();

        #[block]
        {
            check(&sig, &msg, &who);
        }
    }

    /// The hybrid 2-of-2 threshold key: sr25519 + FN-DSA-512.
    #[benchmark]
    fn verify_threshold_sr25519_fn_dsa512() {
        let pair = ThresholdPair::new(
            2,
            vec![
                Arc::new(Sr25519Signer::new::<T>("threshold")),
                Arc::new(fn_dsa512::Pair::from_seed(&seed(51))),
            ],
        )
        .expect("well-formed key");
        let msg = message();
        let sig = MultiSignature::from(pair.sign(&msg, true));
        let who = pair.account_id();

        #[block]
        {
            check(&sig, &msg, &who);
        }
    }

    /// The most expensive threshold signature: 4-of-4 ML-DSA-87, key set included.
    #[benchmark]
    fn verify_threshold_max_ml_dsa87() {
        let pair = ThresholdPair::new(
            polymesh_signatures::threshold::MAX_MEMBERS as u8,
            (0..polymesh_signatures::threshold::MAX_MEMBERS as u8)
                .map(|i| {
                    Arc::new(ml_dsa87::Pair::from_seed(&seed(100 + i)))
                        as Arc<dyn LeafSigner + Send + Sync>
                })
                .collect(),
        )
        .expect("well-formed key");
        let msg = message();
        let sig = MultiSignature::from(pair.sign(&msg, true));
        let who = pair.account_id();

        #[block]
        {
            check(&sig, &msg, &who);
        }
    }
}
