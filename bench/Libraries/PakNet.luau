--!strict

--[=[
	PakNet: fires and listens for each test through PakNet, for the Throughput and Attack runs.
	PakNet mounts its remotes under this adapter's own script.

	Return type: the PakNet Library
--]=]

local Adapter = require("./Adapter")

local PakNet = require("../Vendor/paknet") :: any

local Byte = PakNet.UInt8
local Vector = PakNet.Vector3()

local function Remote(Datatype: any): any
	return PakNet:DefineRemote({ params = PakNet:Schema(Datatype), remoteType = "r" })
end

local Net: { [string]: any } = PakNet:Mount(script, {
	Booleans = Remote(PakNet.Array(PakNet.Boolean)),
	Entities = Remote(PakNet.Array(PakNet.Dictionary(Adapter.EntityFields(Byte)))),
	Strings = Remote(PakNet.Array(PakNet.String8)),
	Numbers = Remote(PakNet.Array(Byte)),
	Dict = Remote(PakNet.Map(PakNet.String8, Byte)),
	Vectors = Remote(PakNet.Array(Vector)),
})

return Adapter.RemoteEvents(Net)
