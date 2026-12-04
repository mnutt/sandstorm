// Browser checks against the disposable standalone-bootstrap installation.
import assert from 'node:assert/strict';
import {execFile} from 'node:child_process';
import {X509Certificate} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {dirname, join} from 'node:path';
import {connect} from 'node:tls';
import {promisify} from 'node:util';
import {expect} from '@playwright/test';

const exec = promisify(execFile);

function servedFingerprint(origin, ca) {
  const url = new URL(origin);
  return new Promise((resolve, reject) => {
    const socket = connect({
      host:'127.0.0.1', port:Number(url.port || 443), servername:url.hostname, ca,
    }, () => {
      resolve(socket.getPeerCertificate().fingerprint256);
      socket.end();
    });
    socket.setTimeout(3000, () => socket.destroy(new Error('TLS probe timed out')));
    socket.once('error', reject);
  });
}

export async function verifyCertificates(page, origin, certificatePath) {
  const directory = dirname(certificatePath);
  const key = join(directory, 'key.pem');
  const original = await readFile(certificatePath);
  // Retain the public key pinned by the bootstrap browser and rotate the leaf.
  const {stdout:pem} = await exec('openssl', [
    'x509', '-in', certificatePath, '-signkey', key, '-days', '3', '-set_serial', '9173',
  ]);
  const rotated = {name:'rotated.pem', mimeType:'application/x-pem-file', buffer:Buffer.from(pem)};
  const token = 'standalone-certificates-fixture-token';
  const sockets = new Set();
  let secretReturned = false;
  let sawProvider = false;
  function checkResponse({payload}) {
    const data = Buffer.from(payload);
    sawProvider ||= data.includes('cloudflare');
    secretReturned ||= data.includes(token) || data.includes('PRIVATE KEY-----');
  }
  function inspect(socket) {
    if (new URL(socket.url()).pathname !== '/rpc') return;
    sockets.add(socket);
    socket.on('framereceived', checkResponse);
  }
  page.on('websocket', inspect);
  const button = name => page.getByRole('button', {name, exact:true});
  const status = text => page.getByRole('status').filter({hasText:text});
  const upload = async (chain, privateKey) => {
    await page.getByLabel('Certificate chain (PEM)').setInputFiles(chain);
    await page.getByLabel('Matching private key (PEM)').setInputFiles(privateKey);
    await button('Upload certificate').click();
  };
  async function verifyActive(bytes) {
    const certificate = new X509Certificate(bytes);
    await expect.poll(async () => {
      try { return await servedFingerprint(origin, bytes); } catch { return ''; }
    }, {timeout:30000}).toBe(certificate.fingerprint256);
    const start = Date.parse(certificate.validFrom);
    const end = Date.parse(certificate.validTo);
    const renewAt = start + Math.floor((end - start) * 2 / 3);
    const dates = await page.evaluate(ms => ms.map(n => new Date(n).toLocaleString()), [end, renewAt]);
    const detail = name => page.getByText(name, {exact:true}).locator('+ dd');
    await expect(detail('Expires')).toHaveText(dates[0], {timeout:30000});
    await expect(detail('Next renewal attempt')).toHaveText(dates[1], {timeout:30000});
  }

  try {
    await page.goto(origin + '/admin/certificates');
    await verifyActive(original);
    await page.getByLabel('Provider', {exact:true}).selectOption('cloudflare');
    const options = page.getByLabel('Provider options (JSON)');
    await options.fill('{}');
    await button('Configure DNS provider').click();
    await expect(page.getByRole('alert')).toContainText('Could not configure the DNS provider');
    await options.fill(JSON.stringify({token}));
    await button('Configure DNS provider').click();
    await expect(status('DNS provider configured.')).toBeVisible();
    await page.reload();
    await expect(page.getByText('Configured provider: Cloudflare', {exact:true})).toBeVisible();
    assert.ok(sawProvider, 'expected the configured provider in the status response');
    await button('Forget DNS provider').click();
    await expect(status('DNS provider forgotten.')).toBeVisible();
    await page.reload();
    await expect(options).toHaveValue('');

    await upload(rotated, key);
    await expect(status('Certificate updated.')).toBeVisible();
    await verifyActive(rotated.buffer);
    await upload(certificatePath, join(directory, 'wrong.pem'));
    await expect(page.getByRole('alert')).toContainText('Certificate installation failed');
    await verifyActive(rotated.buffer);
    await upload(certificatePath, key);
    await expect(status('Certificate updated.')).toBeVisible();
    await page.reload();
    await verifyActive(original);
    assert.equal(secretReturned, false, 'certificate RPC responses must omit key and provider secrets');
  } finally {
    page.off('websocket', inspect);
    for (const socket of sockets) socket.off('framereceived', checkResponse);
  }
}
