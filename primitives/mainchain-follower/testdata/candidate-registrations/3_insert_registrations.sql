-- Outputs at the candidates validator address, and the near misses that must
-- not be mistaken for registrations: no Registration Token, the token at
-- another address, a token of another policy, and a datum that does not decode.
--
-- The validator addresses are enterprise script addresses: by design the
-- validator and the Registration Token minting policy are one script, so
-- addr_test1wzs6…gwml (script hash a1…a1) is where tokens of policy a1…a1 are
-- deposited, and addr_test1wzet…unz (b2…b2) is the other token's validator.
--
-- A registration's position is (block_no, tx.block_index); `tx_out.index` only
-- decides which output of a transaction counts, and the first one does.

INSERT INTO multi_asset ( id , policy , name , fingerprint )
VALUES
    ( 1 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , decode('01010101','hex') , 'registration_token' ),
    ( 2 , decode('b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2','hex') , decode('02020202','hex') , 'some_other_token'   );

INSERT INTO tx ( id , hash , block_id , block_index , out_sum , fee , deposit , size , valid_contract , script_size )
VALUES
    ( 1000 , decode('e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8','hex') , 1 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- pool A activates
    ( 1001 , decode('e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9','hex') , 1 , 1 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- output at the validator address with no Registration Token
    ( 1002 , decode('eaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaea','hex') , 2 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- Registration Token at some other address
    ( 1003 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') , 2 , 3 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- pool B inactivates, and pays itself a second token-bearing output
    ( 1004 , decode('ecececececececececececececececececececececececececececececececec','hex') , 3 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- validator address, token of another policy; that token's own validator
    ( 1005 , decode('edededededededededededededededededededededededededededededededed','hex') , 4 , 2 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- pool C activates
    ( 1006 , decode('eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','hex') , 5 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- a token-bearing output whose datum this node cannot decode
    ( 1007 , decode('efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef','hex') , 6 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- pool D activates, behind the undecodable deposit
    ( 1008 , decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex') , 7 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ); -- a datum db-sync can store but nothing can convert to Plutus data

INSERT INTO datum ( id , hash , tx_id , value )
VALUES
    ( 1000 , decode('e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8','hex') , 1000 , '{"constructor":0,"fields":[{"bytes":"0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a"},{"bytes":"22222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222"},{"bytes":"333333333333333333333333333333333333333333333333333333333333333333"},{"bytes":"4444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"int":1},{"list":[{"constructor":0,"fields":[{"bytes":"61757261"},{"bytes":"7171717171717171717171717171717171717171717171717171717171717171"},{"bytes":"71717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171"}]},{"constructor":0,"fields":[{"bytes":"6772616e"},{"bytes":"7272727272727272727272727272727272727272727272727272727272727272"},{"bytes":"72727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272"}]}]}]}' ),
    ( 1001 , decode('e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9','hex') , 1001 , '{"constructor":0,"fields":[{"bytes":"0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a"},{"bytes":"22222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222"},{"bytes":"333333333333333333333333333333333333333333333333333333333333333333"},{"bytes":"4444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"int":1},{"list":[{"constructor":0,"fields":[{"bytes":"61757261"},{"bytes":"7171717171717171717171717171717171717171717171717171717171717171"},{"bytes":"71717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171"}]},{"constructor":0,"fields":[{"bytes":"6772616e"},{"bytes":"7272727272727272727272727272727272727272727272727272727272727272"},{"bytes":"72727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272"}]}]}]}' ),
    ( 1003 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') , 1003 , '{"constructor":0,"fields":[{"bytes":"0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b"},{"bytes":"22222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222"},{"bytes":"333333333333333333333333333333333333333333333333333333333333333333"},{"bytes":"4444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"int":0},{"list":[]}]}' ),
    ( 1005 , decode('edededededededededededededededededededededededededededededededed','hex') , 1005 , '{"constructor":0,"fields":[{"bytes":"0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c"},{"bytes":"22222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222"},{"bytes":"333333333333333333333333333333333333333333333333333333333333333333"},{"bytes":"4444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"int":1},{"list":[{"constructor":0,"fields":[{"bytes":"6772616e"},{"bytes":"7373737373737373737373737373737373737373737373737373737373737373"},{"bytes":"73737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373"}]}]}]}' ),
    ( 1007 , decode('efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef','hex') , 1007 , '{"constructor":0,"fields":[{"bytes":"0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d"},{"bytes":"22222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222222"},{"bytes":"333333333333333333333333333333333333333333333333333333333333333333"},{"bytes":"4444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"int":1},{"list":[{"constructor":0,"fields":[{"bytes":"6772616e"},{"bytes":"7474747474747474747474747474747474747474747474747474747474747474"},{"bytes":"74747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474"}]}]}]}' ),
    -- Sixty-four nested lists, which reaches serde_json's 128-level limit, so
    -- this datum cannot even be read out of the row.
    ( 1008 , decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex') , 1008 , '{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}' ),
    -- The minting policy let through a datum this node has no decoder for.
    ( 1006 , decode('eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','hex') , 1006 , '{"int":1}' );

INSERT INTO tx_out ( id , tx_id , index , address , address_raw , address_has_script , payment_cred , stake_address_id , value , data_hash )
VALUES
    ( 2000 , 1000 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8','hex') ),
    ( 2001 , 1001 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9','hex') ),
    ( 2002 , 1002 , 0 , 'addr_test_somewhere_else' , '' , TRUE , NULL , NULL , 0 , decode('e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8','hex') ),
    ( 2003 , 1003 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') ),
    ( 2004 , 1003 , 1 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') ),
    ( 2005 , 1004 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') ),
    ( 2010 , 1004 , 1 , 'addr_test1wzet9v4jk2et9v4jk2et9v4jk2et9v4jk2et9v4jk2et9vsgm9unz' , '' , TRUE , NULL , NULL , 0 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') ),
    ( 2006 , 1005 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('edededededededededededededededededededededededededededededededed','hex') ),
    ( 2007 , 1006 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','hex') ),
    ( 2008 , 1007 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef','hex') ),
    ( 2009 , 1008 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex') );

-- tx_out 2001 is deliberately absent here: an output at the validator address
-- carrying no Registration Token is not a registration.
INSERT INTO ma_tx_out ( id , quantity , tx_out_id , ident )
VALUES
    ( 3000 , 1 , 2000 , 1 ),
    ( 3002 , 1 , 2002 , 1 ),
    ( 3003 , 1 , 2003 , 1 ),
    ( 3004 , 1 , 2004 , 1 ),
    ( 3005 , 1 , 2005 , 2 ),
    ( 3010 , 1 , 2010 , 2 ),
    ( 3006 , 1 , 2006 , 1 ),
    ( 3007 , 1 , 2007 , 1 ),
    ( 3008 , 1 , 2008 , 1 ),
    ( 3009 , 1 , 2009 , 1 );
