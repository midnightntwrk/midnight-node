-- The db-sync tables the NIGHT staking query reads, with the columns it reads.
CREATE DOMAIN hash28type AS bytea CHECK (octet_length(VALUE) = 28);
CREATE DOMAIN hash32type AS bytea CHECK (octet_length(VALUE) = 32);
CREATE DOMAIN txindex AS smallint CHECK (VALUE >= 0);
CREATE DOMAIN word31type AS integer CHECK (VALUE >= 0);
CREATE DOMAIN word64type AS numeric(20,0) CHECK (VALUE >= 0);
CREATE DOMAIN "uinteger" AS integer CHECK (VALUE >= 0);

CREATE TABLE block (
	id bigint PRIMARY KEY,
	hash hash32type NOT NULL,
	epoch_no "uinteger",
	block_no "uinteger"
);
CREATE TABLE tx (
	id bigint PRIMARY KEY,
	hash hash32type NOT NULL,
	block_id bigint NOT NULL,
	block_index word31type NOT NULL,
	valid_contract boolean NOT NULL
);
CREATE TABLE datum (
	id bigint PRIMARY KEY,
	hash hash32type NOT NULL,
	bytes bytea NOT NULL
);
CREATE TABLE tx_out (
	id bigint PRIMARY KEY,
	tx_id bigint NOT NULL,
	index txindex NOT NULL,
	address character varying NOT NULL DEFAULT '',
	payment_cred hash28type,
	data_hash hash32type
);
CREATE TABLE tx_in (
	id bigint PRIMARY KEY,
	tx_in_id bigint NOT NULL,
	tx_out_id bigint NOT NULL,
	tx_out_index txindex NOT NULL
);
CREATE TABLE multi_asset (
	id bigint PRIMARY KEY,
	policy hash28type NOT NULL,
	name bytea NOT NULL
);
CREATE TABLE ma_tx_out (
	id bigint PRIMARY KEY,
	quantity word64type NOT NULL,
	tx_out_id bigint NOT NULL,
	ident bigint NOT NULL
);
CREATE TABLE stake_address (
	id bigint PRIMARY KEY,
	script_hash hash28type
);
CREATE TABLE redeemer_data (
	id bigint PRIMARY KEY,
	bytes bytea NOT NULL
);
CREATE TABLE redeemer (
	id bigint PRIMARY KEY,
	redeemer_data_id bigint NOT NULL
);
CREATE TABLE withdrawal (
	id bigint PRIMARY KEY,
	addr_id bigint NOT NULL,
	tx_id bigint NOT NULL,
	redeemer_id bigint
);
