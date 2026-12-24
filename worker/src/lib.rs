use std::collections::BTreeMap;

use codec::Encode;

pub use polymesh_worker_common::{
    BackendBitmask, BackendCodeHash, BackendContextHash, BackendKind, BackendModuleDefinition,
    FALLBACK_TO_RUNTIME, MODULE_CODE_SIZE_LIMIT, PROTOCOL_PDART, Protocol, ProtocolError,
    ProtocolId, ProtocolNumber, ProtocolVersion, WorkFlags, WorkRequest, WorkRequestId,
    WorkResponse, WorkResponseResult, WorkSeed, WorkStatus, WorkStatusFlagsAndId, WorkerSessionId,
    WorkerVersion, config::*, error::*,
};
use polymesh_worker_common::{
    BackendModuleKind, ProtocolInitializationMethod, ProtocolModuleConfig, ProtocolModuleConfigHash,
};

pub mod backend;
pub mod cache;
#[cfg(feature = "worker-differential")]
mod differential;
#[cfg(feature = "worker-differential")]
pub fn initialize_differential_log() {
    differential::initialize_log();
}
#[cfg(all(
    target_os = "linux",
    target_env = "gnu",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub mod native_process;
pub mod worker;

/// The max supported worker version.
///
/// This version number should be incremented when the worker <-> host interface changes in a
/// non-backwards-compatible way, including changes to how the runtime communicates with the
/// worker host.
///
/// If the runtime requires a newer worker version, it must fall back to executing the work in the
/// runtime instead of the worker.  This allows nodes running older versions to continue syncing
/// with the network (at a slower speed).
///
/// Version history:
/// - 1: Initial worker host interface (v8.0.0 - v8.1.3).
/// - 2: v8.2.0.  The worker validates the requested protocol version while loading modules.
///   Runtimes that require version 2 must not use older hosts, whose builtin module lookup
///   ignores the protocol version.
pub const WORKER_VERSION: WorkerVersion = 2;

/// Decompress the given module code bytes if they are compressed, otherwise return the original bytes.
pub fn decompress_module_code(bytes: &[u8]) -> Option<Vec<u8>> {
    match sp_maybe_compressed_blob::decompress(bytes, MODULE_CODE_SIZE_LIMIT) {
        Ok(decompressed) => Some(decompressed.to_vec()),
        Err(err) => {
            log::error!("Failed to decompress module code: {err}");
            None
        }
    }
}

pub struct StaticProtocol {
    config: ProtocolModuleConfig,
    config_hash: ProtocolModuleConfigHash,
    polkavm_code: &'static [u8],
    polkavm_code_hash: BackendCodeHash,
    wasm_code: &'static [u8],
    wasm_code_hash: BackendCodeHash,
    native_code: Vec<u8>,
    native_code_hash: BackendCodeHash,
}

impl StaticProtocol {
    pub fn new(protocol: Protocol, polkavm_code: &'static [u8], wasm_code: &'static [u8]) -> Self {
        let mut modules = Vec::new();

        let polkavm_code_hash = blake2b256_hash(polkavm_code);
        let wasm_code_hash = blake2b256_hash(wasm_code);
        let native_code = protocol.encode();
        let native_code_hash = blake2b256_hash(&native_code);
        // Setup module definitions for the protocol config.
        modules.push(BackendModuleDefinition {
            module_kind: BackendModuleKind::PolkaVM,
            module_version: 2,
            code_hash: polkavm_code_hash,
        });
        modules.push(BackendModuleDefinition {
            module_kind: BackendModuleKind::Wasm,
            module_version: 2,
            code_hash: wasm_code_hash,
        });
        modules.push(BackendModuleDefinition {
            module_kind: BackendModuleKind::Native,
            module_version: 2,
            code_hash: native_code_hash,
        });
        let config = ProtocolModuleConfig {
            protocol,
            initialization_method: ProtocolInitializationMethod::SaveContextFromFirstInstance,
            modules,
        };
        let config_hash = blake2b256_hash(&config.encode());

        Self {
            config,
            config_hash,
            polkavm_code,
            polkavm_code_hash,
            wasm_code,
            wasm_code_hash,
            native_code,
            native_code_hash,
        }
    }

    pub fn get_code_bytes(
        &self,
        kind: BackendModuleKind,
        code_hash: BackendCodeHash,
    ) -> Option<Vec<u8>> {
        match kind {
            BackendModuleKind::PolkaVM if code_hash == self.polkavm_code_hash => {
                Some(self.polkavm_code.to_vec())
            }
            BackendModuleKind::Wasm if code_hash == self.wasm_code_hash => {
                Some(self.wasm_code.to_vec())
            }
            BackendModuleKind::Native if code_hash == self.native_code_hash => {
                Some(self.native_code.clone())
            }
            _ => None,
        }
    }
}

