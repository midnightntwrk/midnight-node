// This file is part of midnight-node.
// Copyright (C) Midnight Foundation
// SPDX-License-Identifier: Apache-2.0
// Licensed under the Apache License, Version 2.0 (the "License");
// You may not use this file except in compliance with the License.
// You may obtain a copy of the License at
// http://www.apache.org/licenses/LICENSE-2.0
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use midnight_ledger_unsafe_helpers::{
    ClaimKind, HashOutput, SystemTransaction, UnshieldedSignatureScheme, UnshieldedWallet,
    UserAddress, WalletSeed, deserialize, extract_tx_with_context,
};
use midnight_node_e2e::api::cardano::{
    BridgeTransferRecipient, CardanoClient, SignedBridgeTransaction,
};
#[cfg(feature = "indexer")]
use midnight_node_e2e::api::indexer::{BridgeEvent, BridgeEventVariant, IndexerClient};
use midnight_node_e2e::api::midnight::{C2MBridgePalletCalls, MidnightClient};
use midnight_node_e2e::config::Settings;
use midnight_node_e2e::e2e_test;
use midnight_node_metadata::midnight_metadata_latest as mn_meta;
use midnight_node_metadata::midnight_metadata_latest::runtime_types::midnight_primitives::bridge::BridgeRecipient;
use midnight_node_metadata::midnight_metadata_latest::runtime_types::sp_partner_chains_bridge::{
    BridgeTransferV1, TransferRecipient,
};
use midnight_node_toolkit::cli_parsers::SchemeSeed;
use midnight_node_toolkit::commands::generate_txs::{self, GenerateTxsArgs};
use midnight_node_toolkit::tx_generator::builder::{Builder, ClaimKindArg, ClaimRewardsArgs};
use midnight_node_toolkit::tx_generator::destination::Destination;
use midnight_node_toolkit::tx_generator::source::Source;
use std::time::Duration;
use subxt::dynamic::Value as DynValue;

use crate::global_faucet_manager;

// Well-known local-env and dev wallet seed
const CLAIM_FUNDING_SEED_HEX: &str =
    "0000000000000000000000000000000000000000000000000000000000000001";

/// Arbitrary recipient address bytes used as the bridge target on Midnight.
const RECIPIENT_ADDRESS: [u8; 32] = [7u8; 32];

/// Recipient one byte short of a Midnight address.
const SHORT_RECIPIENT_ADDRESS: [u8; 31] = [9u8; 31];

// Distinct per test: these tests run concurrently and can share a block, and
// `UnlockToTreasury` carries only the amount.
const BRIDGE_AMOUNT_STARS: u64 = 49_000_000;
const INVALID_RECIPIENT_AMOUNT_STARS: u64 = 48_000_000;
const SHORT_RECIPIENT_AMOUNT_STARS: u64 = 47_000_000;
const UNAPPROVED_AMOUNT_STARS: u64 = 46_000_000;

/// Upper bound on how long the test waits for the bridge transfer to be observed
/// by midnight and produce the user-transfer system tx.
#[cfg(not(any(feature = "qanet", feature = "devnet")))]
const BRIDGE_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(120);

/// Cardano Preview takes hours to make a transfer stable enough to observe.
#[cfg(any(feature = "qanet", feature = "devnet"))]
const BRIDGE_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);

/// Upper bound on how long the indexer-side assertions wait for the indexer to
/// catch up to a finalized Midnight block. The indexer is typically a few
/// hundred ms behind finalization on local-env; 60s is generous headroom.
#[cfg(feature = "indexer")]
const INDEXER_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(60);

/// Build a ready-to-use `IndexerClient`. Blocks until the indexer's `/ready`
/// endpoint succeeds — fails fast with a clear error if the indexer isn't up
/// rather than letting individual assertions time out mid-test.
#[cfg(feature = "indexer")]
async fn indexer_client_ready() -> IndexerClient {
    let client = IndexerClient::from_env_or_default();
    client
        .await_ready(Duration::from_secs(30))
        .await
        .expect("indexer-api is not reachable; bring it up or unset --features indexer");
    tracing::info!(indexer_url = client.graphql_url(), "indexer reachable");
    client
}

