// Exercise publication through the installed gateway while its supervisor stays alive.
import assert from 'node:assert/strict';
import {execFile} from 'node:child_process';
import {mkdtemp, rm, writeFile} from 'node:fs/promises';
import {basename, join} from 'node:path';
import {promisify} from 'node:util';

export async function checkPublishedFiles(request, origin, www, withdraw, restore) {
  const dir = await mkdtemp(join(www, 'published files '));
  try {
    const directoryUrl = origin + '/' + encodeURIComponent(basename(dir));
    const fileUrl = directoryUrl + '/index.html';
    const content = Buffer.from('Published file fixture\n');
    await writeFile(join(dir, 'index.html'), content);
    await promisify(execFile)('mkfifo', [join(dir, 'pipe')]);

    const get = await request.get(fileUrl);
    assert.equal(get.status(), 200);
    assert.deepEqual(await get.body(), content);
    const head = await request.head(fileUrl);
    assert.equal(head.status(), 200);
    assert.equal(head.headers()['content-length'], String(content.length));
    assert.equal((await head.body()).length, 0);
    const redirect = await request.get(directoryUrl + '?lang=en', {maxRedirects:0});
    assert.equal(redirect.status(), 303);
    assert.equal(new URL(redirect.headers().location, directoryUrl).href, directoryUrl + '/?lang=en');
    assert.equal((await redirect.body()).length, 0);
    const post = await request.post(fileUrl);
    assert.equal(post.status(), 405);
    assert.equal(post.headers().allow, 'GET, HEAD');
    assert.equal((await request.get(directoryUrl + '/pipe', {timeout:5000})).status(), 404);
    assert.equal((await request.get(fileUrl + '/child')).status(), 404);
    await withdraw();
    try {
      assert.equal((await request.get(fileUrl)).status(), 404);
    } finally {
      await restore();
    }
    const restored = await request.get(fileUrl);
    assert.equal(restored.status(), 200);
    assert.deepEqual(await restored.body(), content);
  } finally {
    await rm(dir, {recursive:true,force:true});
  }
}
