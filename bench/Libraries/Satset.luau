--!strict

--[=[
	Satset: fires and listens for each test through Satset, for the Throughput and Attack runs.
	Fire reuses one payload table per test and replaces its Value on each call, so it assumes
	Satset does not keep a reference to the payload.

	Return type: the Satset Library
--]=]

local Adapter = require("./Adapter")

local Satset = require("../Vendor/satset") :: any

local Types = Satset.Types

local function Define(Name: string, Schema: any): any
	return Satset.definePacket({ name = Name, schema = Schema, reliable = true })
end

Satset.start()

local Packets: { [string]: any } = {
	Booleans = Define("Booleans", { Value = Types.array(Types.bool) }),
	Entities = Define("Entities", { Value = Types.array(Satset.struct(Adapter.EntityFields(Types.u8))) }),
	Strings = Define("Strings", { Value = Types.array(Types.string8) }),
	Numbers = Define("Numbers", { Value = Types.array(Types.u8) }),
	Dict = Define("Dict", { Value = Types.map(Types.string8, Types.u8) }),
	Vectors = Define("Vectors", { Value = Types.array(Types.Vector3) }),
}

return Adapter.Wrap(Packets, function(_: string, Target: any): (any) -> ()
	local Payload: { Value: any } = { Value = nil }
	return function(Value: any)
		Payload.Value = Value
		Target:fireServer(Payload)
	end
end, function(_: string, Target: any, Handler: (Player, any) -> ())
	Target:listenServer(function(Player: Player, Payload: any)
		Handler(Player, Payload.Value)
	end)
end)