pub struct StaticModules {
    initialized: bool,
    protocols: BTreeMap<Protocol, StaticProtocol>,
}

impl StaticModules {
    pub fn new() -> Self {
        Self {
            initialized: false,
            protocols: BTreeMap::new(),
        }
    }

    fn dart_v0_polkavm_bytes(&self) -> &'static [u8] {
        #[cfg(not(feature = "testing"))]
        {
            include_bytes!("../modules/dart/v0/polymesh-worker-protocol-dart-v0.polkavm.zst")
        }
        #[cfg(feature = "testing")]
        {
            include_bytes!(
                "../modules/dart/v0/polymesh-worker-protocol-dart-v0.testing.polkavm.zst"
            )
        }
    }

    fn dart_v0_wasm_bytes(&self) -> &'static [u8] {
        #[cfg(not(feature = "testing"))]
        {
            include_bytes!("../modules/dart/v0/polymesh-worker-protocol-dart-v0.wasm.zst")
        }
        #[cfg(feature = "testing")]
        {
            include_bytes!("../modules/dart/v0/polymesh-worker-protocol-dart-v0.testing.wasm.zst")
        }
    }

    fn add_dart_v0(&mut self) {
        let protocol = Protocol {
            id: PROTOCOL_PDART,
            version: ProtocolVersion::new(0, 1, 0),
        };
        self.protocols.insert(
            protocol,
            StaticProtocol::new(
                protocol,
                self.dart_v0_polkavm_bytes(),
                self.dart_v0_wasm_bytes(),
            ),
        );
    }

    fn dart_v1_polkavm_bytes(&self) -> &'static [u8] {
        #[cfg(not(feature = "testing"))]
        {
            include_bytes!("../modules/dart/v1/polymesh-worker-protocol-dart-v1.polkavm.zst")
        }
        #[cfg(feature = "testing")]
        {
            include_bytes!(
                "../modules/dart/v1/polymesh-worker-protocol-dart-v1.testing.polkavm.zst"
            )
        }
    }

    fn dart_v1_wasm_bytes(&self) -> &'static [u8] {
        #[cfg(not(feature = "testing"))]
        {
            include_bytes!("../modules/dart/v1/polymesh-worker-protocol-dart-v1.wasm.zst")
        }
        #[cfg(feature = "testing")]
        {
            include_bytes!("../modules/dart/v1/polymesh-worker-protocol-dart-v1.testing.wasm.zst")
        }
    }

    fn add_dart_v1(&mut self) {
        let protocol = Protocol {
            id: PROTOCOL_PDART,
            version: ProtocolVersion::new(1, 0, 1),
        };
        self.protocols.insert(
            protocol,
            StaticProtocol::new(
                protocol,
                self.dart_v1_polkavm_bytes(),
                self.dart_v1_wasm_bytes(),
            ),
        );
    }

    /// The worker "crypto" protocol v1.0.0 (signature verification; there is no `testing` build).
    fn add_crypto_v1(&mut self) {
        let protocol = Protocol {
            id: polymesh_worker_common::PROTOCOL_CRYPTO,
            version: ProtocolVersion::new(1, 0, 0),
        };
        self.protocols.insert(
            protocol,
            StaticProtocol::new(
                protocol,
                include_bytes!("../modules/crypto/v1/polymesh-worker-protocol-crypto.polkavm.zst"),
                include_bytes!("../modules/crypto/v1/polymesh-worker-protocol-crypto.wasm.zst"),
            ),
        );
    }

    fn initialize(&mut self) {
        if self.initialized {
            return;
        }
        // Add P-DART protocol static modules.
        self.add_dart_v0();
        self.add_dart_v1();
        // Add the crypto protocol static modules.
        self.add_crypto_v1();

        // Add Testing protocol static modules if the testing feature is enabled.
        #[cfg(feature = "testing")]
        {
            let protocol = Protocol {
                id: polymesh_worker_common::PROTOCOL_TESTING,
                version: ProtocolVersion::new(0, 1, 0),
            };
            let polkavm_code = include_bytes!(
                "../modules/testing/v0/polymesh-worker-protocol-testing.polkavm.zst"
            );
            let wasm_code =
                include_bytes!("../modules/testing/v0/polymesh-worker-protocol-testing.wasm.zst");
            self.protocols.insert(
                protocol,
                StaticProtocol::new(protocol, polkavm_code, wasm_code),
            );
        }

        self.initialized = true;
    }
}

