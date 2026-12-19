# file(DOWNLOAD) skips the network when the existing file matches.
file(DOWNLOAD "${URL}" "${OUTPUT}" EXPECTED_HASH "SHA256=${SHA256}" TLS_VERIFY ON)
