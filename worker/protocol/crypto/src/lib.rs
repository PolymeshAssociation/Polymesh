// This file is part of the Polymesh distribution (https://github.com/PolymeshAssociation/Polymesh).
// Copyright (c) 2026 Polymesh Association

//! The worker "crypto" protocol: signature verification (and later other crypto operations)
//! for the v8.x runtimes, before they can import the `PolymeshCrypto` host functions (v9.0).
//!
//! Requests mirror `PolymeshCrypto` exactly (same operations, algorithm ids and status values,
//! see `polymesh-crypto-host`), so moving a runtime from this protocol to the host functions
//! changes only its `PqVerifier`.  Every backend (native, PolkaVM, WASM, runtime fallback) runs
//! `polymesh_crypto_host`'s implementation.
//!
//! Design: `docs/plans/pqc-crypto-host-interface.md` §8.

#![cfg_attr(not(feature = "std"), no_std)]
#![cfg_attr(not(feature = "native"), no_main)]

polymesh_worker_common::impl_module_runtime! {
    heap_size: 4 * 1024 * 1024,
    scratch_size: 1024 * 1024,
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

pub use polymesh_crypto_host::{SchemeId, VerifyStatus};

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
    /// `PolymeshCrypto::verify`.
    Verify {
        alg: u32,
        public: Vec<u8>,
        message: Vec<u8>,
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
        Ok(match self {
            Self::Verify {
                alg,
                public,
                message,
                signature,
            } => CryptoWorkResponse::Verify(polymesh_crypto_host::verify(
                alg, &public, &message, &signature,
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
            signature: vec![],
        };
        let res = execute_work_request(&WorkRequest::new(&req)).expect("executes");
        assert_eq!(
            res.decode::<CryptoWorkResponse>().unwrap(),
            CryptoWorkResponse::Verify(VerifyStatus::Unsupported as u32)
        );

        // A malformed ML-DSA-65 signature is invalid (not an error).
        let req = CryptoWorkRequest::Verify {
            alg: SchemeId::MlDsa65.id() as u32,
            public: vec![0; 1952],
            message: b"m".to_vec(),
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
}
