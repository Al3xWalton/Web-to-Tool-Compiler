#!/bin/sh
# Creates a local, self-signed code-signing certificate named
# "__name__ local" in your login keychain, so `make install` can sign
# __name__ and __name__-mcp with a stable identity.
#
# Why: macOS remembers "Always Allow" for a keychain item per program
# signature. Unsigned builds change identity on every rebuild, so macOS
# asks again. Signed with this certificate, every build is the same app.
#
# What it adds: one certificate (code signing only, not a certificate
# authority, valid ten years) and its private key, which can't be
# exported. No trust setting is changed: the keychain matches a signature
# by this certificate's own hash, not by a trusted authority.
#
# The trade-off: `codesign` may use the key without asking, so any program
# running as you could sign a binary as this identity, and a binary so
# signed would get __name__'s keychain access without a prompt. Programs
# running as you can already read what you can, so this adds little; delete
# the certificate in Keychain Access to undo it.
#
# Nothing leaves this machine, and no password or Apple account is needed.
# Run once:  make setup-signing
set -eu

# Only macOS has a keychain to sign for.
if [ "$(uname -s)" != Darwin ]; then
  echo "Signing is for macOS only; nothing to do on this system."
  exit 0
fi
if [ "$(id -u)" -eq 0 ]; then
  echo "Run this as yourself, not as root: the certificate goes in your login keychain." >&2
  exit 1
fi

NAME="__name__ local"
KEYCHAIN="${HOME:?HOME is not set}/Library/Keychains/login.keychain-db"
# The system's own tools, by full path, so nothing earlier on PATH stands in.
# macOS's OpenSSL (LibreSSL) writes .p12 files that `security` imports.
OPENSSL=/usr/bin/openssl
SECURITY=/usr/bin/security

if [ ! -f "$KEYCHAIN" ]; then
  echo "Login keychain not found at $KEYCHAIN." >&2
  exit 1
fi

# Without -v: a self-signed identity is untrusted, which -v hides, but
# codesign signs with it all the same. Listed here means its key is
# present too.
if "$SECURITY" find-identity -p codesigning "$KEYCHAIN" 2>/dev/null | grep -q "\"$NAME\""; then
  echo "Signing identity \"$NAME\" already exists."
  exit 0
fi
if "$SECURITY" find-certificate -c "$NAME" "$KEYCHAIN" >/dev/null 2>&1; then
  echo "A certificate \"$NAME\" exists but can't sign (its key is missing)."
  echo "Delete it in Keychain Access, then run: make setup-signing"
  exit 1
fi

# Private files only: the key sits in this folder until it is imported.
umask 077
DIR=$(mktemp -d)
trap 'rm -rf "$DIR"' EXIT

cat > "$DIR/cert.conf" <<CONF
[req]
distinguished_name = dn
prompt = no
x509_extensions = ext
[dn]
CN = $NAME
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CONF

if ! "$OPENSSL" req -x509 -newkey rsa:2048 -nodes -days 3650 \
  -keyout "$DIR/key.pem" -out "$DIR/cert.pem" -config "$DIR/cert.conf" 2>"$DIR/err"; then
  echo "Could not create the certificate:" >&2
  cat "$DIR/err" >&2
  exit 1
fi

# A random one-time password only protects the temporary .p12 file. OpenSSL
# reads it from the environment, so it is not in its command line;
# `security import` can only take it as an argument.
P12_PASS=$("$OPENSSL" rand -hex 16)
export P12_PASS
if ! "$OPENSSL" pkcs12 -export -inkey "$DIR/key.pem" -in "$DIR/cert.pem" \
  -name "$NAME" -out "$DIR/id.p12" -passout env:P12_PASS 2>"$DIR/err"; then
  echo "Could not package the certificate:" >&2
  cat "$DIR/err" >&2
  exit 1
fi

"$SECURITY" import "$DIR/id.p12" -k "$KEYCHAIN" -P "$P12_PASS" -x -T /usr/bin/codesign >/dev/null

echo "Created \"$NAME\". Now run: make install"
