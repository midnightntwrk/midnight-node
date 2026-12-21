-- Reserve classification under pallet version 2: one transaction per block, each spending the one before.
-- tx 1 (block 1): funding: the pre-Init forever NFT, the Reserve NIGHT and user NIGHT
-- tx 2 (block 2): Init: merges the forever NFT and the NIGHT into the state UTXO with the first state
-- tx 3 (block 3): Release: 40 to the ICS first, then the state UTXO with the rest and the next state
-- tx 4 (block 4): Pause, beside a user paying 30 to the ICS
-- tx 5 (block 5): Unpause
-- tx 6 (block 6): unexpected: 40 of the Reserve paid to another address, nothing to the ICS
-- tx 7 (block 7): unexpected: release-shaped, but a user puts 40 back at the reserve address, which nets the Reserve out
-- tx 8 (block 8): unexpected: 40 of the Reserve paid to another address, beside a user paying 100 to the ICS
INSERT INTO tx (id, hash, block_id, block_index, out_sum, fee, deposit, size, invalid_before, invalid_hereafter, valid_contract, script_size) VALUES
  (1, decode('d000000000000000000000000000000000000000000000000000000000000001','hex'), 1, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024),
  (2, decode('d000000000000000000000000000000000000000000000000000000000000002','hex'), 2, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024),
  (3, decode('d000000000000000000000000000000000000000000000000000000000000003','hex'), 3, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024),
  (4, decode('d000000000000000000000000000000000000000000000000000000000000004','hex'), 4, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024),
  (5, decode('d000000000000000000000000000000000000000000000000000000000000005','hex'), 5, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024),
  (6, decode('d000000000000000000000000000000000000000000000000000000000000006','hex'), 6, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024),
  (7, decode('d000000000000000000000000000000000000000000000000000000000000007','hex'), 7, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024),
  (8, decode('d000000000000000000000000000000000000000000000000000000000000008','hex'), 8, 0, 0, 0, 0, 1024, NULL, NULL, TRUE, 1024);
INSERT INTO tx_out (id, tx_id, index, address, address_raw, address_has_script, payment_cred, stake_address_id, value, data_hash) VALUES
  (10, 1, 0, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d4','hex')),
  (11, 1, 1, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, NULL),
  (12, 1, 2, 'user address', '', TRUE, NULL, NULL, 0, NULL),
  (13, 1, 3, 'user address', '', TRUE, NULL, NULL, 0, NULL),
  (14, 1, 4, 'user address', '', TRUE, NULL, NULL, 0, NULL),
  (20, 2, 0, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d0','hex')),
  (30, 3, 0, 'ics address', '', TRUE, NULL, NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d4','hex')),
  (31, 3, 1, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d1','hex')),
  (40, 4, 0, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d2','hex')),
  (41, 4, 1, 'ics address', '', TRUE, NULL, NULL, 0, NULL),
  (42, 4, 2, 'user address', '', TRUE, NULL, NULL, 0, NULL),
  (50, 5, 0, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d1','hex')),
  (60, 6, 0, 'other address', '', TRUE, NULL, NULL, 0, NULL),
  (61, 6, 1, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d3','hex')),
  (70, 7, 0, 'ics address', '', TRUE, NULL, NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d4','hex')),
  (71, 7, 1, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d1','hex')),
  (72, 7, 2, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, NULL),
  (73, 7, 3, 'user address', '', TRUE, NULL, NULL, 0, NULL),
  (80, 8, 0, 'ics address', '', TRUE, NULL, NULL, 0, NULL),
  (81, 8, 1, 'reserve address', '', TRUE, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), NULL, 0, decode('00000000000000000000000000000000000000000000000000000000000000d3','hex')),
  (82, 8, 2, 'other address', '', TRUE, NULL, NULL, 0, NULL);
INSERT INTO datum (id, hash, tx_id, value, bytes) VALUES
  (1, decode('00000000000000000000000000000000000000000000000000000000000000d0','hex'), 1, '{}', decode('d8799f1903e8001a01499700d87980ff','hex')),
  (2, decode('00000000000000000000000000000000000000000000000000000000000000d1','hex'), 1, '{}', decode('d8799f1903c018281a02932e00d87980ff','hex')),
  (3, decode('00000000000000000000000000000000000000000000000000000000000000d2','hex'), 1, '{}', decode('d8799f1903c018281a02932e00d87a80ff','hex')),
  (4, decode('00000000000000000000000000000000000000000000000000000000000000d3','hex'), 1, '{}', decode('d8799f19039818501a03dcc500d87980ff','hex')),
  (5, decode('00000000000000000000000000000000000000000000000000000000000000d4','hex'), 1, '{}', decode('d87980','hex'));
INSERT INTO multi_asset (id, policy, name, fingerprint) VALUES
  (1, decode('500000000000000000000000000000000000434845434b504f494e69','hex'), 'native token', 'nativeToken'),
  (3, decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex'), ''::bytea, 'foreverNft');
INSERT INTO ma_tx_out (id, quantity, tx_out_id, ident) VALUES
  (1, 1, 10, 3),
  (2, 1000, 11, 1),
  (3, 500, 12, 1),
  (4, 500, 13, 1),
  (5, 100, 14, 1),
  (6, 1, 20, 3),
  (7, 1000, 20, 1),
  (8, 40, 30, 1),
  (9, 1, 31, 3),
  (10, 960, 31, 1),
  (11, 1, 40, 3),
  (12, 960, 40, 1),
  (13, 30, 41, 1),
  (14, 470, 42, 1),
  (15, 1, 50, 3),
  (16, 960, 50, 1),
  (17, 40, 60, 1),
  (18, 1, 61, 3),
  (19, 920, 61, 1),
  (20, 40, 70, 1),
  (21, 1, 71, 3),
  (22, 880, 71, 1),
  (23, 40, 72, 1),
  (24, 460, 73, 1),
  (25, 100, 80, 1),
  (26, 1, 81, 3),
  (27, 840, 81, 1),
  (28, 40, 82, 1);
INSERT INTO tx_metadata (id, "key", json, bytes, tx_id) VALUES
  (1, 6500973, '["0xabcd"]', '', 4),
  (2, 6500973, '["0x1234"]', '', 7),
  (3, 6500973, '["0x9999"]', '', 8);
INSERT INTO tx_in (id, tx_in_id, tx_out_id, tx_out_index, redeemer_id) VALUES
  (1, 2, 1, 0, NULL),
  (2, 2, 1, 1, NULL),
  (3, 3, 2, 0, NULL),
  (4, 4, 3, 1, NULL),
  (5, 4, 1, 2, NULL),
  (6, 5, 4, 0, NULL),
  (7, 6, 5, 0, NULL),
  (8, 7, 6, 1, NULL),
  (9, 7, 1, 3, NULL),
  (10, 8, 7, 1, NULL),
  (11, 8, 1, 4, NULL);
