// Local ACME CA and DNS-01 validation for the installed standalone shell.
import assert from 'node:assert/strict';
import { createHash, createPublicKey, randomBytes, verify } from 'node:crypto';
import { execFile } from 'node:child_process';
import { readFile, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { promisify } from 'node:util';
const exec = promisify(execFile);
const digest = (value) => createHash('sha256').update(value).digest('base64url');

export function acmeFixture(directory) {
  const awaitingDns = new Set();
  const nonces = new Set(),
    txt = new Set(),
    validated = new Set();
  const names = ['*.local.sandstorm.io', 'local.sandstorm.io'];
  const verifiedNames = new Set();
  let registeredKey,
    certificate,
    orders = 0,
    wrongCertificate = false;
  return {
    txt,
    addVerifiedName(name) {
      names.push(name);
      verifiedNames.add(name);
    },
    rejectNextCertificate() {
      wrongCertificate = true;
    },
    get key() {
      return registeredKey;
    },
    get certificate() {
      return certificate;
    },
    get orders() {
      return orders;
    },
    async handle(req, res, body, origin) {
      const path = req.url;
      const send = (data, status = 200, headers = {}) => {
        const nonce = randomBytes(18).toString('base64url');
        nonces.add(nonce);
        res.writeHead(status, { 'Replay-Nonce': nonce, ...headers });
        res.end(typeof data === 'string' ? data : JSON.stringify(data));
      };
      if (path === '/acme/directory') {
        assert.equal(req.method, 'GET');
        return send({
          newNonce: origin + '/acme/nonce',
          newAccount: origin + '/acme/register',
          newOrder: origin + '/acme/order',
          meta: {termsOfService: origin + '/acme/terms'},
        });
      }
      if (path === '/acme/terms') {
        assert.equal(req.method, 'GET');
        res.writeHead(200, {'Content-Type':'text/plain'});
        res.end('Local test CA terms');
        return;
      }
      if (path === '/acme/nonce') {
        assert.equal(req.method, 'HEAD');
        return send('');
      }
      assert.equal(req.method, 'POST');
      const jws = JSON.parse(body);
      const header = JSON.parse(Buffer.from(jws.protected, 'base64url'));
      assert.equal(header.alg, 'ES256');
      assert.equal(header.url, origin + path);
      assert.ok(nonces.delete(header.nonce));
      if (path !== '/acme/register') assert.equal(header.kid, origin + '/acme/account/1');
      const key = path === '/acme/register' ? header.jwk : registeredKey;
      assert.ok(
        verify(
          'sha256',
          Buffer.from(jws.protected + '.' + jws.payload),
          {
            key: createPublicKey({ key, format: 'jwk' }),
            dsaEncoding: 'ieee-p1363',
          },
          Buffer.from(jws.signature, 'base64url'),
        ),
      );
      const payload = jws.payload && JSON.parse(Buffer.from(jws.payload, 'base64url'));
      const order = {
        status: certificate ? 'valid' : validated.size === names.length ? 'ready' : 'pending',
        authorizations: names.map((_, i) => origin + '/acme/auth/' + i),
        finalize: origin + '/acme/finalize',
        ...(certificate ? { certificate: origin + '/acme/cert' } : {}),
      };
      switch (path) {
        case '/acme/register':
          assert.deepEqual(payload.contact, ['mailto:fixture@example.test']);
          assert.equal(payload.termsOfServiceAgreed, true);
          registeredKey = key;
          return send({ status: 'valid' }, 201, { Location: origin + '/acme/account/1' });
        case '/acme/order':
          assert.deepEqual(
            payload.identifiers,
            names.map((value) => ({ type: 'dns', value })),
          );
          assert.equal(txt.size, 0);
          validated.clear();
          for (const [i,name] of names.entries()) {
            if (verifiedNames.has(name)) validated.add(String(i));
          }
          certificate = undefined;
          orders++;
          return send({ ...order, status: 'pending' }, 201, { Location: origin + '/acme/current' });
        case '/acme/current':
          return send(order);
        case '/acme/finalize': {
          assert.equal(order.status, 'ready');
          const csr = join(directory, 'order.csr');
          await writeFile(csr, Buffer.from(payload.csr, 'base64url'));
          const { stdout } = await exec('openssl', [
            'x509',
            '-req',
            '-inform',
            'DER',
            '-in',
            csr,
            '-CA',
            join(directory, 'recovery-cert.pem'),
            '-CAkey',
            join(directory, 'recovery-key.pem'),
            '-set_serial',
            String(100 + orders),
            '-copy_extensions',
            'copy',
            '-days',
            '30',
          ]);
          certificate = stdout;
          return send({ ...order, status: 'valid', certificate: origin + '/acme/cert' });
        }
        case '/acme/cert': {
          const ca = await readFile(join(directory, 'recovery-cert.pem'), 'utf8');
          return send(wrongCertificate ? ca : certificate + ca);
        }
      }
      const match = /^\/acme\/(auth|challenge)\/(\d+)$/.exec(path);
      assert.ok(match);
      const [, type, index] = match;
      assert.ok(Number(index) < names.length);
      const token = digest('fixture-challenge-' + orders + '-' + index);
      if (type === 'challenge') {
        const { crv, kty, x, y } = key;
        assert.equal(txt.size, 1);
        assert.ok(txt.has(digest(token + '.' + digest(JSON.stringify({ crv, kty, x, y })))));
        awaitingDns.add(index);
      } else if (awaitingDns.delete(index)) {
        const { crv, kty, x, y } = key;
        assert.ok(txt.has(digest(token + '.' + digest(JSON.stringify({ crv, kty, x, y })))));
        validated.add(index);
      }
      const challenge = {
        type: 'dns-01',
        status: validated.has(index) ? 'valid' : 'pending',
        token,
        url: origin + '/acme/challenge/' + index,
      };
      return send(
        type === 'challenge'
          ? challenge
          : {
              identifier: { type: 'dns', value: names[index].replace(/^\*\./,'') },
              wildcard: names[index].startsWith('*.'),
              status: challenge.status,
              challenges: [challenge],
            },
      );
    },
  };
}
