--!strict

--[=[
	BitNet: fires and listens for each test through BitNet, for the Throughput and Attack runs.

	Return type: the BitNet Library
--]=]

local Adapter = require("./Adapter")

local BitNet = (require("../Vendor/bitnet") :: any)({})

local Types = BitNet.types
local Byte = Types.u8

local Events: { [string]: any } = {
	Booleans = BitNet.event({ Args = Types.array(Types.bool) }),
	Entities = BitNet.event({ Args = Types.array(Types.struct(Adapter.EntityFields(Byte))) }),
	Strings = BitNet.event({ Args = Types.array(Types.string) }),
	Numbers = BitNet.event({ Args = Types.array(Byte) }),
	Dict = BitNet.event({ Args = Types.map(Types.string, Byte) }),
	Vectors = BitNet.event({ Args = Types.array(Types.vec3) }),
}

return Adapter.RemoteEvents(Events)