#[e2e_test]
async fn bridge_transfer_cnight_to_midnight_address() {
    let claim_seed = WalletSeed::try_from_hex_str(CLAIM_FUNDING_SEED_HEX).expect("seed parses");
    let recipient_address: [u8; 32] = UnshieldedWallet::default(claim_seed).user_address.0.0;

    let (cardano_client, midnight_client, prepared) = setup_and_prepare_bridge_transfer(
        BridgeTransferRecipient::Address(recipient_address.into()),
        BRIDGE_AMOUNT_STARS,
    )
    .await;
    let bridge_tx = prepared.tx_id;
    tracing::info!(bridge_tx = %hex::encode(&bridge_tx), "bridge transfer signed (not yet submitted)");

    approve_mc_tx_hashes_via_governance(&midnight_client, &[bridge_tx])
        .await
        .expect("Failed to pre-approve bridge tx hash via governance");
    tracing::info!("bridge tx hash pre-approved on Midnight");

    let min_midnight_block = midnight_client
        .get_finalized_block_number()
        .await
        .expect("Failed to read finalized head before submitting Cardano tx");

    // The recipient can already have bridge history (local-env's mNIGHT faucet bridges to the
    // same dev wallet), so the indexer asserts below compare against this snapshot.
    #[cfg(feature = "indexer")]
    let balance_baseline = indexer_client_ready()
        .await
        .bridge_balance(&recipient_address)
        .await
        .expect("Failed to read the recipient's indexer bridgeBalance before the transfer");

    cardano_client
        .submit_tx(prepared.signed_tx_bytes)
        .await
        .expect("Failed to submit bridge transfer transaction to Cardano");
    tracing::info!(bridge_tx = %hex::encode(&bridge_tx), min_midnight_block, "bridge transfer submitted on Cardano");

    let c2m_bridge_calls =
        wait_for_bridge_transfer(&midnight_client, min_midnight_block, bridge_tx).await;

    // ----- BridgeTransferV1 argument -----
    let transfer = own_transfer(&c2m_bridge_calls, bridge_tx);
    assert_eq!(
        transfer.amount, BRIDGE_AMOUNT_STARS,
        "BridgeTransferV1.amount should equal the STAR amount transferred"
    );
    // BridgeRecipient = BoundedVec<u8, BridgeRecipientMaxLen>; the pallet keeps
    // the raw recipient bytes verbatim inside the `Address` variant.
    let recipient_bytes = match &transfer.recipient {
        TransferRecipient::Address { recipient } => recipient.0.0.as_slice(),
        other => {
            panic!("BridgeTransferV1.recipient should be TransferRecipient::Address; got {other:?}")
        }
    };
    assert_eq!(
        recipient_bytes, &recipient_address,
        "BridgeTransferV1.recipient should carry the original 32-byte recipient"
    );

    // ----- DistributeNight system transaction -----
    let instr = c2m_bridge_calls.system_transactions_applied.iter().find_map(|sta| {
        let sys_tx: SystemTransaction =
            deserialize(sta.0.serialized_system_transaction.as_slice()).ok()?;
        match sys_tx {
            SystemTransaction::DistributeNight(ClaimKind::CardanoBridge, output_instructions) => {
                output_instructions
                    .into_iter()
                    .find(|i| i.target_address == UserAddress(HashOutput(recipient_address)))
            }
            _ => None,
        }
    }).unwrap_or_else(||panic!("Expected SystemTransaction::DistributeNight(CardanoBridge, [instr]) targeting the bridge recipient"));

    assert_eq!(
        instr.amount, BRIDGE_AMOUNT_STARS as u128,
        "DistributeNight amount should equal BRIDGE_AMOUNT_STARS"
    );

    // ----- C2MBridge::Event::UserTransfer -----
    let user_transfer = c2m_bridge_calls
        .c2m_bridge_events
        .iter()
        .find_map(|ev| match ev {
            mn_meta::c2m_bridge::Event::UserTransfer {
                mc_tx_hash,
                amount,
                recipient,
                midnight_tx_hash,
            } if mc_tx_hash.0 == bridge_tx => {
                Some((mc_tx_hash, *amount, recipient, midnight_tx_hash))
            }
            _ => None,
        })
        .expect(
            "Expected a UserTransfer event in the block where the bridge transfer \
             was processed (its absence suggests the approval did not land in time, so the \
             pallet emitted UnapprovedTransfer instead)",
        );

    let (mc_tx_hash, amount, recipient, _midnight_tx_hash) = user_transfer;
    assert_eq!(
        mc_tx_hash.0, bridge_tx,
        "UserTransfer.mc_tx_hash should match the Cardano tx id"
    );
    assert_eq!(
        amount, BRIDGE_AMOUNT_STARS,
        "UserTransfer.amount should equal the cNight amount transferred"
    );
    assert_eq!(
        recipient.0.0.as_slice(),
        &recipient_address,
        "UserTransfer.recipient should carry the original 32-byte recipient"
    );

    // ----- Claim the bridged mNIGHT -----
    let params = midnight_client
        .get_ledger_parameters()
        .await
        .expect("Failed to read ledger parameters for bridge-fee computation");
    let claimable = claimable_amount(
        BRIDGE_AMOUNT_STARS as u128,
        params.cardano_to_midnight_bridge_fee_basis_points,
        params.c_to_m_bridge_min_amount,
    );

    // ----- Indexer: deposit-side surface -----
    //
    // Verify the indexer surfaces the just-finalized deposit before we issue the
    // claim. Two assertions:
    //   1. The `BridgeUserTransfer` row carries the right Cardano + Midnight tx
    //      hashes and the right amount.
    //   2. `bridgeBalance.balance == claimable` (post-fee). This pins the
    //      semantics: `balance` is "still claimable now", NOT `deposited -
    //      claimed`. A regression that switched `balance` back to the gross
    //      pre-fee figure would surface here.
    #[cfg(feature = "indexer")]
    {
        let indexer = indexer_client_ready().await;
        let user_transfer = indexer
            .await_bridge_event(
                Some(&recipient_address),
                Some(BridgeEventVariant::UserTransfer),
                |ev| matches!(ev, BridgeEvent::UserTransfer { cardano_tx_hash, .. } if cardano_tx_hash == &bridge_tx),
                INDEXER_OBSERVATION_TIMEOUT,
            )
            .await
            .expect("indexer never surfaced a matching BridgeUserTransfer");
        match user_transfer {
            BridgeEvent::UserTransfer {
                amount,
                cardano_tx_hash,
                midnight_tx_hash,
                recipient: ev_recipient,
                ..
            } => {
                assert_eq!(
                    amount, BRIDGE_AMOUNT_STARS as u128,
                    "indexer BridgeUserTransfer.amount should equal the bridged STAR amount"
                );
                assert_eq!(
                    cardano_tx_hash, bridge_tx,
                    "indexer BridgeUserTransfer.cardanoTxHash should equal the Cardano bridge tx id"
                );
                assert_ne!(
                    midnight_tx_hash, [0u8; 32],
                    "indexer BridgeUserTransfer.midnightTxHash should be non-zero (the handle_transfers tx)"
                );
                assert_eq!(
                    ev_recipient, recipient_address,
                    "indexer BridgeUserTransfer.recipient should equal the dev-seed-derived recipient"
                );
            }
            other => panic!("expected BridgeUserTransfer, got {other:?}"),
        }
        let balance_before_claim = indexer
            .await_bridge_balance_where(
                &recipient_address,
                |bb| {
                    bb.deposited == balance_baseline.deposited + BRIDGE_AMOUNT_STARS as u128
                        && bb.claimed == balance_baseline.claimed
                        && bb.balance == balance_baseline.balance + claimable
                },
                INDEXER_OBSERVATION_TIMEOUT,
            )
            .await
            .expect(
                "indexer bridgeBalance did not converge to expected pre-claim state \
                 (deposited +gross, claimed unchanged, balance +claimable post-fee)",
            );
        tracing::info!(
            ?balance_before_claim,
            "indexer pre-claim bridgeBalance matches expected post-fee semantics"
        );
    }
    assert!(
        claimable > 0,
        "post-fee claimable must be positive (amount={}, fee_bps={}, min={})",
        BRIDGE_AMOUNT_STARS,
        params.cardano_to_midnight_bridge_fee_basis_points,
        params.c_to_m_bridge_min_amount,
    );
    tracing::info!(
        claimable,
        "claiming bridged mNIGHT via toolkit claim-rewards --claim-kind cardano-bridge"
    );

    // Build + prove a ClaimRewards(CardanoBridge) tx against the live chain,
    // signed by the dev seed whose unshielded address is the bridge recipient.
    // The toolkit's in-process local prover handles ZK proving (no external
    // proof server); ZK params come from the cache configured in .envrc.
    let url = midnight_client.base_url().to_string();
    let tempdir = tempfile::tempdir().expect("create tempdir");
    let claim_file = tempdir.path().join("bridge_claim.mn");
    let claim_file_str = claim_file.to_string_lossy().to_string();
    let claim_args = GenerateTxsArgs {
        builder: Builder::ClaimRewards(ClaimRewardsArgs {
            funding_seed: SchemeSeed {
                seed: CLAIM_FUNDING_SEED_HEX.parse().expect("valid funding seed"),
                scheme: UnshieldedSignatureScheme::Schnorr,
            },
            rng_seed: None,
            amount: claimable,
            claim_kind: ClaimKindArg::CardanoBridge,
        }),
        source: Source {
            src_url: Some(url.clone()),
            fetch_concurrency: crate::fetch_concurrency(),
            fetch_compute_concurrency: None,
            src_files: None,
            dust_warp: false,
            ignore_block_context: false,
            fetch_only_cached: false,
            fetch_cache: crate::fetch_cache_config(),
            ledger_state_db: String::new(),
            replay_checkpoint_interval: 0,
            indexer_url: None,
            network: "undeployed".to_string(),
            indexer_concurrency:
                midnight_ledger_unsafe_helpers::indexer_client::DEFAULT_WALLET_SYNC_CONCURRENCY,
            no_fast_sync: false,
            blockfrost_project_id: None,
        },
        destination: Destination {
            dest_urls: vec![],
            rate: 1.0,
            dest_file: Some(claim_file_str.clone()),
            no_watch_progress: true,
        },
        proof_server: None,
        dry_run: false,
    };
    generate_txs::execute(claim_args)
        .await
        .expect("generate-txs claim-rewards (cardano-bridge) failed");

    // Submit the claim and require the apply_transaction extrinsic to *succeed*
    // (not merely be included): `wait_for_finalized_success` checks the
    // ExtrinsicSuccess event, confirming the ledger accepted the bridge claim. We
    // keep the events to verify the recipient was actually credited.
    //
    // We assert via the claim's own `Midnight::UnshieldedTokens` event rather than
    // reading a wallet balance: on a running node `Midnight::StateKey` is only a
    // storage-key (a root pointer into the node's ledger DB), not the materialized
    // `LedgerState`, so the balance can't be read in-process without replaying
    // blocks. The `created` UTXO list on this event *is* the on-chain record of the
    // balance credit, and asserting it also exercises the ledger fix that makes
    // claim-minted UTXOs visible to the host API.
    let claim_bytes = std::fs::read(&claim_file).expect("read generated claim tx file");
    let (claim_tx_bytes, _block_context) = extract_tx_with_context(&claim_bytes);
    let claim_events = midnight_client
        .submit_midnight_tx(claim_tx_bytes)
        .await
        .expect("claim tx rejected by RPC at submission")
        .wait_for_finalized_success()
        .await
        .expect("ClaimRewards(CardanoBridge) extrinsic should finalize successfully");

    // Sum the NIGHT credited to the recipient by this claim and require it to equal
    // the claimed amount (i.e. the recipient's balance increased by exactly that).
    const NIGHT_TOKEN_TYPE: [u8; 32] = [0u8; 32];
    let mut credited_to_recipient: u128 = 0;
    for ev in claim_events.iter().filter_map(Result::ok) {
        if let Ok(mn_meta::Event::Midnight(mn_meta::midnight::Event::UnshieldedTokens(details))) =
            ev.decode_as::<mn_meta::Event>()
        {
            for utxo in details.created {
                if utxo.address == recipient_address && utxo.token_type == NIGHT_TOKEN_TYPE {
                    credited_to_recipient = credited_to_recipient.saturating_add(utxo.value);
                }
            }
        }
    }
    assert_eq!(
        credited_to_recipient, claimable,
        "claim should credit the recipient a fresh NIGHT UTXO equal to the claimed bridged \
         amount (balance increase {claimable}), but it was credited {credited_to_recipient}"
    );
    tracing::info!(
        credited_to_recipient,
        "bridged mNIGHT successfully claimed; recipient credited the claimed amount"
    );

    // ----- Indexer: claim-side surface -----
    //
    // Pin two things after the claim apply:
    //   1. The `BridgeClaimTransaction` row is discoverable via `Block.transactions`
    //      (the `Transaction` interface) with the right recipient and amount.
    //   2. `bridgeBalance.claimed` advanced by exactly `claimable` and `balance`
    //      dropped to 0 — i.e. the recipient has nothing left to claim.
    #[cfg(feature = "indexer")]
    {
        let indexer = indexer_client_ready().await;
        // We don't know the exact block the claim landed in (it post-dates
        // `min_midnight_block` by an unknown number of blocks). Walk a window
        // forward from there; on local-env the claim lands within ~5 blocks.
        let claim = indexer
            .await_bridge_claim_for_recipient(
                &recipient_address,
                min_midnight_block,
                64,
                INDEXER_OBSERVATION_TIMEOUT,
            )
            .await
            .expect("indexer never surfaced a BridgeClaimTransaction for the recipient");
        assert_eq!(
            claim.amount, claimable,
            "indexer BridgeClaimTransaction.amount should equal the claimed (post-fee) amount"
        );
        assert_eq!(
            claim.recipient, recipient_address,
            "indexer BridgeClaimTransaction.recipient should equal the dev-seed-derived recipient"
        );
        assert_eq!(
            claim.night_credited_to_recipient, claimable,
            "indexer BridgeClaimTransaction.unshieldedCreatedOutputs should credit the recipient \
             a NIGHT UTXO equal to the claim amount"
        );
        let balance_after_claim = indexer
            .await_bridge_balance_where(
                &recipient_address,
                |bb| {
                    bb.claimed == balance_baseline.claimed + claimable
                        && bb.balance == balance_baseline.balance
                },
                INDEXER_OBSERVATION_TIMEOUT,
            )
            .await
            .expect(
                "indexer bridgeBalance did not converge to post-claim state \
                 (claimed +claimable, balance back to its pre-transfer value)",
            );
        assert_eq!(
            balance_after_claim.deposited,
            balance_baseline.deposited + BRIDGE_AMOUNT_STARS as u128,
            "indexer bridgeBalance.deposited should remain at the gross deposit total post-claim"
        );
        tracing::info!(
            ?balance_after_claim,
            "indexer post-claim bridgeBalance drained as expected"
        );
    }
}

