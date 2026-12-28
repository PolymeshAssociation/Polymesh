// This file is part of the Polymesh distribution (https://github.com/PolymeshAssociation/Polymesh).
// Copyright (c) 2026 Polymesh Association

//! The worker "crypto" protocol: signature verification (and later other crypto operations)
//! for the v8.x runtimes, before they can import the `PolymeshCrypto` host functions (v9.0).
//!
//! Requests mirror `PolymeshCrypto` exactly (same operations, host algorithm ids and status
//! values, see `polymesh-crypto-host`), so moving a runtime from this protocol to the host
//! functions changes only its `PqVerifier`.  Every backend (native, PolkaVM, WASM, runtime
//! fallback) runs `polymesh_crypto_host`'s implementation.
//!
//! Polymesh-only: upstream support uses new host functions instead.
//!
//! # Memory
//!
//! An encoded request must fit in the scratch area: at most [`MAX_REQUEST_SIZE`] bytes.  Larger
//! requests are refused (the backend can't write them, and [`CryptoWorkRequest`] checks again),
//! so the runtime verifies them itself.  The heap holds the decoded copy of a request plus the
//! verifiers' working memory with a wide margin, so no request that fits can run it out.
//!
//! Design: `docs/plans/pqc-crypto-host-interface.md` §8.

#![cfg_attr(not(feature = "std"), no_std)]
#![cfg_attr(not(feature = "native"), no_main)]

/// Size of the scratch area (requests and responses).
const CRYPTO_SCRATCH_SIZE: usize = 4 * 1024 * 1024;

/// The largest encoded [`CryptoWorkRequest`] the protocol takes.  Leaves room in the scratch
/// area for the `WorkRequest` length prefix.
pub const MAX_REQUEST_SIZE: usize = CRYPTO_SCRATCH_SIZE - 64;

polymesh_worker_common::impl_module_runtime! {
    heap_size: 32 * 1024 * 1024,
    scratch_size: CRYPTO_SCRATCH_SIZE,
    error: Error,
    init_params: init_params,
    load_params: load_params,
    save_params: save_params,
    execute: execute_work_request,
}

polymesh_worker_common::impl_work_request!(CryptoWorkRequest, CryptoWorkResponse, PROTOCOL);

use polymesh_worker_common::{PROTOCOL_CRYPTO, Protocol, ProtocolError, ProtocolVersion};

use codec::{Decode, DecodeWithMemTracking, Encode};
use scale_info::TypeInfo;
use sp_std::vec::Vec;

pub use polymesh_crypto_host::{HostAlg, SchemeId, VerifyStatus};

pub const PROTOCOL: Protocol = Protocol {
    id: PROTOCOL_CRYPTO,
    version: ProtocolVersion::new(1, 0, 0),
};

/// A crypto work request: one `PolymeshCrypto` call.
#[derive(
    Clone,
    Debug,
    Encode,
    Decode,
    PartialEq,
    Eq,
    TypeInfo,
    DecodeWithMemTracking
)]
pub enum CryptoWorkRequest {
    /// `PolymeshCrypto::verify` (`alg` is a host algorithm id, [`HostAlg`]).
    Verify {
        alg: u32,
        public: Vec<u8>,
        message: Vec<u8>,
        ctx: Vec<u8>,
        signature: Vec<u8>,
    },
    /// `PolymeshCrypto::verify_batch` (`items` is SCALE `Vec<BatchItem>`).
    VerifyBatch { alg: u32, items: Vec<u8> },
    /// `PolymeshCrypto::call`.
    Call { op: u32, input: Vec<u8> },
}

/// The response to a [`CryptoWorkRequest`] of the same variant.
#[derive(
    Clone,
    Debug,
    Encode,
    Decode,
    PartialEq,
    Eq,
    TypeInfo,
    DecodeWithMemTracking
)]
pub enum CryptoWorkResponse {
    /// A [`VerifyStatus`] value.
    Verify(u32),
    /// `None` if unsupported, else one bit per item.
    VerifyBatch(Option<Vec<u8>>),
    /// `None` if unsupported.
    Call(Option<Vec<u8>>),
}

