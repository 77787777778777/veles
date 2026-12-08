#!/usr/bin/env bash
# scripts/install/test-install-ps1-signature.sh — install.ps1's signature
# check (its $ReleaseKeys block and Test-ReleaseSignature), here, under
# PowerShell 7 on Linux, with throwaway keys:
#
#   nix shell nixpkgs#powershell -c bash scripts/install/test-install-ps1-signature.sh
#
# The rest of install.ps1 needs Windows (curl.exe, tar.exe, junctions);
# scripts/win/test-install-ps1.sh runs all of it on the Windows host, under
# PowerShell 7 and Windows PowerShell 5.1. This one takes the two pieces
# out of the real script, puts a throwaway key's modulus in place of the
# release key's, and checks them against signatures made the way
# sign-release.sh makes them. PowerShell 7's RSA.Create() is OpenSSL here,
# so the RSACng branch (Windows PowerShell 5.1) is NOT exercised by this.
set -euo pipefail
cd "$(dirname "$0")/../.."
for tool in pwsh openssl perl base64; do command -v "$tool" >/dev/null || { echo "$tool required" >&2; exit 2; }; done
t=$(mktemp -d "${TMPDIR:-/tmp}/veles-ps1sig-test.XXXXXX")
trap 'rm -rf "$t"' EXIT
for k in a b; do
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:4096 -out "$t/$k.pem" 2>/dev/null
done
sign() { # LIST KEY OUT
    openssl dgst -sha512 -sign "$2" -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:digest \
        -sigopt rsa_mgf1_md:sha512 -out "$3" "$1"
}
modulus=$(openssl rsa -in "$t/a.pem" -noout -modulus 2>/dev/null | sed 's/^Modulus=//' | perl -ne 'chomp; print pack("H*", $_)' | base64 -w0)
# The key block and the function, from the shipped script.
awk '/^\$ReleaseKeys = @\(/ { on = 1 } on { print } on && /^function Test-ReleaseSignature/ { fn = 1 } fn && /^}$/ { exit }' \
    scripts/install/install.ps1 >"$t/real.ps1"
grep -q '^function Test-ReleaseSignature' "$t/real.ps1" && [[ $(tail -1 "$t/real.ps1") == "}" ]] \
    || { echo "could not take Test-ReleaseSignature out of install.ps1" >&2; exit 1; }
sed -e "s|^        Modulus = '[^']*'$|        Modulus = '$modulus'|" "$t/real.ps1" >"$t/copy.ps1"
grep -qF "Modulus = '$modulus'" "$t/copy.ps1" || { echo "could not substitute the key" >&2; exit 1; }

printf '%064d  release-manifest.json\n%064d  veles-1.0.0-abcdef1-linux-x86_64.tar.zst\n' 1 2 >"$t/SHA256SUMS"
sign "$t/SHA256SUMS" "$t/a.pem" "$t/good.sig"
sign "$t/SHA256SUMS" "$t/b.pem" "$t/other.sig"
head -c 511 "$t/good.sig" >"$t/short.sig"
: >"$t/empty.sig"
{ cat "$t/SHA256SUMS"; printf '%064d  extra\n' 3; } >"$t/SHA256SUMS.changed"
cat >"$t/run.ps1" <<PS
\$ErrorActionPreference = 'Stop'
. '$t/copy.ps1'
function Check(\$what, \$sums, \$sig, \$expect) {
  \$why = Test-ReleaseSignature ([IO.File]::ReadAllBytes(\$sums)) ([IO.File]::ReadAllBytes(\$sig))
  if (\$expect -eq \$null) {
    if (\$why) { throw "\${what}: refused: \$why" }
  } elseif (-not \$why -or \$why -notlike "*\$expect*") { throw "\${what}: expected '\$expect', got '\$why'" }
  Write-Host "  ok  \$what"
}
Check 'a good signature verifies' '$t/SHA256SUMS' '$t/good.sig' \$null
Check 'a changed SHA256SUMS is refused' '$t/SHA256SUMS.changed' '$t/good.sig' 'does not verify under the veles release key'
Check 'a signature by another key is refused' '$t/SHA256SUMS' '$t/other.sig' 'does not verify under the veles release key'
Check 'a truncated signature is refused by its length' '$t/SHA256SUMS' '$t/short.sig' 'is 511 bytes; an RSA-4096 signature is 512'
Check 'an empty signature is refused by its length' '$t/SHA256SUMS' '$t/empty.sig' 'is 0 bytes; an RSA-4096 signature is 512'
# The shipped key block trusts only the release key.
. '$t/real.ps1'
Check 'the shipped key refuses a throwaway signature' '$t/SHA256SUMS' '$t/good.sig' 'does not verify under the veles release key'
Write-Host 'PS1_SIGNATURE_PASS'
PS
pwsh -NoProfile -NonInteractive -File "$t/run.ps1" | tee "$t/out"
grep -q PS1_SIGNATURE_PASS "$t/out"
echo "install.ps1 signature check ($(pwsh -NoProfile -Command '$PSVersionTable.PSVersion.ToString()'), .NET RSA.Create): PASS"
