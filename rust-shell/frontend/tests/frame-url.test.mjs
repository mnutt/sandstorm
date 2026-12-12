import assert from 'node:assert/strict';
import { after, test } from 'node:test';
import { createServer } from 'vite';

const vite = await createServer({configFile:false, optimizeDeps:{noDiscovery:true}, server:{middlewareMode:true, hmr:false}});
after(() => vite.close());
const {frameUrl} = await vite.ssrLoadModule('/src/lib/frame-url.ts');
const {appPath} = await vite.ssrLoadModule('/src/lib/router.ts');

test('grain and provider frames require an isolated HTTPS origin', () => {
  const shell = 'https://shell.test';
  const app = 'https://ui.example.test:9443';
  assert.equal(frameUrl(app + '/init?path=%2F', app, shell).origin, app);
  for (const [url, origin] of [
    ['http://localhost/init', 'http://localhost'],
    [shell + '/init', shell],
    [app + '/init', shell],
    ['https://user@ui.example.test:9443/init', app],
  ]) assert.throws(() => frameUrl(url, origin, shell));
});

test('normalized grain paths remain root-relative when reused', () => {
  assert.equal(appPath('/one/../two?query#part'), '/two?query#part');
  for (const path of ['/one/..//example.test', '/%2e//example.test', '/..//example.test']) {
    assert.equal(appPath(path), null);
  }
});

test('local HTTP shell permits isolated local grain frames only', () => {
  const shell = 'http://sandstorm.localhost:6080';
  const app = 'http://ui-abc.sandstorm.localhost:6080';
  assert.equal(frameUrl(app + '/init', app, shell).origin, app);
  for (const origin of [shell, 'http://notlocalhost', 'http://localhost.example.test']) {
    assert.throws(() => frameUrl(origin + '/init', origin, shell));
  }
});