impl CryptoWorkRequest {
    fn do_execute(self) -> Result<CryptoWorkResponse, ProtocolError> {
        if self.encoded_size() > MAX_REQUEST_SIZE {
            return Err(Error::RequestTooLarge.into());
        }
        Ok(match self {
            Self::Verify {
                alg,
                public,
                message,
                ctx,
                signature,
            } => CryptoWorkResponse::Verify(polymesh_crypto_host::verify(
                alg, &public, &message, &ctx, &signature,
            ) as u32),
            Self::VerifyBatch { alg, items } => {
                CryptoWorkResponse::VerifyBatch(polymesh_crypto_host::verify_batch(alg, &items))
            }
            Self::Call { op, input } => {
                CryptoWorkResponse::Call(polymesh_crypto_host::call(op, &input))
            }
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Error {
    InvalidParams,
    /// The request is larger than [`MAX_REQUEST_SIZE`].
    RequestTooLarge,
}

impl From<Error> for ProtocolError {
    fn from(err: Error) -> Self {
        ProtocolError::custom_error([err as u8, 0, 0])
    }
}

/// The protocol has no parameters.
fn init_params() -> Result<usize, Error> {
    Ok(0)
}

fn load_params(params: &[u8]) -> Result<(), Error> {
    if params.is_empty() {
        Ok(())
    } else {
        Err(Error::InvalidParams)
    }
}

fn save_params(params: &mut Vec<u8>) -> Result<usize, Error> {
    params.clear();
    Ok(0)
}

#[cfg(all(test, feature = "std"))]
mod tests {
    use super::*;
    use polymesh_worker_common::WorkRequest;

    #[test]
    fn verify_through_work_request() {
        // An unsupported algorithm: the runtime must verify itself.
        let req = CryptoWorkRequest::Verify {
            alg: 1,
            public: vec![],
            message: b"m".to_vec(),
            ctx: vec![],
            signature: vec![],
        };
        let res = execute_work_request(&WorkRequest::new(&req)).expect("executes");
        assert_eq!(
            res.decode::<CryptoWorkResponse>().unwrap(),
            CryptoWorkResponse::Verify(VerifyStatus::Unsupported as u32)
        );

        // A malformed ML-DSA-65 signature is invalid (not an error).
        let req = CryptoWorkRequest::Verify {
            alg: HostAlg::MlDsa65V1.id(),
            public: vec![0; 1952],
            message: b"m".to_vec(),
            ctx: vec![],
            signature: vec![0; 10],
        };
        assert_eq!(
            req.execute().unwrap(),
            CryptoWorkResponse::Verify(VerifyStatus::Invalid as u32)
        );
        assert_eq!(
            CryptoWorkRequest::Call {
                op: 0x1_0000,
                input: vec![]
            }
            .execute()
            .unwrap(),
            CryptoWorkResponse::Call(None)
        );
    }

    #[test]
    fn oversized_request_is_refused() {
        let req = |len| CryptoWorkRequest::Verify {
            alg: HostAlg::MlDsa65V1.id(),
            public: vec![0; 1952],
            message: vec![0; len],
            ctx: vec![],
            signature: vec![0; 3309],
        };
        let overhead = req(0).encoded_size();
        // Compact length prefixes grow with the message: find the largest message that fits.
        let max = (0..8)
            .map(|d| MAX_REQUEST_SIZE - overhead - d)
            .find(|len| req(*len).encoded_size() <= MAX_REQUEST_SIZE)
            .unwrap();
        assert_eq!(
            req(max).execute().unwrap(),
            CryptoWorkResponse::Verify(VerifyStatus::Invalid as u32)
        );
        assert!(req(max + 8).execute().is_err());
    }
}
