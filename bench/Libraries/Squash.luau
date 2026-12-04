--!strict

--[=[
	Squash: fires and listens for each test through Squash, for the Throughput and Attack runs.
	Every write goes through one shared cursor with a capacity of CAPACITY bytes.

	Return type: the Squash Library
--]=]

local Adapter = require("./Adapter")

local Squash = require("../Vendor/squash") :: any

local CAPACITY = 4096

local Byte = Squash.u8()
local Text = Squash.string()
local Vector = Squash.Vector3(Squash.f32())
local Flag = Squash.boolean()

local SERIALIZERS: { [string]: any } = {
	Booleans = Squash.array(Flag),
	Entities = Squash.array(Squash.record(Adapter.EntityFields(Byte))),
	Strings = Squash.array(Text),
	Numbers = Squash.array(Byte),
	Dict = Squash.map(Text, Byte),
	Vectors = Squash.array(Vector),
}

local Cursor = Squash.cursor(CAPACITY)
local Start = Squash.getpos(Squash.getbuf(Cursor))

local function Write(Name: string, Value: any): buffer
	Squash.setpos(Squash.getbuf(Cursor), Start)
	SERIALIZERS[Name].ser(Cursor, Value)
	return Squash.tobuffer(Cursor)
end

local function Read(Name: string, Data: buffer): any
	return SERIALIZERS[Name].des(Squash.frombuffer(Data))
end

local Remotes: { [string]: RemoteEvent } = {}
for Test in SERIALIZERS do
	Remotes[Test] = Adapter.Remote("Squash", Test)
end

return Adapter.Wrap(Remotes, function(Test: string, Target: RemoteEvent): (any) -> ()
	return function(Value: any)
		Target:FireServer(Write(Test, Value))
	end
end, function(Test: string, Target: RemoteEvent, Handler: (Player, any) -> ())
	Target.OnServerEvent:Connect(function(Player: Player, Data: unknown)
		if typeof(Data) == "buffer" then
			Handler(Player, Read(Test, Data))
		end
	end)
end)