/// Bridge transfer whose Cardano-side metadatum is not valid Midnight address bytes.
#[e2e_test]
async fn bridge_transfer_invalid_recipient_unlocks_to_treasury() {
    let (cardano_client, midnight_client, prepared) = setup_and_prepare_bridge_transfer(
        BridgeTransferRecipient::Invalid,
        INVALID_RECIPIENT_AMOUNT_STARS,
    )
    .await;
    let bridge_tx = prepared.tx_id;
    tracing::info!(bridge_tx = %hex::encode(&bridge_tx), "invalid bridge transfer signed (not yet submitted)");

    approve_mc_tx_hashes_via_governance(&midnight_client, &[bridge_tx])
        .await
        .expect("Failed to pre-approve bridge tx hash via governance");
    tracing::info!("bridge tx hash pre-approved on Midnight");

    let min_midnight_block = midnight_client
        .get_finalized_block_number()
        .await
        .expect("Failed to read finalized head before submitting Cardano tx");
    cardano_client
        .submit_tx(prepared.signed_tx_bytes)
        .await
        .expect("Failed to submit invalid bridge transfer transaction to Cardano");
    tracing::info!(bridge_tx = %hex::encode(&bridge_tx), min_midnight_block, "invalid bridge transfer submitted on Cardano");

    let c2m_bridge_calls =
        wait_for_bridge_transfer(&midnight_client, min_midnight_block, bridge_tx).await;

    // ----- BridgeTransferV1 argument -----
    let transfer = own_transfer(&c2m_bridge_calls, bridge_tx);
    assert_eq!(
        transfer.amount, INVALID_RECIPIENT_AMOUNT_STARS,
        "BridgeTransferV1.amount should equal the STAR amount transferred"
    );
    assert!(
        matches!(transfer.recipient, TransferRecipient::Invalid),
        "BridgeTransferV1.recipient should be TransferRecipient::Invalid; got {:?}",
        transfer.recipient
    );

    // ----- UnlockToTreasury system transaction -----
    let _ = c2m_bridge_calls.system_transactions_applied.iter().find_map(|sta| {
        let sys_tx: SystemTransaction =
            deserialize(sta.0.serialized_system_transaction.as_slice()).ok()?;
        match sys_tx {
            SystemTransaction::UnlockToTreasury { amount } if amount == INVALID_RECIPIENT_AMOUNT_STARS as u128 => {
                Some(amount)
            }
            _ => None,
        }
    }).unwrap_or_else(||panic!("Expected SystemTransaction::UnlockToTreasury {{ amount }} for an invalid bridge transfer"));

    // ----- C2MBridge::Event::InvalidTransfer -----
    let invalid_transfer = c2m_bridge_calls
        .c2m_bridge_events
        .iter()
        .find_map(|ev| match ev {
            mn_meta::c2m_bridge::Event::InvalidTransfer {
                mc_tx_hash,
                amount,
                midnight_tx_hash,
            } if mc_tx_hash.0 == bridge_tx => Some((mc_tx_hash, *amount, midnight_tx_hash)),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "Expected a C2MBridge::Event::InvalidTransfer in the block where the bridge \
                 transfer was processed. None was emitted, which means \
                 `execute_system_transaction` returned Err — most likely the ledger rejected \
                 `UnlockToTreasury {{ amount: {} }}` (check node logs for c2m-bridge errors). \
                 c2m_bridge_events observed: {:?}",
                INVALID_RECIPIENT_AMOUNT_STARS, c2m_bridge_calls.c2m_bridge_events
            )
        });

    let (mc_tx_hash, amount, _midnight_tx_hash) = invalid_transfer;
    assert_eq!(
        mc_tx_hash.0, bridge_tx,
        "InvalidTransfer.mc_tx_hash should match the Cardano tx id"
    );
    assert_eq!(
        amount, INVALID_RECIPIENT_AMOUNT_STARS,
        "InvalidTransfer.amount should equal the STAR amount transferred"
    );

    // ----- Indexer: BridgeInvalidTransfer row -----
    #[cfg(feature = "indexer")]
    {
        let indexer = indexer_client_ready().await;
        let event = indexer
            .await_bridge_event(
                None,
                Some(BridgeEventVariant::InvalidTransfer),
                |ev| matches!(ev, BridgeEvent::InvalidTransfer { cardano_tx_hash, .. } if cardano_tx_hash == &bridge_tx),
                INDEXER_OBSERVATION_TIMEOUT,
            )
            .await
            .expect("indexer never surfaced a matching BridgeInvalidTransfer");
        match event {
            BridgeEvent::InvalidTransfer {
                amount,
                cardano_tx_hash,
                ..
            } => {
                assert_eq!(
                    amount, INVALID_RECIPIENT_AMOUNT_STARS as u128,
                    "indexer BridgeInvalidTransfer.amount should equal the bridged STAR amount"
                );
                assert_eq!(
                    cardano_tx_hash, bridge_tx,
                    "indexer BridgeInvalidTransfer.cardanoTxHash should match the Cardano bridge tx id"
                );
            }
            other => panic!("expected BridgeInvalidTransfer, got {other:?}"),
        }
    }
}

