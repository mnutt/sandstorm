import assert from "node:assert/strict";
import { createServer } from "node:http";
import { fetchPackage } from "/imports/server/fetch-package";
import { httpCallAsync } from "/imports/server/http-helpers";
import { Mongo } from "meteor/mongo";
import { SandstormDb, setAppIndexHttpCallForTests } from "/imports/sandstorm-db/db";

const packageId = "b5bb9d8014a0f9b1d61e21e796d78dcc";

describe("Local app sources", function () {
  it("downloads the index and packages from configured local app sources", async function () {
    const paths = [];
    const server = createServer((req, res) => {
      paths.push(req.url);
      if (req.url === "/index/apps/index.json") {
        res.end(JSON.stringify({ apps: [{
          appId: "local", name: "Local", versionNumber: 1, packageId,
        }] }));
      } else {
        res.end("package bytes");
      }
    });
    await new Promise((resolve, reject) => {
      server.on("error", reject).listen(0, "127.0.0.1", resolve);
    });
    try {
      const base = "http://127.0.0.1:" + server.address().port;
      const collections = {
        settings: new Mongo.Collection(null),
        appIndex: new Mongo.Collection(null),
        userActions: new Mongo.Collection(null),
        packages: new Mongo.Collection(null),
      };
      let packageUrl;
      const db = {
        collections,
        getSettingAsync: SandstormDb.prototype.getSettingAsync,
        getAllPreinstalledAppIds: async () => [],
        startInstall: async (id, url) => {
          assert.equal(id, packageId);
          packageUrl = url;
        },
      };
      await collections.userActions.insertAsync({ appId: "local" });
      await collections.settings.insertAsync({ _id: "appUpdatesEnabled", value: true });
      await collections.settings.insertAsync({ _id: "ipBlacklist", value: "127.0.0.0/8" });
      await collections.settings.insertAsync({ _id: "appMarketUrl", value: base });
      await collections.settings.insertAsync({ _id: "appIndexUrl", value: base + "/index/" });
      setAppIndexHttpCallForTests(httpCallAsync);
      await SandstormDb.prototype.updateAppIndex.call(db);
      assert.equal(packageUrl, base + "/index/packages/" + packageId);
      for (const url of [packageUrl, base + "/packages/" + packageId]) {
        const result = await fetchPackage(db, packageId, url, {}, response => response.text());
        assert.equal(result, "package bytes");
      }

      assert.deepEqual(paths, ["/index/apps/index.json", "/index/packages/" + packageId,
        "/packages/" + packageId]);
    } finally {
      setAppIndexHttpCallForTests(undefined);
      server.close();
    }
  });
});
