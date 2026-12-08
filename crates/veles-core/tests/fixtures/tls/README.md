# TLS test fixtures (tests/tls.rs, PLAN-pq.md P3)

Throwaway certificates for the loopback servers in `tests/tls.rs`. The
private keys here protect nothing: they exist only so a test server can
sign its handshake. Valid for 100 years from 2026-12-07.

| file | key | signed by | used for |
|---|---|---|---|
| `rsa-ca.pem` | RSA 3072 | itself | trust anchor |
| `p256-ca.pem` | ECDSA P-256 | itself | trust anchor |
| `rsa-leaf.pem`, `rsa-leaf.key` | RSA 2048 | `rsa-ca` | an all-RSA server |
| `p256-leaf.pem`, `p256-leaf.key` | ECDSA P-256 | `rsa-ca` | a server that can only sign with P-256 |
| `rsa-leaf-by-p256-ca.pem` (key: `rsa-leaf.key`) | RSA 2048 | `p256-ca` | an RSA leaf under a P-256 chain |

The CA keys were deleted after signing. To make a new set, run this in
this directory (OpenSSL 3, `nix develop` has it), then delete the CA keys
again:

```sh
CA_EXT="-addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign"
openssl req -x509 -newkey rsa:3072 -nodes -sha256 -days 36500 -subj "/CN=veles test RSA CA" $CA_EXT -keyout rsa-ca.key -out rsa-ca.pem
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -sha256 -days 36500 -subj "/CN=veles test P-256 CA" $CA_EXT -keyout p256-ca.key -out p256-ca.pem
openssl req -new -newkey rsa:2048 -nodes -subj "/CN=localhost" -keyout rsa-leaf.key -out rsa-leaf.csr
openssl x509 -req -in rsa-leaf.csr -CA rsa-ca.pem -CAkey rsa-ca.key -set_serial 2 -days 36500 -sha256 -extfile leaf.ext -out rsa-leaf.pem
openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -subj "/CN=localhost" -keyout p256-leaf.key -out p256-leaf.csr
openssl x509 -req -in p256-leaf.csr -CA rsa-ca.pem -CAkey rsa-ca.key -set_serial 3 -days 36500 -sha256 -extfile leaf.ext -out p256-leaf.pem
openssl x509 -req -in rsa-leaf.csr -CA p256-ca.pem -CAkey p256-ca.key -set_serial 4 -days 36500 -sha256 -extfile leaf.ext -out rsa-leaf-by-p256-ca.pem
rm -f *.csr rsa-ca.key p256-ca.key
```

`leaf.ext` gives every leaf `CA:FALSE`, `serverAuth` and the names
`localhost` and `127.0.0.1`.
