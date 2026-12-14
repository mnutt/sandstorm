# Sandcats.org setup

Sandstorm defaults to legacy Sandcats.io. To register a new name under
`sandcats.org`, choose the Sandhost backend and supply the Installation API
webkey exported by the DNS grain. Changing the backend alone cannot migrate a name.

## Install

Run the installer with a bundle that includes the Sandhost client.

```sh
sudo env SANDCATS_BACKEND=sandhost SANDCATS_API_WEBKEY='https://api-…/#TOKEN' \
  bash install.sh /absolute/path/to/sandstorm-bundle.tar.xz
```

Use the full exported URL including the token. The interactive installer can
prompt for it. For unattended installs, also set `DESIRED_SANDCATS_NAME` and
`SANDCATS_REGISTRATION_EMAIL`. To use a different managed domain, set
`OVERRIDE_SANDCATS_BASE_DOMAIN` (for example, `sandhost.org` for testing).

Set the DNS grain's API origin to the webkey origin without the slash or
fragment, then restart its DNS listeners. Check this setting if you see
`invalid_signature`. The API host can differ from the managed domain.

## Existing installations

For an already registered name, keep the other settings in `sandstorm.conf`
including `HTTPS_PORT` and set the following values for your domain.

```
SANDCATS_BACKEND=sandhost
SANDCATS_BASE_DOMAIN=sandcats.org
SANDCATS_ADDRESS_MODE=observed
BASE_URL=https://alice.sandcats.org
WILDCARD_HOST=*.alice.sandcats.org
```

Keep the private signing key in `var/sandcats/id_rsa` and the full API URL
in `var/sandcats/api-webkey`. Both files must be readable by `SERVER_USER`,
which should own the directory with mode `0700`. Back up both files securely.
Restart Sandstorm after changing configuration or replacing the webkey.

Sandstorm checks the server's public IPv4 address about once a minute and
updates DNS when it changes. Failed requests back off to about 15 minutes.

For Tailscale, choose `explicit` during installation or set
`SANDCATS_ADDRESS_MODE=explicit` and `SANDCATS_IP_ADDRESS` to your Tailscale
IPv4 address in `100.64.0.0/10`. DNS records remain public. In explicit mode
Sandstorm skips public IP discovery. Update the address and restart Sandstorm
if your tailnet address changes.

## Recover a name

Choose `recover` at the installer name prompt or run the installed helper.

```sh
sudo bash /opt/sandstorm/latest/recover-sandcats.sh /opt/sandstorm
```

Enter the token sent by email. After confirmation, the helper saves the old
key as `id_rsa.before-recovery` and activates the new key. Restart Sandstorm.
If confirmation fails or the connection drops, keep `id_rsa.recovery` and
retry. The service may already have accepted that key.

## Check HTTPS

Verify public DNS delegation and the base and wildcard records. The certificate
UI uses the configured backend for DNS-01. To test issuance and renewal before
production, set `ACME_DIRECTORY` to
`https://acme-staging-v02.api.letsencrypt.org/directory` during installation.
Browsers will not trust staging certificates.
