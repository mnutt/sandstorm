#!/bin/bash
# Exercise the actual channel updater offline with a disposable installation and signing key.
# Run as a user with unprivileged user namespaces enabled, or as root.
set -euo pipefail

bundle=${1:-bundle}
work=$(mktemp -d /tmp/sandstorm-update-test.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
current=$work/current
mkdir -p "$current"/{bin,keys,usr} "$work"/{tmp,var/pid,tools,source/sandstorm-999999}
cp "$bundle/sandstorm" "$current/sandstorm"
cp -a "$bundle"/{dev,etc,etc.host,host.list,proc,run,run.host,tmp,var} "$current/"
for dir in lib lib64 usr/lib usr/lib64; do
  if [[ -d "$bundle/$dir" ]]; then
    cp -a "$bundle/$dir" "$current/$dir"
  fi
done
# Force the test to fail outside the bundle even when host libraries happen to match.
cp "$bundle/bin/gpg" "$current/test-bundle-gpg"
ln -s /test-bundle-gpg "$current/bin/gpg"
ln -s current "$work/latest"
echo UPDATE_CHANNEL=dev > "$work/sandstorm.conf"
if [[ $EUID == 0 ]]; then echo SERVER_USER=nobody >> "$work/sandstorm.conf"; fi

export GNUPGHOME=$work/gnupg
mkdir -m 700 "$GNUPGHOME"
gpg --batch --passphrase '' --quick-generate-key 'Update test' rsa2048 sign 0
gpg --export > "$current/keys/release-keyring.gpg"
gpg --with-colons --list-keys | awk -F: '$1 == "fpr" { print $10 }' \
    > "$current/keys/release-key-fingerprint"
tar -C "$work/source" -cJf "$work/release" sandstorm-999999
gpg --batch --digest-algo SHA512 --detach-sign "$work/release"

cat > "$work/tools/curl" <<'CURL'
#!/bin/bash
case "${!#}" in
  https://install.sandstorm.org/dev\?*) echo 999999 ;;
  */sandstorm-999999.tar.xz) cat ../release ;;
  */sandstorm-999999.tar.xz.sig) cat ../release.sig ;;
  *) exit 1 ;;
esac
CURL
chmod +x "$work/tools/curl"
export PATH="$work/tools:$PATH"
export LC_ALL=C

# The updater must leave the old installation active on verification failure.
cp "$work/release" "$work/original"
echo tampered >> "$work/release"
if "$current/sandstorm" update > "$work/log" 2>&1; then
  echo "Accepted a modified release" >&2
  exit 1
fi
grep -q 'BAD signature' "$work/log" || { cat "$work/log" >&2; exit 1; }
[[ $(readlink "$work/latest") == current && ! -e $work/sandstorm-999999 ]]

mv "$work/original" "$work/release"
"$current/sandstorm" update
[[ $(readlink "$work/latest") == sandstorm-999999 ]]
