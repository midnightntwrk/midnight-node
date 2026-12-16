#security #node #ledger
# Cap a decoded transaction's contract actions before copying them

`get_decoded_transaction` copied every contract action of a transaction before
applying its `max_items` cap. Identical actions share storage nodes, so a
payload of a few KB can hold millions of them, and decoding it took seconds and
gigabytes before it was refused as `TransactionTooLarge`. The action count is
now read from the intents and checked first.

The same transactions are refused with the same error as before. Node-only
change, not part of consensus.
