-- Stake for the pools the registration fixtures use. Pool ids are the
-- blake2b-224 of each pool's cold key, which is how a registration's datum
-- names its pool.
INSERT INTO pool_hash ( id , hash_raw , "view" )
VALUES
    ( 1 , decode('70aa03a952c8459ee814e9ae4ed22f8f55aed90fdbf55a78f5e9874e','hex') , 'pool_a' ),
    ( 2 , decode('d6e7554bf8e691f201d0bcaaea386908b8530621ce6bc1cd1886c8af','hex') , 'pool_b' ),
    ( 3 , decode('97981a17610cb528785847f95eb75587466ed436a1bd2e3ba774cc56','hex') , 'pool_c' );

INSERT INTO epoch_stake ( id , addr_id , pool_id , amount , epoch_no )
VALUES
    ( 1 , 10 , 1 , 1000 , 19 ),
    ( 2 , 11 , 1 , 2500 , 19 ),
    ( 3 , 10 , 2 ,  700 , 19 ),
    ( 4 , 10 , 1 , 9999 , 20 );
