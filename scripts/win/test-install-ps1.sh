#!/usr/bin/env bash
# scripts/win/test-install-ps1.sh — scripts/install/install.ps1 on the real
# Windows host against a fixture release of a real portable zip.
#
#   guix shell socat libarchive -- scripts/win/test-install-ps1.sh ZIP <host>
#
# The zip is published as release vX (SHA256SUMS) and, repacked with only
# BUNDLE-INFO's version bumped, as vX+0.0.1, by the loopback fixture server
# (scripts/install/fixture-release.sh), which the host reaches through an
# ssh reverse tunnel on ITS loopback. Every SHA256SUMS is signed like a
# release (RSASSA-PSS SHA-512, SHA256SUMS.rsa4096.sig) with a throwaway
# RSA-4096 key, and the host runs a COPY of install.ps1 whose $ReleaseKeys
# hold that key (the real script trusts only the real release key; one
# case shows it refusing the fixture). On the host, with a throwaway
# install root and APPDATA, under PowerShell 7 (pwsh) and again under
# Windows PowerShell 5.1 (powershell.exe, the RSACng path): install vX ->
# veles --version; write a config; install the latest -> `current`
# switched, previous kept, config intact; a tampered zip, a changed
# SHA256SUMS, a signature by another key, a truncated signature and a
# missing one -> refused; -RequireSignature still installs.
set -euo pipefail
zip=$(realpath "${1:?usage: test-install-ps1.sh ZIP <host>}")
host=${2:-${VELES_WIN_HOST:?usage: test-install-ps1.sh ZIP <ssh host> (or set VELES_WIN_HOST)}}
here=$(cd "$(dirname "$0")/../.." && pwd)
for tool in socat bsdtar sha256sum jq ssh scp openssl perl base64; do command -v "$tool" >/dev/null || { echo "$tool required" >&2; exit 2; }; done
name=$(basename "$zip")
[[ $name =~ ^veles-([0-9]+)\.([0-9]+)\.([0-9]+)-([0-9a-z-]+)-windows-x86_64\.zip$ ]] || { echo "unexpected zip name $name" >&2; exit 2; }
v1=${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.${BASH_REMATCH[3]}
v2=${BASH_REMATCH[1]}.${BASH_REMATCH[2]}.$((BASH_REMATCH[3] + 1))
rev=${BASH_REMATCH[4]}
t=$(mktemp -d "${TMPDIR:-/tmp}/veles-ps1-test.XXXXXX")
server=""
cleanup() { [[ -z $server ]] || kill "$server" 2>/dev/null || true; rm -rf "$t"; }
trap cleanup EXIT

# Throwaway keys: A is the copy's release key, B any other RSA-4096 key.
for k in a b; do
    openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:4096 -out "$t/$k.pem" 2>/dev/null
done
sign() { # LIST [KEY]: write LIST.rsa4096.sig the way sign-release.sh does
    openssl dgst -sha512 -sign "${2:-$t/a.pem}" -sigopt rsa_padding_mode:pss -sigopt rsa_pss_saltlen:digest \
        -sigopt rsa_mgf1_md:sha512 -out "$1.rsa4096.sig" "$1"
}
modulus=$(openssl rsa -in "$t/a.pem" -noout -modulus 2>/dev/null | sed 's/^Modulus=//' | perl -ne 'chomp; print pack("H*", $_)' | base64 -w0)
exponent=$(openssl rsa -in "$t/a.pem" -noout -text 2>/dev/null | sed -n 's/^publicExponent: \([0-9]*\).*/\1/p')
[[ $exponent == 65537 ]] || { echo "unexpected exponent $exponent (the copy keeps AQAB)" >&2; exit 1; }
sed -e "s|^        Modulus = '[^']*'$|        Modulus = '$modulus'|" "$here/scripts/install/install.ps1" > "$t/install.ps1"
grep -qF "Modulus = '$modulus'" "$t/install.ps1" || { echo "could not substitute the key of install.ps1" >&2; exit 1; }

mkdir -p "$t/srv/download/v$v1" "$t/srv/download/v$v2" "$t/x"
# A dev zip may carry a -dirty revision; release names never do.
name=veles-$v1-${rev%-dirty}-windows-x86_64.zip
cp "$zip" "$t/srv/download/v$v1/$name"
(cd "$t/srv/download/v$v1" && sha256sum "$name" > SHA256SUMS)
sign "$t/srv/download/v$v1/SHA256SUMS"
bsdtar -xf "$zip" -C "$t/x"
root=$(ls "$t/x")
jq -c --arg v "$v2" '.version = $v' "$t/x/$root/BUNDLE-INFO.json" > "$t/info" && cat "$t/info" > "$t/x/$root/BUNDLE-INFO.json"
name2=veles-$v2-${rev%-dirty}-windows-x86_64.zip
mv "$t/x/$root" "$t/x/veles-$v2-$rev-windows-x86_64"
(cd "$t/x" && bsdtar -a -cf "$t/srv/download/v$v2/$name2" "veles-$v2-$rev-windows-x86_64")
(cd "$t/srv/download/v$v2" && sha256sum "$name2" > SHA256SUMS)
sign "$t/srv/download/v$v2/SHA256SUMS"
# Refusals, one release each, all carrying v1's zip (the signature or the
# checksum must stop each before anything is unpacked):
#   9.0.0 the zip differs from its signed line        -> checksum mismatch
#   9.0.1 SHA256SUMS changed after it was signed      -> does not verify
#   9.0.2 signed by key B                             -> does not verify
#   9.0.3 a truncated signature                       -> is 511 bytes
#   9.0.4 no signature at all                         -> has no SHA256SUMS.rsa4096.sig
for v in 9.0.0 9.0.1 9.0.2 9.0.3 9.0.4; do
    d=$t/srv/download/v$v; mkdir -p "$d"
    zn=veles-$v-${rev%-dirty}-windows-x86_64.zip
    cp "$zip" "$d/$zn"
    (cd "$d" && sha256sum "$zn" > SHA256SUMS)
done
echo "0000000000000000000000000000000000000000000000000000000000000000  veles-9.0.0-${rev%-dirty}-windows-x86_64.zip" > "$t/srv/download/v9.0.0/SHA256SUMS"
sign "$t/srv/download/v9.0.0/SHA256SUMS"
sign "$t/srv/download/v9.0.1/SHA256SUMS"
echo "0000000000000000000000000000000000000000000000000000000000000000  veles-plugin-extra.tar.zst" >> "$t/srv/download/v9.0.1/SHA256SUMS"
sign "$t/srv/download/v9.0.2/SHA256SUMS" "$t/b.pem"
sign "$t/srv/download/v9.0.3/SHA256SUMS"
head -c 511 "$t/srv/download/v9.0.3/SHA256SUMS.rsa4096.sig" > "$t/short" && mv "$t/short" "$t/srv/download/v9.0.3/SHA256SUMS.rsa4096.sig"
echo "v$v2" > "$t/srv/LATEST"
port=$((20000 + RANDOM % 20000))
bash "$here/scripts/install/fixture-release.sh" serve "$t/srv" "$port" 2>"$t/server.log" &
server=$!
cat > "$t/probe.ps1" <<PS
\$ErrorActionPreference = 'Stop'
\$p = 'C:\\veles\\ps1probe'
if (Test-Path \$p) { cmd /c rmdir /s /q \$p }
New-Item -ItemType Directory -Force "\$p\\appdata", "\$p\\localappdata" | Out-Null
\$env:APPDATA = "\$p\\appdata"; \$env:LOCALAPPDATA = "\$p\\localappdata"
\$env:VELES_INSTALL_ROOT = "\$p\\root"; \$env:VELES_RELEASE_BASE_URL = 'http://127.0.0.1:$port/releases'
\$savedPath = [Environment]::GetEnvironmentVariable('Path', 'User')
\$edition = \$PSVersionTable.PSEdition
function Ok(\$m) { Write-Host "  ok  [\$edition] \$m" }
function Refused(\$script, \$version, \$pattern, \$what) {
  \$failed = \$false
  try { & \$script -Version \$version *> "\$p\\refused.log" } catch { \$failed = \$true }
  if (-not \$failed -or -not (Select-String -Quiet -SimpleMatch -Path "\$p\\refused.log" -Pattern \$pattern)) { throw "\$what was not refused as expected" }
  if (@((Get-Item "\$p\\root\\current").Target)[0] -notlike '*$v2-$rev') { throw "current moved after: \$what" }
  Ok "\$what refused, current untouched"
}
try {
  & C:\\veles\\install.ps1 -Version v$v1 *> "\$p\\one.log"
  \$v = & "\$p\\root\\current\\bin\\veles.exe" --version
  if (\$v -notmatch '$v1') { throw "v$v1 not installed: \$v" }
  if (-not (Select-String -Quiet -Path "\$p\\one.log" -Pattern 'signature: SHA256SUMS is signed by the veles release key')) { throw 'no signature line' }
  # A new machine has no provider, so the installer's own \`veles doctor\`
  # fails and says so on stderr. The installer must report that and go on
  # to its end: Windows PowerShell 5.1 made that line a terminating error.
  if (-not (Select-String -Quiet -SimpleMatch -Path "\$p\\one.log" -Pattern 'veles doctor reported problems above')) { throw 'the installer did not report what doctor said' }
  if (-not (Select-String -Quiet -SimpleMatch -Path "\$p\\one.log" -Pattern 'next:  veles setup')) { throw 'the installer did not reach its end' }

  Ok "install v$v1 from the fixture release, its signature verified: \$v"
  New-Item -ItemType Directory -Force "\$p\\appdata\\veles" | Out-Null
  Set-Content "\$p\\appdata\\veles\\config.toml" '[model]'
  \$before = (Get-FileHash "\$p\\appdata\\veles\\config.toml").Hash
  & C:\\veles\\install.ps1 *> "\$p\\two.log"
  \$target = @((Get-Item "\$p\\root\\current").Target)[0]
  if (\$target -notlike '*$v2-$rev') { throw "current is \$target" }
  if (-not (Test-Path "\$p\\root\\releases\\$v1-$rev\\bin\\veles.exe")) { throw 'previous release not kept' }
  if ((Get-FileHash "\$p\\appdata\\veles\\config.toml").Hash -ne \$before) { throw 'config changed' }
  & "\$p\\root\\current\\bin\\veles.exe" --version | Out-Null
  if (\$LASTEXITCODE -ne 0) { throw 'upgraded veles does not run' }
  if (-not (Select-String -Quiet -Path "\$p\\two.log" -Pattern 'upgraded: $v1-$rev -> $v2-$rev')) { throw 'no upgrade line' }
  Ok "upgrade to the latest ($v2): junction switched, previous kept, config intact"
  Refused C:\\veles\\install.ps1 v9.0.0 'checksum mismatch' 'a zip that differs from SHA256SUMS'
  Refused C:\\veles\\install.ps1 v9.0.1 'does not verify under the veles release key' 'SHA256SUMS changed after signing'
  Refused C:\\veles\\install.ps1 v9.0.2 'does not verify under the veles release key' 'a signature by another key'
  Refused C:\\veles\\install.ps1 v9.0.3 'is 511 bytes; an RSA-4096 signature is 512' 'a truncated signature'
  Refused C:\\veles\\install.ps1 v9.0.4 'has no SHA256SUMS.rsa4096.sig' 'a release without a signature'
  Refused C:\\veles\\install-real.ps1 v$v2 'does not verify under the veles release key' 'the shipped install.ps1 on a throwaway-key release'
  & C:\\veles\\install.ps1 -RequireSignature -Version v$v2 *> "\$p\\sig.log"
  if (-not (Select-String -Quiet -Path "\$p\\sig.log" -Pattern 'signature: SHA256SUMS is signed')) { throw '-RequireSignature did not verify' }
  Ok '-RequireSignature installs a verified release'
  Write-Host "INSTALL_PS1_PASS_\$edition"
} catch {
  Write-Host "FAIL [\$edition]: \$_"
  Get-ChildItem "\$p\\*.log" | ForEach-Object { Write-Host "--- \$(\$_.Name)"; Get-Content \$_.FullName | Select-Object -Last 20 }
} finally {
  [Environment]::SetEnvironmentVariable('Path', \$savedPath, 'User')
  cmd /c rmdir /s /q \$p
}
PS
scp -q -o BatchMode=yes "$t/install.ps1" "$host:C:/veles/install.ps1"
scp -q -o BatchMode=yes "$here/scripts/install/install.ps1" "$host:C:/veles/install-real.ps1"
scp -q -o BatchMode=yes "$t/probe.ps1" "$host:C:/veles/ps1probe.ps1"
# PowerShell 7 (RSA.Create) and Windows PowerShell 5.1 (RSACng).
for shell in pwsh powershell; do
    ssh -o BatchMode=yes -o ExitOnForwardFailure=yes -R "127.0.0.1:$port:127.0.0.1:$port" "$host" \
        "$shell -NoProfile -ExecutionPolicy Bypass -File C:\\veles\\ps1probe.ps1" 2>/dev/null | tr -d '\r' | tee -a "$t/out"
done
grep -q INSTALL_PS1_PASS_Core "$t/out" && grep -q INSTALL_PS1_PASS_Desktop "$t/out"
