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

//! Reading a NIGHT stake snapshot from db-sync (MIP rules 16, 18, 19 and 23): Phase 1's
//! pool stake headers and Phase 2's stake rows.
//!
//! A pool's rows are its entries in the stake distribution, each flagged when its credential
//! owns the pool's certificate at the snapshot point, plus a row of 0 lovelace for each owner
//! of that certificate the distribution does not delegate to the pool. Phase 1 counts the
//! latter into the header's delegator count, and Phase 2 reads them, through the same
//! certificate.

use super::{CandidatesDataSourceImpl, observed_async_trait};
use crate::SnapshotDataSource;
use crate::data_source::metrics::start_sub_query_timer;
use db_sync_sqlx::EpochNumber;
use midnight_primitives_snapshot::{
	PoolStakeHeader, PoolStakeHeaders, PoolStatus, SNAPSHOT_POINT_EPOCH_OFFSET, STAKE_EPOCH_OFFSET,
	StakeCredential, StakeRow, StakeRowsRequest,
};
use sidechain_domain::{MainchainKeyHash, McBlockHash, McEpochNumber};
use sqlx::{Pool, Postgres};
use std::collections::{BTreeMap, BTreeSet};

observed_async_trait!(
impl SnapshotDataSource for CandidatesDataSourceImpl {
	async fn get_pool_stake_headers(
		&self,
		snapshot: McEpochNumber,
		pools: &[MainchainKeyHash],
		up_to_block: &McBlockHash,
	) -> Result<PoolStakeHeaders, Box<dyn std::error::Error + Send + Sync>> {
		// Fails while db-sync lacks the block the Midnight block names, so a node whose
		// db-sync lags errs instead of reading a partial snapshot.
		self.tip_block_number(up_to_block).await?;
		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "snapshot_get_pool_stake");
		let rows = read_pool_stake(&self.pool, snapshot, pools).await?;
		Ok(assemble_pool_stake_headers(snapshot, pools, rows)?)
	}

	async fn get_stake_rows(
		&self,
		request: &StakeRowsRequest,
		up_to_block: &McBlockHash,
	) -> Result<Vec<StakeRow>, Box<dyn std::error::Error + Send + Sync>> {
		self.tip_block_number(up_to_block).await?;
		let _sq_timer = start_sub_query_timer(&self.metrics_opt, "snapshot_get_stake_rows");
		let rows = read_stake_rows(&self.pool, request).await?;
		Ok(rows.into_iter().map(StakeRow::try_from).collect::<Result<_, _>>()?)
	}
});

/// One row of the stake distribution.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct StakeDistributionRow {
	pub pool_hash: [u8; 28],
	/// 0 for a stake key, 1 for a stake script: bit 4 of the stake address's header byte.
	pub kind: i32,
	/// The stake address without its header byte.
	pub credential: Vec<u8>,
	/// Lovelace, as decimal text.
	pub lovelace: String,
	/// Whether the credential owns the pool's certificate at the snapshot point.
	pub is_owner: bool,
}

impl TryFrom<StakeDistributionRow> for StakeRow {
	type Error = String;
	fn try_from(row: StakeDistributionRow) -> Result<Self, String> {
		let hash: [u8; 28] = row
			.credential
			.try_into()
			.map_err(|c: Vec<u8>| format!("stake credential of {} bytes, not 28", c.len()))?;
		let credential = match row.kind {
			0 => StakeCredential::Key(hash),
			1 => StakeCredential::Script(hash),
			other => return Err(format!("stake credential kind {other}")),
		};
		let lovelace = row
			.lovelace
			.parse::<u64>()
			.map_err(|e| format!("stake {:?}: {e}", row.lovelace))?;
		Ok(StakeRow {
			pool_id: MainchainKeyHash(row.pool_hash),
			credential,
			lovelace,
			is_owner: row.is_owner,
		})
	}
}

