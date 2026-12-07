#!/usr/bin/env bash
# Vendors every library the bench compares, at pinned versions, into vendor/ (git-ignored), with the
# limits the bench needs raised, and compiles each code generator's schema from schemas/. Then it
# writes Courier's serializer into vendor/serializer for the Benchmark run, with an Interpreted copy
# that has its native marks removed. Needs git, gh and unzip, and Courier's release build. It
# downloads the Windows builds of Blink, BlinkBlox and NetRay-Compile, so it runs on Windows only.
set -euo pipefail
cd "$(dirname "$0")"

QUICKNET_COMMIT=edba9a2
BLINK_VERSION=v0.18.9
BLINKBLOX_VERSION=v1.6.3
NETRAY_VERSION=v0.2.0
SATSET_VERSION=v0.6.0
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT
mkdir -p vendor

Clone() {
	git clone --quiet "https://github.com/$1.git" "$WORK/$2"
	git -C "$WORK/$2" checkout --quiet "$3"
}

Clone breadboardengineer1234/QuickNet quicknet "$QUICKNET_COMMIT"
rm -rf vendor/quicknet
cp -r "$WORK/quicknet/src" vendor/quicknet
sed -i -e 's/MaxCallsPerFrame = 100,/MaxCallsPerFrame = 65535,/' \
	-e 's/MaxPacketSize = 50000,/MaxPacketSize = 2000000,/' vendor/quicknet/Config.luau
for Raised in 'MaxCallsPerFrame = 65535,' 'MaxPacketSize = 2000000,'; do
	grep -qF "$Raised" vendor/quicknet/Config.luau || { echo "QuickNet's Config no longer has the line that sets ${Raised%% *}" >&2; exit 1; }
done

Clone bookek/satset satset "$SATSET_VERSION"
rm -rf vendor/satset
cp -r "$WORK/satset/src" vendor/satset

gh release download "$BLINK_VERSION" --repo 1Axen/blink -p "blink-windows-x86_64.tar.gz" -D "$WORK"
tar xzf "$WORK/blink-windows-x86_64.tar.gz" -C "$WORK"
rm -rf vendor/blink
(cd schemas && "$WORK/blink.exe" Bench.blink -y -q)

gh release download "$BLINKBLOX_VERSION" --repo XopoIII/BlinkBlox -p "blinkblox-windows-x86_64.tar.gz" -D "$WORK"
tar xzf "$WORK/blinkblox-windows-x86_64.tar.gz" -C "$WORK"
rm -rf vendor/blinkblox
# BlinkBlox reads its argument with the extension .blink, so its schema is BenchBlox.blink.
(cd schemas && "$WORK/blinkblox.exe" BenchBlox.blink -y -q)

gh release download "$NETRAY_VERSION" --repo AstaWasTaken/NetRay-Compile -p "NetRay-Compile-windows-x86_64.zip" -D "$WORK"
unzip -q "$WORK/NetRay-Compile-windows-x86_64.zip" -d "$WORK"
rm -rf vendor/netraycompile
"$WORK/NetRay-Compile.exe" compile schemas/Bench.idl --out-dir vendor/netraycompile --scope NetRayCompile
rm vendor/netraycompile/Schema.idl vendor/netraycompile/CompileInfo.txt

COURIER=../compiler/target/release/courier.exe
rm -rf vendor/net vendor/serializer
"$COURIER" --runtime 'game:GetService("ReplicatedStorage"):WaitForChild("Courier")' schemas/Bench.courier vendor/net
mkdir -p vendor/serializer
"$COURIER" --serializer schemas/Bench.courier vendor/serializer/Serializer.luau
sed -e '/^--!native[[:space:]]*$/d' -e '/^[[:space:]]*@native[[:space:]]*$/d' -e 's/@native //g' \
	vendor/serializer/Serializer.luau > vendor/serializer/SerializerInterpreted.luau
