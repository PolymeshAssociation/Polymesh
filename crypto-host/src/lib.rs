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
//! Algorithm ids ([`HostAlg`]) are this interface's own, separate from the `MultiSignature`
//! codec index ([`SchemeId`]).  Each id names one exact algorithm, parameter set, encoding and
//! verification rule, and carries a version: a breaking change to verification is a new id
//! (version bump), never a change to an existing one.  Status values other than
//! [`VerifyStatus::Invalid`] and [`VerifyStatus::Valid`] mean "not handled here: verify in the
//! runtime".
//!
//! There is no message-length limit here: the runtime decides what it passes in (transaction
//! payloads longer than 256 bytes are hashed before signing).
#![cfg_attr(not(feature = "std"), no_std)]

extern crate alloc;

use alloc::vec::Vec;
use codec::{Decode, Encode};

pub use polymesh_signatures::SchemeId;

/// Version of the interface (not of any algorithm).
pub const ABI_VERSION: u32 = 1;

/// The longest FIPS 204 / FIPS 206 context string.
pub const MAX_CONTEXT_LEN: usize = 255;

/// The most items one [`verify_batch`] call takes.
pub const MAX_BATCH_ITEMS: usize = 256;

/// First id of the [`call`] operations (below are algorithm ids).
pub const FIRST_OP_ID: u32 = 0x1_0000;

/// A host algorithm id: `(algorithm << 8) | version`, below [`FIRST_OP_ID`].
///
/// Version 1 of each algorithm is the `polymesh-signatures` verifier with a FIPS 204 / FIPS
/// 206 context string: pure mode, standard encodings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum HostAlg {
    /// ML-DSA-65 (FIPS 204), version 1.
    MlDsa65V1 = 0x0101,
    /// ML-DSA-87 (FIPS 204), version 1.
    MlDsa87V1 = 0x0201,
    /// FN-DSA-512 (draft FIPS 206), version 1.
    FnDsa512V1 = 0x0301,
}

impl HostAlg {
    /// Every id this build implements.
    pub const ALL: [HostAlg; 3] = [Self::MlDsa65V1, Self::MlDsa87V1, Self::FnDsa512V1];

    /// The numeric id.
    pub const fn id(self) -> u32 {
        self as u32
    }

    /// The id for a numeric value, if this build implements it.
    pub fn from_id(alg: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == alg)
    }

    /// The current host id for a `MultiSignature` scheme (`None` for the classical schemes,
    /// which have `sp_io` host functions).
    pub const fn for_scheme(scheme: SchemeId) -> Option<Self> {
        match scheme {
            SchemeId::MlDsa65 => Some(Self::MlDsa65V1),
            SchemeId::MlDsa87 => Some(Self::MlDsa87V1),
            SchemeId::FnDsa512 => Some(Self::FnDsa512V1),
            SchemeId::Ed25519 | SchemeId::Sr25519 | SchemeId::Ecdsa | SchemeId::Eth => None,
        }
    }

    /// The scheme whose signatures this id verifies.
    pub const fn scheme(self) -> SchemeId {
        match self {
            Self::MlDsa65V1 => SchemeId::MlDsa65,
            Self::MlDsa87V1 => SchemeId::MlDsa87,
            Self::FnDsa512V1 => SchemeId::FnDsa512,
        }
    }
}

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
    HostAlg::from_id(alg).is_some()
}

/// Verify one signature made with context `ctx`.  Never panics: malformed lengths and
/// encodings, and a context longer than [`MAX_CONTEXT_LEN`], are `Invalid`.
pub fn verify(
    alg: u32,
    public: &[u8],
    message: &[u8],
    ctx: &[u8],
    signature: &[u8],
) -> VerifyStatus {
    let Some(alg) = HostAlg::from_id(alg) else {
        return VerifyStatus::Unsupported;
    };
    if ctx.len() > MAX_CONTEXT_LEN {
        return VerifyStatus::Invalid;
    }
    polymesh_signatures::verify_pq_bytes(alg.scheme(), public, message, ctx, signature)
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
    /// The context string.
    pub ctx: Vec<u8>,
    /// The signature.
    pub signature: Vec<u8>,
}

