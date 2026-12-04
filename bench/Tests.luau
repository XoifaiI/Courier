--!strict

--[=[
	Tests: the payload pool of each test, 1024 payloads made from a fixed seed so every library
	and every run sends the same values, and Sizes, the one table of how large a payload is.
	Booleans, Numbers, Strings and Vectors are lists; Entities is a list of structs of six bytes
	(ENTITY_FIELDS); Dict maps words to bytes. The pools are built from one random stream in the
	order Booleans, Entities, Strings, Numbers, Dict, Vectors, so reordering them changes every
	payload.

	Count is the length of a pool payload. Most is the longest a library may be told to expect
	(Lync declares it) and the longest Validate accepts, so it leaves room above Count; every
	text is at most MOST_TEXT characters.

	Return type: the Tests module
	Example usage:
		for _, Test in Tests.Names do
			local Payload = Tests.Pools[Test][1]
		end
--]=]

export type Size = {
	Count: number,
	Most: number,
}

local POOL = 1024
local LETTERS = "abcdefghijklmnopqrstuvwxyz"

local Rng = Random.new(0)

local function Word(Shortest: number, Longest: number): string
	local Letters = table.create(Longest)
	for Index = 1, Rng:NextInteger(Shortest, Longest) do
		local Letter = Rng:NextInteger(1, 26)
		Letters[Index] = string.sub(LETTERS, Letter, Letter)
	end
	return table.concat(Letters)
end

local function Pool(Make: () -> any): { any }
	local Out = table.create(POOL)
	for Index = 1, POOL do
		Out[Index] = Make()
	end
	return Out
end

local ENTITY_FIELDS = { "id", "x", "y", "z", "orientation", "animation" }
local MOST_TEXT = 50

local SIZES: { [string]: Size } = {
	Booleans = { Count = 1000, Most = 1000 },
	Entities = { Count = 100, Most = 1000 },
	Strings = { Count = 300, Most = 500 },
	Numbers = { Count = 1000, Most = 2000 },
	Dict = { Count = 200, Most = 500 },
	Vectors = { Count = 100, Most = 500 },
}

local POOLS: { [string]: { any } } = {
	Booleans = Pool(function()
		local Out = table.create(SIZES.Booleans.Count)
		for Index = 1, SIZES.Booleans.Count do
			Out[Index] = Rng:NextInteger(0, 1) == 1
		end
		return Out
	end),
	Entities = Pool(function()
		local Out = table.create(SIZES.Entities.Count)
		for Index = 1, SIZES.Entities.Count do
			local Entity = {}
			for _, Field in ENTITY_FIELDS do
				Entity[Field] = Rng:NextInteger(0, 255)
			end
			Out[Index] = Entity
		end
		return Out
	end),
	Strings = Pool(function()
		local Out = table.create(SIZES.Strings.Count)
		for Index = 1, SIZES.Strings.Count do
			Out[Index] = Word(4, 16)
		end
		return Out
	end),
	Numbers = Pool(function()
		local Out = table.create(SIZES.Numbers.Count)
		for Index = 1, SIZES.Numbers.Count do
			Out[Index] = Rng:NextInteger(0, 255)
		end
		return Out
	end),
	Dict = Pool(function()
		local Out = {}
		local Count = 0
		while Count < SIZES.Dict.Count do
			local Key = Word(4, 12)
			if Out[Key] == nil then
				Out[Key] = Rng:NextInteger(0, 255)
				Count += 1
			end
		end
		return Out
	end),
	Vectors = Pool(function()
		local Out = table.create(SIZES.Vectors.Count)
		for Index = 1, SIZES.Vectors.Count do
			Out[Index] = Vector3.new(Rng:NextNumber() * 100, Rng:NextNumber() * 100, Rng:NextNumber() * 100)
		end
		return Out
	end),
}

local NAMES: { string } = {}
for Name in POOLS do
	table.insert(NAMES, Name)
end
table.sort(NAMES)

return {
	ENTITY_FIELDS = ENTITY_FIELDS,
	MOST_TEXT = MOST_TEXT,
	Sizes = SIZES,
	Pools = POOLS,
	Names = NAMES,
}
