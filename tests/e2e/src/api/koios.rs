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

//! Answers the suite's Ogmios queries from a [Koios](https://koios.rest) API,
//! for Cardano networks running an era that Ogmios cannot follow.

use super::submit::{http_client, send, submit_transaction};
use ogmios_client::{OgmiosClient, OgmiosClientError, OgmiosParams};
use reqwest::{Client, RequestBuilder};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use time::{OffsetDateTime, format_description::well_known::Iso8601};

/// Koios never returns more rows than this in one response.
const PAGE_SIZE: usize = 1000;

pub struct KoiosClient {
    base_url: String,
    http: Client,
}

impl KoiosClient {
    /// `KOIOS_TOKEN` raises the rate limits of the anonymous tier.
    pub fn new(base_url: &str) -> Self {
        Self {
            base_url: base_url.to_string(),
            http: http_client(),
        }
    }

    async fn tip(&self) -> Result<Value, OgmiosClientError> {
        send(self.get("tip")).await.map(first_row)
    }

    async fn genesis(&self) -> Result<Value, OgmiosClientError> {
        let genesis = first_row(send(self.get("genesis")).await?);
        genesis_to_ogmios(&genesis)
    }

    async fn protocol_parameters(&self) -> Result<Value, OgmiosClientError> {
        let params = send(self.get("cli_protocol_params")).await?;
        protocol_parameters_to_ogmios(&params)
    }

    async fn utxos(&self, addresses: &Value) -> Result<Value, OgmiosClientError> {
        let mut utxos = Vec::new();
        loop {
            let page = self
                .post("address_utxos")
                .query(&[("order", "block_height,tx_hash,tx_index")])
                .query(&[("offset", utxos.len())])
                .json(&json!({ "_addresses": addresses, "_extended": true }));
            let page = send(page).await?;
            let rows = page.as_array().ok_or_else(|| unexpected(&page))?;
            for row in rows {
                utxos.push(utxo_to_ogmios(row)?);
            }
            if rows.len() < PAGE_SIZE {
                return Ok(Value::Array(utxos));
            }
        }
    }

    fn get(&self, endpoint: &str) -> RequestBuilder {
        self.authorized(self.http.get(format!("{}/{endpoint}", self.base_url)))
    }

    fn post(&self, endpoint: &str) -> RequestBuilder {
        self.authorized(self.http.post(format!("{}/{endpoint}", self.base_url)))
    }

    fn authorized(&self, request: RequestBuilder) -> RequestBuilder {
        match std::env::var("KOIOS_TOKEN") {
            Ok(token) => request.bearer_auth(token),
            Err(_) => request,
        }
    }
}

impl OgmiosClient for KoiosClient {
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
            "queryLedgerState/tip" => json!({ "slot": self.tip().await?["abs_slot"] }),
            "queryNetwork/blockHeight" => self.tip().await?["block_height"].take(),
            "queryNetwork/genesisConfiguration" => self.genesis().await?,
            "queryLedgerState/protocolParameters" => self.protocol_parameters().await?,
            "queryLedgerState/utxo" => self.utxos(&params["addresses"]).await?,
            "submitTransaction" => {
                let tx = &params["transaction"]["cbor"];
                submit_transaction(&self.http, self.post("submittx"), tx).await?
            }
            _ => {
                return Err(OgmiosClientError::ParametersError(format!(
                    "{method} is not available through Koios"
                )));
            }
        };
        serde_json::from_value(response)
            .map_err(|e| OgmiosClientError::ResponseError(e.to_string()))
    }
}

fn unexpected(value: &Value) -> OgmiosClientError {
    OgmiosClientError::ResponseError(format!("unexpected Koios value: {value}"))
}

fn first_row(mut rows: Value) -> Value {
    rows[0].take()
}

/// Koios renders most integers as strings.
fn integer(value: &Value) -> Result<u64, OgmiosClientError> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .ok_or_else(|| unexpected(value))
}

/// Ogmios renders prices as fractions, Koios as decimals.
fn price_fraction(price: &Value) -> Result<String, OgmiosClientError> {
    const DENOMINATOR: f64 = 1e10;
    let price = price.as_f64().ok_or_else(|| unexpected(price))?;
    Ok(format!("{}/{DENOMINATOR}", (price * DENOMINATOR).round()))
}

fn lovelace(amount: &Value) -> Value {
    json!({ "ada": { "lovelace": amount } })
}

fn bytes(size: &Value) -> Value {
    json!({ "bytes": size })
}

fn execution_units(units: &Value) -> Value {
    json!({ "memory": units["memory"], "cpu": units["steps"] })
}