/// The next rows of `request.pools` in `request.snapshot`, after `request.after` in the first of
/// them, in the order Phase 2 walks: pool, then credential kind, then credential hash, as
/// `StakeCredential` orders. Their entries in the stake distribution Ariadne reads, and a row of
/// 0 for each owner of the pool's certificate at the snapshot point that has no entry there.
pub(crate) async fn read_stake_rows(
	pool: &Pool<Postgres>,
	request: &StakeRowsRequest,
) -> Result<Vec<StakeDistributionRow>, sqlx::Error> {
	let Some(first) = request.pools.first() else {
		return Ok(Vec::new());
	};
	let hashes: Vec<Vec<u8>> = request.pools.iter().map(|p| p.0.to_vec()).collect();
	// Before every credential of the first pool when nothing of it has been taken.
	let (after_kind, after_hash) = match request.after {
		None => (-1, Vec::new()),
		Some(StakeCredential::Key(hash)) => (0, hash.to_vec()),
		Some(StakeCredential::Script(hash)) => (1, hash.to_vec()),
	};
	// The certificate is chosen as `read_pool_stake` chooses it, so the owner rows added here
	// are those Phase 1 counted.
	sqlx::query_as::<_, StakeDistributionRow>(
		"WITH certificates AS (
			SELECT DISTINCT ON (pool_update.hash_id)
				pool_update.hash_id AS pool_id,
				pool_update.id AS update_id
			FROM pool_update
			INNER JOIN pool_hash ON pool_hash.id = pool_update.hash_id
			INNER JOIN tx ON tx.id = pool_update.registered_tx_id
			INNER JOIN block ON block.id = tx.block_id
			WHERE pool_hash.hash_raw = ANY($2) AND COALESCE(block.epoch_no, 0) <= $7
			ORDER BY pool_update.hash_id, pool_update.registered_tx_id DESC,
				pool_update.cert_index DESC
		),
		owners AS (
			SELECT DISTINCT certificates.pool_id, pool_owner.addr_id
			FROM certificates
			INNER JOIN pool_owner ON pool_owner.pool_update_id = certificates.update_id
		),
		distribution AS (
			SELECT epoch_stake.pool_id, epoch_stake.addr_id, epoch_stake.amount
			FROM epoch_stake
			INNER JOIN pool_hash ON pool_hash.id = epoch_stake.pool_id
			WHERE epoch_stake.epoch_no = $1 AND pool_hash.hash_raw = ANY($2)
		),
		entries AS (
			SELECT distribution.pool_id, distribution.addr_id,
				CAST(distribution.amount AS NUMERIC) AS amount,
				owners.addr_id IS NOT NULL AS is_owner
			FROM distribution
			LEFT JOIN owners ON owners.pool_id = distribution.pool_id
				AND owners.addr_id = distribution.addr_id
			UNION ALL
			SELECT owners.pool_id, owners.addr_id, CAST(0 AS NUMERIC) AS amount, TRUE AS is_owner
			FROM owners
			LEFT JOIN distribution ON distribution.pool_id = owners.pool_id
				AND distribution.addr_id = owners.addr_id
			WHERE distribution.addr_id IS NULL
		)
		SELECT * FROM (
			SELECT pool_hash.hash_raw AS pool_hash,
				(get_byte(stake_address.hash_raw, 0) & 16) >> 4 AS kind,
				substring(stake_address.hash_raw from 2) AS credential,
				CAST(entries.amount AS TEXT) AS lovelace,
				entries.is_owner AS is_owner
			FROM entries
			INNER JOIN pool_hash ON pool_hash.id = entries.pool_id
			INNER JOIN stake_address ON stake_address.id = entries.addr_id
		) AS rows
		WHERE (rows.pool_hash::bytea, rows.kind, rows.credential) > ($3::bytea, $4::int, $5::bytea)
		ORDER BY rows.pool_hash, rows.kind, rows.credential
		LIMIT $6",
	)
	.bind(EpochNumber(request.snapshot.0.saturating_sub(STAKE_EPOCH_OFFSET)))
	.bind(&hashes)
	.bind(first.0.to_vec())
	.bind(after_kind)
	.bind(after_hash)
	.bind(i64::from(request.max_rows))
	.bind(EpochNumber(request.snapshot.0.saturating_sub(SNAPSHOT_POINT_EPOCH_OFFSET)))
	.fetch_all(pool)
	.await
}

/// What db-sync holds for the pools of one snapshot, before it is shaped into headers.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct PoolStakeRows {
	pub stake: Vec<PoolStakeSumRow>,
	pub certificates: Vec<CertificateRow>,
	pub owners: Vec<OwnerRow>,
	pub retirements: Vec<RetirementRow>,
}

/// A pool's stake in the epoch Ariadne reads for the snapshot.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct PoolStakeSumRow {
	pub pool_hash: [u8; 28],
	/// Lovelace, as decimal text: `SUM` over `lovelace` is `numeric`.
	pub ada: String,
	pub delegators: i64,
}

/// A pool's latest certificate at the snapshot point.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct CertificateRow {
	pub pool_hash: [u8; 28],
	pub update_id: i64,
	pub tx_id: i64,
	pub margin: f64,
}

/// An owner of one certificate.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct OwnerRow {
	pub update_id: i64,
	/// The owner's stake address without its header byte: its key hash.
	pub owner: Vec<u8>,
	/// Whether the stake distribution has an entry of the owner for the certificate's pool.
	pub staked: bool,
}

