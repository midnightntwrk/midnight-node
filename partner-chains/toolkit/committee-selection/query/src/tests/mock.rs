use sidechain_domain::*;

pub(crate) const TEST_UTXO_ID: UtxoId =
	UtxoId { tx_hash: McTxHash([0u8; 32]), index: UtxoIndex(0) };
