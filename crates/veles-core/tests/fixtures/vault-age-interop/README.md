# Stock age and the vault's ssh-rsa stanza

A throwaway RSA-4096 test key and one value encrypted to it by stock age,
so a test proves the vault's own `ssh-rsa` stanza code (`rsa4096.rs`)
opens what age writes. The key protects nothing.

Made 2026-12-07 with OpenSSL 3.5.8, OpenSSH's ssh-keygen and age 1.3.2:

```sh
openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:4096 -out key.pem
ssh-keygen -y -f key.pem | cut -d' ' -f1,2 > key.pub
printf 'value-from-stock-age-1.3.2' | age -a -r "$(cat key.pub)" -o from-stock-age.age
age -d -i key.pem from-stock-age.age    # prints the value
```

Tests:

- `rsa4096::tests::a_file_stock_age_wrote_opens_here` (ordinary): our
  code opens `from-stock-age.age` with `key.pem`, and the `ssh-rsa` line
  our code makes from `key.pem` is `key.pub` exactly.
- `vault::tests::stock_age_opens_what_the_vault_writes` (`#[ignore]`:
  needs the `age` command, which neither the dev shell nor the Nix check
  sandbox has): a vault value written by our code is opened by
  `age -d -i <vault>/identity.pem`. Run it by hand:

```sh
AGE_BIN=$(command -v age) cargo test -p veles-core --lib \
  stock_age_opens_what_the_vault_writes -- --ignored --nocapture
```
