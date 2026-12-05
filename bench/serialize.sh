#!/usr/bin/env bash
# Writes the modules the Serialize run loads into vendor/serialize, from what fetch.sh vendored:
# Courier's serializer output, and a copy of each generated library's Client and Server modules
# that takes game, Instance and _G from Runs/Serialize/FakeGame. Every module also gets an
# Interpreted copy with its native marks removed. Run it after fetch.sh (which calls it) or on
# its own; it needs no network. With --keep-before it first keeps the current Courier serializer as
# vendor/serialize/courier-before, for the Serialize run's row "Courier (before)". It runs Courier's
# courier.exe, so it runs on Windows only. The libraries in the loop below are the ones
# Libraries/init.luau marks Generated.
set -euo pipefail
cd "$(dirname "$0")"

FAKES='local game, Instance, _G = require("../../../Runs/Serialize/FakeGame").Current()'

Interpreted() {
	sed -e '/^--!native[[:space:]]*$/d' -e '/^[[:space:]]*@native[[:space:]]*$/d' -e 's/@native //g' "$1" > "$2"
}

# Old files go but the folders stay: deleting a folder `rojo serve` watches stops its sync. The
# courier-before copy is made from the current Courier serializer with --keep-before, and emptied
# without it.
mkdir -p vendor/serialize/courier vendor/serialize/courier-before
if [ "${1:-}" = "--keep-before" ]; then
	if [ -f vendor/serialize/courier/Serializer.luau ]; then
		find vendor/serialize/courier-before -type f -delete
		cp vendor/serialize/courier/Serializer.luau vendor/serialize/courier-before/Serializer.luau
		cp vendor/serialize/courier/SerializerInterpreted.luau vendor/serialize/courier-before/SerializerInterpreted.luau
	fi
else
	find vendor/serialize/courier-before -type f -delete
fi
find vendor/serialize -type f -not -path "vendor/serialize/courier-before/*" -delete
../compiler/target/release/courier.exe --serializer schemas/Bench.courier vendor/serialize/courier/Serializer.luau
Interpreted vendor/serialize/courier/Serializer.luau vendor/serialize/courier/SerializerInterpreted.luau

for Library in blink blinkblox netraycompile zap; do
	if [ ! -d "vendor/$Library" ]; then
		echo "vendor/$Library is missing, so the Serialize run leaves it out"
		continue
	fi
	mkdir -p "vendor/serialize/$Library"
	for Side in Client Server; do
		awk -v Line="$FAKES" 'Placed == 0 && $0 !~ /^[[:space:]]*$/ && $0 !~ /^--/ { print Line; Placed = 1 } { print }' \
			"vendor/$Library/$Side.luau" > "vendor/serialize/$Library/$Side.luau"
		Interpreted "vendor/serialize/$Library/$Side.luau" "vendor/serialize/$Library/${Side}Interpreted.luau"
	done
	if [ -f "vendor/$Library/Types.luau" ]; then
		cp "vendor/$Library/Types.luau" "vendor/serialize/$Library/Types.luau"
	fi
done
