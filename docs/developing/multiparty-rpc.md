# Direct gateway sessions with Cap’n Proto v2

Set `USE_MULTIPARTY_RPC=true` in `sandstorm.conf` and restart Sandstorm to try
the experimental route. The default is off. Remove the setting and restart to
return to the original route. The backend queries `Supervisor.keepAlive()` on
each new control connection, including after a backend restart. A supervisor
advertises direct support only when it has opened the separate gateway listener.
Older supervisors return the default value of false and continue to use the proxy.

## Which calls move

The gateway asks the backend for a session. The backend forwards that request
to the shell. The shell creates a session, attaches its revocation observer
with `addRequirements()`, and returns the supervisor-hosted capability over the
same two-party connection. Cap’n Proto can recognize this returning reference
at the backend. The shell continues to own the observer.

The two paths for subsequent calls are

```
default    gateway -> backend -> supervisor membrane -> app
direct     gateway -----------> supervisor membrane -> app
```

The backend can only introduce a gateway to a capability it imported on a
participating supervisor connection. This includes eligible UI and API sessions.
Shell-hosted sessions and other locally implemented wrappers keep their existing
routes. No grain-to-grain introductions are enabled. The supervisor still sees
calls, tracks activity and applies revocation and persistence rules. Both the
app and Node continue using their existing two-party protocols.

## Transport and lifecycle

Each participating process uses a single `LocalRpc` RPC system for the relevant
sockets. Each socket reuses Cap’n Proto’s buffered two-party message transport.
Sharing the outer RPC system lets it recognize the connection that hosts an
import when exporting that capability to a different peer.

1. The backend sends a Provide to the supervisor and gives the gateway a contact
   containing the grain ID, backend connection ID and a fresh 128-bit token.
2. On use, the gateway opens the grain’s separate Unix socket named `gateway`.
   It reuses this connection for other handoffs from the same supervisor instance.
   The direct socket exposes no bootstrap capability. Only the original `socket`
   connection participates in setting the supervisor’s core callback.
3. The supervisor matches the gateway’s Accept to the Provide by token, in
   either arrival order. Cap’n Proto handles pipelined calls and ordering during
   the transition. An early call can still traverse the backend.
4. Dropping the provision releases the rendezvous. A canceled pending Accept
   releases its waiter. If a replacement supervisor receives an Accept intended
   for its predecessor, the unmatched wait expires after 10 seconds.

Concurrent introductions share a pending connect. A connection attempt has its
own 10-second deadline, since a stalled connect never reaches the supervisor's
Accept handler. A peer leaves the cache before it drains pending writes. A late
destructor cannot remove its replacement.

The gateway retires a direct link after 60 seconds with no calls or capabilities
held in either direction. Reuse cancels this timer. An open session keeps its link
active even if the user has stopped making requests.

A failed direct call can surface as a disconnect. The transport does not replay
an in-flight request. The gateway still depends on its backend control connection
and exits on backend disconnect. A direct route adds a listener at the supervisor
and a connected socket at each end while the link is open.

## Verification

Run `make tmp/.ekam-run` and then `tmp/sandstorm/local-rpc-test` to repeat just
the handoff tests. They use separate RPC systems and a two-party shell stand-in.
They cut the gateway’s proxy socket after resolution and check that the direct
session still serves requests and response-stream callbacks, then revoke it.
The tests also check revocation during handoff, legacy negotiation, supervisor
replacement, failed and concurrent connections, draining writes and idle expiry.

To exercise the Meteor shell and gateway with a browser, run
`USE_MULTIPARTY_RPC=true TESTCASE="apps/powerbox.js Test Powerbox" make test`.
The test server uses the default route when the variable is unset.

For a running instance, compare an identical workload with the setting off and
on, using fresh supervisors. Inspect Unix sockets with `ss -xnp` and look for the
connected `gateway` endpoint in the grain directory. Separate first-session
latency from repeated requests, and measure CPU in the backend, gateway and
supervisor as well as client latency. Local RPC timings alone cannot predict
browser performance.
