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

//! Polymesh's extensible crypto interface (design: `docs/plans/pqc-crypto-host-interface.md`).
//!
//! - [`verify`], [`verify_batch`] and [`call`]: the one implementation of the interface's
//!   operations.  The node's [`polymesh_crypto`] host functions, the worker "crypto" protocol
//!   (native backend and PolkaVM/WASM modules) and the runtime's own fallback all call these, so
//!   an algorithm's code is written, tested and audited once.  Pure Rust, `no_std`, built on
//!   `polymesh-signatures` (the same code off-chain clients use).
//! - [`polymesh_crypto`]: the `PolymeshCrypto` runtime interface.  The node registers its host
//!   functions from the first v8.x release that has them; v8.x runtimes do **not** import them
//!   (a runtime importing a host function the node lacks fails to load).  The v9.0 runtime will.
//!
//! Algorithm ids ([`SchemeId`]) are frozen: each names one exact algorithm, parameter set,
//! encoding and mode forever.  Status values other than [`VerifyStatus::Invalid`] and
//! [`VerifyStatus::Valid`] mean "not handled here: verify in the runtime".
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, Encode};

pub use polymesh_signatures::SchemeId;

/// Version of the interface (not of any algorithm).
pub const ABI_VERSION: u32 = 1;

/// The longest message [`verify`] accepts.  Transaction signing payloads are at most 256 bytes
/// (longer ones are hashed), and k-of-n leaf messages add 54 bytes.
pub const MAX_MESSAGE_LEN: usize = 64 * 1024;

/// The most items one [`verify_batch`] call takes.
pub const MAX_BATCH_ITEMS: usize = 256;

/// First id of the [`call`] operations (below are algorithm ids).
pub const FIRST_OP_ID: u32 = 0x1_0000;

/// The result of a signature check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum VerifyStatus {
    /// The signature is not valid (including malformed inputs).
    Invalid = 0,
    /// The signature is valid.
    Valid = 1,
    /// This implementation doesn't have the algorithm: verify in the runtime.
    Unsupported = 2,
}

