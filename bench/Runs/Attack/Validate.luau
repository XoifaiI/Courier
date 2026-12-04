--!strict

--[=[
	Validate: whether a value a library delivered for a test is one that test could have sent, by
	shape and size, with the longest lists and maps from Tests.Sizes and the longest text from
	Tests.MOST_TEXT. Any Vector3 is valid, NaN and infinity included, since a game may send them.
	The Attack run counts the deliveries that fail it.
--]=]

local Tests = require("../../Tests")

local ENTITY_FIELDS: { [string]: boolean } = {}
for _, Field in Tests.ENTITY_FIELDS do
	ENTITY_FIELDS[Field] = true
end

local function IsByte(Value: any): boolean
	return type(Value) == "number" and Value == Value // 1 and Value >= 0 and Value <= 255
end

local function IsText(Value: any): boolean
	return type(Value) == "string" and #Value <= Tests.MOST_TEXT
end

local function IsVector(Value: any): boolean
	return typeof(Value) == "Vector3"
end

local function IsBoolean(Value: any): boolean
	return type(Value) == "boolean"
end

local function IsEntity(Value: any): boolean
	if type(Value) ~= "table" then
		return false
	end
	local Count = 0
	for Key, Field in Value do
		Count += 1
		if not ENTITY_FIELDS[Key] or not IsByte(Field) then
			return false
		end
	end
	return Count == #Tests.ENTITY_FIELDS
end

local function IsList(Value: any, Most: number, IsItem: (any) -> boolean): boolean
	if type(Value) ~= "table" then
		return false
	end
	local Length = #Value
	if Length > Most then
		return false
	end
	local Count = 0
	for _ in Value do
		Count += 1
	end
	if Count ~= Length then
		return false
	end
	for Index = 1, Length do
		if not IsItem(Value[Index]) then
			return false
		end
	end
	return true
end

local function IsMap(Value: any): boolean
	if type(Value) ~= "table" then
		return false
	end
	local Count = 0
	for Key, Field in Value do
		Count += 1
		if Count > Tests.Sizes.Dict.Most or not IsText(Key) or not IsByte(Field) then
			return false
		end
	end
	return true
end

local CHECKS: { [string]: (any) -> boolean } = {
	Booleans = function(Value)
		return IsList(Value, Tests.Sizes.Booleans.Most, IsBoolean)
	end,
	Entities = function(Value)
		return IsList(Value, Tests.Sizes.Entities.Most, IsEntity)
	end,
	Strings = function(Value)
		return IsList(Value, Tests.Sizes.Strings.Most, IsText)
	end,
	Numbers = function(Value)
		return IsList(Value, Tests.Sizes.Numbers.Most, IsByte)
	end,
	Dict = IsMap,
	Vectors = function(Value)
		return IsList(Value, Tests.Sizes.Vectors.Most, IsVector)
	end,
}

return function(Test: string, Value: any): boolean
	local Check = CHECKS[Test]
	if Check == nil then
		error(`Validate: there is no test called {Test}`)
	end
	return Check(Value)
end
