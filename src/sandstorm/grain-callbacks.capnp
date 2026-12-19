@0xeffa1bf32dad439b;
$import "/capnp/c++.capnp".namespace("sandstorm");

# The backend supplies the grain ID, never the application.
interface GrainCallbacks {
  restoreDriver @0 (grainId :Text, token :Data) -> (cap :Capability);

  dropDriver @1 (grainId :Text, token :Data);

  getIdentityId @2 (grainId :Text, identity :import "identity.capnp".Identity) -> (id :Data);
  # Called by the grain-bound backend core with the presented capability.

  makeObjectToken @3 (grainId :Text, ref :import "supervisor.capnp".SupervisorObjectId,
                      owner :import "supervisor.capnp".ApiTokenOwner,
                      requirements :List(import "supervisor.capnp".MembraneRequirement)) -> (token :Data);

  wakeLocks @4 (grainId :Text) -> (registrar :import "supervisor.capnp".WakeLockRegistrar);

  reportGrainSize @5 (grainId :Text, bytes :UInt64);

  backgroundActivity @6 (grainId :Text, event :import "activity.capnp".ActivityEvent, generation :UInt32,
                         view :import "grain.capnp".UiView);

  schedule @7 (grainId :Text, job :import "grain.capnp".ScheduledJob);

  admitNotificationHandle @9 (claim :Data) -> (handle :import "supervisor.capnp".PersistentHandle);
  # The driver validates and spends the requester-sealed grant before assuming dismissal ownership.

  claimedNotificationHandle @8 (saveTemplate :Data) -> (handle :import "supervisor.capnp".PersistentHandle);
  # The trusted shell supplies the validated claim template. The backend driver connection
  # carries the resulting handle independently of the claiming web session.
}
