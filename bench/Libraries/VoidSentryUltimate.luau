--!strict

--[=[
	VoidSentryUltimate: fires and listens for each test through VoidSentryUltimate, for the
	Throughput and Attack runs.

	Return type: the VoidSentryUltimate Library
--]=]

local Adapter = require("./Adapter")

local VoidSentryUltimate = require("../Vendor/voidsentryultimate") :: any

local Types = VoidSentryUltimate.Types

local SCHEMAS: { [string]: any } = {
	Booleans = Types.Array(Types.Bool),
	Dict = Types.Map(Types.String8, Types.U8),
	Entities = Types.Array(Types.Struct(Adapter.EntityFields(Types.U8))),
	Numbers = Types.Array(Types.U8),
	Strings = Types.Array(Types.String8),
	Vectors = Types.Array(Types.Vector),
}

local Remotes: { [string]: RemoteEvent } = {}
for Test in SCHEMAS do
	Remotes[Test] = Adapter.Remote("VoidSentryUltimate", Test)
end

local Serialize = VoidSentryUltimate.Serialize
local Deserialize = VoidSentryUltimate.Deserialize

return Adapter.Wrap(Remotes, function(Test: string, Target: RemoteEvent): (any) -> ()
	local Schema = SCHEMAS[Test]
	return function(Value: any)
		Target:FireServer(Serialize(Schema, Value))
	end
end, function(Test: string, Target: RemoteEvent, Handler: (Player, any) -> ())
	local Schema = SCHEMAS[Test]
	Target.OnServerEvent:Connect(function(Player: Player, Data: unknown)
		if typeof(Data) == "buffer" then
			Handler(Player, (Deserialize(Schema, Data)))
		end
	end)
end)
