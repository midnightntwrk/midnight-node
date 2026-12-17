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

use midnight_node_ledger_helpers::fork::raw_block_data::{RawTransaction, SerializedTxBatches};
use midnight_node_res::networks::MidnightNetwork;
use pallet_candidate_registrations::config::CandidateRegistrationsGenesis;
use serde_valid::Validate as _;

use frame_system::offchain::CreateAuthorizedTransaction;
use midnight_node_ledger_helpers::BlockContext;

#[cfg(feature = "decentralization")]
use midnight_node_runtime::CandidateRegistrationsConfig;
use midnight_node_runtime::{
	AccountId, Block, BridgeConfig, C2MBridgeConfig, CNightObservationCall,
	CNightObservationConfig, CouncilConfig, CouncilMembershipConfig, CrossChainPublic,
	FederatedAuthorityObservationConfig, MidnightCall, MidnightConfig, MidnightSystemCall,
	ReserveReleaseSchedule, Runtime, RuntimeCall, RuntimeGenesisConfig,
	SessionCommitteeManagementConfig, SidechainConfig, Signature, SystemCall,
	SystemParametersConfig, TechnicalCommitteeConfig, TechnicalCommitteeMembershipConfig,
	TimestampCall, UncheckedExtrinsic, WASM_BINARY, opaque::SessionKeys,
};

use midnight_primitives_cnight_observation::ObservedUtxos;
use sc_chain_spec::{ChainSpecExtension, GenericChainSpec};
use sidechain_domain::{
	AssetName, MainchainAddress, McTxHash, cardano_address::validate_enterprise_script_address,
};
use sp_consensus_aura::sr25519::AuthorityId as AuraId;
use sp_consensus_babe::AuthorityId as BabeId;
use sp_consensus_beefy::ecdsa_crypto::AuthorityId as BeefyId;
use sp_consensus_grandpa::AuthorityId as GrandpaId;
use sp_core::{Encode, H256, Pair, Public};
use sp_partner_chains_bridge::{
	MainChainScripts as BridgeMainChainScripts, SubminimalTransfersConfig,
};
use sp_runtime::traits::{IdentifyAccount, Verify};
use std::{fmt, str::FromStr};

/// Parse asset name from config - accepts either hex-encoded string or plain UTF-8 string.
/// If the string is valid hex, it decodes it as hex bytes.
/// Otherwise, it treats the string as UTF-8 and uses its bytes directly.
fn parse_asset_name(s: &str) -> AssetName {
	// Try to decode as hex first
	if let Ok(asset_name) = AssetName::decode_hex(s) {
		return asset_name;
	}
	// Fall back to treating as UTF-8 string - convert to hex and decode
	let hex_string = hex::encode(s.as_bytes());
	AssetName::decode_hex(&hex_string).expect("UTF-8 to hex conversion should always succeed")
}

pub enum ChainSpecInitError {
	Missing(String),
	ParseError(String),
	Serialization(String),
	GenesisStateError(midnight_node_ledger::latest::storage::GetRootError),
}

impl fmt::Display for ChainSpecInitError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			ChainSpecInitError::Missing(msg) => write!(f, "ChainSpec Missing error: {msg}"),
			ChainSpecInitError::ParseError(msg) => write!(f, "ChainSpec Parse error: {msg}"),
			ChainSpecInitError::Serialization(msg) => {
				write!(f, "ChainSpec Serialization error: {msg}")
			},
			ChainSpecInitError::GenesisStateError(msg) => {
				write!(f, "ChainSpec GenesisState error: {msg}")
			},
		}
	}
}

#[derive(Default, Clone, Debug, serde::Serialize, serde::Deserialize, ChainSpecExtension)]
#[serde(rename_all = "camelCase")]
pub struct Extensions {
	/// Block numbers with known hashes.
	pub fork_blocks: sc_client_api::ForkBlocks<Block>,
	/// Known bad block hashes.
	pub bad_blocks: sc_client_api::BadBlocks<Block>,
}

pub type ChainSpec = GenericChainSpec<Extensions>;