impl backend::BackendModuleLoader for StaticModules {
    fn get_protocol_module_config_hash(
        &mut self,
        protocol: Protocol,
    ) -> Option<ProtocolModuleConfigHash> {
        self.initialize();
        if let Some(static_protocol) = self.protocols.get(&protocol) {
            Some(static_protocol.config_hash)
        } else {
            None
        }
    }

    /// Try loading the prtocol module config for the given protocol and config hash.
    fn get_protocol_module_config(
        &mut self,
        protocol: Protocol,
        config_hash: ProtocolModuleConfigHash,
    ) -> Option<ProtocolModuleConfig> {
        self.initialize();
        if let Some(static_protocol) = self.protocols.get(&protocol) {
            if static_protocol.config_hash == config_hash {
                Some(static_protocol.config.clone())
            } else {
                None
            }
        } else {
            None
        }
    }

    fn get_module_code_bytes(
        &mut self,
        protocol: Protocol,
        kind: BackendModuleKind,
        code_hash: BackendCodeHash,
    ) -> Option<Vec<u8>> {
        self.initialize();
        if let Some(static_protocol) = self.protocols.get(&protocol) {
            static_protocol.get_code_bytes(kind, code_hash)
        } else {
            None
        }
    }

    fn get_module_context_bytes(
        &mut self,
        _protocol: Protocol,
        _ctx_hash: BackendContextHash,
    ) -> Option<Vec<u8>> {
        None
    }
}

pub fn blake2b256_hash(data: &[u8]) -> [u8; 32] {
    use digest::{Digest, generic_array::typenum::U32};
    type Blake2b256 = blake2::Blake2b<U32>;
    Blake2b256::digest(data).into()
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use super::*;
    use crate::backend::BackendModuleLoader;

    #[test]
    fn static_modules_require_exact_protocol_version() {
        let mut modules = StaticModules::new();
        let v1 = Protocol {
            id: PROTOCOL_PDART,
            version: ProtocolVersion::new(1, 0, 1),
        };
        assert!(modules.get_protocol_module_config_hash(v1).is_some());

        let unknown = Protocol {
            id: PROTOCOL_PDART,
            version: ProtocolVersion::new(9, 0, 0),
        };
        assert!(modules.get_protocol_module_config_hash(unknown).is_none());
    }
}

/// The embedded crypto protocol modules verify real signatures on every VM backend.
#[cfg(test)]
mod crypto_module_tests {
    use super::*;
    use crate::backend::Backends;
    use codec::Encode;
    use polymesh_signatures::{fn_dsa512, ml_dsa65, ml_dsa87};
    use polymesh_worker_protocol_crypto::{
        CryptoWorkRequest, CryptoWorkResponse, HostAlg, MAX_REQUEST_SIZE, PROTOCOL, SchemeId,
        VerifyStatus,
    };
    use sp_core::Pair as _;

    const CTX: &[u8] = b"crypto-module-test";

    fn cases() -> Vec<(SchemeId, Vec<u8>, Vec<u8>)> {
        let msg = b"polymesh crypto module";
        let a = ml_dsa65::Pair::from_seed(&polymesh_signatures::PqSeed([1; 64]));
        let b = ml_dsa87::Pair::from_seed(&polymesh_signatures::PqSeed([2; 64]));
        let c = fn_dsa512::Pair::from_seed(&polymesh_signatures::PqSeed([3; 64]));
        vec![
            (
                SchemeId::MlDsa65,
                a.public().0.to_vec(),
                a.sign_with_context(msg, CTX).0.to_vec(),
            ),
            (
                SchemeId::MlDsa87,
                b.public().0.to_vec(),
                b.sign_with_context(msg, CTX).0.to_vec(),
            ),
            (
                SchemeId::FnDsa512,
                c.public().0.to_vec(),
                c.sign_with_context(msg, CTX).0.to_vec(),
            ),
        ]
    }

    fn alg_of(case: &(SchemeId, Vec<u8>, Vec<u8>)) -> u32 {
        HostAlg::for_scheme(case.0).unwrap().id()
    }

    fn verify_ok(alg: u32, case: &(SchemeId, Vec<u8>, Vec<u8>), msg: &[u8]) -> CryptoWorkRequest {
        CryptoWorkRequest::Verify {
            alg,
            public: case.1.clone(),
            message: msg.to_vec(),
            ctx: CTX.to_vec(),
            signature: case.2.clone(),
        }
    }

    fn run(
        instance: &mut Box<dyn backend::BackendModuleInstance>,
        req: CryptoWorkRequest,
    ) -> CryptoWorkResponse {
        instance
            .execute(&WorkRequest::new(&req))
            .expect("no worker error")
            .expect("no protocol error")
            .decode()
            .expect("decodes")
    }

