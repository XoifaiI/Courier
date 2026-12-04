--!strict

--[=[
	VoidSentryUltimate: fires and listens for each test through VoidSentryUltimate, for the
	Throughput and Attack runs.
--]=]

local ReplicatedStorage = game:GetService("ReplicatedStorage")
local RunService = game:GetService("RunService")

local VoidSentryUltimate = require("../Vendor/voidsentryultimate") :: any

local TESTS = { "Booleans", "Dict", "Entities", "Numbers", "Strings", "Vectors" }

local Types = VoidSentryUltimate.Types

local SCHEMAS: { [string]: any } = {
	Booleans = Types.Array(Types.Bool),
	Dict = Types.Map(Types.String8, Types.U8),
	Entities = Types.Array(Types.Struct({
		id = Types.U8,
		x = Types.U8,
		y = Types.U8,
		z = Types.U8,
		orientation = Types.U8,
		animation = Types.U8,
	})),
	Numbers = Types.Array(Types.U8),
	Strings = Types.Array(Types.String8),
	Vectors = Types.Array(Types.Vector),
}

local function Remote(Name: string): RemoteEvent
	if RunService:IsServer() then
		local Event = Instance.new("RemoteEvent")
		Event.Name = `VoidSentryUltimate{Name}`
		Event.Parent = ReplicatedStorage
		return Event
	end
	return ReplicatedStorage:WaitForChild(`VoidSentryUltimate{Name}`) :: RemoteEvent
end

local Remotes: { [string]: RemoteEvent } = {}
for _, Test in TESTS do
	Remotes[Test] = Remote(Test)
end

local Serialize = VoidSentryUltimate.Serialize
local Deserialize = VoidSentryUltimate.Deserialize

local Fire: { [string]: (any) -> () } = {}
for _, Test in TESTS do
	local Target = Remotes[Test]
	local Schema = SCHEMAS[Test]
	Fire[Test] = function(Value: any)
		Target:FireServer(Serialize(Schema, Value))
	end
end

return {
	Tests = TESTS,
	Fire = Fire,
	On = function(Test: string, Handler: (Player, any) -> ())
		local Schema = SCHEMAS[Test]
		Remotes[Test].OnServerEvent:Connect(function(Player: Player, Data: unknown)
			if typeof(Data) == "buffer" then
				Handler(Player, (Deserialize(Schema, Data)))
			end
		end)
	end,
}
