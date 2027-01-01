#toolkit
# Download runtime metadata once per runtime version when fetching blocks

A fetch worker started up to 100 block requests at once. Until the first one had cached the
runtime metadata, every request downloaded its own copy, which could stall the connection
on a fresh start or after a runtime upgrade. Workers now cache the metadata for both ends of
a batch before fetching the rest.

PR: https://github.com/midnightntwrk/midnight-node/pull/2666
Issue: https://github.com/midnightntwrk/midnight-node/issues/2467