/// Verify many signatures of one algorithm.  `items` is SCALE `Vec<BatchItem>`.
///
/// Returns `None` if `alg` is unsupported, else one bit per item (LSB first; 1 = valid).  A
/// malformed `items` encoding or more than [`MAX_BATCH_ITEMS`] items gives `Some(vec![])`,
/// which no caller can mistake for a result with all items valid.
pub fn verify_batch(alg: u32, items: &[u8]) -> Option<Vec<u8>> {
    HostAlg::from_id(alg)?;
    let Ok(items) = Vec::<BatchItem>::decode(&mut &items[..]) else {
        return Some(Vec::new());
    };
    if items.len() > MAX_BATCH_ITEMS {
        return Some(Vec::new());
    }
    let mut bits = alloc::vec![0u8; items.len().div_ceil(8)];
    for (i, item) in items.iter().enumerate() {
        if verify(alg, &item.public, &item.message, &item.ctx, &item.signature)
            == VerifyStatus::Valid
        {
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

    /// Verify one signature made with context `ctx`: 0 = invalid, 1 = valid, anything else =
    /// verify in the runtime.
    fn verify(
        alg: u32,
        public: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
        message: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
        ctx: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
        signature: sp_runtime_interface::pass_by::PassFatPointerAndRead<&[u8]>,
    ) -> u32 {
        std::panic::catch_unwind(|| crate::verify(alg, public, message, ctx, signature))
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

    const CTX: &[u8] = b"test-ctx";

    fn item(public: &[u8], message: &[u8], signature: &[u8]) -> BatchItem {
        BatchItem {
            public: public.to_vec(),
            message: message.to_vec(),
            ctx: CTX.to_vec(),
            signature: signature.to_vec(),
        }
    }

    #[test]
    fn host_alg_ids() {
        for alg in HostAlg::ALL {
            assert!(alg.id() < FIRST_OP_ID);
            assert_eq!(HostAlg::from_id(alg.id()), Some(alg));
            assert_eq!(HostAlg::for_scheme(alg.scheme()), Some(alg));
            // Not the codec index.
            assert_ne!(alg.id(), alg.scheme().id() as u32);
        }
        assert_eq!(HostAlg::for_scheme(SchemeId::Sr25519), None);
    }

    #[test]
    fn verify_statuses() {
        let md65 = ml_dsa65::Pair::from_seed_slice(&[1; 32]).unwrap();
        let md87 = ml_dsa87::Pair::from_seed_slice(&[2; 32]).unwrap();
        let fn512 = fn_dsa512::Pair::from_seed_slice(&[3; 32]).unwrap();
        for (alg, pk, sig) in [
            (
                HostAlg::MlDsa65V1.id(),
                md65.public().0.to_vec(),
                md65.sign_with_context(b"m", CTX).0.to_vec(),
            ),
            (
                HostAlg::MlDsa87V1.id(),
                md87.public().0.to_vec(),
                md87.sign_with_context(b"m", CTX).0.to_vec(),
            ),
            (
                HostAlg::FnDsa512V1.id(),
                fn512.public().0.to_vec(),
                fn512.sign_with_context(b"m", CTX).0.to_vec(),
            ),
        ] {
            assert!(is_supported(alg));
            assert_eq!(verify(alg, &pk, b"m", CTX, &sig), VerifyStatus::Valid);
            assert_eq!(verify(alg, &pk, b"x", CTX, &sig), VerifyStatus::Invalid);
            assert_eq!(verify(alg, &pk, b"m", b"", &sig), VerifyStatus::Invalid);
            assert_eq!(
                verify(alg, &pk, b"m", &[0; 256], &sig),
                VerifyStatus::Invalid
            );
            assert_eq!(
                verify(alg, &pk[1..], b"m", CTX, &sig),
                VerifyStatus::Invalid
            );
            assert_eq!(
                verify(alg, &pk, b"m", CTX, &sig[1..]),
                VerifyStatus::Invalid
            );
            // The host function gives the same answers.
            assert_eq!(polymesh_crypto::verify(alg, &pk, b"m", CTX, &sig), 1);
            assert_eq!(polymesh_crypto::verify(alg, &pk, b"x", CTX, &sig), 0);
        }
        // Codec indices, classical, reserved and out-of-range ids are unsupported.
        for alg in [
            0u32, 1, 2, 3, 200, 201, 202, 203, 210, 250, 0x0102, 0x1_0000,
        ] {
            assert!(!is_supported(alg));
            assert_eq!(verify(alg, &[], b"m", b"", &[]), VerifyStatus::Unsupported);
            assert_eq!(polymesh_crypto::verify(alg, &[], b"m", b"", &[]), 2);
        }
        assert_eq!(polymesh_crypto::abi_version(), ABI_VERSION);
        assert_eq!(VerifyStatus::decide(7), None);
    }

    /// No native message-length cap: the runtime decides.
    #[test]
    fn long_message() {
        let pair = ml_dsa65::Pair::from_seed_slice(&[1; 32]).unwrap();
        let msg = vec![7u8; 1024 * 1024];
        let sig = pair.sign_with_context(&msg, CTX);
        assert_eq!(
            verify(
                HostAlg::MlDsa65V1.id(),
                pair.public().as_ref(),
                &msg,
                CTX,
                sig.as_ref()
            ),
            VerifyStatus::Valid
        );
    }

    #[test]
    fn batch() {
        let alg = HostAlg::MlDsa65V1.id();
        let pair = ml_dsa65::Pair::from_seed_slice(&[1; 32]).unwrap();
        let pk = pair.public().0;
        let good = pair.sign_with_context(b"a", CTX).0;
        let items: Vec<BatchItem> = (0..10)
            .map(|i| {
                if i % 3 == 0 {
                    item(&pk, b"bad", &good)
                } else {
                    item(&pk, b"a", &good)
                }
            })
            .collect();
        let res = verify_batch(alg, &items.encode()).unwrap();
        assert_eq!(
            res,
            polymesh_crypto::verify_batch(alg, &items.encode()).unwrap()
        );
        for i in 0..10 {
            assert_eq!(batch_item_valid(&res, 10, i), i % 3 != 0, "item {i}");
        }
        assert!(!batch_item_valid(&res, 17, 1), "wrong count");
        assert_eq!(verify_batch(200, &items.encode()), None);
        assert_eq!(verify_batch(alg, b"garbage"), Some(vec![]));
        assert_eq!(call(FIRST_OP_ID, b""), None);
    }
}