#[derive(Clone, Debug, PartialEq, sp_runtime::Serialize)]
pub struct AuthorityKeys {
	pub session: SessionKeys,
	pub cross_chain: CrossChainPublic,
}

/// Generate a crypto pair from seed.
pub fn get_from_seed<TPublic: Public>(seed: &str) -> <TPublic::Pair as Pair>::Public {
	TPublic::Pair::from_string(seed, None)
		.expect("static values are valid; qed")
		.public()
}

type AccountPublic = <Signature as Verify>::Signer;

pub fn get_account_id_from_seed<TPublic: Public>(seed: &str) -> AccountId
where
	AccountPublic: From<<TPublic::Pair as Pair>::Public>,
{
	AccountPublic::from(get_from_seed::<TPublic>(seed)).into_account()
}

pub fn authority_keys_from_seed(s: &str) -> AuthorityKeys {
	AuthorityKeys {
		session: SessionKeys {
			aura: get_from_seed::<AuraId>(s),
			grandpa: get_from_seed::<GrandpaId>(s),
			babe: get_from_seed::<BabeId>(s),
			beefy: get_from_seed::<BeefyId>(s),
		},
		cross_chain: get_from_seed::<CrossChainPublic>(s),
	}
}

pub fn runtime_wasm() -> &'static [u8] {
	WASM_BINARY.expect("Runtime wasm not available")
}

pub fn get_chainspec_extrinsics(
	genesis_block: &[u8],
	observed_utxos_cnight: &ObservedUtxos,
	genesis_remark: Option<&[u8]>,
) -> Vec<String> {
	let genesis_block: SerializedTxBatches =
		serde_json::from_slice(genesis_block).expect("failed to deseriailzed genesis block");
	let txs: Vec<_> = genesis_block.batches.into_iter().flatten().collect();

	let mut extrinsics: Vec<String> = Vec::with_capacity(txs.len());

	let mut block_context: Option<BlockContext> = None;

	for tx in txs {
		match tx.tx {
			RawTransaction::Midnight(midnight_tx) => {
				let extrinsic = <Runtime as CreateAuthorizedTransaction<RuntimeCall>>::create_authorized_transaction(
					RuntimeCall::Midnight(MidnightCall::send_mn_transaction { midnight_tx }),
				);
				extrinsics.push(hex::encode(extrinsic.encode()));
			},
			RawTransaction::System(midnight_system_tx) => {
				let extrinsic = UncheckedExtrinsic::new_bare(RuntimeCall::MidnightSystem(
					MidnightSystemCall::send_mn_system_transaction { midnight_system_tx },
				));
				extrinsics.push(hex::encode(extrinsic.encode()));
			},
		}
		if let Some(ref block_context) = block_context {
			if block_context.tblock != tx.context.tblock {
				panic!("Transactions in genesis block contain differing block contexts");
			}
		} else {
			block_context = Some(tx.context);
		}
	}

	// Add Timestamp Set extrinsic
	let timestamp_millis = if let Some(ctx) = block_context {
		ctx.tblock.to_secs() * 1000
	} else {
		// No txs in genesis block (mainnet case): read timestamp from cardano-tip.json
		use crate::genesis::CardanoTipConfig;
		let tip: CardanoTipConfig = serde_json::from_str(
			&std::fs::read_to_string("res/mainnet/cardano-tip.json")
				.expect("failed to read res/mainnet/cardano-tip.json for genesis timestamp"),
		)
		.expect("failed to parse res/mainnet/cardano-tip.json");
		tip.timestamp.parse::<u64>().expect("invalid timestamp in cardano-tip.json") * 1000
	};
	let timestamp_extrinsic =
		UncheckedExtrinsic::new_bare(RuntimeCall::Timestamp(TimestampCall::set {
			now: timestamp_millis,
		}));
	extrinsics.push(hex::encode(timestamp_extrinsic.encode()));

	// Add System::remark extrinsic with genesis message (if configured)
	if let Some(remark) = genesis_remark {
		let remark_extrinsic =
			UncheckedExtrinsic::new_bare(RuntimeCall::System(SystemCall::remark {
				remark: remark.to_vec(),
			}));
		extrinsics.push(hex::encode(remark_extrinsic.encode()));
	}

	// Add CNight extrinsic
	if !observed_utxos_cnight.utxos.is_empty() {
		let cnight_extrinsic = UncheckedExtrinsic::new_bare(RuntimeCall::CNightObservation(
			CNightObservationCall::process_tokens {
				utxos: observed_utxos_cnight.utxos.clone(),
				next_cardano_position: observed_utxos_cnight.end.clone(),
			},
		));
		extrinsics.push(hex::encode(cnight_extrinsic.encode()));
	}

	extrinsics
}

