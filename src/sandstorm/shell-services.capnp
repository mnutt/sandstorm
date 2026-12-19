@0xd4a6127b2bc6cd83;
$import "/capnp/c++.capnp".namespace("sandstorm");

interface TlsKeySource {
  watch @0 (after :Text) -> (version :Text, key :Text, certChain :Text);
  # Empty after returns the current state; otherwise wait for a material change.
  # Empty key means explicitly removed keys. Database errors fail the call, and
  # must not clear the gateway's last known keys. Cancellation ends observation.
}

# Private bootstrap for the gateway and backend on the mode-0600 Unix socket.
# Never expose this capability through the browser shell.
interface ShellServices extends(TlsKeySource, import "grain-callbacks.capnp".GrainCallbacks) {
  appRouter @0 () -> (router :import "backend.capnp".GatewayRouter);
}
