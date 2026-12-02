// A follow-up read or authorization check after a completed write cannot turn
// that write into an apparent policy rejection. Hide its result after revocation
// while preserving an uncertain outcome for the caller; never replay the write.
export async function confirmMutation(read) {
  try {
    return await read();
  } catch {
    throw Object.assign(new Error("Could not confirm the completed operation. Check its current state before trying again."), {status:500});
  }
}

// Only the operation that knows when it first publishes state can certify a
// correctable rejection. Transport errors never carry that certification.
export async function selectionResult(operation) {
  let publishing = false;
  try {
    return await operation(() => { publishing = true; });
  } catch (error) {
    const code = error?.error ?? error?.status;
    if (!publishing && [400, 403, 404, 413, 422].includes(code)) {
      return {status:'rejected', code, message:error.reason || error.message};
    }
    throw error;
  }
}
