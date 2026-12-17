-- The db-sync tables the snapshot's Phase 1 reads, with the columns it reads, and those
-- CandidatesDataSourceImpl::new indexes.
CREATE DOMAIN hash28type AS bytea CHECK (octet_length(VALUE) = 28);
CREATE DOMAIN hash32type AS bytea CHECK (octet_length(VALUE) = 32);
CREATE DOMAIN word31type AS integer CHECK (VALUE >= 0);
CREATE DOMAIN word64type AS numeric(20,0) CHECK (VALUE >= 0);
CREATE DOMAIN lovelace AS numeric(20,0) CHECK (VALUE >= 0);
CREATE DOMAIN "uinteger" AS integer CHECK (VALUE >= 0);
CREATE DOMAIN txindex AS smallint CHECK (VALUE >= 0);
CREATE DOMAIN addr29type AS bytea CHECK (octet_length(VALUE) = 29);

CREATE TABLE block (id bigint PRIMARY KEY, hash hash32type NOT NULL, epoch_no "uinteger", block_no "uinteger");
CREATE TABLE tx (id bigint PRIMARY KEY, hash hash32type NOT NULL, block_id bigint NOT NULL, block_index word31type NOT NULL DEFAULT 0, valid_contract boolean NOT NULL DEFAULT true);
CREATE TABLE tx_out (id bigint PRIMARY KEY, tx_id bigint NOT NULL, index txindex NOT NULL, address character varying NOT NULL);
CREATE TABLE ma_tx_out (id bigint PRIMARY KEY, quantity word64type NOT NULL, tx_out_id bigint NOT NULL, ident bigint NOT NULL);
CREATE TABLE pool_hash (id bigint PRIMARY KEY, hash_raw hash28type NOT NULL);
CREATE TABLE stake_address (id bigint PRIMARY KEY, hash_raw addr29type NOT NULL);
CREATE TABLE pool_update (id bigint PRIMARY KEY, hash_id bigint NOT NULL, cert_index integer NOT NULL DEFAULT 0, margin double precision NOT NULL, registered_tx_id bigint NOT NULL);
CREATE TABLE pool_owner (id bigint PRIMARY KEY, addr_id bigint NOT NULL, pool_update_id bigint NOT NULL);
CREATE TABLE pool_retire (id bigint PRIMARY KEY, hash_id bigint NOT NULL, cert_index integer NOT NULL DEFAULT 0, announced_tx_id bigint NOT NULL, retiring_epoch word31type NOT NULL);
CREATE TABLE epoch_stake (id bigint PRIMARY KEY, addr_id bigint NOT NULL, pool_id bigint NOT NULL, amount lovelace NOT NULL, epoch_no word31type NOT NULL);
