#!/usr/bin/env bash
# Writes the modules the Codec run loads into vendor/codec, from what fetch.sh vendored:
# Courier's codec output, and a copy of each generated library's Client and Server modules
# that takes game, Instance and _G from Runs/Codec/FakeGame. Every module also gets an
# Interpreted copy with its native marks removed. Run it after fetch.sh (which calls it) or on
# its own; it needs no network. It runs Courier's courier.exe, so it runs on Windows only. The
# libraries in the loop below are the ones Libraries/init.luau marks Generated.
set -euo pipefail
cd "$(dirname "$0")"

FAKES='local game, Instance, _G = require("../../../Runs/Codec/FakeGame").Current()'

Interpreted() {
	sed -e '/^--!native[[:space:]]*$/d' -e '/^[[:space:]]*@native[[:space:]]*$/d' -e 's/@native //g' "$1" > "$2"
}

# Old files go but the folders stay: deleting a folder `rojo serve` watches stops its sync.
mkdir -p vendor/codec
find vendor/codec -type f -delete
mkdir -p vendor/codec/courier
../compiler/target/release/courier.exe --codec schemas/Bench.courier vendor/codec/courier/Codec.luau
Interpreted vendor/codec/courier/Codec.luau vendor/codec/courier/CodecInterpreted.luau

for Library in blink blinkblox netraycompile zap; do
	if [ ! -d "vendor/$Library" ]; then
		echo "vendor/$Library is missing, so the Codec run leaves it out"
		continue
	fi
	mkdir -p "vendor/codec/$Library"
	for Side in Client Server; do
		awk -v Line="$FAKES" 'Placed == 0 && $0 !~ /^[[:space:]]*$/ && $0 !~ /^--/ { print Line; Placed = 1 } { print }' \
			"vendor/$Library/$Side.luau" > "vendor/codec/$Library/$Side.luau"
		Interpreted "vendor/codec/$Library/$Side.luau" "vendor/codec/$Library/${Side}Interpreted.luau"
	done
	if [ -f "vendor/$Library/Types.luau" ]; then
		cp "vendor/$Library/Types.luau" "vendor/codec/$Library/Types.luau"
	fi
done
