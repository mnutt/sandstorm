// Match the C++ bridge: default Cap'n Proto message allowance, minus the RPC envelope.
export const RPC_BYTES = (8 * 1024 * 1024 - 256) * 8;
