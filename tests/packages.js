"use strict";

const { expect, test } = require("@playwright/test");
const { execFile } = require("node:child_process");
const { createHash } = require("node:crypto");
const fs = require("node:fs");
const path = require("node:path");
const { promisify } = require("node:util");
const { long_wait } = require("./utils");

const download = promisify(execFile);

async function packageId(file) {
  const hash = createHash("sha256");
  for await (const chunk of fs.createReadStream(file)) hash.update(chunk);
  return hash.digest("hex").slice(0, 32);
}

async function cachedPackage(url, id) {
  const dir = process.env.SANDSTORM_TEST_SPK_CACHE;
  fs.mkdirSync(dir, { recursive: true });
  const file = path.join(dir, id + ".spk");
  if (fs.existsSync(file) && (await packageId(file)) === id) return file;

  const tmp = file + "." + process.pid;
  try {
    await download("curl", ["-fsSL", "--retry", "2", "--max-time", "60", "-o", tmp, url]);
    expect(await packageId(tmp), url).toBe(id);
    fs.renameSync(tmp, file);
    return file;
  } finally {
    fs.rmSync(tmp, { force: true });
  }
}

// Playwright clears the output directory for each run. Claim one package at a
// time across workers, then publish its ID only when the install UI is ready.
async function uploadOnce(name, upload, reuse) {
  const root = path.join(test.info().project.outputDir, "packages");
  fs.mkdirSync(root, { recursive: true });
  const dir = path.join(root, name);
  if (fs.mkdirSync(dir, { recursive: true })) {
    let id = "failed";
    try {
      id = await upload();
    } finally {
      fs.writeFileSync(path.join(dir, id), "");
    }
  } else {
    const result = () => fs.readdirSync(dir)[0];
    await expect.poll(result, { timeout: long_wait }).toBeDefined();
    const id = result();
    expect(id, "First upload of " + name + " failed").toMatch(/^[a-f0-9]{32}$/);
    await reuse(id);
  }
}

module.exports = { cachedPackage, uploadOnce };
