import { Meteor } from "meteor/meteor";
import { spawn } from "node:child_process";

// The bridge needs the hooks connection on every start, including when a
// persisted job starts this grain without a browser session.
const hooks = process.env.SANDSTORM && spawn("/bin/app-hooks", [], {
  stdio: ["pipe", "inherit", "inherit"],
});
if (hooks) {
  hooks.on("exit", () => { throw new Error("AppHooks helper exited"); });
}

Meteor.methods({
  getServerRuntime() {
    return process.env.SERVER_RUNTIME;
  },
  schedule(objectId) {
    if (!hooks || typeof objectId !== "string" || !/^[a-zA-Z0-9_-]{1,127}$/.test(objectId)) {
      throw new Meteor.Error(400, "Invalid callback ID.");
    }
    hooks.stdin.write(objectId + "\n");
  },
});
