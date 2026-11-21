@0xd4a6127b2bc6cd83;
$import "/capnp/c++.capnp".namespace("sandstorm");

interface TlsKeySource {
  # Private gateway bootstrap, available only on the mode-0600 Unix socket.
  # Never expose this capability through the browser shell.
  watch @0 (after :Text) -> (version :Text, key :Text, certChain :Text);
  # Empty after returns the current state; otherwise wait for a material change.
  # Empty key means explicitly removed keys. Database errors fail the call, and
  # must not clear the gateway's last known keys. Cancellation ends observation.
}
