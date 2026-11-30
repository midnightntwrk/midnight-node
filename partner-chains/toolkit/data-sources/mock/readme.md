# Partner Chains Mock Data Sources

This module provides mocks of data sources required by Partner Chains features.

It serves a set of hardcoded incoming transactions and configurable candidates data.
Other functionality is not provided yet.

The Midnight node reads the candidates data file from the `mock_registrations_file` config
value (`MOCK_REGISTRATIONS_FILE` in the environment); the `dev` preset uses [res/mock-bridge-data/default-registrations.json](../../../../res/mock-bridge-data/default-registrations.json).
This file should contain a JSON array, which every item is an object, that contains all the data required to choose committee.
If there are N items in the list, the item with index `epoch_number mod N` defines the response for the requests for the `epoch_number`.
