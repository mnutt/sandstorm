// node-capnp owns the native Cancelable for each remote promise.
export async function awaitRpc(request, signal) {
  if (!signal) return request;
  function cancel() {
    // The bundled node-capnp cancel() attaches a fulfillment-only cleanup callback
    // to this request. Its rejected child would otherwise go unobserved. Supply
    // the rejection continuation just for that synchronous cleanup registration.
    const then = request.then;
    request.then = (fulfilled, rejected = () => {}) => then.call(request, fulfilled, rejected);
    try {
      request.cancel();
    } finally {
      delete request.then;
    }
  }
  signal.addEventListener("abort", cancel, { once: true });
  try {
    if (signal.aborted) cancel();
    return await request;
  } finally {
    signal.removeEventListener("abort", cancel);
  }
}
