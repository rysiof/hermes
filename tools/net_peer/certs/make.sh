#!/bin/bash
# Makes the certificates TLS is tested with, by the host's OpenSSL. They're kept in the tree, so this only
# needs running again to change them. Every key here is for tests and nothing else: they're public.
#
#   ca-ed25519      an Ed25519 CA, the image's trust anchor
#   server-ed25519  peer.test and more, issued by it
#   expired         the same names, issued by it, valid only in 2020
#   rsa             the same names with an RSA key, issued by it, which the image can't use
#   ca-p256         a P-256 CA, signing with SHA-256, the other trust anchor
#   inter-p256      an intermediate under it, signed with SHA-384, which can issue only leaves
#   server-p256     peer.test, issued by the intermediate
#   ca-other        an Ed25519 CA the image doesn't trust, and other, a leaf it issued for the same names
set -euo pipefail
cd "$(dirname "$0")"

GOOD=(-not_before 20260101000000Z -not_after 21260101000000Z)
NAMES="subjectAltName=DNS:peer.test,DNS:*.peer.test,IP:10.0.2.2,IP:127.0.0.1"
LEAF=(-addext "basicConstraints=critical,CA:FALSE" -addext "keyUsage=critical,digitalSignature"
    -addext "extendedKeyUsage=serverAuth" -addext "$NAMES")

key() {
    openssl genpkey "$@"
}

key -algorithm ed25519 -out ca-ed25519.key
openssl req -x509 -new -key ca-ed25519.key -subj "/CN=Hermes Test CA Ed25519" "${GOOD[@]}" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca-ed25519.pem

key -algorithm ed25519 -out ca-other.key
openssl req -x509 -new -key ca-other.key -subj "/CN=Hermes Test CA Nobody Trusts" "${GOOD[@]}" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca-other.pem

key -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out ca-p256.key
openssl req -x509 -new -key ca-p256.key -sha256 -subj "/CN=Hermes Test CA P-256" "${GOOD[@]}" \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign,cRLSign" -out ca-p256.pem

key -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out inter-p256.key
openssl req -x509 -new -key inter-p256.key -subj "/CN=Hermes Test Intermediate P-256" \
    -CA ca-p256.pem -CAkey ca-p256.key -sha384 "${GOOD[@]}" -set_serial 2 \
    -addext "basicConstraints=critical,CA:TRUE,pathlen:0" -addext "keyUsage=critical,keyCertSign" -out inter-p256.pem

leaf() { # name issuer not-before not-after serial key-options...
    local name=$1 ca=$2 before=$3 after=$4 serial=$5
    shift 5
    key "$@" -out "$name.key"
    openssl req -x509 -new -key "$name.key" -subj "/CN=peer.test" -CA "$ca.pem" -CAkey "$ca.key" \
        -not_before "$before" -not_after "$after" -set_serial "$serial" "${LEAF[@]}" -out "$name.pem"
}

leaf server-ed25519 ca-ed25519 20260101000000Z 21260101000000Z 10 -algorithm ed25519
leaf expired ca-ed25519 20200101000000Z 20210101000000Z 11 -algorithm ed25519
leaf rsa ca-ed25519 20260101000000Z 21260101000000Z 12 -algorithm RSA -pkeyopt rsa_keygen_bits:2048
leaf other ca-other 20260101000000Z 21260101000000Z 13 -algorithm ed25519
leaf server-p256 inter-p256 20260101000000Z 21260101000000Z 14 -algorithm EC -pkeyopt ec_paramgen_curve:P-256
# What mustn't be trusted for its issuers: one issued by a leaf, and one below an intermediate under
# inter-p256, which inter-p256's path length doesn't allow.
leaf by-leaf server-ed25519 20260101000000Z 21260101000000Z 15 -algorithm ed25519
key -algorithm EC -pkeyopt ec_paramgen_curve:P-256 -out inter2-p256.key
openssl req -x509 -new -key inter2-p256.key -subj "/CN=Hermes Test Intermediate Too Deep" \
    -CA inter-p256.pem -CAkey inter-p256.key -sha256 "${GOOD[@]}" -set_serial 3 \
    -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign" -out inter2-p256.pem
leaf too-deep inter2-p256 20260101000000Z 21260101000000Z 16 -algorithm EC -pkeyopt ec_paramgen_curve:P-256

# What a server sends: its certificate, then any intermediate.
cat server-p256.pem inter-p256.pem > server-p256-chain.pem
for name in ca-ed25519 ca-p256 ca-other inter-p256 server-ed25519 server-p256 expired rsa other by-leaf inter2-p256 too-deep; do
    openssl x509 -in "$name.pem" -outform DER -out "$name.der"
done
# The image's own server key: an Ed25519 seed is the last 32 bytes of its PKCS #8 DER.
openssl pkey -in server-ed25519.key -outform DER | tail -c 32 > server-ed25519.seed
# And the P-256 one: the private key of SEC 1's ECPrivateKey, after its seven bytes of header.
openssl ec -in server-p256.key -outform DER | tail -c +8 | head -c 32 > server-p256.scalar
# The keys as DER, as TLS_CREDENTIAL_PRIVATE_KEY takes them: PKCS #8 for each, and SEC 1 for P-256's too.
for name in server-ed25519 server-p256 rsa; do
    openssl pkcs8 -topk8 -nocrypt -in "$name.key" -outform DER -out "$name.key.der"
done
openssl ec -in server-p256.key -outform DER -out server-p256.sec1.der
chmod 644 ./*.der
rm -f ./*.csr ./*.srl