/// A governance-approved deposit whose recipient is shorter than a Midnight
/// address is rejected as invalid and diverted to the treasury, and the bridge
/// keeps processing the deposits queued behind it.

#[e2e_test]
async fn approved_bridge_transfer_with_short_recipient_keeps_the_bridge_live() {
    // ----- Phase 1: approved deposit with a 31-byte recipient -----
    let (cardano_client, midnight_client, prepared) = setup_and_prepare_bridge_transfer(
        BridgeTransferRecipient::Address(SHORT_RECIPIENT_ADDRESS.to_vec()),
        SHORT_RECIPIENT_AMOUNT_STARS,
    )
    .await;
    let bridge_tx = prepared.tx_id;
    tracing::info!(
        bridge_tx = %hex::encode(&bridge_tx),
        recipient_len = SHORT_RECIPIENT_ADDRESS.len(),
        "short-recipient bridge transfer signed (not yet submitted)"
    );

    // Signed now but submitted only after the short-recipient deposit resolves,
    // so one governance round approves both.
    let (follow_up_cardano_client, _, follow_up_prepared) = setup_and_prepare_bridge_transfer(
        BridgeTransferRecipient::Address(RECIPIENT_ADDRESS.into()),
        BRIDGE_AMOUNT_STARS,
    )
    .await;
    let follow_up_tx = follow_up_prepared.tx_id;

    // Approved by governance: without this the deposit would be diverted to the
    // treasury as unapproved, which is a different path and would not exercise
    // the recipient decoding at all.
    approve_mc_tx_hashes_via_governance(&midnight_client, &[bridge_tx, follow_up_tx])
        .await
        .expect("Failed to pre-approve bridge tx hashes via governance");
    tracing::info!("bridge tx hashes pre-approved on Midnight");

    let min_midnight_block = midnight_client
        .get_finalized_block_number()
        .await
        .expect("Failed to read finalized head before submitting Cardano tx");
    cardano_client
        .submit_tx(prepared.signed_tx_bytes)
        .await
        .expect("Failed to submit short-recipient bridge transfer transaction to Cardano");
    tracing::info!(bridge_tx = %hex::encode(&bridge_tx), min_midnight_block, "short-recipient bridge transfer submitted on Cardano");

    let resolved = await_bridge_calls_resolving(&midnight_client, min_midnight_block, bridge_tx)
        .await
        .unwrap_or_else(|| {
            panic!(
                "The approved 31-byte-recipient deposit (Cardano tx {}) produced no C2MBridge \
                 event within {:?}. It was presented to `handle_transfers` but never resolved, \
                 which means the handler reported `TransferHandlerError::Retriable` and the \
                 deposit is being re-presented every block.",
                hex::encode(bridge_tx),
                BRIDGE_OBSERVATION_TIMEOUT,
            )
        });

    // ----- BridgeTransferV1 argument -----
    let transfer = resolved
        .transfers
        .iter()
        .find(|t| t.mc_tx_hash.0 == bridge_tx)
        .expect("Expected the short-recipient transfer in the handle_transfers call");
    assert_eq!(
        transfer.amount, SHORT_RECIPIENT_AMOUNT_STARS,
        "BridgeTransferV1.amount should equal the STAR amount transferred"
    );
    assert!(
        matches!(transfer.recipient, TransferRecipient::Invalid),
        "A recipient shorter than 32 bytes must be decoded as \
         TransferRecipient::Invalid, not carried through as an address the ledger \
         cannot credit; got {:?}",
        transfer.recipient
    );

    // ----- UnlockToTreasury system transaction -----
    resolved
        .system_transactions_applied
        .iter()
        .find_map(|sta| {
            let sys_tx: SystemTransaction =
                deserialize(sta.0.serialized_system_transaction.as_slice()).ok()?;
            match sys_tx {
                SystemTransaction::UnlockToTreasury { amount }
                    if amount == SHORT_RECIPIENT_AMOUNT_STARS as u128 =>
                {
                    Some(amount)
                }
                _ => None,
            }
        })
        .unwrap_or_else(|| {
            panic!(
                "Expected SystemTransaction::UnlockToTreasury {{ amount: {} }} for the \
                 short-recipient deposit",
                SHORT_RECIPIENT_AMOUNT_STARS
            )
        });

    // ----- C2MBridge::Event::InvalidTransfer -----
    let amount = resolved
        .c2m_bridge_events
        .iter()
        .find_map(|ev| match ev {
            mn_meta::c2m_bridge::Event::InvalidTransfer {
                mc_tx_hash, amount, ..
            } if mc_tx_hash.0 == bridge_tx => Some(*amount),
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "Expected a C2MBridge::Event::InvalidTransfer for Cardano tx {}. \
                 c2m_bridge_events observed: {:?}",
                hex::encode(bridge_tx),
                resolved.c2m_bridge_events
            )
        });
    assert_eq!(
        amount, SHORT_RECIPIENT_AMOUNT_STARS,
        "InvalidTransfer.amount should equal the STAR amount transferred"
    );

    // ----- Phase 2: the bridge must still process later deposits -----
    let min_midnight_block = midnight_client
        .get_finalized_block_number()
        .await
        .expect("Failed to read finalized head before submitting the follow-up Cardano tx");
    follow_up_cardano_client
        .submit_tx(follow_up_prepared.signed_tx_bytes)
        .await
        .expect("Failed to submit the follow-up bridge transfer transaction to Cardano");
    tracing::info!(bridge_tx = %hex::encode(&follow_up_tx), "follow-up bridge transfer submitted on Cardano");

    let follow_up =
        await_bridge_calls_resolving(&midnight_client, min_midnight_block, follow_up_tx)
            .await
            .unwrap_or_else(|| {
                panic!(
                    "A well-formed deposit (Cardano tx {}) submitted after the short-recipient one \
                 was never handled within {:?}. `handle_transfers` stops at the first transfer \
                 whose handler errors, so a deposit stuck earlier in the queue blocks every \
                 deposit observed after it.",
                    hex::encode(follow_up_tx),
                    BRIDGE_OBSERVATION_TIMEOUT,
                )
            });
    let credited = follow_up.c2m_bridge_events.iter().any(|ev| {
        matches!(
            ev,
            mn_meta::c2m_bridge::Event::UserTransfer { mc_tx_hash, .. }
                if mc_tx_hash.0 == follow_up_tx
        )
    });
    assert!(
        credited,
        "The follow-up deposit resolved, but not as a UserTransfer credit. \
         c2m_bridge_events observed: {:?}",
        follow_up.c2m_bridge_events
    );
}

