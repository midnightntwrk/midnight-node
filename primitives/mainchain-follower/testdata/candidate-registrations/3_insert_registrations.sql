-- Transactions at the NIGHT registration set, in the shapes of
-- midnight-reserve-contracts' night_registration validator, and the near misses
-- that must not be read as events: no token, the token at another address, a
-- token of another policy, a transaction that failed phase-2 validation, and
-- datums that do not decode.
--
-- By design the validator and the token's minting policy are one script, so
-- addr_test1wzs6…gwml (script hash a1…a1) is where tokens of policy a1…a1 are,
-- and every transaction there withdraws from stake credential a1…a1 with its
-- RegistrationAction as the redeemer. addr_test1wzet…unz (b2…b2) is another
-- validator of the same kind.
--
-- A transaction's position is (block_no, tx.block_index); its output 0 is the
-- node the action is about, and later outputs at the address are anchors.

INSERT INTO multi_asset ( id , policy , name , fingerprint )
VALUES
    ( 1 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , decode('','hex') , 'night_registration' ),
    ( 2 , decode('b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2','hex') , decode('','hex') , 'other_registration' );

INSERT INTO tx ( id , hash , block_id , block_index , out_sum , fee , deposit , size , valid_contract , script_size )
VALUES
    ( 1000 , decode('e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8','hex') , 1 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- pool A registers (CreateOneAnchor); output 1 is the Head as its anchor
    ( 1001 , decode('e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9','hex') , 1 , 1 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- output at the validator address with no token
    ( 1009 , decode('f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1','hex') , 2 , 1 , 0 , 0 , 0 , 0 , FALSE , 0 ), -- a Create that failed phase-2 validation
    ( 1002 , decode('eaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaeaea','hex') , 2 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- the token at some other address
    ( 1003 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') , 2 , 3 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- pool B deactivates (Deactivate); output 1 is pool D's node as the pool anchor
    ( 1004 , decode('ecececececececececececececececececececececececececececececececec','hex') , 3 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- validator address, token of another policy; that token's own validator at output 1
    ( 1005 , decode('edededededededededededededededededededededededededededededededed','hex') , 4 , 2 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- pool C updates (Update)
    ( 1006 , decode('eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','hex') , 5 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- output 0's datum does not decode as a node
    ( 1007 , decode('efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef','hex') , 6 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ), -- pool F registers, behind the undecodable one
    ( 1008 , decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex') , 7 , 0 , 0 , 0 , 0 , 0 , TRUE , 0 ); -- a datum db-sync can store but nothing can convert to Plutus data

INSERT INTO datum ( id , hash , tx_id , value )
VALUES
    ( 2000 , decode('e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8','hex') , 1000 , '{"constructor":2,"fields":[{"constructor":1,"fields":[]},{"bytes":"3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a"},{"bytes":""},{"bytes":"0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a"},{"bytes":""},{"constructor":0,"fields":[{"bytes":"0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e"}]},{"bytes":"44444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"map":[{"k":{"bytes":"61757261"},"v":{"bytes":"7171717171717171717171717171717171717171717171717171717171717171"}},{"k":{"bytes":"6772616e"},"v":{"bytes":"7272727272727272727272727272727272727272727272727272727272727272"}}]},{"map":[{"k":{"bytes":"61757261"},"v":{"bytes":"71717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171"}},{"k":{"bytes":"6772616e"},"v":{"bytes":"72727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272"}}]},{"bytes":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"},{"int":340000000},{"map":[]}]}' ),
    ( 2001 , decode('e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0','hex') , 1000 , '{"constructor":0,"fields":[{"bytes":"3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a"},{"bytes":"0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a"}]}' ),
    ( 2002 , decode('e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9','hex') , 1001 , '{"constructor":2,"fields":[{"constructor":1,"fields":[]},{"bytes":"3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a3a"},{"bytes":""},{"bytes":"0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a0a"},{"bytes":""},{"constructor":0,"fields":[{"bytes":"0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e"}]},{"bytes":"44444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"map":[{"k":{"bytes":"61757261"},"v":{"bytes":"7171717171717171717171717171717171717171717171717171717171717171"}},{"k":{"bytes":"6772616e"},"v":{"bytes":"7272727272727272727272727272727272727272727272727272727272727272"}}]},{"map":[{"k":{"bytes":"61757261"},"v":{"bytes":"71717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171717171"}},{"k":{"bytes":"6772616e"},"v":{"bytes":"72727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272727272"}}]},{"bytes":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"},{"int":340000000},{"map":[]}]}' ),
    ( 2003 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') , 1003 , '{"constructor":2,"fields":[{"constructor":0,"fields":[]},{"bytes":"3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b"},{"bytes":""},{"bytes":""},{"bytes":""},{"constructor":0,"fields":[{"bytes":""}]},{"bytes":""},{"map":[]},{"map":[]},{"bytes":""},{"int":0},{"map":[]}]}' ),
    ( 2004 , decode('e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1','hex') , 1003 , '{"constructor":2,"fields":[{"constructor":1,"fields":[]},{"bytes":"3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d3d"},{"bytes":""},{"bytes":"0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d0d"},{"bytes":""},{"constructor":0,"fields":[{"bytes":"0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e"}]},{"bytes":"44444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"7676767676767676767676767676767676767676767676767676767676767676"}}]},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"76767676767676767676767676767676767676767676767676767676767676767676767676767676767676767676767676767676767676767676767676767676"}}]},{"bytes":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"},{"int":340000000},{"map":[]}]}' ),
    ( 2005 , decode('ecececececececececececececececececececececececececececececececec','hex') , 1004 , '{"constructor":2,"fields":[{"constructor":1,"fields":[]},{"bytes":"3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e3e"},{"bytes":""},{"bytes":"0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e"},{"bytes":""},{"constructor":0,"fields":[{"bytes":"0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e"}]},{"bytes":"44444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"7777777777777777777777777777777777777777777777777777777777777777"}}]},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"77777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777777"}}]},{"bytes":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"},{"int":340000000},{"map":[]}]}' ),
    ( 2006 , decode('edededededededededededededededededededededededededededededededed','hex') , 1005 , '{"constructor":2,"fields":[{"constructor":1,"fields":[]},{"bytes":"3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c"},{"bytes":""},{"bytes":"0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c0c"},{"bytes":""},{"constructor":0,"fields":[{"bytes":"0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e"}]},{"bytes":"44444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"7373737373737373737373737373737373737373737373737373737373737373"}}]},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"73737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373737373"}}]},{"bytes":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"},{"int":340000000},{"map":[]}]}' ),
    ( 2007 , decode('efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef','hex') , 1007 , '{"constructor":2,"fields":[{"constructor":1,"fields":[]},{"bytes":"3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f3f"},{"bytes":""},{"bytes":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"},{"bytes":""},{"constructor":0,"fields":[{"bytes":"0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e"}]},{"bytes":"44444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"7474747474747474747474747474747474747474747474747474747474747474"}}]},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"74747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474747474"}}]},{"bytes":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"},{"int":340000000},{"map":[]}]}' ),
    ( 2008 , decode('f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1','hex') , 1009 , '{"constructor":2,"fields":[{"constructor":1,"fields":[]},{"bytes":"414141414141414141414141414141414141414141414141414141414141414141"},{"bytes":""},{"bytes":"11111111111111111111111111111111111111111111111111111111"},{"bytes":""},{"constructor":0,"fields":[{"bytes":"0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e"}]},{"bytes":"44444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444444"},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"7878787878787878787878787878787878787878787878787878787878787878"}}]},{"map":[{"k":{"bytes":"6772616e"},"v":{"bytes":"78787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878787878"}}]},{"bytes":"0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f"},{"int":340000000},{"map":[]}]}' ),
    -- Sixty-four nested lists, which reaches serde_json's 128-level limit, so
    -- this datum cannot even be read out of the row.
    ( 1008 , decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex') , 1008 , '{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[{"list":[]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}]}' ),
    -- Not a node at all.
    ( 1006 , decode('eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','hex') , 1006 , '{"int":1}' );

INSERT INTO tx_out ( id , tx_id , index , address , address_raw , address_has_script , payment_cred , stake_address_id , value , data_hash )
VALUES
    ( 2000 , 1000 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8','hex') ),
    ( 2011 , 1000 , 1 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0','hex') ),
    ( 2001 , 1001 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9e9','hex') ),
    ( 2012 , 1009 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1f1','hex') ),
    ( 2002 , 1002 , 0 , 'addr_test_somewhere_else' , '' , TRUE , NULL , NULL , 0 , decode('e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8e8','hex') ),
    ( 2003 , 1003 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('ebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebebeb','hex') ),
    ( 2004 , 1003 , 1 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1e1','hex') ),
    ( 2005 , 1004 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('ecececececececececececececececececececececececececececececececec','hex') ),
    ( 2010 , 1004 , 1 , 'addr_test1wzet9v4jk2et9v4jk2et9v4jk2et9v4jk2et9v4jk2et9vsgm9unz' , '' , TRUE , NULL , NULL , 0 , decode('ecececececececececececececececececececececececececececececececec','hex') ),
    ( 2006 , 1005 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('edededededededededededededededededededededededededededededededed','hex') ),
    ( 2007 , 1006 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee','hex') ),
    ( 2008 , 1007 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('efefefefefefefefefefefefefefefefefefefefefefefefefefefefefefefef','hex') ),
    ( 2009 , 1008 , 0 , 'addr_test1wzs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rgdp5xs6rggqxgwml' , '' , TRUE , NULL , NULL , 0 , decode('f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0','hex') );

-- tx_out 2001 is deliberately absent here: an output at the validator address
-- carrying no token is not a node.
INSERT INTO ma_tx_out ( id , quantity , tx_out_id , ident )
VALUES
    ( 3000 , 1 , 2000 , 1 ),
    ( 3011 , 1 , 2011 , 1 ),
    ( 3012 , 1 , 2012 , 1 ),
    ( 3002 , 1 , 2002 , 1 ),
    ( 3003 , 1 , 2003 , 1 ),
    ( 3004 , 1 , 2004 , 1 ),
    ( 3005 , 1 , 2005 , 2 ),
    ( 3010 , 1 , 2010 , 2 ),
    ( 3006 , 1 , 2006 , 1 ),
    ( 3007 , 1 , 2007 , 1 ),
    ( 3008 , 1 , 2008 , 1 ),
    ( 3009 , 1 , 2009 , 1 );

-- The withdrawal every transaction at a set makes, its redeemer the action.
-- 1002 has none: the token at another address is not a set's transaction.
INSERT INTO redeemer_data ( id , hash , tx_id , value )
VALUES
    ( 5000 , decode('0000000000000000000000000000000000000000000000000000000000000000','hex') , 1000 , '{"constructor":2,"fields":[]}' ),
    ( 5001 , decode('0101010101010101010101010101010101010101010101010101010101010101','hex') , 1009 , '{"constructor":2,"fields":[]}' ),
    ( 5002 , decode('0202020202020202020202020202020202020202020202020202020202020202','hex') , 1003 , '{"constructor":4,"fields":[]}' ),
    ( 5003 , decode('0303030303030303030303030303030303030303030303030303030303030303','hex') , 1004 , '{"constructor":2,"fields":[]}' ),
    ( 5004 , decode('0404040404040404040404040404040404040404040404040404040404040404','hex') , 1005 , '{"constructor":3,"fields":[]}' ),
    ( 5005 , decode('0505050505050505050505050505050505050505050505050505050505050505','hex') , 1006 , '{"constructor":2,"fields":[]}' ),
    ( 5006 , decode('0606060606060606060606060606060606060606060606060606060606060606','hex') , 1007 , '{"constructor":2,"fields":[]}' ),
    ( 5007 , decode('0707070707070707070707070707070707070707070707070707070707070707','hex') , 1008 , '{"constructor":2,"fields":[]}' );

INSERT INTO redeemer ( id , tx_id , unit_mem , unit_steps , fee , purpose , index , script_hash , redeemer_data_id )
VALUES
    ( 6000 , 1000 , 0 , 0 , 0 , 'reward' , 0 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , 5000 ),
    ( 6001 , 1009 , 0 , 0 , 0 , 'reward' , 0 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , 5001 ),
    ( 6002 , 1003 , 0 , 0 , 0 , 'reward' , 0 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , 5002 ),
    ( 6003 , 1004 , 0 , 0 , 0 , 'reward' , 0 , decode('b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2','hex') , 5003 ),
    ( 6004 , 1005 , 0 , 0 , 0 , 'reward' , 0 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , 5004 ),
    ( 6005 , 1006 , 0 , 0 , 0 , 'reward' , 0 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , 5005 ),
    ( 6006 , 1007 , 0 , 0 , 0 , 'reward' , 0 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , 5006 ),
    ( 6007 , 1008 , 0 , 0 , 0 , 'reward' , 0 , decode('a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1','hex') , 5007 );
