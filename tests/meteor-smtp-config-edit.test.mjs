import assert from "node:assert/strict";
import { test } from "node:test";
import { rootCertificates } from "node:tls";
import { smtpConfigEdit, smtpConfigUpdate, smtpTestConfig } from "../shell/imports/server/smtp-config-edit.mjs";

test("partial SMTP updates preserve absent fields and distinguish STARTTLS, implicit and automatic", () => {
  const update = config => smtpConfigUpdate(smtpConfigEdit(config));
  assert.deepEqual(update({hostname:"mail.test"}), {$set:{"value.hostname":"mail.test"}});
  assert.deepEqual(update({smtpTlsMode:"starttls"}), {$set:{"value.secure":false}});
  assert.deepEqual(update({smtpTlsMode:"implicit"}), {$set:{"value.secure":true}});
  assert.deepEqual(update({smtpTlsMode:"",caPem:""}), {$set:{}, $unset:{"value.secure":"","value.caPem":""}});
  assert.throws(() => update({smtpTlsMode:"other"}), /connection security/);
});

test("CA bundles accept multiple public certificates and reject malformed or oversized data", () => {
  const bundle = rootCertificates.slice(0,2).join("\n").trim();
  assert.equal(smtpConfigEdit({caPem:bundle}).set.caPem, bundle);
  for (const caPem of [bundle+"\nextra", "-----BEGIN PRIVATE KEY-----", "-----BEGIN CERTIFICATE-----\nQQ==\n-----END CERTIFICATE-----", " ".repeat(65537)]) {
    assert.throws(() => smtpConfigEdit({caPem}));
  }
});

test("draft delivery resolves the legacy URL scheme only for the matching relay", () => {
  const draft = {hostname:"relay.test",port:2465,auth:{user:"test",pass:"password"}};
  const url = "smtps://test:password@relay.test:2465";
  assert.equal(smtpTestConfig(smtpConfigEdit(draft), {}, url).secure, true);
  assert.equal(smtpTestConfig(smtpConfigEdit(draft), {secure:false}, url).secure, false);
  assert.equal(smtpTestConfig(smtpConfigEdit({...draft, smtpTlsMode:"starttls"}), {}, url).secure, false);
  const different = {...draft, hostname:"other.test", auth:{user:"",pass:""}};
  assert.deepEqual(smtpTestConfig(smtpConfigEdit(different), {}, url), different);
});
