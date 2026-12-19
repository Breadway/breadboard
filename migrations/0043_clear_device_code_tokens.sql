-- Device codes no longer store the minted bearer token in plaintext: the token
-- is minted only when the CLI polls the approved code. Clear any handoff token
-- left in the column by an older server.

UPDATE device_codes SET token = NULL;
