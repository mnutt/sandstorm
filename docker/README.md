# Build and run Sandstorm on Linux x86-64

From a Git checkout, run these commands at the repository root. The helper
initializes missing submodules before sending the source to the builder.
Existing submodule checkouts are left alone. Build dependencies, Meteor
packages, MongoDB and npm audits require network access during the build.

```sh
docker/build --target development -t sandstorm-dev
docker/build -t sandstorm-local
```

For Podman, prefix both commands with `CONTAINER_ENGINE=podman`. Use
`--build-arg PARALLEL=2` to lower the default of four compiler jobs.
With submodules already initialized, the equivalent Docker command for the
default image is `docker build -f docker/Dockerfile -t sandstorm-local .`.

- **development** opens a non-root Bash shell in `/src`. It includes the
  toolchain, Meteor and its Node/npm, the source tree, native tests, npm
  test dependencies, Chrome, ChromeDriver and test apps.
- **runtime** is the default. It copies the result of `make fast` from the
  shared build stage into a fresh Debian image. The launcher binds port
  6080 in the container and uses `http://sandstorm.localhost:16082` externally.
  Use a fresh volume. It assumes MongoDB 7 and disables self-updates.
  Development accounts are off.

## Test offline

Ekam runs native tests during compilation. To rerun the Sandstorm C++ tests
without network access in the development image, use

```sh
docker run --rm --network none --cap-drop=ALL --security-opt=no-new-privileges \
  sandstorm-dev docker/test-native
```

For an interactive shell, replace `--rm` with `--rm -it` and omit
`docker/test-native`. A fresh `make fast` still performs network requests.

The basic browser suite installs the built tarball and starts its own
server inside a disposable container. Use the runtime options for procfs
and map the local test hostname to loopback. Generate the profile under Runtime setup first. For rootless Podman, run

```sh
podman run --rm --init --network=none --add-host=local.sandstorm.org:127.0.0.1 \
  --cap-drop=ALL --security-opt=no-new-privileges \
  --security-opt=seccomp="$PWD/build/sandstorm-seccomp.json" \
  '--security-opt=unmask=/proc/*' \
  -e npm_config_offline=true -e TESTCASE=tests/basic.js \
  localhost/sandstorm-dev tests/run-local.sh sandstorm-0-fast.tar.xz test-app.spk
```

For Docker, substitute `docker`, `--security-opt=systempaths=unconfined`
and the Docker image name. Other test suites may require additional services or network access.

## Runtime setup

Keep the port on loopback. Generate the profile with curl and jq.
This pins the upstream Moby baseline used in testing. Review it against your Engine version
before deploying.

```sh
mkdir -p build
curl -fsSL https://raw.githubusercontent.com/moby/moby/4a555486e7a70eed2330c516d68953c5a9898b34/vendor/github.com/moby/profiles/seccomp/default.json -o build/moby-default.json &&
echo '6416b47770785a41ac59073cdc77d9fe98517df2799dc83ef207e622de3053f6  build/moby-default.json' | sha256sum -c - &&
jq -f docker/seccomp.jq build/moby-default.json > build/sandstorm-seccomp.json
```

For [rootless Docker](https://docs.docker.com/engine/security/rootless/), try

```sh
docker run -d --init --name sandstorm-local --stop-timeout 30 \
  --cap-drop=ALL --security-opt=no-new-privileges \
  --security-opt=seccomp="$PWD/build/sandstorm-seccomp.json" \
  --security-opt=systempaths=unconfined \
  -p 127.0.0.1:16082:6080 -v sandstorm-data:/opt/sandstorm/var sandstorm-local
```

For rootless Podman, use

```sh
podman run -d --init --name sandstorm-local --stop-timeout 30 \
  --cap-drop=ALL --security-opt=no-new-privileges \
  --security-opt=seccomp="$PWD/build/sandstorm-seccomp.json" \
  '--security-opt=unmask=/proc/*' \
  -p 127.0.0.1:16082:6080 -v sandstorm-data:/opt/sandstorm/var localhost/sandstorm-local
```

Wait for initial migrations, then open http://sandstorm.localhost:16082/apps
or check with

```sh
curl -fsS http://sandstorm.localhost:16082/apps | grep -q __meteor_runtime_config__
```

Use `docker logs sandstorm-local` for startup errors and
`docker exec sandstorm-local ./sandstorm admin-token` for initial setup.
Substitute `podman` as appropriate. Keep `--init` so the daemon gets reaped
and the entrypoint can detect its exit. Stop with `docker stop sandstorm-local`.
Allow first-time MongoDB initialization to finish before stopping.

## Why the runtime options matter

- The non-root path in [run-bundle.c++](../src/sandstorm/run-bundle.c++)
  creates user and PID namespaces, clones a server monitor, mounts a fresh
  procfs and switches roots. [Docker's default seccomp profile](https://docs.docker.com/engine/security/seccomp/)
  restricts these calls. The adjustment permits the monitor's specific clone
  flags and six syscalls, including hostname operations for the
  [grain supervisor](../src/sandstorm/supervisor.c++). Kernel permission
  checks still apply. No host devices or Docker socket are passed through.
- With masked procfs paths the nested procfs mount failed with EPERM even
  after the syscall filter permitted mounts. Docker's
  [systempaths option](https://github.com/moby/buildkit/blob/master/docs/rootless.md)
  relaxes more protections than the Podman option. This exposes additional
  kernel interfaces. Prefer a rootless engine on an isolated development host.
  Neither command requires privileged mode or added capabilities.
- [AppArmor](https://docs.docker.com/engine/security/apparmor/) or host
  user namespace restrictions can independently block mounts or namespace
  creation. Check audit logs on those hosts. A tailored host profile may be
  necessary. If default container policies are mandatory, use a VM for now.
