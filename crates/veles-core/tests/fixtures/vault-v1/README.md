# A version 1 vault, as 0.3.0 wrote it

Three nodes of one pool (`alder`, `birch`, `cedar`; node id = name), each
directory a node's `vault/` as the 0.3.0 code left it: `identity.txt` (age
X25519), `signing.key` (Ed25519, PKCS#8 base64) and that node's own copy
of `vault.json` (version 1). Test keys and made-up values; they protect
nothing. The migration's tests (`vault_v1.rs`) copy them to a scratch
directory.

Written 2026-12-07 by a test run once against the unchanged 0.3.0
`vault.rs` (commit 233263ac on branch `pq-vault`, test
`vault::tests::dump_v1_fixture`, removed in the next commit), with
`V1_FIXTURE_OUT=<dir> cargo test -p veles-core --lib dump_v1_fixture --
--ignored`. What it did, in order:

1. alder: `init`; sets `PROVIDER_KEY` (provider, host api.example.com),
   `BOT_TOKEN` (platform) and `NOTED` (user, no shell, two hosts, a note).
2. alder admits birch; birch adopts with alder's fingerprint; birch sets
   `FROM_BIRCH`; alder merges it.
3. alder sets and removes `REMOVED` (a tombstone), and writes
   `PROVIDER_KEY` a second time; birch merges.
4. alder admits cedar; cedar adopts.
5. birch, not having seen cedar's admit, sets `ONLY_AB` (encrypted to
   alder and birch); cedar merges birch's file (and cannot read it);
   alder merges and re-encrypts it for cedar; birch merges alder's.

What each node reads, as 0.3.0 printed it:

    alder: readable [BOT_TOKEN, FROM_BIRCH, NOTED, ONLY_AB, PROVIDER_KEY], unreadable []
    birch: readable [BOT_TOKEN, FROM_BIRCH, NOTED, ONLY_AB, PROVIDER_KEY], unreadable []
    cedar: readable [BOT_TOKEN, FROM_BIRCH, NOTED, PROVIDER_KEY], unreadable [ONLY_AB]
