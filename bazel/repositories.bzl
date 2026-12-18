"""Locate the Node SDK for the project Meteor release."""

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
