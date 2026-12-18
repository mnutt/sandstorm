"""Expose the pinned, pre-Bzlmod Cap'n Proto sources and Meteor's Node SDK."""

def _capnp_sources(ctx):
    # The pinned release has WORKSPACE-era BUILD files in these four directories.
    # Keep the submodule untouched and expose the source tree as one package.
    root = ctx.workspace_root.get_child("deps/capnproto/c++/src")
    for directory in ["kj", "kj/compat", "capnp", "capnp/compat"]:
        for entry in root.get_child(directory).readdir():
            if entry.basename not in ["BUILD.bazel", "compat"]:
                ctx.symlink(entry, directory + "/" + entry.basename)
    ctx.symlink(ctx.path(Label("//bazel:capnp.BUILD.bazel")), "BUILD.bazel")

capnp_sources = repository_rule(implementation = _capnp_sources, local = True)

def _meteor_node(ctx):
    script = ctx.workspace_root.get_child("find-meteor-dev-bundle.sh")
    ctx.watch(script)
    ctx.watch(ctx.workspace_root.get_child("shell/.meteor/release"))
    result = ctx.execute([script])
    if result.return_code:
        fail("Cannot find Meteor's Node SDK. Run (cd shell && meteor node --version).\n" + result.stderr)
    bundle = ctx.path(result.stdout.strip())
    ctx.symlink(bundle.get_child("include/node"), "include/node")
    ctx.symlink(bundle.get_child("bin/node"), "node")
    ctx.symlink(ctx.path(Label("//bazel:node.BUILD.bazel")), "BUILD.bazel")

meteor_node = repository_rule(
    implementation = _meteor_node,
    environ = ["HOME", "METEOR_WAREHOUSE_DIR"],
    local = True,
)