/// Unapproved Cardano Tx is accounted as transfer to Midnight Trasury
#[e2e_test]
async fn unapproved_cardano_tx_makes_transfer_that_unlocks_to_treasury() {
    let (cardano_client, midnight_client, prepared) = setup_and_prepare_bridge_transfer(
        BridgeTransferRecipient::Address(RECIPIENT_ADDRESS.into()),
        UNAPPROVED_AMOUNT_STARS,
    )
    .await;
    let bridge_tx = prepared.tx_id;
    tracing::info!(bridge_tx = %hex::encode(&bridge_tx), "invalid bridge transfer signed (not yet submitted)");

    let min_midnight_block = midnight_client
        .get_finalized_block_number()
        .await
        .expect("Failed to read finalized head before submitting Cardano tx");
    cardano_client
        .submit_tx(prepared.signed_tx_bytes)
        .await
        .expect("Failed to submit invalid bridge transfer transaction to Cardano");
    tracing::info!(bridge_tx = %hex::encode(&bridge_tx), min_midnight_block, "invalid bridge transfer submitted on Cardano");

    let c2m_bridge_calls =
        wait_for_bridge_transfer(&midnight_client, min_midnight_block, bridge_tx).await;

    // ----- BridgeTransferV1 argument -----
    let transfer = own_transfer(&c2m_bridge_calls, bridge_tx);
    assert_eq!(
        transfer.amount, UNAPPROVED_AMOUNT_STARS,
        "BridgeTransferV1.amount should equal the STAR amount transferred"
    );
    let recipient_bytes = match &transfer.recipient {
        TransferRecipient::Address { recipient } => recipient.0.0.as_slice(),
        other => {
            panic!("BridgeTransferV1.recipient should be TransferRecipient::Address; got {other:?}")
        }
    };
    assert_eq!(
        recipient_bytes, &RECIPIENT_ADDRESS,
        "BridgeTransferV1.recipient should carry the original 32-byte recipient"
    );

    // ----- C2MBridge::Event::UnapprovedTransfer -----
    let invalid_transfer = c2m_bridge_calls
        .c2m_bridge_events
        .iter()
        .find_map(|ev| match ev {
            mn_meta::c2m_bridge::Event::UnapprovedTransfer {
                mc_tx_hash,
                amount,
                recipient,
                midnight_tx_hash,
            } if mc_tx_hash.0 == bridge_tx => {
                Some((mc_tx_hash, recipient, *amount, midnight_tx_hash))
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "Expected a C2MBridge::Event::InvalidTransfer in the block where the bridge \
                 transfer was processed. None was emitted, which means \
                 `execute_system_transaction` returned Err — most likely the ledger rejected \
                 `UnlockToTreasury {{ amount: {} }}` (check node logs for c2m-bridge errors). \
                 c2m_bridge_events observed: {:?}",
                UNAPPROVED_AMOUNT_STARS, c2m_bridge_calls.c2m_bridge_events
            )
        });

    // ----- UnlockToTreasury system transaction -----
    let _ = c2m_bridge_calls.system_transactions_applied.iter().find_map(|sta| {
        let sys_tx: SystemTransaction =
            deserialize(sta.0.serialized_system_transaction.as_slice()).ok()?;
        match sys_tx {
            SystemTransaction::UnlockToTreasury { amount } if amount == UNAPPROVED_AMOUNT_STARS as u128 => {
                Some(amount)
            }
            _ => None,
        }
    }).unwrap_or_else(||panic!("Expected SystemTransaction::UnlockToTreasury {{ amount }} for an invalid bridge transfer"));

    let (mc_tx_hash, recipient, amount, _midnight_tx_hash) = invalid_transfer;
    assert_eq!(
        mc_tx_hash.0, bridge_tx,
        "InvalidTransfer.mc_tx_hash should match the Cardano tx id"
    );
    assert_eq!(
        recipient.0.0.as_slice(),
        &RECIPIENT_ADDRESS,
        "UserTransfer.recipient should carry the original 32-byte recipient"
    );
    assert_eq!(
        amount, UNAPPROVED_AMOUNT_STARS,
        "InvalidTransfer.amount should equal the STAR amount transferred"
    );

    // ----- Indexer: BridgeUnapprovedTransfer row -----
    #[cfg(feature = "indexer")]
    {
        let indexer = indexer_client_ready().await;
        let event = indexer
            .await_bridge_event(
                None,
                Some(BridgeEventVariant::UnapprovedTransfer),
                |ev| matches!(ev, BridgeEvent::UnapprovedTransfer { cardano_tx_hash, .. } if cardano_tx_hash == &bridge_tx),
                INDEXER_OBSERVATION_TIMEOUT,
            )
            .await
            .expect("indexer never surfaced a matching BridgeUnapprovedTransfer");
        match event {
            BridgeEvent::UnapprovedTransfer {
                amount,
                cardano_tx_hash,
                ..
            } => {
                assert_eq!(
                    amount, UNAPPROVED_AMOUNT_STARS as u128,
                    "indexer BridgeUnapprovedTransfer.amount should equal the bridged STAR amount"
                );
                assert_eq!(
                    cardano_tx_hash, bridge_tx,
                    "indexer BridgeUnapprovedTransfer.cardanoTxHash should match the Cardano bridge tx id"
                );
            }
            other => panic!("expected BridgeUnapprovedTransfer, got {other:?}"),
        }
    }
}

