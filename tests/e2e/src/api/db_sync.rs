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

//! Answers the suite's Ogmios queries from a `cardano-db-sync` database and
//! submits through the `cardano-submit-api` next to it, for private networks
//! running an era that Ogmios cannot follow.

use super::koios::protocol_parameters_to_ogmios;
use super::submit::{http_client, submit_transaction};
use ogmios_client::{OgmiosClient, OgmiosClientError, OgmiosParams};
use reqwest::{Client, Url};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};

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
    'txFeePerByte', min_fee_a,
    'txFeeFixed', min_fee_b,
    'minFeeRefScriptCostPerByte', min_fee_ref_script_cost_per_byte,
    'stakePoolDeposit', pool_deposit,
    'stakeAddressDeposit', key_deposit,
    'minPoolCost', min_pool_cost,
    'utxoCostPerByte', coins_per_utxo_size,
    'maxBlockBodySize', max_block_size,
    'maxBlockHeaderSize', max_bh_size,
    'maxTxSize', max_tx_size,
    'maxValueSize', max_val_size,
    'maxCollateralInputs', max_collateral_inputs,
    'collateralPercentage', collateral_percent,
    'maxTxExecutionUnits', json_build_object('memory', max_tx_ex_mem, 'steps', max_tx_ex_steps),
    'maxBlockExecutionUnits',
        json_build_object('memory', max_block_ex_mem, 'steps', max_block_ex_steps),
    'executionUnitPrices', json_build_object('priceMemory', price_mem, 'priceSteps', price_step),
    'costModels', costs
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
            http: http_client(),
            submit_url: format!("http://{host}:{SUBMIT_API_PORT}/api/submit/tx"),
        })
    }

    async fn tip(&self) -> Result<Value, OgmiosClientError> {
        parse(&self.fetch_one(TIP).await?)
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

    async fn protocol_parameters(&self) -> Result<Value, OgmiosClientError> {
        protocol_parameters_to_ogmios(&parse(&self.fetch_one(PROTOCOL_PARAMETERS).await?)?)
    }

    async fn fetch_one(&self, query: &'static str) -> Result<String, OgmiosClientError> {
        sqlx::query_scalar(query)
            .fetch_one(&self.pool)
            .await
            .map_err(database_error)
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
            "queryLedgerState/protocolParameters" => self.protocol_parameters().await?,
            "queryLedgerState/utxo" => self.utxos(&params["addresses"]).await?,
            "submitTransaction" => {
                let tx = &params["transaction"]["cbor"];
                submit_transaction(&self.http, self.http.post(&self.submit_url), tx).await?
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a database that db-sync is filling, named by `E2E_OGMIOS_URL`.
    #[tokio::test]
    #[ignore]
    async fn answers_every_query() {
        use ogmios_client::{query_ledger_state::QueryLedgerState, query_network::QueryNetwork};
        let client = DbSyncClient::new(&std::env::var("E2E_OGMIOS_URL").unwrap()).unwrap();
        let address = crate::config::Settings::default()
            .constants
            .payments
            .funded_address;

        assert!(client.get_tip().await.unwrap().slot > 0);
        assert_eq!(
            client
                .shelley_genesis_configuration()
                .await
                .unwrap()
                .security_parameter,
            5
        );
        let params = client.query_protocol_parameters().await.unwrap();
        assert_eq!(params.plutus_cost_models.plutus_v3.len(), 251);
        assert!(!client.query_utxos(&[address]).await.unwrap().is_empty());
    }
}
