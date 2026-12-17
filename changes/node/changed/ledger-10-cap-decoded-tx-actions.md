#node #ledger
# Cap decoded ledger 10 transaction actions before copying them

`get_decoded_transaction` for a ledger 10 transaction copied every contract action
before applying `max_items`. Identical actions share storage nodes, so a payload of a
few KB can hold millions of them. The action count is now read from the intents and
checked first, as ledger 9 already does.

PR: https://github.com/midnightntwrk/midnight-node/pull/2645
