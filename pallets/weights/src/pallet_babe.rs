// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Default weights for the Babe Pallet
//! This file was not auto-generated.

use polymesh_primitives::{
    RocksDbWeight as DbWeight, Weight, WEIGHT_REF_TIME_PER_MICROS, WEIGHT_REF_TIME_PER_NANOS,
};
/// Weights for pallet_babe using the Substrate node and recommended hardware.
pub struct SubstrateWeight;
impl pallet_babe::WeightInfo for SubstrateWeight {
    fn plan_config_change() -> Weight {
        DbWeight::get().writes(1)
    }

    fn report_equivocation(validator_count: u32, max_nominators_per_validator: u32) -> Weight {
        // we take the validator set count from the membership proof to
        // calculate the weight but we set a floor of 100 validators.
        let validator_count = validator_count.max(100) as u64;

        // checking membership proof
        let membership_proof = Weight::from_parts(35u64 * WEIGHT_REF_TIME_PER_MICROS, 0)
            .saturating_add(
                Weight::from_parts(175u64 * WEIGHT_REF_TIME_PER_NANOS, 0)
                    .saturating_mul(validator_count),
            )
            .saturating_add(DbWeight::get().reads(5));

        // `PqKeyOwnerProofSystem` checks the BABE and the PQ seal key membership proofs
        membership_proof
            .saturating_mul(2)
            // check equivocation proof
            .saturating_add(Weight::from_parts(110u64 * WEIGHT_REF_TIME_PER_MICROS, 0))
            // check the PQ seals of both headers. `pallet_pq_seal::check_equivocation_pq_seals`,
            // ML-DSA-65, Apple M3 Max
            .saturating_add(Weight::from_parts(129u64 * WEIGHT_REF_TIME_PER_MICROS, 0))
            // report offence
            .saturating_add(Weight::from_parts(110u64 * WEIGHT_REF_TIME_PER_MICROS, 0))
            .saturating_add(Weight::from_parts(
                25u64 * WEIGHT_REF_TIME_PER_MICROS * max_nominators_per_validator as u64,
                0,
            ))
            .saturating_add(DbWeight::get().reads(14 + 3 * max_nominators_per_validator as u64))
            .saturating_add(DbWeight::get().writes(10 + 3 * max_nominators_per_validator as u64))
    }
}
