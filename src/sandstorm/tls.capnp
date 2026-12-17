@0xd4a6127b2bc6cd83;
$import "/capnp/c++.capnp".namespace("sandstorm");

using Router = import "backend.capnp".GatewayRouter;

interface TlsKeySource {
  # Private gateway bootstrap, available only on the mode-0600 Unix socket.
  # Never expose this capability through the browser shell.
  appRouter @1 (legacy :Router) -> (router :Router);
  # The returned capability implements openUiSession for native app tickets.

  restoreDriver @2 (grainId :Text, token :Data) -> (cap :Capability, requiresLegacyDriver :Bool);
  # True only for a recognized legacy driver. Authorization errors fail the call.

  dropDriver @3 (grainId :Text, token :Data);

  getIdentityId @4 (grainId :Text, identity :import "identity.capnp".Identity) -> (id :Data);
  # Called by the grain-bound backend core with the presented capability.

  makeObjectToken @5 (grainId :Text, ref :import "supervisor.capnp".SupervisorObjectId,
                      owner :import "supervisor.capnp".ApiTokenOwner,
                      requirements :List(import "supervisor.capnp".MembraneRequirement)) -> (token :Data);

  wakeLocks @6 (grainId :Text) -> (registrar :import "supervisor.capnp".WakeLockRegistrar);

  reportGrainSize @7 (grainId :Text, bytes :UInt64);

  backgroundActivity @8 (grainId :Text, event :import "activity.capnp".ActivityEvent, generation :UInt32,
                         view :import "grain.capnp".UiView);

  schedule @9 (grainId :Text, job :import "grain.capnp".ScheduledJob);

  admitNotificationHandle @11 (claim :Data) -> (handle :import "supervisor.capnp".PersistentHandle);
  # The driver validates and spends the requester-sealed grant before assuming dismissal ownership.

  claimedNotificationHandle @10 (saveTemplate :Data) -> (handle :import "supervisor.capnp".PersistentHandle);
  # The trusted shell supplies the validated claim template. The backend driver connection
  # carries the resulting handle independently of the claiming web session.

  watch @0 (after :Text) -> (version :Text, key :Text, certChain :Text);
  # Empty after returns the current state; otherwise wait for a material change.
  # Empty key means explicitly removed keys. Database errors fail the call, and
  # must not clear the gateway's last known keys. Cancellation ends observation.
}
