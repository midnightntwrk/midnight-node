//! CLI parameter wrappers for cryptographic keys with secure parsing and validation.

use std::str::FromStr;

/// ECDSA private key wrapper for Partner Chain validator operations.
#[derive(Clone, Debug)]
pub struct SidechainSigningKeyParam(pub secp256k1::SecretKey);

impl SidechainSigningKeyParam {
	/// Derives the corresponding ECDSA public key.
	pub fn to_pub_key(&self) -> secp256k1::PublicKey {
		secp256k1::PublicKey::from_secret_key_global(&self.0)
	}
}

impl FromStr for SidechainSigningKeyParam {
	type Err = secp256k1::Error;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		let trimmed = s.trim_start_matches("0x");
		let pair = secp256k1::SecretKey::from_str(trimmed)?;
		Ok(SidechainSigningKeyParam(pair))
	}
}

/// Error types that can occur during Ed25519 signing key parsing.
#[derive(Debug, thiserror::Error)]
pub enum Ed25519SigningKeyError {
	/// Hexadecimal decoding error
	#[error("{0}")]
	HexError(#[from] hex::FromHexError),
	/// Ed25519 key validation error
	#[error("{0}")]
	Ed25519Error(#[from] ed25519_zebra::Error),
}

pub(crate) fn parse_zebra_signing_key(
	s: &str,
) -> Result<ed25519_zebra::SigningKey, Ed25519SigningKeyError> {
	let trimmed = s.trim_start_matches("0x");
	Ok(ed25519_zebra::SigningKey::try_from(hex::decode(trimmed)?.as_slice())?)
}

/// Ed25519 private key wrapper for Cardano stake pool operations.
#[derive(Clone, Debug)]
pub struct StakePoolSigningKeyParam(pub ed25519_zebra::SigningKey);

impl FromStr for StakePoolSigningKeyParam {
	type Err = Ed25519SigningKeyError;

	fn from_str(s: &str) -> Result<Self, Self::Err> {
		Ok(Self(parse_zebra_signing_key(s)?))
	}
}