impl VerifyStatus {
    /// Interpret a status from the host or a worker.  `None` (fall back to the runtime) for
    /// [`Self::Unsupported`] and any value this runtime doesn't know.
    pub fn decide(status: u32) -> Option<bool> {
        match status {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
}

impl From<bool> for VerifyStatus {
    fn from(valid: bool) -> Self {
        if valid { Self::Valid } else { Self::Invalid }
    }
}

/// Is `alg` an algorithm this build implements?
pub fn is_supported(alg: u32) -> bool {
    supported_scheme(alg).is_some()
}

/// The algorithms implemented here: the post-quantum ones.  The classical ones already have
/// `sp_io` host functions.
fn supported_scheme(alg: u32) -> Option<SchemeId> {
    let scheme = SchemeId::from_id(u8::try_from(alg).ok()?)?;
    scheme.is_post_quantum().then_some(scheme)
}

/// Verify one signature.  Never panics: malformed lengths and encodings are `Invalid`.
pub fn verify(alg: u32, public: &[u8], message: &[u8], signature: &[u8]) -> VerifyStatus {
    let Some(scheme) = supported_scheme(alg) else {
        return VerifyStatus::Unsupported;
    };
    if message.len() > MAX_MESSAGE_LEN {
        return VerifyStatus::Invalid;
    }
    polymesh_signatures::verify_pq_bytes(scheme, public, message, signature)
        .map(VerifyStatus::from)
        .unwrap_or(VerifyStatus::Unsupported)
}

/// One item of a [`verify_batch`] request.
#[derive(Clone, Debug, PartialEq, Eq, Encode, Decode)]
pub struct BatchItem {
    /// The public key.
    pub public: Vec<u8>,
    /// The signed message.
    pub message: Vec<u8>,
    /// The signature.
    pub signature: Vec<u8>,
}

/// Verify many signatures of one algorithm.  `items` is SCALE `Vec<BatchItem>`.
///
/// Returns `None` if `alg` is unsupported, else one bit per item (LSB first; 1 = valid).  A
/// malformed `items` encoding or more than [`MAX_BATCH_ITEMS`] items gives `Some(vec![])`,
/// which no caller can mistake for a result with all items valid.
pub fn verify_batch(alg: u32, items: &[u8]) -> Option<Vec<u8>> {
    supported_scheme(alg)?;
    let Ok(items) = Vec::<BatchItem>::decode(&mut &items[..]) else {
        return Some(Vec::new());
    };
    if items.len() > MAX_BATCH_ITEMS {
        return Some(Vec::new());
    }
    let mut bits = alloc::vec![0u8; items.len().div_ceil(8)];
    for (i, item) in items.iter().enumerate() {
        if verify(alg, &item.public, &item.message, &item.signature) == VerifyStatus::Valid {
            bits[i / 8] |= 1 << (i % 8);
        }
    }
    Some(bits)
}

/// Is item `index` valid in a [`verify_batch`] result for `count` items?  `false` if the
/// result has the wrong length.
pub fn batch_item_valid(result: &[u8], count: usize, index: usize) -> bool {
    result.len() == count.div_ceil(8)
        && index < count
        && result[index / 8] & (1 << (index % 8)) != 0
}

/// A generic operation (ids from [`FIRST_OP_ID`]).  None are defined yet: `None` means
/// unsupported.
pub fn call(op: u32, _input: &[u8]) -> Option<Vec<u8>> {
    let _ = op;
    None
}

/// The `PolymeshCrypto` host functions (ABI version [`ABI_VERSION`]).
///
/// Every function only calls the implementation above; under `std` (the node) a panic is
/// turned into "unsupported" (the runtime then verifies itself), never a trap.
///
/// Needs the `host-interface` feature (off in the worker modules).
#[cfg(feature = "host-interface")]
#[sp_runtime_interface::runtime_interface]
pub trait PolymeshCrypto {
    /// The interface's ABI version.
    fn abi_version() -> u32 {
        ABI_VERSION
    }

    /// Does this node implement `alg` natively?  For logging and metrics only: the answer
    /// differs between nodes, so it must not affect state, weight or control flow beyond
    /// choosing the native or runtime path.
    fn is_supported(alg: u32) -> bool {
        crate::is_supported(alg)
    }

    /// Verify one signature: 0 = invalid, 1 = valid, anything else = verify in the runtime.
    fn verify(
        alg: u32,
        public: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
        message: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
        signature: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
    ) -> u32 {
        std::panic::catch_unwind(|| crate::verify(alg, public, message, signature))
            .unwrap_or(VerifyStatus::Unsupported) as u32
    }

    /// Verify many signatures of one algorithm (see [`crate::verify_batch`]).
    fn verify_batch(
        alg: u32,
        items: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
    ) -> sp_runtime_interface::pass_by::AllocateAndReturnByCodec<Option<Vec<u8>>> {
        std::panic::catch_unwind(|| crate::verify_batch(alg, items)).unwrap_or(None)
    }

    /// A generic operation (see [`crate::call`]).
    fn call(
        op: u32,
        input: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
    ) -> sp_runtime_interface::pass_by::AllocateAndReturnByCodec<Option<Vec<u8>>> {
        std::panic::catch_unwind(|| crate::call(op, input)).unwrap_or(None)
    }
}

#[cfg(all(test, feature = "std", feature = "host-interface"))]
mod tests {
    use super::*;
    use polymesh_signatures::{fn_dsa512, ml_dsa65, ml_dsa87};
    use sp_core::Pair;

    fn item(public: &[u8], message: &[u8], signature: &[u8]) -> BatchItem {
        BatchItem {
            public: public.to_vec(),
            message: message.to_vec(),
            signature: signature.to_vec(),
        }
    }

    #[test]
    fn verify_statuses() {
        let md65 = ml_dsa65::Pair::from_seed_slice(&[1; 32]).unwrap();
        let md87 = ml_dsa87::Pair::from_seed_slice(&[2; 32]).unwrap();
        let fn512 = fn_dsa512::Pair::from_seed_slice(&[3; 32]).unwrap();
        for (alg, pk, sig) in [
            (
                200u32,
                md65.public().0.to_vec(),
                md65.sign_raw(b"m").0.to_vec(),
            ),
            (
                201,
                md87.public().0.to_vec(),
                md87.sign_raw(b"m").0.to_vec(),
            ),
            (
                202,
                fn512.public().0.to_vec(),
                fn512.sign_raw(b"m").0.to_vec(),
            ),
        ] {
            assert!(is_supported(alg));
            assert_eq!(verify(alg, &pk, b"m", &sig), VerifyStatus::Valid);
            assert_eq!(verify(alg, &pk, b"x", &sig), VerifyStatus::Invalid);
            assert_eq!(verify(alg, &pk[1..], b"m", &sig), VerifyStatus::Invalid);
            assert_eq!(verify(alg, &pk, b"m", &sig[1..]), VerifyStatus::Invalid);
            // The host function gives the same answers.
            assert_eq!(polymesh_crypto::verify(alg, &pk, b"m", &sig), 1);
            assert_eq!(polymesh_crypto::verify(alg, &pk, b"x", &sig), 0);
        }
        // Classical, reserved and out-of-range ids are unsupported.
        for alg in [0u32, 1, 2, 3, 203, 250, 255, 256, 0x1_0000] {
            assert!(!is_supported(alg));
            assert_eq!(verify(alg, &[], b"m", &[]), VerifyStatus::Unsupported);
            assert_eq!(polymesh_crypto::verify(alg, &[], b"m", &[]), 2);
        }
        assert_eq!(polymesh_crypto::abi_version(), ABI_VERSION);
        assert_eq!(VerifyStatus::decide(7), None);
    }

    #[test]
    fn batch() {
        let pair = ml_dsa65::Pair::from_seed_slice(&[1; 32]).unwrap();
        let pk = pair.public().0;
        let good = pair.sign_raw(b"a").0;
        let items: Vec<BatchItem> = (0..10)
            .map(|i| {
                if i % 3 == 0 {
                    item(&pk, b"bad", &good)
                } else {
                    item(&pk, b"a", &good)
                }
            })
            .collect();
        let res = verify_batch(200, &items.encode()).unwrap();
        assert_eq!(
            res,
            polymesh_crypto::verify_batch(200, &items.encode()).unwrap()
        );
        for i in 0..10 {
            assert_eq!(batch_item_valid(&res, 10, i), i % 3 != 0, "item {i}");
        }
        assert!(!batch_item_valid(&res, 17, 1), "wrong count");
        assert_eq!(verify_batch(1, &items.encode()), None);
        assert_eq!(verify_batch(200, b"garbage"), Some(vec![]));
        assert_eq!(call(FIRST_OP_ID, b""), None);
    }
}
