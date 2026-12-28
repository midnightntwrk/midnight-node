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

//! Nests one Cardano transaction inside another, which Dijkstra allows and
//! whisky cannot build yet.

use blake2::{Blake2b, Digest, digest::consts::U32};
use minicbor::{Decoder, Encoder, data::Type, decode, encode::Write};
use std::collections::BTreeMap;
use whisky::csl::PrivateKey;

const FEE: u64 = 2;
const SUB_TRANSACTIONS: u64 = 23;
const KEY_WITNESSES: u64 = 0;

/// CBOR values by their key in a transaction body or witness set.
type Fields = BTreeMap<u64, Vec<u8>>;

pub struct NestedTransaction {
    pub signed_tx_bytes: Vec<u8>,
    pub nested_tx_id: [u8; 32],
}

/// Signs and combines two unsigned transactions. The top level pays the fee for
/// both, and the nested one has to balance without any.
pub fn nest(
    top_level: &[u8],
    nested: &[u8],
    keys: &[PrivateKey],
) -> Result<NestedTransaction, decode::Error> {
    let (mut body, witnesses) = split_transaction(top_level)?;
    let (mut nested_body, nested_witnesses) = split_transaction(nested)?;

    nested_body.remove(&FEE);
    let nested_body = encode_fields(&nested_body);
    let nested_tx = signed_transaction(&nested_body, nested_witnesses, keys);
    let sub_transactions = [encode(|e| e.array(1).map(drop)), nested_tx].concat();
    body.insert(SUB_TRANSACTIONS, sub_transactions);

    Ok(NestedTransaction {
        signed_tx_bytes: signed_transaction(&encode_fields(&body), witnesses, keys),
        nested_tx_id: transaction_id(&nested_body),
    })
}

fn split_transaction(tx: &[u8]) -> Result<(Fields, Fields), decode::Error> {
    let mut decoder = Decoder::new(tx);
    decoder.array()?;
    Ok((decode_fields(&mut decoder)?, decode_fields(&mut decoder)?))
}

fn signed_transaction(body: &[u8], mut witnesses: Fields, keys: &[PrivateKey]) -> Vec<u8> {
    let tx_id = transaction_id(body);
    let key_witnesses = encode(|e| {
        e.array(keys.len() as u64)?;
        for key in keys {
            e.array(2)?
                .bytes(&key.to_public().as_bytes())?
                .bytes(&key.sign(&tx_id).to_bytes())?;
        }
        Ok(())
    });
    witnesses.insert(KEY_WITNESSES, key_witnesses);
    [
        encode(|e| e.array(3).map(drop)),
        body.to_vec(),
        encode_fields(&witnesses),
        encode(|e| e.null().map(drop)),
    ]
    .concat()
}

/// Works on the original bytes, so it holds for bodies that whisky cannot parse.
pub fn signed_transaction_id(tx: &[u8]) -> Result<[u8; 32], decode::Error> {
    let mut decoder = Decoder::new(tx);
    decoder.array()?;
    let start = decoder.position();
    decoder.skip()?;
    Ok(transaction_id(&tx[start..decoder.position()]))
}

fn transaction_id(body: &[u8]) -> [u8; 32] {
    Blake2b::<U32>::digest(body).into()
}

fn decode_fields(decoder: &mut Decoder) -> Result<Fields, decode::Error> {
    let length = decoder.map()?;
    let mut fields = Fields::new();
    while length.map_or(decoder.datatype()? != Type::Break, |n| {
        (fields.len() as u64) < n
    }) {
        let key = decoder.u64()?;
        let start = decoder.position();
        decoder.skip()?;
        fields.insert(key, decoder.input()[start..decoder.position()].to_vec());
    }
    Ok(fields)
}

fn encode_fields(fields: &Fields) -> Vec<u8> {
    let mut encoded = encode(|e| e.map(fields.len() as u64).map(drop));
    for (key, value) in fields {
        encoded.extend(encode(|e| e.u64(*key).map(drop)));
        encoded.extend(value);
    }
    encoded
}

fn encode(
    write: impl FnOnce(
        &mut Encoder<Vec<u8>>,
    ) -> Result<(), minicbor::encode::Error<<Vec<u8> as Write>::Error>>,
) -> Vec<u8> {
    let mut encoder = Encoder::new(Vec::new());
    write(&mut encoder).expect("writing to a Vec cannot fail");
    encoder.into_writer()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_of_a_nested_transaction_is_the_hash_of_its_body() {
        // [{0: [], 2: 5}, {}, null]
        let top_level = [0x83, 0xa2, 0x00, 0x80, 0x02, 0x05, 0xa0, 0xf6];
        let nested = nest(&top_level, &top_level, &[]).unwrap();

        // [{0: [], 2: 5, 23: [[{0: []}, {0: []}, null]]}, {0: []}, null]
        let nested_tx = [0x83, 0xa1, 0x00, 0x80, 0xa1, 0x00, 0x80, 0xf6];
        let body = [&[0xa3, 0x00, 0x80, 0x02, 0x05, 0x17, 0x81][..], &nested_tx].concat();
        assert_eq!(
            signed_transaction_id(&nested.signed_tx_bytes).unwrap(),
            transaction_id(&body)
        );
        assert_eq!(nested.nested_tx_id, transaction_id(&[0xa1, 0x00, 0x80]));
    }
}
