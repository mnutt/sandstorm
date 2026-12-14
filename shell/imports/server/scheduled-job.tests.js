import assert from "assert";
import { schedulePeriodic } from "/imports/server/scheduled-job";

describe("Periodic scheduling", function () {
  it("reports a failed insert to the caller after saving the callback", async function () {
    const callback = {
      castAs() {
        return { save: async () => ({ sturdyRef: Buffer.from("saved-callback") }) };
      },
    };
    const db = {
      async addPeriodicScheduledJob(grainId, name, token, period) {
        assert.strictEqual(token, "saved-callback");
        assert.strictEqual(period, "hourly");
        throw new Error("insert failed");
      },
    };

    await assert.rejects(
      schedulePeriodic(db, "grain", { defaultText: "job" }, callback, "hourly"),
      /insert failed/);
  });
});