/// A retirement certificate announced by the snapshot point.
#[derive(Debug, Clone, sqlx::FromRow, PartialEq)]
pub(crate) struct RetirementRow {
	pub pool_hash: [u8; 28],
	pub tx_id: i64,
	pub retiring_epoch: i32,
}

pub(crate) async fn read_pool_stake(
	pool: &Pool<Postgres>,
	snapshot: McEpochNumber,
	pools: &[MainchainKeyHash],
) -> Result<PoolStakeRows, sqlx::Error> {
	if pools.is_empty() {
		return Ok(PoolStakeRows::default());
	}
	let hashes: Vec<Vec<u8>> = pools.iter().map(|p| p.0.to_vec()).collect();
	let stake_epoch = EpochNumber(snapshot.0.saturating_sub(STAKE_EPOCH_OFFSET));
	let certificate_epoch = EpochNumber(snapshot.0.saturating_sub(SNAPSHOT_POINT_EPOCH_OFFSET));

	let stake = sqlx::query_as::<_, PoolStakeSumRow>(
		"SELECT pool_hash.hash_raw AS pool_hash,
			CAST(SUM(epoch_stake.amount) AS TEXT) AS ada,
			COUNT(*) AS delegators
		FROM epoch_stake
		INNER JOIN pool_hash ON pool_hash.id = epoch_stake.pool_id
		WHERE epoch_stake.epoch_no = $1 AND pool_hash.hash_raw = ANY($2)
		GROUP BY pool_hash.hash_raw",
	)
	.bind(stake_epoch)
	.bind(&hashes)
	.fetch_all(pool)
	.await?;

	// The genesis block has no epoch number; its certificates are in force from the start.
	let certificates = sqlx::query_as::<_, CertificateRow>(
		"SELECT DISTINCT ON (pool_hash.hash_raw)
			pool_hash.hash_raw AS pool_hash,
			pool_update.id AS update_id,
			pool_update.registered_tx_id AS tx_id,
			pool_update.margin AS margin
		FROM pool_update
		INNER JOIN pool_hash ON pool_hash.id = pool_update.hash_id
		INNER JOIN tx ON tx.id = pool_update.registered_tx_id
		INNER JOIN block ON block.id = tx.block_id
		WHERE pool_hash.hash_raw = ANY($1) AND COALESCE(block.epoch_no, 0) <= $2
		ORDER BY pool_hash.hash_raw, pool_update.registered_tx_id DESC, pool_update.cert_index DESC",
	)
	.bind(&hashes)
	.bind(certificate_epoch)
	.fetch_all(pool)
	.await?;

	let update_ids: Vec<i64> = certificates.iter().map(|c| c.update_id).collect();
	let owners = sqlx::query_as::<_, OwnerRow>(
		"SELECT pool_owner.pool_update_id AS update_id,
			substring(stake_address.hash_raw from 2) AS owner,
			EXISTS (
				SELECT 1 FROM epoch_stake
				WHERE epoch_stake.epoch_no = $2
					AND epoch_stake.pool_id = pool_update.hash_id
					AND epoch_stake.addr_id = pool_owner.addr_id
			) AS staked
		FROM pool_owner
		INNER JOIN pool_update ON pool_update.id = pool_owner.pool_update_id
		INNER JOIN stake_address ON stake_address.id = pool_owner.addr_id
		WHERE pool_owner.pool_update_id = ANY($1)",
	)
	.bind(&update_ids)
	.bind(stake_epoch)
	.fetch_all(pool)
	.await?;

	let retirements = sqlx::query_as::<_, RetirementRow>(
		"SELECT pool_hash.hash_raw AS pool_hash,
			pool_retire.announced_tx_id AS tx_id,
			CAST(pool_retire.retiring_epoch AS INTEGER) AS retiring_epoch
		FROM pool_retire
		INNER JOIN pool_hash ON pool_hash.id = pool_retire.hash_id
		INNER JOIN tx ON tx.id = pool_retire.announced_tx_id
		INNER JOIN block ON block.id = tx.block_id
		WHERE pool_hash.hash_raw = ANY($1) AND COALESCE(block.epoch_no, 0) <= $2",
	)
	.bind(&hashes)
	.bind(certificate_epoch)
	.fetch_all(pool)
	.await?;

	Ok(PoolStakeRows { stake, certificates, owners, retirements })
}