/// Subminimal-transfer accumulation: three transfers of 999 STARS each, all
/// individually below `c_to_m_bridge_min_amount`. The first two accumulate in
/// `SubminimalTransfers` storage without producing a system tx; we sleep 10s
/// after the second to demonstrate the pallet does not flush spontaneously.
/// The third transfer pushes the running sum past the configured threshold
/// (2000 STARS), at which point the pallet emits:
///   * `Event::SubminimalFlushTransfer { amount: 2997, count: 3, midnight_tx_hash }`
///   * `SystemTransaction::UnlockToTreasury { amount: 2997 }`
/// and resets the accumulator.
#[e2e_test]
async fn subminimal_transfers_accumulate_and_flush_on_threshold_breach() {
    /// Each individual transfer (< `c_to_m_bridge_min_amount=1000` STARS).
    const SUBMINIMAL_AMOUNT_STARS: u64 = 999;
    /// Flush threshold (STARS). Must satisfy
    /// `2 * SUBMINIMAL_AMOUNT_STARS < threshold < 3 * SUBMINIMAL_AMOUNT_STARS`
    /// so #1 and #2 accumulate but #3 flushes.
    const FLUSH_THRESHOLD_STARS: u64 = 2000;
    const EXPECTED_TOTAL_STARS: u128 = 3 * SUBMINIMAL_AMOUNT_STARS as u128;

    // Bring up a midnight client just to drive governance; subsequent
    // setup_and_prepare_bridge_transfer calls will mint fresh wallets per
    // transfer.
    let settings = Settings::default();
    let midnight_client = MidnightClient::new(settings.node_client).await;

    // Update subminimal flush threshold to a small value, so it can be breached
    // with few subminimal transactions
    let current_threshold = read_subminimal_flush_threshold(&midnight_client)
        .await
        .expect("Failed to read SubminimalTransfersConfig from chain state");
    if current_threshold == FLUSH_THRESHOLD_STARS {
        tracing::info!("subminimal flush threshold already configured, skipping governance call");
    } else {
        tracing::info!("Updating subminimal flush threshold via governance");
        set_subminimal_threshold_via_governance(&midnight_client, FLUSH_THRESHOLD_STARS)
            .await
            .expect("Failed to set subminimal flush threshold via governance");
    }

    let mut bridge_tx_ids: Vec<[u8; 32]> = Vec::with_capacity(3);

    for i in 1..=3u8 {
        let (cardano_client, midnight_client, prepared) = setup_and_prepare_bridge_transfer(
            BridgeTransferRecipient::Address(RECIPIENT_ADDRESS.into()),
            SUBMINIMAL_AMOUNT_STARS,
        )
        .await;

        bridge_tx_ids.push(prepared.tx_id);
        let min_midnight_block = midnight_client
            .get_finalized_block_number()
            .await
            .expect("Failed to read finalized head before submitting subminimal tx");
        cardano_client
            .submit_tx(prepared.signed_tx_bytes)
            .await
            .expect("Failed to submit subminimal bridge transfer to Cardano");

        let calls =
            wait_for_bridge_transfer(&midnight_client, min_midnight_block, prepared.tx_id).await;

        // Only this test's transfers are subminimal, so any other test's unlock
        // sharing the block is far above the subminimal total.
        let unlock_amount = calls.system_transactions_applied.iter().find_map(|sta| {
            match deserialize(sta.0.serialized_system_transaction.as_slice()).ok()? {
                SystemTransaction::UnlockToTreasury { amount }
                    if amount <= EXPECTED_TOTAL_STARS =>
                {
                    Some(amount)
                }
                _ => None,
            }
        });
        let flush_event = calls.c2m_bridge_events.iter().find_map(|ev| match ev {
            mn_meta::c2m_bridge::Event::SubminimalFlushTransfer {
                amount,
                count,
                midnight_tx_hash,
            } => Some((*amount, *count, midnight_tx_hash)),
            _ => None,
        });

        if i < 3 {
            assert!(
                flush_event.is_none(),
                "Subminimal transfer #{} (sum {} STARS) must NOT trigger a flush",
                i,
                i as u64 * SUBMINIMAL_AMOUNT_STARS,
            );
            assert!(
                unlock_amount.is_none(),
                "Subminimal transfer #{} must NOT produce an UnlockToTreasury system tx",
                i,
            );
        } else {
            // Final transfer: assert flush fires with the expected amounts.
            let (amount, count, _midnight_tx_hash) = flush_event
                .expect("Subminimal transfer #3 should trigger a SubminimalFlushTransfer event");
            assert_eq!(
                amount as u128, EXPECTED_TOTAL_STARS,
                "SubminimalFlushTransfer.amount should equal sum of all 3 subminimal transfers"
            );
            assert_eq!(
                count, 3,
                "SubminimalFlushTransfer.count should equal the number of transfers accumulated"
            );

            let unlock_amount = unlock_amount.expect(
                "Subminimal flush must produce an UnlockToTreasury system tx for the accumulated sum",
            );
            assert_eq!(
                unlock_amount, EXPECTED_TOTAL_STARS,
                "UnlockToTreasury amount should equal the total subminimal sum being flushed"
            );

            // ----- Indexer: BridgeSubminimalFlushTransfer row -----
            //
            // SubminimalFlushTransfer carries no per-Cardano-tx identifier
            // (the flush is the aggregate of N subminimal txs), so we match
            // on the expected amount + count rather than a hash. Counter
            // doesn't reset between tests today; if it ever did, a stricter
            // blockHeight gate would be safer.
            #[cfg(feature = "indexer")]
            {
                let indexer = indexer_client_ready().await;
                let event = indexer
                    .await_bridge_event(
                        None,
                        Some(BridgeEventVariant::SubminimalFlushTransfer),
                        |ev| {
                            matches!(
                                ev,
                                BridgeEvent::SubminimalFlushTransfer {
                                    amount,
                                    count,
                                    ..
                                } if *amount == EXPECTED_TOTAL_STARS && *count == 3
                            )
                        },
                        INDEXER_OBSERVATION_TIMEOUT,
                    )
                    .await
                    .expect(
                        "indexer never surfaced a matching BridgeSubminimalFlushTransfer \
                         (expected amount = sum of 3 subminimal transfers, count = 3)",
                    );
                match event {
                    BridgeEvent::SubminimalFlushTransfer { amount, count, .. } => {
                        assert_eq!(
                            amount, EXPECTED_TOTAL_STARS,
                            "indexer BridgeSubminimalFlushTransfer.amount should equal the flushed total"
                        );
                        assert_eq!(
                            count, 3,
                            "indexer BridgeSubminimalFlushTransfer.count should equal the number of accumulated transfers"
                        );
                    }
                    other => panic!("expected BridgeSubminimalFlushTransfer, got {other:?}"),
                }
            }
        }
    }
}