fn genesis_to_ogmios(genesis: &Value) -> Result<Value, OgmiosClientError> {
    let start_time = OffsetDateTime::from_unix_timestamp(integer(&genesis["systemstart"])? as i64)
        .ok()
        .and_then(|start| start.format(&Iso8601::DEFAULT).ok())
        .ok_or_else(|| unexpected(&genesis["systemstart"]))?;
    let network = genesis["networkid"].as_str().map(str::to_lowercase);
    Ok(json!({
        "networkMagic": integer(&genesis["networkmagic"])?,
        "network": network,
        "securityParameter": integer(&genesis["securityparam"])?,
        "activeSlotsCoefficient": genesis["activeslotcoeff"],
        "epochLength": integer(&genesis["epochlength"])?,
        "slotLength": { "milliseconds": 1000 * integer(&genesis["slotlength"])? },
        "startTime": start_time,
    }))
}

/// Takes the parameters as `cardano-cli` prints them.
pub fn protocol_parameters_to_ogmios(params: &Value) -> Result<Value, OgmiosClientError> {
    let prices = &params["executionUnitPrices"];
    let cost_models = &params["costModels"];
    Ok(json!({
        "minFeeCoefficient": params["txFeePerByte"],
        "minFeeConstant": lovelace(&params["txFeeFixed"]),
        "minFeeReferenceScripts": { "base": params["minFeeRefScriptCostPerByte"] },
        "stakePoolDeposit": lovelace(&params["stakePoolDeposit"]),
        "stakeCredentialDeposit": lovelace(&params["stakeAddressDeposit"]),
        "minStakePoolCost": lovelace(&params["minPoolCost"]),
        "minUtxoDepositCoefficient": params["utxoCostPerByte"],
        "maxBlockBodySize": bytes(&params["maxBlockBodySize"]),
        "maxBlockHeaderSize": bytes(&params["maxBlockHeaderSize"]),
        "maxTransactionSize": bytes(&params["maxTxSize"]),
        "maxValueSize": bytes(&params["maxValueSize"]),
        "maxCollateralInputs": params["maxCollateralInputs"],
        "collateralPercentage": params["collateralPercentage"],
        "maxExecutionUnitsPerTransaction": execution_units(&params["maxTxExecutionUnits"]),
        "maxExecutionUnitsPerBlock": execution_units(&params["maxBlockExecutionUnits"]),
        "scriptExecutionPrices": {
            "memory": price_fraction(&prices["priceMemory"])?,
            "cpu": price_fraction(&prices["priceSteps"])?,
        },
        "plutusCostModels": {
            "plutus:v1": cost_models["PlutusV1"],
            "plutus:v2": cost_models["PlutusV2"],
            "plutus:v3": cost_models["PlutusV3"],
        },
    }))
}

fn utxo_to_ogmios(utxo: &Value) -> Result<Value, OgmiosClientError> {
    let mut value = Map::new();
    value.insert(
        "ada".into(),
        json!({ "lovelace": integer(&utxo["value"])? }),
    );
    for asset in utxo["asset_list"].as_array().into_iter().flatten() {
        let policy_id = asset["policy_id"]
            .as_str()
            .ok_or_else(|| unexpected(asset))?;
        let name = asset["asset_name"].as_str().unwrap_or_default();
        let assets = value.entry(policy_id).or_insert_with(|| json!({}));
        assets[name] = json!(integer(&asset["quantity"])?);
    }
    Ok(json!({
        "transaction": { "id": utxo["tx_hash"] },
        "index": utxo["tx_index"],
        "address": utxo["address"],
        "value": value,
        "datum": utxo["inline_datum"]["bytes"],
        "datumHash": utxo["datum_hash"],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ogmios_client::types::OgmiosUtxo;

    #[test]
    fn utxo_keeps_every_asset_of_a_policy() {
        let policy_id = "9c".repeat(28);
        let utxo = utxo_to_ogmios(&json!({
            "tx_hash": "f9".repeat(32),
            "tx_index": 2,
            "address": "addr_test1",
            "value": "1948120",
            "datum_hash": null,
            "inline_datum": { "bytes": "9f00ff" },
            "asset_list": [
                { "policy_id": policy_id, "asset_name": "", "quantity": "1" },
                { "policy_id": policy_id, "asset_name": "4e49474854", "quantity": "100" },
            ],
        }))
        .unwrap();
        let utxo: OgmiosUtxo = serde_json::from_value(utxo).unwrap();

        assert_eq!(utxo.index, 2);
        assert_eq!(utxo.value.lovelace, 1_948_120);
        assert_eq!(utxo.value.native_tokens[&[0x9c; 28]].len(), 2);
        assert_eq!(utxo.datum.unwrap().bytes, [0x9f, 0x00, 0xff]);
    }

    #[test]
    fn prices_become_fractions() {
        assert_eq!(
            price_fraction(&json!(0.0577)).unwrap(),
            "577000000/10000000000"
        );
        assert_eq!(
            price_fraction(&json!(0.0000721)).unwrap(),
            "721000/10000000000"
        );
    }
}