    #[test]
    fn crypto_modules_verify_on_vm_backends() {
        let msg = b"polymesh crypto module".to_vec();
        let kinds = [
            #[cfg(all(feature = "polkavm", target_arch = "x86_64"))]
            BackendKind::PolkaVM,
            #[cfg(feature = "wasmer")]
            BackendKind::Wasmer,
            #[cfg(feature = "wasmtime")]
            BackendKind::Wasmtime,
        ];
        for kind in kinds {
            let backends = Backends::with_backends(&[kind], None);
            let module = backends
                .load_module(PROTOCOL, &mut StaticModules::new())
                .unwrap_or_else(|| panic!("{kind:?}: module loads"));
            let mut instance = module.instantiate().expect("instantiates");
            instance.initialize(None).expect("initializes");

            for (scheme, public, signature) in cases() {
                let alg = HostAlg::for_scheme(scheme).unwrap().id();
                let verify = |message: &[u8], signature: &[u8]| CryptoWorkRequest::Verify {
                    alg,
                    public: public.clone(),
                    message: message.to_vec(),
                    ctx: CTX.to_vec(),
                    signature: signature.to_vec(),
                };
                let mut bad = signature.clone();
                bad[10] ^= 1;
                assert_eq!(
                    run(&mut instance, verify(&msg, &signature)),
                    CryptoWorkResponse::Verify(VerifyStatus::Valid as u32),
                    "{kind:?} {scheme:?} valid"
                );
                assert_eq!(
                    run(&mut instance, verify(b"other", &signature)),
                    CryptoWorkResponse::Verify(VerifyStatus::Invalid as u32),
                    "{kind:?} {scheme:?} wrong message"
                );
                assert_eq!(
                    run(&mut instance, verify(&msg, &bad)),
                    CryptoWorkResponse::Verify(VerifyStatus::Invalid as u32),
                    "{kind:?} {scheme:?} tampered"
                );

                // A batch of [valid, tampered, valid]: bits 0 and 2.
                let item = |signature: &[u8]| polymesh_crypto_host::BatchItem {
                    public: public.clone(),
                    message: msg.clone(),
                    ctx: CTX.to_vec(),
                    signature: signature.to_vec(),
                };
                let items = vec![item(&signature), item(&bad), item(&signature)];
                assert_eq!(
                    run(
                        &mut instance,
                        CryptoWorkRequest::VerifyBatch {
                            alg,
                            items: items.encode(),
                        }
                    ),
                    CryptoWorkResponse::VerifyBatch(Some(vec![0b101])),
                    "{kind:?} {scheme:?} batch"
                );
            }

            // Classical algorithms are left to the runtime.
            assert_eq!(
                run(
                    &mut instance,
                    CryptoWorkRequest::Verify {
                        alg: SchemeId::Sr25519.id() as u32,
                        public: vec![0; 32],
                        message: msg.clone(),
                        ctx: vec![],
                        signature: vec![0; 64],
                    }
                ),
                CryptoWorkResponse::Verify(VerifyStatus::Unsupported as u32),
                "{kind:?} sr25519"
            );

            // The largest request that fits runs without exhausting the module's memory; a
            // larger one is refused (an error, not a trap).
            let big = |len: usize| CryptoWorkRequest::Verify {
                alg: HostAlg::MlDsa87V1.id(),
                public: cases()[1].1.clone(),
                message: vec![7; len],
                ctx: CTX.to_vec(),
                signature: cases()[1].2.clone(),
            };
            let overhead = big(0).encoded_size();
            let max = (0..8)
                .map(|d| MAX_REQUEST_SIZE - overhead - d)
                .find(|len| big(*len).encoded_size() <= MAX_REQUEST_SIZE)
                .unwrap();
            for _ in 0..3 {
                assert_eq!(
                    run(&mut instance, big(max)),
                    CryptoWorkResponse::Verify(VerifyStatus::Invalid as u32),
                    "{kind:?} max-size request"
                );
            }
            let too_big = instance.execute(&WorkRequest::new(&big(max + 1024)));
            assert!(
                !matches!(too_big, Ok(Ok(_))),
                "{kind:?} oversized request must be refused"
            );
            // The instance still works afterwards.
            assert_eq!(
                run(
                    &mut instance,
                    verify_ok(alg_of(&cases()[0]), &cases()[0], &msg)
                ),
                CryptoWorkResponse::Verify(VerifyStatus::Valid as u32),
                "{kind:?} after oversized request"
            );
        }
    }
}
