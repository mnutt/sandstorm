import assert from 'node:assert/strict';
import { test } from 'node:test';
import { chromium, expect } from '@playwright/test';
import { shellBinary, start, stop } from './harness.mjs';

test('sidebar preference survives reloads; navigation stays pinned while content scrolls', { timeout: 60000 }, async () => {
  let browser, server;
  try {
    const running = await start(shellBinary, [], {
      RUST_SHELL_ADDR: '127.0.0.1:0', RUST_SHELL_FIXTURE_SOCKET: '',
    }, /Rust shell: (http:\/\/\S+)/);
    server = running.child;
    browser = await chromium.launch({ executablePath: process.env.CHROMIUM || '/usr/bin/chromium', headless: true });
    const page = await browser.newPage({viewport:{width:1280,height:720}});
    const errors = [];
    page.on('pageerror', error => errors.push(error.message));
    const ready = () => page.getByRole('status').filter({hasText:/^ready$/}).waitFor();
    await page.goto(running.match[1]);
    await ready();
    const sidebar = page.getByRole('complementary', {name:'Shell navigation'});
    async function checkIconAlignment() {
      const desktop = page.viewportSize().width > 600;
      const logo = page.locator('.brand-logo');
      await expect(logo).toHaveCSS('margin-right', desktop ? '-6px' : '0px');
      await expect(logo).toHaveCSS('margin-top', desktop ? '-4px' : '0px');
      const box = await logo.boundingBox();
      assert.equal(box.x, desktop ? 12 : 8);
      for (const name of ['Apps','Grains']) {
        const icon = await sidebar.getByRole('link',{name,exact:true}).locator('svg').boundingBox();
        assert.equal(icon.x + icon.width / 2, 22, name);
      }
    }
    await checkIconAlignment();
    const layout = page.locator('.shell-layout');
    const wordmark = page.locator('.wordmark');
    const home = page.getByRole('link',{name:'Sandstorm',exact:true});
    await expect(wordmark).toBeVisible();
    async function checkTransition(button, property) {
      await page.evaluate(property => {
        window.wordmarkTransition = new Promise(resolve => {
          document.querySelector('.wordmark').addEventListener('transitionend', event => {
            if (event.propertyName === 'transform') resolve(event.elapsedTime);
          });
        });
        window.sidebarTransition = new Promise(resolve => {
          function ended(event) {
            if (event.propertyName !== property) return;
            document.removeEventListener('transitionend', ended);
            resolve(event.elapsedTime);
          }
          document.addEventListener('transitionend', ended);
        });
      }, property);
      await page.getByRole('button', {name:button, exact:true}).click();
      const [seconds, slide] = await page.evaluate(() => Promise.all([window.sidebarTransition, window.wordmarkTransition]));
      assert.equal(slide, seconds);
      assert.ok(seconds > 0 && seconds <= 0.1);
    }
    const expandedWidth = (await sidebar.boundingBox()).width;
    await checkTransition('Collapse sidebar', 'grid-template-columns');
    await expect(wordmark).toBeHidden();
    await expect(home).toHaveAttribute('href','/grains');
    await expect(page.getByRole('button', {name:'Expand sidebar',exact:true})).toHaveAttribute('aria-expanded','false');
    await expect(sidebar).toHaveCSS('width','44px');
    await checkIconAlignment();
    await expect(sidebar.getByRole('link',{name:'Apps',exact:true})).toBeVisible();
    await page.reload();
    await ready();
    await expect(page.getByRole('button', {name:'Expand sidebar',exact:true})).toBeVisible();
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-collapsed.png',fullPage:true});
    await sidebar.getByRole('link',{name:'Apps',exact:true}).click();
    await expect(sidebar.getByRole('link',{name:'Apps',exact:true})).toHaveAttribute('aria-current','page');
    await page.getByRole('button', {name:'Expand sidebar',exact:true}).click();
    await page.reload();
    await expect(page.getByRole('button', {name:'Collapse sidebar',exact:true})).toBeVisible();
    assert.equal((await sidebar.boundingBox()).width, expandedWidth);
    await page.getByRole('link',{name:'Notifications',exact:true}).click();
    await ready();
    for (let i=0;i<12;++i) {
      await page.getByRole('button',{name:'Add test notification'}).click();
      await expect(page.locator('.notification-item')).toHaveCount(i+2);
    }
    await page.evaluate(() => scrollTo(0,400));
    await expect.poll(() => page.evaluate(() => scrollY)).toBeGreaterThan(100);
    assert.equal(Math.round((await page.locator('header').boundingBox()).y),0);
    assert.equal(Math.round((await sidebar.boundingBox()).y),Math.round((await page.locator('header').boundingBox()).height));
    const account = page.getByRole('button',{name:'Account: Fixture mode',exact:true});
    await account.click();
    const menu = page.locator('.account-menu');
    await expect(menu).toBeVisible();
    await expect.poll(async () => (await menu.boundingBox()).y).toBeLessThan(60);
    const bounds = await menu.boundingBox();
    assert.ok(bounds.y >= (await account.boundingBox()).height);
    assert.ok(bounds.y + bounds.height <= 720);
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-account.png'});
    await page.keyboard.press('Escape');
    await expect(account).toBeFocused();
    await page.screenshot({path:'/tmp/sandstorm-rust-ui-sticky.png'});
    for (const width of [390,320]) {
      await page.setViewportSize({width,height:844});
      await checkIconAlignment();
      await page.evaluate(() => scrollTo(0,300));
      await expect.poll(() => page.evaluate(() => scrollY)).toBeGreaterThan(100);
      assert.equal(Math.round((await page.locator('header').boundingBox()).y),0);
      assert.equal(Math.round((await sidebar.boundingBox()).y),Math.round((await page.locator('header').boundingBox()).height));
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth),true);
    }
    await page.getByRole('button', {name:'Collapse sidebar',exact:true}).click();
    await expect(sidebar).toHaveCSS('width','44px');
    await checkIconAlignment();
    await page.reload();
    await ready();
    await expect(sidebar).toHaveCSS('width','44px');
    await checkIconAlignment();
    await checkTransition('Expand sidebar', 'width');
    await expect(wordmark).toBeVisible();
    await expect(sidebar).toHaveCSS('width','208px');
    await page.emulateMedia({reducedMotion:'reduce'});
    await expect(sidebar).toHaveCSS('transition-duration','0s');
    await expect(wordmark).toHaveCSS('transition-duration','0s');
    await page.getByRole('button',{name:'Collapse sidebar',exact:true}).click();
    assert.equal((await sidebar.boundingBox()).width,44);
    await expect(wordmark).toBeHidden();
    await page.setViewportSize({width:1280,height:720});
    await expect(layout).toHaveCSS('transition-duration','0s');
    await page.getByRole('button',{name:'Expand sidebar',exact:true}).click();
    assert.equal((await sidebar.boundingBox()).width,expandedWidth);
    // Storage refusal must not break the shell or the in-memory toggle.
    const restricted = await browser.newPage();
    await restricted.addInitScript(() => {
      Storage.prototype.getItem = () => { throw new DOMException('Blocked','SecurityError'); };
      Storage.prototype.setItem = () => { throw new DOMException('Blocked','SecurityError'); };
    });
    await restricted.goto(running.match[1]);
    await restricted.getByRole('button', {name:'Collapse sidebar',exact:true}).click();
    await expect(restricted.getByRole('button', {name:'Expand sidebar',exact:true})).toBeVisible();
    await restricted.close();
    assert.deepEqual(errors,[]);
  } finally { await browser?.close(); await stop(server); }
});
