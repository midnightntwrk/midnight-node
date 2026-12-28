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

//! Transaction submission over HTTP, as served by `cardano-submit-api` and Koios.

use ogmios_client::OgmiosClientError;
use reqwest::{Client, RequestBuilder, StatusCode, header::CONTENT_TYPE};
use serde_json::{Value, json};
use std::time::Duration;

/// Koios occasionally leaves a request hanging, and a retry then succeeds.
const TIMEOUT: Duration = Duration::from_secs(30);

pub fn http_client() -> Client {
    Client::builder()
        .timeout(TIMEOUT)
        .build()
        .expect("Failed to build the HTTP client")
}

/// Submits to `E2E_SUBMIT_API_URL` when it is set, otherwise through `default`.
pub async fn submit_transaction(
    http: &Client,
    default: RequestBuilder,
    tx_cbor_hex: &Value,
) -> Result<Value, OgmiosClientError> {
    let tx_bytes = tx_cbor_hex
        .as_str()
        .and_then(|cbor| hex::decode(cbor).ok())
        .ok_or_else(|| {
            OgmiosClientError::ParametersError(format!("not a transaction: {tx_cbor_hex}"))
        })?;
    let endpoint = match std::env::var("E2E_SUBMIT_API_URL") {
        Ok(url) => http.post(url),
        Err(_) => default,
    };
    let submission = endpoint
        .header(CONTENT_TYPE, "application/cbor")
        .body(tx_bytes);
    let tx_id = send(submission).await?;
    Ok(json!({ "transaction": { "id": tx_id } }))
}

pub async fn send(request: RequestBuilder) -> Result<Value, OgmiosClientError> {
    let response = request.send().await.map_err(transport_error)?;
    let status = response.status();
    let body = response.text().await.map_err(transport_error)?;
    if !status.is_success() {
        return Err(rejection(status, &body));
    }
    serde_json::from_str(&body).map_err(|e| OgmiosClientError::ResponseError(e.to_string()))
}

/// Words failures the way the Ogmios client does, so that callers classify
/// them alike.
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
