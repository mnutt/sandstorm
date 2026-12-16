// Run against the disposable Node-free installation after the operator has claimed it.
import {expect} from '@playwright/test';

import {verifyCertificates} from './standalone-admin-certs.mjs';
import {verifyIdentity} from './standalone-admin-identity.mjs';
import {verifyMonitoring} from './standalone-admin-monitor.mjs';
import {verifyConfiguration} from './standalone-admin-config.mjs';

export async function verifyAdmin(page, origin, smtp, certificate) {
  await page.goto(origin + '/admin');
  const index = page.getByRole('navigation', {name:'Administration'});
  // Keep the legacy destinations reachable as new sections are added.
  const destinations = await index.getByRole('link').evaluateAll(links => links.map(a => a.pathname));
  expect(destinations).toEqual(expect.arrayContaining([
    'users', 'users/invite', 'login', 'email', 'organization', 'app-sources', 'preinstalled-apps',
    'certificates', 'personalization', 'networking', 'maintenance', 'network-capabilities',
    'stats', 'scheduled-tasks', 'hosting-management', 'status',
  ].map(section => '/admin/' + section)));
  await index.getByRole('link', {name:'Preinstalled apps', exact:true}).click();
  await expect(page.getByText('Selected apps are installed automatically for new users.')).toBeVisible();
  await page.getByRole('link', {name:'Administration', exact:true}).click();
  await expect(index).toBeVisible();

  await verifyIdentity(page, origin, smtp);
  await verifyCertificates(page, origin, certificate);
  await verifyMonitoring(page, origin);
  await verifyConfiguration(page, origin);
  await page.goto(origin + '/admin/network-capabilities');
  await page.getByRole('button', {name:/^Grant outbound TLS network access$/i}).click();
  await expect(page.getByLabel('Capability link')).toHaveValue(/^https?:\/\//);
  await page.getByRole('button', {name:'Revoke', exact:true}).click();
  await expect(page.getByRole('status').filter({hasText:'Revoked capability.'})).toBeVisible();
  console.log('Verified native admin sections, maintenance publication and capability issuance and revocation.');
}