/// Shared bootstrap for the c2m-bridge e2e tests
async fn setup_and_prepare_bridge_transfer(
    recipient: BridgeTransferRecipient,
    amount_stars: u64,
) -> (CardanoClient, MidnightClient, SignedBridgeTransaction) {
    let settings = Settings::default();
    let cardano_client = CardanoClient::new(settings.ogmios_client, settings.constants).await;
    let midnight_client = MidnightClient::new(settings.node_client).await;

    let cardano_wallet_address = cardano_client.address_as_bech32();

    // Fund the wallet: one UTXO for collateral, one for minting and transfer
    let faucet = global_faucet_manager().await;
    let collateral_utxo = faucet
        .request_tokens(&cardano_wallet_address, 5_000_000)
        .await;

    let mint_amount: u64 = amount_stars * 2;
    let mint_tx_id = cardano_client
        .mint_tokens(mint_amount, &collateral_utxo)
        .await
        .expect("Failed to mint cNight tokens")
        .transaction
        .id;
    tracing::info!(amount_stars, "Minted test cNight to Cardano wallet");
    let cnight_utxo = cardano_client
        .find_utxo_by_tx_id(&cardano_wallet_address, hex::encode(mint_tx_id))
        .await
        .expect("No cNight UTXO found after minting");

    let payment_utxo = faucet
        .request_tokens(&cardano_wallet_address, 5_000_000)
        .await;

    let ics_address = midnight_client
        .ics_validator_address()
        .await
        .expect("Failed to read ICS validator address from Bridge pallet storage");

    let prepared = cardano_client
        .make_bridge_transfer(
            &cnight_utxo,
            &payment_utxo,
            &ics_address,
            amount_stars,
            recipient,
        )
        .await
        .expect("Failed to build bridge transfer transaction");

    (cardano_client, midnight_client, prepared)
}

/// Wait for the block whose `handle_transfers` call carries `mc_tx_hash`.
async fn wait_for_bridge_transfer(
    midnight_client: &MidnightClient,
    min_block_number: u64,
    mc_tx_hash: [u8; 32],
) -> C2MBridgePalletCalls {
    midnight_client
        .subscribe_to_c2m_bridge_transfers(BRIDGE_OBSERVATION_TIMEOUT, min_block_number, |calls| {
            calls.transfers.iter().any(|t| t.mc_tx_hash.0 == mc_tx_hash)
        })
        .await
        .unwrap_or_else(|e| {
            panic!(
                "Cardano tx {} never reached handle_transfers: {e}",
                hex::encode(mc_tx_hash)
            )
        })
}

