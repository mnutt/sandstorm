"""Exercise the committed build graph in a disposable checkout. Run from the repo root."""

from pathlib import Path
import os
import shutil
import subprocess
import tempfile


def check(condition, message):
    if not condition:
        raise RuntimeError(message)


def exercise(root):
    def run(*args, fails=False):
        print("+", *args, flush=True)
        result = subprocess.run(args, cwd=root, stdout=subprocess.PIPE,
                                stderr=subprocess.STDOUT, text=True)
        check(bool(result.returncode) == fails, result.stdout)
        return result.stdout

    def build(*targets):
        return run("cmake", "--build", "--preset", "dev", "--target", *targets)

    out = root / "build/dev"
    run("cmake", "--preset", "dev")
    targets = ("all", "package-fast", "test-app-spk", "meteor-testapp-spk")
    build(*targets)
    run("ctest", "--preset", "dev", "--no-tests=error")
    for app in ("test-app", "meteor-testapp"):
        run(out / "bin/spk", "verify", out / f"packages/{app}.spk")
    repeat = build(*targets)
    check("no work to do" in repeat, repeat)

    # A stub Meteor entry point loads the real native addon without starting a server.
    probe = out / "probe.cjs"
    probe.write_text('require(process.env.SANDSTORM_NODE_MODULES_DIR + "/capnp.js");')
    node = Path(run("./find-meteor-dev-bundle.sh").strip()) / "bin/node"
    run("env", f"SANDSTORM_NODE_MODULES_DIR={out}/stage/node_modules", node, "meteor-bundle-main.js", probe)

    (root / "src/sandstorm/run-bundle.c++").touch()
    rebuild = build("bundle")
    check("Assembling the Sandstorm bundle" in rebuild and "Building Meteor shell" not in rebuild, rebuild)
    html = root / "src/sandstorm/sandstorm-http-bridge-request.html"
    html.write_text(html.read_text() + "\n<!-- build graph probe -->\n")
    rebuild = build("sandstorm_schemas")
    check("Generating Sandstorm schemas" in rebuild, rebuild)
    (root / "src/sandstorm/grain.capnp").touch()
    check("Generating Sandstorm schemas" in build("sandstorm_schemas"), "Ignored schema edit")
    check("no work to do" in build("sandstorm_schemas"), "Schemas rebuilt without edits")

    # Adding, moving and removing public files must change the produced bundle.
    asset = root / "shell/public/cmake-probe.txt"
    asset.write_text("probe")
    for name in ("cmake-probe.txt", "cmake-renamed.txt", None):
        if name is None:
            asset.unlink()
        elif name != asset.name:
            asset = asset.rename(asset.with_name(name))
        rebuild = build("shell-build")
        check("Building Meteor shell" in rebuild, rebuild)
        manifest = (out / "shell-build/bundle/programs/web.browser/program.json").read_text()
        for candidate in ("cmake-probe.txt", "cmake-renamed.txt"):
            check((candidate in manifest) == (name == candidate), candidate)

    addon = out / "stage/node_modules/capnp.node"
    addon.unlink()
    build("stage-native")
    check(addon.is_file(), "Missing staged addon")
    shutil.rmtree(root / "shell/node_modules")
    build("shell-env")
    check((root / "shell/node_modules/.cmake-installed").is_file(), "Missing npm tree")

    # Exercise overrides without changing the dependency tree used by the dev preset.
    local = root / "local-sodium"
    shutil.copytree(out / "_deps/libsodium-src", local, symlinks=True)
    override = f"-DFETCHCONTENT_SOURCE_DIR_LIBSODIUM={local}"
    run("cmake", "--preset", "release", "-DBUILD_TESTING=OFF", override)
    release = ("cmake", "--build", "--preset", "release", "--target", "sandstorm_libsodium_external")
    run(*release)
    archive, = (root / "build/release/_deps").glob("sodium-*/src/libsodium/.libs/libsodium.a")
    before = archive.stat().st_mtime_ns
    (local / "src/libsodium/randombytes/randombytes.c").touch()
    run(*release)
    check(archive.stat().st_mtime_ns > before, "Ignored local libsodium edit")
    official = ("cmake", "--preset", "release", "-DSANDSTORM_OFFICIAL_RELEASE=ON")
    check("require native tests" in run(*official, fails=True), "Testing disabled")
    check("Local dependency override" in run(*official, "-DBUILD_TESTING=ON", fails=True),
          "Accepted a local dependency")
    run(*official, "-B", "build/isolated-release", "-DBUILD_TESTING=ON")
    tests = run("ctest", "--test-dir", "build/isolated-release", "-N")
    check("sandstorm/util" in tests and "node-capnp" in tests, tests)


if __name__ == "__main__":
    os.environ.setdefault("CMAKE_BUILD_PARALLEL_LEVEL", "8")
    with tempfile.TemporaryDirectory(prefix="sandstorm-cmake-") as tmp:
        root = Path(tmp)
        with subprocess.Popen(["git", "archive", "HEAD"], stdout=subprocess.PIPE) as archive:
            subprocess.run(["tar", "-xf", "-", "-C", root], stdin=archive.stdout, check=True)
            check(archive.wait() == 0, "git archive failed")
        for cache in ("build/downloads", "build/toolchains"):
            if Path(cache).is_dir():
                shutil.copytree(cache, root / cache, symlinks=True)
        exercise(root)
        print("Build regression checks passed.")
