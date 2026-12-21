-- Snapshot 10: stake from epoch 8, certificates as of the end of epoch 6, retirements
-- effective by the start of epoch 7.
-- Pool A (0xa0..): genesis certificate, margin 0.1, two owners; an update in epoch 7 is
--   after the snapshot point. Stake: two keys and a script in epoch 8, one key in epoch 9.
-- Pool B (0xb0..): certificate in epoch 3, retirement announced in 5 for epoch 7: retired.
-- Pool C (0xc0..): retirement announced in 4 for epoch 6, re-registered in 5 at 0.01:
--   registered. No stake; its owners are key 03, delegated to pool B, and key 05, delegated
--   nowhere.
-- Pool D (0xd0..): first certificate in epoch 8: not registered at the snapshot point.
INSERT INTO block (id, hash, epoch_no, block_no) VALUES
  (1, decode(repeat('01', 32), 'hex'), NULL, NULL),
  (2, decode(repeat('02', 32), 'hex'), 2, 20),
  (3, decode(repeat('03', 32), 'hex'), 3, 30),
  (4, decode(repeat('04', 32), 'hex'), 4, 40),
  (5, decode(repeat('05', 32), 'hex'), 5, 50),
  (7, decode(repeat('07', 32), 'hex'), 7, 70),
  (8, decode(repeat('08', 32), 'hex'), 8, 80),
  (9, decode(repeat('09', 32), 'hex'), 9, 90);
INSERT INTO tx (id, hash, block_id) VALUES
  (1, decode(repeat('a1', 32), 'hex'), 1),
  (2, decode(repeat('a2', 32), 'hex'), 2),
  (3, decode(repeat('a3', 32), 'hex'), 3),
  (4, decode(repeat('a4', 32), 'hex'), 4),
  (5, decode(repeat('a5', 32), 'hex'), 5),
  (6, decode(repeat('a6', 32), 'hex'), 5),
  (7, decode(repeat('a7', 32), 'hex'), 7),
  (8, decode(repeat('a8', 32), 'hex'), 8);
INSERT INTO pool_hash (id, hash_raw) VALUES
  (1, decode(repeat('a0', 28), 'hex')),
  (2, decode(repeat('b0', 28), 'hex')),
  (3, decode(repeat('c0', 28), 'hex')),
  (4, decode(repeat('d0', 28), 'hex'));
INSERT INTO stake_address (id, hash_raw) VALUES
  (1, decode('e0' || repeat('02', 28), 'hex')),
  (2, decode('e0' || repeat('01', 28), 'hex')),
  (3, decode('e0' || repeat('03', 28), 'hex')),
  (4, decode('f0' || repeat('00', 28), 'hex')),
  (5, decode('e0' || repeat('05', 28), 'hex'));
INSERT INTO pool_update (id, hash_id, margin, registered_tx_id) VALUES
  (1, 1, 0.1, 1),
  (2, 1, 0.5, 7),
  (3, 2, 0.25, 3),
  (4, 3, 0.3, 2),
  (5, 3, 0.01, 6),
  (6, 4, 0.2, 8);
INSERT INTO pool_owner (id, addr_id, pool_update_id) VALUES
  (1, 1, 1), (2, 2, 1), (3, 3, 2), (4, 3, 5), (5, 5, 5);
INSERT INTO pool_retire (id, hash_id, announced_tx_id, retiring_epoch) VALUES
  (1, 2, 5, 7),
  (2, 3, 4, 6);
INSERT INTO epoch_stake (id, addr_id, pool_id, amount, epoch_no) VALUES
  (1, 1, 1, 100, 8),
  (2, 2, 1, 200, 8),
  (3, 3, 1, 999, 9),
  (4, 3, 2, 50, 8),
  (5, 4, 1, 7, 8);
