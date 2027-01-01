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

//! Stands in for Ogmios on local-env, because no Ogmios release supports Dijkstra yet.

use ogmios_client::{OgmiosClient, OgmiosClientError, OgmiosParams};
use reqwest::{Client, StatusCode, Url, header::CONTENT_TYPE};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::time::Duration;

const SUBMIT_TIMEOUT: Duration = Duration::from_secs(30);

const SUBMIT_API_PORT: u16 = 8090;

const SHELLEY_GENESIS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../local-environment/src/networks/local-env/configurations/genesis/shelley/genesis.json"
);

const START_TIME: &str = r#"
SELECT to_char(start_time, 'YYYY-MM-DD"T"HH24:MI:SS"Z"') FROM meta"#;

const TIP: &str = "
SELECT json_build_object('slot', slot_no, 'height', block_no)::text
FROM block WHERE block_no IS NOT NULL ORDER BY id DESC LIMIT 1";

const PROTOCOL_PARAMETERS: &str = "
SELECT json_build_object(
    'minFeeCoefficient', min_fee_a,
    'minFeeConstant', json_build_object('ada', json_build_object('lovelace', min_fee_b)),
    'minFeeReferenceScripts', json_build_object('base', min_fee_ref_script_cost_per_byte),
    'stakePoolDeposit', json_build_object('ada', json_build_object('lovelace', pool_deposit)),
    'stakeCredentialDeposit', json_build_object('ada', json_build_object('lovelace', key_deposit)),
    'minStakePoolCost', json_build_object('ada', json_build_object('lovelace', min_pool_cost)),
    'minUtxoDepositCoefficient', coins_per_utxo_size,
    'maxBlockBodySize', json_build_object('bytes', max_block_size),
    'maxBlockHeaderSize', json_build_object('bytes', max_bh_size),
    'maxTransactionSize', json_build_object('bytes', max_tx_size),
    'maxValueSize', json_build_object('bytes', max_val_size),
    'maxCollateralInputs', max_collateral_inputs,
    'collateralPercentage', collateral_percent,
    'maxExecutionUnitsPerTransaction',
        json_build_object('memory', max_tx_ex_mem, 'cpu', max_tx_ex_steps),
    'maxExecutionUnitsPerBlock',
        json_build_object('memory', max_block_ex_mem, 'cpu', max_block_ex_steps),
    'scriptExecutionPrices', json_build_object(
        'memory', round(price_mem * 1e10)::bigint || '/10000000000',
        'cpu', round(price_step * 1e10)::bigint || '/10000000000'
    ),
    'plutusCostModels', json_build_object(
        'plutus:v1', costs::json->'PlutusV1',
        'plutus:v2', costs::json->'PlutusV2',
        'plutus:v3', costs::json->'PlutusV3'
    )
)::text
FROM epoch_param JOIN cost_model ON cost_model.id = cost_model_id
ORDER BY epoch_no DESC LIMIT 1";

const UTXOS: &str = "
SELECT json_build_object(
    'transaction', json_build_object('id', encode(tx.hash, 'hex')),
    'index', utxo.index,
    'address', utxo.address,
    'value', (
        SELECT json_object_agg(policy, assets) FROM (
            SELECT 'ada' AS policy, json_build_object('lovelace', utxo.value) AS assets
            UNION ALL
            SELECT encode(asset.policy, 'hex'),
                json_object_agg(encode(asset.name, 'hex'), held.quantity)
            FROM ma_tx_out held JOIN multi_asset asset ON asset.id = held.ident
            WHERE held.tx_out_id = utxo.id
            GROUP BY asset.policy
        ) AS holdings
    ),
    'datum', encode(datum.bytes, 'hex'),
    'datumHash', encode(utxo.data_hash, 'hex')
)::text
FROM tx_out utxo
JOIN tx ON tx.id = utxo.tx_id
LEFT JOIN datum ON datum.id = utxo.inline_datum_id
WHERE utxo.address = ANY($1) AND NOT EXISTS (
    SELECT 1 FROM tx_in spent
    WHERE spent.tx_out_id = utxo.tx_id AND spent.tx_out_index = utxo.index
)
ORDER BY tx.hash, utxo.index";

pub struct DbSyncClient {
    pool: PgPool,
    http: Client,
    submit_url: String,
}

impl DbSyncClient {
    pub fn new(database_url: &str) -> Result<Self, String> {
        let url = Url::parse(database_url).map_err(|e| e.to_string())?;
        let host = url.host_str().ok_or("the database URL has no host")?;
        Ok(Self {
            // One client exists per test thread, and Postgres connections are scarce.
            pool: PgPoolOptions::new()
                .max_connections(2)
                .connect_lazy(database_url)
                .map_err(|e| e.to_string())?,
            http: Client::builder()
                .timeout(SUBMIT_TIMEOUT)
                .build()
                .map_err(|e| e.to_string())?,
            submit_url: format!("http://{host}:{SUBMIT_API_PORT}/api/submit/tx"),
        })
    }