fn own_transfer(
    calls: &C2MBridgePalletCalls,
    mc_tx_hash: [u8; 32],
) -> &BridgeTransferV1<BridgeRecipient> {
    calls
        .transfers
        .iter()
        .find(|t| t.mc_tx_hash.0 == mc_tx_hash)
        .expect("Expected this test's BridgeTransferV1 in the handle_transfers call")
}

/// The Cardano tx hash a `C2MBridge` event refers to.
fn event_mc_tx_hash(event: &mn_meta::c2m_bridge::Event) -> Option<[u8; 32]> {
    match event {
        mn_meta::c2m_bridge::Event::UserTransfer { mc_tx_hash, .. }
        | mn_meta::c2m_bridge::Event::ReserveTransfer { mc_tx_hash, .. }
        | mn_meta::c2m_bridge::Event::InvalidTransfer { mc_tx_hash, .. }
        | mn_meta::c2m_bridge::Event::UnapprovedTransfer { mc_tx_hash, .. } => Some(mc_tx_hash.0),
        mn_meta::c2m_bridge::Event::SubminimalFlushTransfer { .. } => None,
    }
}

/// Wait for the block in which `mc_tx_hash` is successfully accounted by c2m-bridge.
async fn await_bridge_calls_resolving(
    midnight_client: &MidnightClient,
    min_block_number: u64,
    mc_tx_hash: [u8; 32],
) -> Option<C2MBridgePalletCalls> {
    midnight_client
        .subscribe_to_c2m_bridge_transfers(BRIDGE_OBSERVATION_TIMEOUT, min_block_number, |calls| {
            calls
                .c2m_bridge_events
                .iter()
                .any(|ev| event_mc_tx_hash(ev) == Some(mc_tx_hash))
        })
        .await
        .ok()
}

const LOCAL_ENV_COUNCIL_KEYS: &str = "//Four,//Five,//Six";

const LOCAL_ENV_TC_KEYS: &str = "//One,//Two,//Three";

/// Governance keys from a comma-separated environment variable.
fn governance_keys(variable: &str, local_env_keys: &str) -> Vec<String> {
    std::env::var(variable)
        .unwrap_or_else(|_| local_env_keys.to_string())
        .split(',')
        .map(str::to_string)
        .collect()
}

/// Run an arbitrary `RuntimeCall` through the federated governance flow
/// (Council propose+vote+close → Technical Committee propose+vote+close →
/// FederatedAuthority motion close → Root call) so it executes with Root
/// origin. The call is built dynamically against the live metadata so callers
/// don't depend on a generated subxt builder existing for the target pallet.
async fn submit_via_governance(
    midnight: &MidnightClient,
    pallet: &str,
    call: &str,
    args: Vec<DynValue>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let tx = subxt::dynamic::tx(pallet, call, args);
    let encoded_call = midnight.online_client().tx().await?.call_data(&tx)?;
    midnight_node_toolkit::commands::root_call::execute(
        midnight_node_toolkit::commands::root_call::RootCallArgs {
            rpc_url: midnight.base_url().to_string(),
            council_keys: governance_keys("E2E_COUNCIL_KEYS", LOCAL_ENV_COUNCIL_KEYS),
            tc_keys: governance_keys("E2E_TC_KEYS", LOCAL_ENV_TC_KEYS),
            encoded_call: Some(encoded_call),
            encoded_call_file: None,
        },
    )
    .await
}

/// Pre-approve Cardano tx hashes in one `C2MBridge.add_approved_mc_tx_hashes` call.
async fn approve_mc_tx_hashes_via_governance(
    midnight: &MidnightClient,
    mc_tx_hashes: &[[u8; 32]],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // BoundedVec<McTxHash, _> SCALE-encodes identically to Vec<McTxHash>;
    // McTxHash is a single-field tuple struct around `[u8; 32]`.
    let hashes_value = DynValue::unnamed_composite(
        mc_tx_hashes
            .iter()
            .map(|h| DynValue::unnamed_composite(vec![DynValue::from_bytes(h.as_slice())]))
            .collect::<Vec<_>>(),
    );
    submit_via_governance(
        midnight,
        "C2MBridge",
        "add_approved_mc_tx_hashes",
        vec![hashes_value],
    )
    .await
}

/// Set the `SubminimalTransfersConfig.subminimal_transfers_flush_threshold` on
/// the c2m-bridge pallet. Reaches `set_subminimal_transfers_config` with Root
/// origin via governance.
async fn set_subminimal_threshold_via_governance(
    midnight: &MidnightClient,
    threshold: u64,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // SubminimalTransfersConfig { subminimal_transfers_flush_threshold: u64 } is
    // a single-field struct, so the dynamic value is a named composite with the
    // one field.
    let config_value = DynValue::named_composite(vec![(
        "subminimal_transfers_flush_threshold",
        DynValue::u128(threshold as u128),
    )]);
    submit_via_governance(
        midnight,
        "C2MBridge",
        "set_subminimal_transfers_config",
        vec![config_value],
    )
    .await
}

/// Read the c2m-bridge `SubminimalTransfersConfiguration` storage value and
/// return its `subminimal_transfers_flush_threshold` field. Lets callers skip a
/// no-op governance round-trip when the chain already holds the desired value.
async fn read_subminimal_flush_threshold(
    midnight: &MidnightClient,
) -> Result<u64, Box<dyn std::error::Error + Send + Sync>> {
    let storage_address = mn_meta::storage()
        .c2m_bridge()
        .subminimal_transfers_configuration();
    // ValueQuery storage: absent → use Default (= 0). Existing → decode.
    let threshold = match midnight
        .online_client()
        .at_current_block()
        .await?
        .storage()
        .try_fetch(&storage_address, ())
        .await?
    {
        Some(value) => value.decode()?.subminimal_transfers_flush_threshold,
        None => 0,
    };
    Ok(threshold)
}

/// Mirror of the ledger's `basis_points_of` + bridge-fee split (see
/// midnight-ledger `semantics.rs`): a Cardano-bridge transfer credits the
/// recipient's claimable balance with `amount - fee`, where the fee is
/// `fee_bps` basis points of `amount` (or the whole amount if it is below
/// `min_amount`). Used to compute the exact amount the recipient can claim.
fn claimable_amount(amount: u128, fee_bps: u32, min_amount: u128) -> u128 {
    if amount < min_amount {
        return 0;
    }
    let quotient = amount / 10_000;
    let remainder = amount % 10_000;
    let fee = quotient * fee_bps as u128 + (remainder * fee_bps as u128) / 10_000;
    amount - fee
}