pub fn get_chainspec_properties(
	genesis_block: &[u8],
	genesis_state: &[u8],
	observed_utxos_cnight: &ObservedUtxos,
	genesis_remark: Option<&[u8]>,
) -> serde_json::map::Map<String, serde_json::Value> {
	serde_json::json!({
		"genesis_extrinsics": get_chainspec_extrinsics(genesis_block, observed_utxos_cnight, genesis_remark),
		"genesis_state": hex::encode(genesis_state),
	})
	.as_object()
	.expect("Map given; qed")
	.clone()
}

pub fn block_from_hash(block_hash: &str) -> H256 {
	H256::from_slice(&hex::decode(block_hash.replace("0x", "")).unwrap()[..])
}

/// Where on Cardano `pallet-candidate-registrations` observes registrations.
///
/// The address comes from `night_registrations_addresses.json`. By design the
/// NIGHT registrations validator and the Registration Token minting policy are
/// one script, so only the address is configured: nodes derive the policy id
/// from its payment credential. That needs an enterprise script address, which
/// is checked here so a bad one fails chain-spec building rather than every
/// node's observation. An empty address means the validator is not deployed,
/// and leaves observation off.
///
/// Observation starts from the beginning of Cardano: the cursor only skips
/// transactions, and none before the policy existed can carry its token.
// Without the pallet only its tests use it.
#[cfg_attr(not(feature = "decentralization"), allow(dead_code))]
fn candidate_registrations_genesis(
	validator_address: &str,
) -> Result<CandidateRegistrationsGenesis, ChainSpecInitError> {
	if validator_address.is_empty() {
		return Ok(CandidateRegistrationsGenesis::default());
	}

	validate_enterprise_script_address(validator_address.as_bytes()).map_err(|e| {
		ChainSpecInitError::ParseError(format!(
			"night_registrations_addresses validator_address {validator_address:?} is invalid: {e}"
		))
	})?;

	Ok(CandidateRegistrationsGenesis {
		validator_address: validator_address.to_string(),
		next_cardano_position: Default::default(),
	})
}

/// Where the node observes delegation locks: the `night_staking` script's address, from
/// `night_registrations_addresses.json`. An empty address leaves observation off.
/// Observation starts from the beginning of Cardano: no lock transaction precedes the
/// script.
#[cfg_attr(not(feature = "decentralization"), allow(dead_code))]
fn night_staking_genesis(
	validator_address: &str,
) -> Result<pallet_night_staking::config::NightStakingGenesis, ChainSpecInitError> {
	if !validator_address.is_empty() {
		validate_enterprise_script_address(validator_address.as_bytes()).map_err(|e| {
			ChainSpecInitError::ParseError(format!(
				"night_registrations_addresses staking_validator_address {validator_address:?} \
				 is invalid: {e}"
			))
		})?;
	}
	Ok(pallet_night_staking::config::NightStakingGenesis {
		validator_address: validator_address.to_string(),
		next_cardano_position: Default::default(),
	})
}