/// Shapes one snapshot's rows into its headers, one per pool of `pools`, in that order.
///
/// A pool is registered at the snapshot point if a certificate registered it by then and
/// no retirement announced after that certificate took effect by the start of `S - 3`; a
/// later certificate cancels an earlier retirement, as in the ledger. A pool with no
/// certificate by then is not registered, and has no margin or owners.
///
/// A pool's delegator count is its entries in the stake distribution plus the owners of its
/// certificate without one: the rows Phase 2 reads for it.
pub(crate) fn assemble_pool_stake_headers(
	snapshot: McEpochNumber,
	pools: &[MainchainKeyHash],
	rows: PoolStakeRows,
) -> Result<PoolStakeHeaders, String> {
	let stake: BTreeMap<[u8; 28], (u64, u32)> = rows
		.stake
		.into_iter()
		.map(|row| {
			let ada = row.ada.parse::<u64>().map_err(|e| format!("stake {:?}: {e}", row.ada))?;
			let delegators = u32::try_from(row.delegators).map_err(|e| e.to_string())?;
			Ok((row.pool_hash, (ada, delegators)))
		})
		.collect::<Result<_, String>>()?;
	let certificates: BTreeMap<[u8; 28], CertificateRow> =
		rows.certificates.into_iter().map(|c| (c.pool_hash, c)).collect();
	let mut unstaked_owners: BTreeMap<i64, BTreeSet<[u8; 28]>> = BTreeMap::new();
	for row in rows.owners {
		let owner: [u8; 28] = row
			.owner
			.try_into()
			.map_err(|o: Vec<u8>| format!("owner of {} bytes, not 28", o.len()))?;
		if !row.staked {
			unstaked_owners.entry(row.update_id).or_default().insert(owner);
		}
	}
	// The epoch right after the snapshot point: a retirement in effect from its start had
	// taken effect at the point.
	let effective_by = i64::from(snapshot.0.saturating_sub(SNAPSHOT_POINT_EPOCH_OFFSET - 1));

	let headers = pools
		.iter()
		.map(|pool_id| {
			let (ada, delegator_count) = stake.get(&pool_id.0).copied().unwrap_or((0, 0));
			let Some(certificate) = certificates.get(&pool_id.0) else {
				return Ok(PoolStakeHeader {
					pool_id: *pool_id,
					ada,
					delegator_count,
					status: PoolStatus::PoolRetiredOnCardano,
					margin: (0, 1),
				});
			};
			let retired = rows.retirements.iter().any(|r| {
				r.pool_hash == pool_id.0
					&& r.tx_id > certificate.tx_id
					&& i64::from(r.retiring_epoch) <= effective_by
			});
			let unstaked = unstaked_owners.get(&certificate.update_id).map_or(0, |o| o.len());
			let delegator_count = u32::try_from(unstaked)
				.ok()
				.and_then(|unstaked| delegator_count.checked_add(unstaked))
				.ok_or_else(|| format!("pool {pool_id:?} has more rows than u32 counts"))?;
			Ok(PoolStakeHeader {
				pool_id: *pool_id,
				ada,
				delegator_count,
				status: if retired {
					PoolStatus::PoolRetiredOnCardano
				} else {
					PoolStatus::Registered
				},
				margin: margin_fraction(certificate.margin)?,
			})
		})
		.collect::<Result<Vec<_>, String>>()?;
	Ok(PoolStakeHeaders { snapshot, pools: headers })
}

/// A margin as db-sync's `float8`, as a reduced fraction.
///
/// The ledger holds a margin as an exact rational and db-sync stores its nearest double. The
/// shortest decimal that reads back as that double is the margin the pool declared whenever it
/// declared a decimal of at most 15 significant digits; any other rational, such as `1/3`, is
/// approximated.
pub(crate) fn margin_fraction(margin: f64) -> Result<(u64, u64), String> {
	let invalid = || format!("margin {margin} is not a fraction between 0 and 1");
	if !(0.0..=1.0).contains(&margin) {
		return Err(invalid());
	}
	// Rust prints a finite `f64` as its shortest round-trip decimal, without an exponent;
	// adding 0.0 turns -0.0 into 0.0, which prints without a sign.
	let text = format!("{}", margin + 0.0);
	let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
	let digits: u128 = format!("{whole}{fraction}").parse().map_err(|_| invalid())?;
	let scale = u32::try_from(fraction.len()).map_err(|_| invalid())?;
	let denominator = 10u128.checked_pow(scale).ok_or_else(invalid)?;
	let divisor = gcd(digits, denominator);
	Ok((
		u64::try_from(digits / divisor).map_err(|_| invalid())?,
		u64::try_from(denominator / divisor).map_err(|_| invalid())?,
	))
}

fn gcd(mut a: u128, mut b: u128) -> u128 {
	while b != 0 {
		(a, b) = (b, a % b);
	}
	a.max(1)
}

#[cfg(test)]
mod tests;
