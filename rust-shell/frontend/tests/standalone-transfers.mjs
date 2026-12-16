// Exercise both ends against an isolated HTTP peer. Use the real archive from
// the outgoing transfer to verify that the downloader restores a working grain.
import {execFileSync} from 'node:child_process';
import assert from 'node:assert/strict';
import {once} from 'node:events';
import {createServer} from 'node:http';
import {expect} from '@playwright/test';

export async function verifyTransfers(page, origin, title) {
  const original = page.url();
  const id = new URL(original).pathname.split('/').pop();
  const button = name => page.getByRole('button', {name, exact:true});
  await page.goto(origin + '/grains');
  const initial = page.waitForResponse(res=>res.url()===origin+'/transfers/control',{timeout:10000});
  await button('Transfer grains').click();
  const status = await initial;
  if (!status.ok()) throw new Error('Cannot open transfers: '+status.status()+' '+await status.text());
  // Requests from a stale tab must not act on the current browser account.
  async function control(data, account, credentials='same-origin') {
    return page.evaluate(async ({data,account,credentials}) => {
      const response=await fetch('/transfers/control',{method:'POST',credentials,
        headers:{'Content-Type':'application/json','X-Sandstorm-Account':account}, body:JSON.stringify(data)});
      return response.status;
    }, {data,account,credentials});
  }
  const account = await status.request().headerValue('x-sandstorm-account');
  const offer = {action:'offer',destination:'https://destination.example.test'};
  assert.equal(await control(offer,account,'omit'),403);
  assert.equal(await control(offer,'different-account'),403);
  assert.equal(await control({...offer,destination:'https://destination.example.test/path'},account),400);
  assert.equal(await control({action:'accept',source:offer.destination,token:'invalid'},account),400);
  await expect(page.getByLabel('Destination server')).toBeVisible();
  await page.getByLabel('Destination server').fill('https://destination.example.test');
  await button('Review transfer').click();
  const offered = page.waitForResponse(res=>res.url()===origin+'/transfers/control' && res.request().postDataJSON().action==='offer');
  await page.getByRole('dialog').getByRole('button',{name:'Authorize transfer'}).click();
  const oldId = (await (await offered).json()).id;
  assert.ok(oldId);
  const link = page.getByRole('link',{name:'Continue on destination server'});
  await expect(link).toBeVisible();
  const invitation = new URL(await link.getAttribute('href'));
  assert.equal(invitation.origin,'https://destination.example.test');
  assert.equal(await control(offer,account),400);
  assert.equal(await control({action:'cancel'},'different-account'),403);
  const token = invitation.hash.split(':')[1];
  assert.match(token,/^[a-f0-9]{64}$/);
  const headers = {Authorization:'Bearer ' + token};
  async function remote(method, path, auth = true) {
    return page.evaluate(async ({method,path,headers}) => {
      const response = await fetch(path,{method,headers,credentials:'omit'});
      return {status:response.status, data:response.headers.get('Content-Type')?.includes('json') ? await response.json() : null};
    },{method,path,headers:auth ? headers : {}});
  }
  assert.equal((await remote('GET','/transfers/list',false)).status,403);
  const list = await remote('GET','/transfers/list');
  assert.equal(list.status,200);
  assert.equal(list.data.isSansdtormTransferList,true);
  const grain = list.data.grains.find(g=>g._id===id);
  assert.equal(grain.title,title);
  assert.equal((await remote('POST','/transfers/prepare/unknown')).status,403);
  const prepared = await remote('POST','/transfers/prepare/'+id);
  assert.equal(prepared.status,200);
  const path = '/downloadBackup/'+prepared.data.fileToken;
  assert.equal((await remote('HEAD',path,false)).status,405);
  const archive = await page.evaluate(async path=>{
    const response = await fetch(path,{credentials:'omit'});
    if (!response.ok) throw new Error('Expected a transfer archive.');
    return Array.from(new Uint8Array(await response.arrayBuffer()));
  },path);
  assert.equal((await remote('GET',path,false)).status,403);
  await button('Revoke access').click();
  await expect(button('Review transfer')).toBeVisible();
  assert.equal((await remote('GET','/transfers/list')).status,403);

  console.log('Verified source authorization and one-use backup delivery.');
  let attempts=0, downloads=0, revocations=0;
  const server=createServer((req,res)=>{
    if (req.url==='/downloadBackup/expired') return res.writeHead(403).end();
    if (req.url==='/downloadBackup/fixture') {
      if (++downloads === 1) return res.writeHead(425).end();
      res.writeHead(200,{'Content-Type':'application/zip'}).end(Buffer.from(archive));
      return;
    }
    if (req.headers.authorization!==headers.Authorization) return res.writeHead(403).end();
    if (req.url==='/transfers/list') {
      res.end(JSON.stringify({isSansdtormTransferList:true,grains:[grain,{...grain,_id:'another',title:'Second grain'}]}));
    } else if (req.url==='/transfers/prepare/'+id && req.method==='POST') {
      res.end(JSON.stringify({fileToken:++attempts === 1 ? 'expired' : 'fixture'}));
    } else if (req.url==='/transfers/prepare/another') {
      // Leave the response pending until the client pauses the queue.
      res.writeHead(200);
      res.flushHeaders();
    } else if (req.url==='/transfers/cancel' && req.method==='DELETE') {
      if (++revocations===1) return res.writeHead(503).end();
      res.end();
    } else res.writeHead(404).end();
  });
  server.listen(0,'127.0.0.1');
  try {
    await once(server,'listening');
    const peer='http://127.0.0.1:'+server.address().port;
    await page.goto(origin+'/grains');
    await page.goto(origin+'/transfers#initiate:'+token+':'+peer);
    await expect(button('Review grains')).toBeVisible();
    await button('Review grains').click();
    await expect(button('Deselect all')).toBeVisible();
    assert.equal(await control({action:'cancel',transferId:oldId},account),400);
    assert.equal(await control({action:'start'},account),400);
    await button('Deselect all').click();
    const first=page.getByRole('checkbox',{name:title});
    await expect(first).not.toBeChecked();
    await first.check();
    await expect(button('Copy selected grains')).toBeEnabled();
    await button('Copy selected grains').click();
    await expect(page.getByRole('alert')).toContainText('403',{timeout:15000});
    await button('Clear errors').click();
    await expect(page.getByRole('checkbox',{name:'Second grain'})).not.toBeChecked();
    await button('Select all').click();
    await button('Copy selected grains').click();
    const copied = page.getByRole('listitem').filter({hasText:'Copied'}).getByRole('link',{name:title});
    await expect(copied).toBeVisible({timeout:60000});
    const restored = await copied.getAttribute('href');
    assert.notEqual(origin+restored,original);
    assert.equal(attempts,2);
    assert.equal(downloads,2);
    // The second selected grain starts automatically after the first restore.
    await expect(page.getByText('Copying…',{exact:true})).toBeVisible({timeout:10000});
    await button('Pause transfer').click();
    await expect(button('Copy selected grains')).toBeEnabled({timeout:10000});
    await expect(page.getByRole('alert')).toHaveCount(0);
    // Discard all worker state. The destination must recover the original
    // mapping from MongoDB without issuing another backup request.
    await page.goto('about:blank');
    const instance = process.env.SANDSTORM_TEST_CONTROL;
    execFileSync(instance,['stop']);
    execFileSync(instance,['start']);
    await expect.poll(async () => {
      try { return (await page.goto(origin+'/auth/options',{timeout:3000})).ok(); }
      catch { return false; }
    },{timeout:30000}).toBe(true);
    await page.goto(origin+'/transfers');
    await expect(copied).toHaveAttribute('href',restored);
    await expect(button('Copy selected grains')).toBeEnabled();
    await button('Cancel transfer').click();
    await expect(page.getByRole('alert')).toContainText('Could not confirm revocation');
    await page.reload();
    await expect(button('Retry revocation')).toBeEnabled();
    await expect(button('Copy selected grains')).toHaveCount(0);
    await button('Retry revocation').click();
    await expect(button('Review transfer')).toBeVisible();
    assert.equal(revocations,2);
    assert.equal(attempts,2);
    await page.goto(origin+restored);
    await expect(page.frameLocator('.frame-stage iframe:visible').getByRole('heading',{name:'Test Two'})).toBeVisible({timeout:60000});
    console.log('Verified transfer authorization, backup delivery, selection, retry, restore and revocation.');
  } finally {
    server.closeAllConnections();
    await new Promise(resolve=>server.close(resolve));
  }
}
