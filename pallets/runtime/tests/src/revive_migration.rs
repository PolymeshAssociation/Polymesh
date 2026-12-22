//! Tests for the revive v4 multi-block migration wired into `pallet_migrations`.
//!
//! Revive's `DeletionQueue` changed its value from a bare `TrieId` to
//! `DeletionQueueItem { trie_id, account_id }`. Entries queued by the old runtime no longer decode,
//! so `on_idle` stops at the first one and the queue never drains. These tests seed old-format
//! entries through raw storage (the revive items are crate-private) and check that the runtime's
//! configured migrations rewrite them.
#![cfg(not(feature = "runtime-benchmarks"))]

use codec::{Decode, Encode};
use frame_support::migrations::{MultiStepMigrator, SteppedMigration, SteppedMigrations};
use frame_support::storage::storage_prefix;
use frame_support::traits::{OnIdle, OnRuntimeUpgrade};
use frame_support::{StorageHasher, Twox64Concat};
use sp_io::default_child_storage;

use crate::storage::TestStorage;
use crate::ExtBuilder;

type AccountId = <TestStorage as frame_system::Config>::AccountId;
type Revive = pallet_revive::Pallet<TestStorage>;
type MultiBlockMigrations = pallet_migrations::Pallet<TestStorage>;
type ReviveV4 = pallet_revive::migrations::v4::Migration<TestStorage>;

/// Number of child-trie keys seeded per queued contract.
const TRIE_KEYS: u8 = 3;

fn queue_key(index: u32) -> Vec<u8> {
    let mut key = storage_prefix(b"Revive", b"DeletionQueue").to_vec();
    key.extend(Twox64Concat::hash(&index.encode()));
    key
}

fn counter_key() -> Vec<u8> {
    storage_prefix(b"Revive", b"DeletionQueueCounter").to_vec()
}

/// `(insert_counter, delete_counter)`, the encoding of `DeletionQueueManager`.
fn queue_counter() -> (u32, u32) {
    sp_io::storage::get(&counter_key())
        .map(|raw| Decode::decode(&mut &raw[..]).expect("counter decodes"))
        .unwrap_or_default()
}

fn trie_id(index: u32) -> Vec<u8> {
    format!("old-trie-{index}").into_bytes()
}

fn trie_key(i: u8) -> Vec<u8> {
    vec![i; 32]
}

fn trie_is_empty(trie_id: &[u8]) -> bool {
    (0..TRIE_KEYS).all(|i| default_child_storage::get(trie_id, &trie_key(i)).is_none())
}

/// Queue `count` terminated contracts exactly as the pre-v4 runtime stored them.
fn seed_old_queue(count: u32) {
    for index in 0..count {
        let trie_id = trie_id(index);
        for i in 0..TRIE_KEYS {
            default_child_storage::set(&trie_id, &trie_key(i), b"value");
        }
        // Old value: a bare `TrieId` (`BoundedVec<u8, _>`), which encodes like `Vec<u8>`.
        sp_io::storage::set(&queue_key(index), &trie_id.encode());
    }
    sp_io::storage::set(&counter_key(), &(count, 0u32).encode());
}

fn max_block_weight() -> frame_support::weights::Weight {
    <TestStorage as frame_system::Config>::BlockWeights::get().max_block
}

/// Run the runtime's configured multi-block migrations to completion.
fn run_configured_migrations() {
    MultiBlockMigrations::on_runtime_upgrade();
    for _ in 0..10 {
        if !MultiBlockMigrations::ongoing() {
            break;
        }
        MultiBlockMigrations::step();
    }
    assert!(
        !MultiBlockMigrations::ongoing(),
        "multi-block migrations did not finish within 10 blocks"
    );
}

#[test]
fn runtime_schedules_revive_v4() {
    type Migrations = <TestStorage as pallet_migrations::Config>::Migrations;
    assert_eq!(Migrations::len(), 1);
    assert_eq!(Migrations::nth_id(0), Some(ReviveV4::id().encode()));
}

#[test]
fn revive_v4_rewrites_old_deletion_queue_and_unblocks_on_idle() {
    ExtBuilder::default().build().execute_with(|| {
        const QUEUED: u32 = 2;
        seed_old_queue(QUEUED);

        // Before the migration, the old entries do not decode and `on_idle` makes no progress.
        Revive::on_idle(1, max_block_weight());
        assert_eq!(queue_counter(), (QUEUED, 0));
        for index in 0..QUEUED {
            assert!(!trie_is_empty(&trie_id(index)));
        }

        run_configured_migrations();
        let v4_id = ReviveV4::id().encode();
        assert!(
            pallet_migrations::Historic::<TestStorage>::iter_keys().any(|id| id[..] == v4_id[..]),
            "revive v4 not recorded as completed"
        );

        // Each entry keeps its trie id; old entries get a zero placeholder account.
        let zero_account = AccountId::from([0u8; 32]);
        for index in 0..QUEUED {
            let raw = sp_io::storage::get(&queue_key(index)).expect("entry still queued");
            let (got_trie_id, account_id) =
                <(Vec<u8>, AccountId)>::decode(&mut &raw[..]).expect("new-format entry");
            assert_eq!(got_trie_id, trie_id(index));
            assert_eq!(account_id, zero_account);
        }
        assert_eq!(queue_counter(), (QUEUED, 0));

        // After the migration, `on_idle` drains the queue and the contracts' child tries.
        Revive::on_idle(2, max_block_weight());
        assert_eq!(queue_counter(), (QUEUED, QUEUED));
        for index in 0..QUEUED {
            assert!(sp_io::storage::get(&queue_key(index)).is_none());
            assert!(trie_is_empty(&trie_id(index)));
        }
    });
}

#[test]
fn revive_v4_is_a_noop_on_empty_queue() {
    ExtBuilder::default().build().execute_with(|| {
        run_configured_migrations();
        assert_eq!(queue_counter(), (0, 0));
    });
}
