--!strict

--[=[
	QuickNet: fires and listens for each test through QuickNet, for the Throughput and Attack runs.
	Each event's rate limit is set to UNLIMITED_CALLS calls in WINDOW_SECONDS seconds, which
	effectively disables it, and fetch.sh raises QuickNet's MaxCallsPerFrame and MaxPacketSize
	defaults, so the Attack run meets QuickNet with its limits raised.

	Return type: the QuickNet Library
--]=]

local Adapter = require("./Adapter")

local QuickNet = require("../Vendor/quicknet") :: any

local Data = QuickNet.Data

local UNLIMITED_CALLS = 1000000000
local WINDOW_SECONDS = 30

local function Event(Name: string, Schema: any): any
	return QuickNet:register(Name, Schema):SetRateLimit(UNLIMITED_CALLS, WINDOW_SECONDS)
end

local Events: { [string]: any } = {
	Booleans = Event("Booleans", { Data.Boolean }),
	Entities = Event("Entities", { Adapter.EntityFields(Data.NumberU8) }),
	Strings = Event("Strings", { Data.String }),
	Numbers = Event("Numbers", { Data.NumberU8 }),
	Dict = Event("Dict", { [Data.String] = Data.NumberU8 }),
	Vectors = Event("Vectors", { Data.Vector3F32 }),
}

return Adapter.RemoteEvents(Events)