    async fn tip(&self) -> Result<Value, OgmiosClientError> {
        parse(&self.fetch_one(TIP).await?)
    }

    async fn fetch_one(&self, query: &'static str) -> Result<String, OgmiosClientError> {
        sqlx::query_scalar(query)
            .fetch_one(&self.pool)
            .await
            .map_err(database_error)
    }

    async fn genesis(&self) -> Result<Value, OgmiosClientError> {
        let start_time: String = self.fetch_one(START_TIME).await?;
        let genesis = std::fs::read_to_string(SHELLEY_GENESIS)
            .map_err(|e| OgmiosClientError::ParametersError(format!("{SHELLEY_GENESIS}: {e}")))?;
        let genesis = parse(&genesis)?;
        Ok(json!({
            "networkMagic": genesis["networkMagic"],
            "network": "testnet",
            "securityParameter": genesis["securityParam"],
            "activeSlotsCoefficient": genesis["activeSlotsCoeff"].to_string(),
            "epochLength": genesis["epochLength"],
            "slotLength": { "milliseconds": genesis["slotLength"].as_u64().map(|s| 1000 * s) },
            "startTime": start_time,
        }))
    }

    async fn utxos(&self, addresses: &Value) -> Result<Value, OgmiosClientError> {
        let addresses: Vec<String> = serde_json::from_value(addresses.clone())
            .map_err(|e| OgmiosClientError::ParametersError(e.to_string()))?;
        let utxos: Vec<String> = sqlx::query_scalar(UTXOS)
            .bind(addresses)
            .fetch_all(&self.pool)
            .await
            .map_err(database_error)?;
        utxos.iter().map(|utxo| parse(utxo)).collect()
    }

    async fn submit(&self, tx_cbor_hex: &Value) -> Result<Value, OgmiosClientError> {
        let tx_bytes = tx_cbor_hex
            .as_str()
            .and_then(|cbor| hex::decode(cbor).ok())
            .ok_or_else(|| {
                OgmiosClientError::ParametersError(format!("not a transaction: {tx_cbor_hex}"))
            })?;
        let response = self
            .http
            .post(&self.submit_url)
            .header(CONTENT_TYPE, "application/cbor")
            .body(tx_bytes)
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status();
        let body = response.text().await.map_err(transport_error)?;
        if !status.is_success() {
            return Err(rejection(status, &body));
        }
        Ok(json!({ "transaction": { "id": parse(&body)? } }))
    }
}

impl OgmiosClient for DbSyncClient {
    async fn request<T: DeserializeOwned>(
        &self,
        method: &str,
        params: OgmiosParams,
    ) -> Result<T, OgmiosClientError> {
        let params = match params {
            OgmiosParams::ByName(params) => json!(params),
            OgmiosParams::Positional(params) => json!(params),
        };
        let response = match method {
            "queryLedgerState/tip" => json!({ "slot": self.tip().await?["slot"] }),
            "queryNetwork/blockHeight" => self.tip().await?["height"].take(),
            "queryNetwork/genesisConfiguration" => self.genesis().await?,
            "queryLedgerState/protocolParameters" => {
                parse(&self.fetch_one(PROTOCOL_PARAMETERS).await?)?
            }
            "queryLedgerState/utxo" => self.utxos(&params["addresses"]).await?,
            "submitTransaction" => self.submit(&params["transaction"]["cbor"]).await?,
            _ => {
                return Err(OgmiosClientError::ParametersError(format!(
                    "{method} is not available through db-sync"
                )));
            }
        };
        serde_json::from_value(response)
            .map_err(|e| OgmiosClientError::ResponseError(e.to_string()))
    }
}

fn parse(json: &str) -> Result<Value, OgmiosClientError> {
    serde_json::from_str(json).map_err(|e| OgmiosClientError::ResponseError(e.to_string()))
}

fn database_error(e: sqlx::Error) -> OgmiosClientError {
    OgmiosClientError::RequestError(format!("connect: {e}"))
}

/// Callers classify errors by the Ogmios client's wording.
fn transport_error(e: reqwest::Error) -> OgmiosClientError {
    OgmiosClientError::RequestError(if e.is_connect() {
        format!("connect: {e}")
    } else {
        format!("Request timeout: {e}")
    })
}

fn rejection(status: StatusCode, body: &str) -> OgmiosClientError {
    OgmiosClientError::RequestError(if status.is_server_error() {
        format!("Request timeout: {status}: {body}")
    } else {
        format!("{status}: {body}")
    })
}