pub fn chain_config<T: MidnightNetwork>(genesis: T) -> Result<ChainSpec, ChainSpecInitError> {
	let chain_spec_builder = ChainSpec::builder(runtime_wasm(), Default::default())
		.with_name(genesis.name())
		.with_id(genesis.id())
		.with_chain_type(genesis.chain_type())
		.with_properties(get_chainspec_properties(
			genesis.genesis_block(),
			genesis.genesis_state(),
			&genesis.cnight_genesis().observed_utxos,
			genesis.message_config().as_ref().map(|m| m.message.as_bytes()),
		))
		.with_genesis_config(genesis_config(genesis)?);

	Ok(chain_spec_builder.build())
}

fn genesis_config<T: MidnightNetwork>(genesis: T) -> Result<serde_json::Value, ChainSpecInitError> {
	let authority_keys = genesis
		.initial_authorities()
		.into_iter()
		.map(|keys| AuthorityKeys {
			session: SessionKeys {
				aura: keys.aura_pubkey.into(),
				grandpa: keys.grandpa_pubkey.into(),
				babe: keys.babe_pubkey.into(),
				beefy: keys.beefy_pubkey.into(),
			},
			cross_chain: keys.crosschain_pubkey.into(),
		})
		.collect::<Vec<_>>();

	let cnight_genesis = genesis.cnight_genesis();
	cnight_genesis.validate().map_err(|e| {
		ChainSpecInitError::ParseError(format!("failed to validate cnight genesis config: {e}"))
	})?;

	#[cfg(feature = "decentralization")]
	let candidate_registrations_genesis = candidate_registrations_genesis(
		&genesis.night_registrations_addresses().validator_address,
	)?;
	#[cfg(feature = "decentralization")]
	let night_staking_genesis =
		night_staking_genesis(&genesis.night_registrations_addresses().staking_validator_address)?;

	let config = RuntimeGenesisConfig {
		system: Default::default(),
		aura: Default::default(),
		babe: Default::default(),
		beefy: Default::default(),
		grandpa: Default::default(),
		midnight: MidnightConfig {
			_config: Default::default(),
			network_id: genesis.network_id(),
			genesis_state_key: midnight_node_ledger::latest::storage::get_root(
				genesis.genesis_state(),
				Some(&genesis.network_id()),
			)
			.map_err(ChainSpecInitError::GenesisStateError)?,
		},
		// Session keys are registered by `session_committee_management` genesis via
		// `SessionInterface::set_keys`, not duplicated here.
		session: Default::default(),
		sidechain: SidechainConfig {
			genesis_utxo: std::str::FromStr::from_str(genesis.genesis_utxo()).map_err(|_| {
				ChainSpecInitError::ParseError("failed to convert genesis_utxo".to_string())
			})?,
			slots_per_epoch: sidechain_slots::SlotsPerEpoch(300),
			..Default::default()
		},
		session_committee_management: SessionCommitteeManagementConfig {
			initial_authorities: authority_keys
				.iter()
				.cloned()
				.map(|keys| (keys.cross_chain, keys.session).into())
				.collect::<Vec<_>>(),
			main_chain_scripts: genesis.main_chain_scripts().into(),
		},
		tx_pause: Default::default(),
		safe_mode: Default::default(),
		#[cfg(feature = "decentralization")]
		candidate_registrations: CandidateRegistrationsConfig {
			config: candidate_registrations_genesis,
			_marker: Default::default(),
		},
		#[cfg(feature = "decentralization")]
		night_staking: midnight_node_runtime::NightStakingConfig {
			config: night_staking_genesis,
			_marker: Default::default(),
		},
		#[cfg(feature = "decentralization")]
		rewards: Default::default(),
		c_night_observation: CNightObservationConfig {
			config: cnight_genesis,
			_marker: Default::default(),
		},
		council: CouncilConfig { ..Default::default() },
		council_membership: CouncilMembershipConfig {
			members: genesis
				.federated_authority_config()
				.council
				.members
				.iter()
				.cloned()
				.map(|key| key.into())
				.collect::<Vec<AccountId>>()
				.try_into()
				.map_err(|_| {
					ChainSpecInitError::ParseError(
						"too many members to initialize 'council_membership'".to_string(),
					)
				})?,
			..Default::default()
		},
		technical_committee: TechnicalCommitteeConfig { ..Default::default() },
		technical_committee_membership: TechnicalCommitteeMembershipConfig {
			members: genesis
				.federated_authority_config()
				.technical_committee
				.members
				.iter()
				.cloned()
				.map(|key| key.into())
				.collect::<Vec<AccountId>>()
				.try_into()
				.map_err(|_| {
					ChainSpecInitError::ParseError(
						"too many members to initialize 'technical_committee_membership'"
							.to_string(),
					)
				})?,
			..Default::default()
		},
		federated_authority_observation: FederatedAuthorityObservationConfig {
			council_address: MainchainAddress::from_str(
				&genesis.federated_authority_config().council.address,
			)
			.map_err(|_| {
				ChainSpecInitError::ParseError("failed to decode `council_address`".to_string())
			})?,
			council_policy_id: genesis.federated_authority_config().council.policy_id,
			technical_committee_address: MainchainAddress::from_str(
				&genesis.federated_authority_config().technical_committee.address,
			)
			.map_err(|_| {
				ChainSpecInitError::ParseError(
					"failed to decode `technical_committee_address`".to_string(),
				)
			})?,
			technical_committee_policy_id: genesis
				.federated_authority_config()
				.technical_committee
				.policy_id,
			council_members_mainchain: genesis
				.federated_authority_config()
				.council
				.members_mainchain
				.clone(),
			technical_committee_members_mainchain: genesis
				.federated_authority_config()
				.technical_committee
				.members_mainchain
				.clone(),
			..Default::default()
		},
		bridge: {
			let ics_config = genesis.ics_config();
			let reserve_config = genesis.reserve_config();
			let bridge_config = genesis.c2m_bridge_config();
			BridgeConfig {
				main_chain_scripts: if ics_config
					.illiquid_circulation_supply_validator_address
					.is_empty()
				{
					None
				} else {
					Some(BridgeMainChainScripts {
						token_policy_id: ics_config.asset.policy_id,
						token_asset_name: parse_asset_name(&ics_config.asset.asset_name),
						illiquid_circulation_supply_validator_address: MainchainAddress::from_str(
							&ics_config.illiquid_circulation_supply_validator_address,
						)
						.map_err(|_| {
							ChainSpecInitError::ParseError(
								"failed to decode illiquid_circulation_supply_validator_address"
									.to_string(),
							)
						})?,
						reserve_validator_address: MainchainAddress::from_str(
							&reserve_config.reserve_validator_address,
						)
						.map_err(|_| {
							ChainSpecInitError::ParseError(
								"failed to decode reserve_validator_address".to_string(),
							)
						})?,
					})
				},
				initial_checkpoint: bridge_config
					.initial_data_checkpoint
					.map(|s| McTxHash::decode_hex(&s))
					.transpose()
					.map_err(|_| {
						ChainSpecInitError::ParseError(
							"failed to decode Bridge initial_data_checkpoint".to_string(),
						)
					})?,
				_marker: Default::default(),
			}
		},
		c2m_bridge: {
			let bridge_config = genesis.c2m_bridge_config();
			C2MBridgeConfig {
				subminimal_transfers_config: SubminimalTransfersConfig {
					subminimal_transfers_flush_threshold: bridge_config
						.subminimal_transfers_flush_threshold,
				},
				approved_txs: bridge_config
					.approved_txs
					.iter()
					.map(|s| McTxHash::decode_hex(s))
					.collect::<Result<_, _>>()
					.map_err(|_| {
						ChainSpecInitError::ParseError(
							"failed to decode c2m approved_txs entry".to_string(),
						)
					})?,
				reserve_release_schedule: bridge_config.reserve_release_schedule.map(|s| {
					ReserveReleaseSchedule {
						release_factor_n: s.release_factor_n.into(),
						release_factor_d: s.release_factor_d.into(),
						release_interval_ms: s.release_interval_ms,
					}
				}),
				_marker: Default::default(),
			}
		},
		system_parameters: {
			let system_params = genesis.system_parameters_config();
			let hash_bytes = system_params.terms_and_conditions_hash_bytes().map_err(|_| {
				ChainSpecInitError::ParseError(
					"failed to parse terms_and_conditions hash".to_string(),
				)
			})?;
			let d_param: sidechain_domain::DParameter = system_params.d_parameter.clone().into();
			SystemParametersConfig {
				terms_and_conditions: pallet_system_parameters::TermsAndConditionsGenesisConfig {
					hash: Some(H256::from(hash_bytes)),
					url: Some(system_params.terms_and_conditions.url.clone()),
				},
				d_parameter: pallet_system_parameters::DParameterGenesisConfig {
					num_permissioned_candidates: Some(d_param.num_permissioned_candidates),
					num_registered_candidates: Some(d_param.num_registered_candidates),
				},
				ada_weight: system_params.ada_weight.map(|w| (w.numerator, w.denominator)),
				_marker: Default::default(),
			}
		},
	};

	serde_json::to_value(config).map_err(|e| ChainSpecInitError::Serialization(e.to_string()))
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Enterprise script address of a validator whose script hash is `[0xa1; 28]`.
	const SCRIPT_ADDRESS: &str = "addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml";
	/// Enterprise address whose payment credential is a key hash.
	const KEY_HASH_ADDRESS: &str =
		"addr_test1vrxumnwdehxumnwdehxumnwdehxumnwdehxumnwdehxumng5y82j7";

	#[test]
	fn an_enterprise_script_address_configures_observation() {
		let genesis =
			candidate_registrations_genesis(SCRIPT_ADDRESS).unwrap_or_else(|e| panic!("{e}"));

		assert_eq!(genesis.validator_address, SCRIPT_ADDRESS);
		assert_eq!(genesis.next_cardano_position, Default::default());
	}

	#[test]
	fn an_empty_address_leaves_observation_off() {
		let genesis = candidate_registrations_genesis("").unwrap_or_else(|e| panic!("{e}"));

		assert!(genesis.validator_address.is_empty());
	}

	#[test]
	fn an_address_no_policy_id_derives_from_is_rejected() {
		for address in [KEY_HASH_ADDRESS, "addr_test_candidates_validator"] {
			let result = candidate_registrations_genesis(address);

			assert!(matches!(result, Err(ChainSpecInitError::ParseError(_))), "{address:?}");
		}
	}

	#[test]
	fn a_staking_address_configures_lock_observation_and_a_bad_one_is_rejected() {
		let genesis = night_staking_genesis(SCRIPT_ADDRESS).unwrap_or_else(|e| panic!("{e}"));
		assert_eq!(genesis.validator_address, SCRIPT_ADDRESS);
		assert!(
			night_staking_genesis("")
				.unwrap_or_else(|e| panic!("{e}"))
				.validator_address
				.is_empty()
		);
		assert!(matches!(
			night_staking_genesis(KEY_HASH_ADDRESS),
			Err(ChainSpecInitError::ParseError(_))
		));
	}

	#[test]
	fn every_network_configures_a_usable_validator_address() {
		let res = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../res");
		let mut checked = 0;
		for entry in std::fs::read_dir(&res).unwrap() {
			let network = entry.unwrap().path();
			if !network.join("registered-candidates-addresses.json").exists() {
				continue;
			}
			// Every network directory carries one, so no preset can point at a
			// file that was forgotten.
			let path = network.join("night_registrations_addresses.json");
			let config_str = std::fs::read_to_string(&path)
				.unwrap_or_else(|e| panic!("{}: {e}", path.display()));
			let config: midnight_node_res::networks::NightRegistrationsAddresses =
				serde_json::from_str(&config_str).unwrap();

			candidate_registrations_genesis(&config.validator_address)
				.unwrap_or_else(|e| panic!("{}: {e}", path.display()));
			night_staking_genesis(&config.staking_validator_address)
				.unwrap_or_else(|e| panic!("{}: {e}", path.display()));
			checked += 1;
		}
		assert!(checked > 0, "no network directories under {}", res.display());
	}
}
